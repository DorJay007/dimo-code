//! Windows workspace paths. Pin directories while resolving a relative name;
//! inspect the opened handles, not a separate metadata lookup before opening.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use winapi_util::file::information;
use windows_permissions::{
    SecurityDescriptor,
    constants::{SeObjectType::SE_FILE_OBJECT, SecurityInformation as Security},
    wrappers::{
        ConvertSecurityDescriptorToStringSecurityDescriptor as to_sddl,
        ConvertStringSecurityDescriptorToSecurityDescriptor as from_sddl, GetSecurityInfo,
        SetSecurityInfo,
    },
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, WRITE_DAC,
};
use winsafe::{HACCESSTOKEN, TokenInfo, co};

fn dacl(descriptor: &SecurityDescriptor) -> Result<String> {
    let acl = to_sddl(descriptor, Security::Dacl)?
        .into_string()
        .map_err(|_| anyhow::anyhow!("文件访问控制列表无效"))?;
    ensure!(
        acl.starts_with("D:") && acl.contains('('),
        "文件缺少访问控制列表"
    );
    // Windows sets SE_DACL_AUTO_INHERITED when applying an ACL. It records
    // inheritance processing, not a grant. Keep protection and every ACE intact.
    if let Some(entries) = acl.strip_prefix("D:AI(") {
        return Ok(format!("D:({entries}"));
    }
    if let Some(entries) = acl.strip_prefix("D:PAI(") {
        return Ok(format!("D:P({entries}"));
    }
    Ok(acl)
}

pub(crate) fn file_dacl(file: &File) -> Result<String> {
    let sd = GetSecurityInfo(file, SE_FILE_OBJECT, Security::Dacl)?;
    dacl(&sd)
}

pub(crate) fn set_dacl(file: &mut File, acl: &str) -> Result<()> {
    ensure!(
        acl.starts_with("D:")
            && acl.contains('(')
            && !acl.contains(['\0', '\n'])
            && !acl.contains("NO_ACCESS_CONTROL"),
        "文件访问控制列表无效"
    );
    let descriptor = from_sddl(acl)?;
    let mut flags = Security::Dacl;
    if acl.starts_with("D:P") {
        flags |= Security::ProtectedDacl;
    }
    let entries = descriptor.dacl().context("文件缺少访问控制列表")?;
    SetSecurityInfo(file, SE_FILE_OBJECT, flags, None, None, Some(entries), None)?;
    Ok(())
}

pub(crate) fn private_acl() -> Result<String> {
    let token = HACCESSTOKEN::GetCurrentProcessToken();
    let TokenInfo::User(user) = token.GetTokenInformation(co::TOKEN_INFORMATION_CLASS::User)?
    else {
        bail!("无法获取当前 Windows 用户");
    };
    let sid = winsafe::ConvertSidToStringSid(user.User.Sid().context("缺少当前用户 SID")?)?;
    let sd = from_sddl(&format!("D:P(A;OICI;FA;;;{sid})"))?;
    dacl(&sd)
}

pub(crate) fn create_private_dir(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    // Set a protected, inheritable user-only ACL before writing any journal or index data.
    let mut dir = File::options()
        .access_mode(FILE_GENERIC_READ | WRITE_DAC)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = dir.metadata()?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "私有目录不能是链接或重解析点"
    );
    set_dacl(&mut dir, &private_acl()?)
}

pub(crate) fn check_private_dir(path: &Path) -> Result<File> {
    let dir = open_dir(path)?;
    let actual = file_dacl(&dir)?;
    let expected = private_acl()?;
    ensure!(actual == expected, "目录必须是私有目录");
    Ok(dir)
}

pub(crate) struct Parent {
    path: PathBuf,
    // Without FILE_SHARE_DELETE the resolved ancestors cannot be renamed out
    // from under a transaction between its preview checks and file operations.
    _dirs: Vec<File>,
}

impl Parent {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn read(&self) -> Result<File> {
        read_file(self.path())
    }
}

pub(crate) fn open_dir(path: &Path) -> Result<File> {
    let dir = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = dir.metadata()?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "工作区路径必须是普通目录，不能是链接或重解析点"
    );
    Ok(dir)
}

/// The parent directory must already be trusted or locked by `lock_parent`.
pub(crate) fn read_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && information(&file)?.number_of_links() == 1,
        "只允许独立普通文件"
    );
    Ok(file)
}

fn valid_component(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with(['.', ' '])
        || part.contains([':', '*', '?', '"', '<', '>', '|'])
        || part.chars().any(char::is_control)
    {
        return false;
    }
    // Device names stay reserved even with a suffix, e.g. NUL.txt.
    let stem = part.split_once('.').map_or(part, |(s, _)| s).trim_end();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
    {
        return false;
    }
    !stem.split_at_checked(3).is_some_and(|(prefix, number)| {
        (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
            && matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
    })
}

pub(crate) fn valid_relative(path: &str) -> bool {
    path.split(['/', '\\']).all(valid_component)
}

pub(crate) fn lock_parent(
    root: &Path,
    relative: &str,
    create: bool,
    created: &mut Vec<(String, u64, u64)>,
) -> Result<Parent> {
    ensure!(valid_relative(relative), "只允许工作区相对路径");
    let mut path = root.canonicalize()?;
    let mut dirs = vec![open_dir(&path)?];
    let mut parts = relative.split(['/', '\\']);
    let name = parts
        .next_back()
        .ok_or_else(|| anyhow::anyhow!("缺少文件名"))?;
    let mut len = 0;
    for part in parts {
        path.push(part);
        len += part.len();
        let made = if create {
            match fs::create_dir(&path) {
                Ok(()) => true,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => false,
                Err(e) => return Err(e.into()),
            }
        } else {
            false
        };
        let dir = open_dir(&path)?;
        if made {
            let info = information(&dir)?;
            created.push((
                relative[..len].replace('\\', "/"),
                info.volume_serial_number(),
                info.file_index(),
            ));
        }
        dirs.push(dir);
        len += 1;
    }
    path.push(name);
    Ok(Parent { path, _dirs: dirs })
}

// Use the same keys for read versions, staged proposals and editor approvals.
// Never rewrite arbitrary arguments (notably replacement text and shell commands).
pub(crate) fn normalize_arguments(name: &str, mut args: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    fn normalize(value: &mut Value) {
        if let Value::String(path) = value
            && path.contains('\\')
        {
            *path = path.replace('\\', "/");
        }
    }
    fn field(obj: &mut Value, key: &str) {
        if let Some(path) = obj.get_mut(key) {
            normalize(path);
        }
    }
    match name {
        "read"
        | "read_file"
        | "file_outline"
        | "view"
        | "create_file"
        | "delete_file"
        | "rename_file"
        | "codebase-retrieval"
        | "codebase-retrieval-raw" => {
            field(&mut args, "path");
            if name == "rename_file" {
                field(&mut args, "to");
            }
        }
        "grep-search" => field(&mut args, "directory_absolute_path"),
        "propose_edits" => {
            if let Some(Value::Array(changes)) = args.get_mut("changes") {
                for change in changes {
                    field(change, "path");
                }
            }
        }
        "repo_map" => {
            if let Some(Value::Array(focus)) = args.get_mut("focus") {
                focus.iter_mut().for_each(normalize);
            }
        }
        _ => {}
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::snapshot;

    #[test]
    fn workspace_text_and_alias_rules() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path();
        let sample = root.join("文档/notes.txt");
        fs::create_dir(root.join("文档"))?;
        fs::write(&sample, "第一行\r\n")?;
        for path in ["文档/notes.txt", r"文档\notes.txt"] {
            assert_eq!(snapshot(root, path)?, "第一行\r\n");
        }
        fs::hard_link(&sample, root.join("other.txt"))?;
        assert!(snapshot(root, "other.txt").is_err());
        fs::remove_file(root.join("other.txt"))?;
        fs::write(&sample, vec![b'x'; 1 << 20])?;
        assert_eq!(snapshot(root, "文档/notes.txt")?.len(), 1 << 20);
        for invalid in [vec![0xff], vec![0], vec![b'x'; (1 << 20) + 1]] {
            fs::write(&sample, invalid)?;
            assert!(snapshot(root, "文档/notes.txt").is_err());
        }
        Ok(())
    }

    #[test]
    fn windows_paths_match_edit_versions_without_rewriting_contents() -> Result<()> {
        use crate::tools::{Call, Mode, Policy};
        let temp = tempfile::tempdir()?;
        fs::create_dir(temp.path().join("src"))?;
        fs::write(temp.path().join("src/sample.txt"), "old")?;
        let paths = [r"src\sample.txt".to_owned()];
        let mut policy = Policy::capture(Mode::Agent, temp.path(), &paths)?;
        policy.enable_edit_proposals(&paths)?;
        let call = Call::parse(
            "update",
            "propose_edits",
            r#"{"changes":[{"path":"src\\sample.txt","old_str":"old","new_str":"C:\\new"}]}"#,
        )?;
        let home = tempfile::tempdir()?;
        let preview = policy.propose(&call.arguments)?.preview(home.path())?;
        assert_eq!(preview.files[0].after, r"C:\new");
        assert_eq!(
            fs::read_to_string(temp.path().join("src/sample.txt"))?,
            "old"
        );
        Ok(())
    }

    #[test]
    fn invalid_targets_are_rejected_before_creating_directories() -> Result<()> {
        let root = tempfile::tempdir()?;
        for path in [
            "../notes.txt",
            r"C:\notes.txt",
            r"\\server\share\notes.txt",
            "new/../x",
            "new/a:b",
            "new/a.",
            "new/NUL.txt",
            "new/coM1",
            "new/lpt².log",
            "new//x",
        ] {
            assert!(
                lock_parent(root.path(), path, true, &mut vec![]).is_err(),
                "{path}"
            );
        }
        assert!(!root.path().join("new").exists());
        Ok(())
    }
}
