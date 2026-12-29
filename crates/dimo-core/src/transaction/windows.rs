use super::LIMIT;
use crate::windows_fs::{Parent, lock_parent, open_dir, read_file};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use uuid::Uuid;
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
use windows_sys::Win32::{
    Foundation::ERROR_UNABLE_TO_MOVE_REPLACEMENT_2,
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE, WRITE_DAC,
    },
};
use winsafe::{HACCESSTOKEN, MoveFileEx, ReplaceFile, TokenInfo, co};

fn name(path: &Path) -> Result<&str> {
    path.to_str().context("事务路径需为有效 Unicode")
}

fn move_new(from: &Path, to: &Path) -> Result<()> {
    MoveFileEx(name(from)?, Some(name(to)?), co::MOVEFILE::WRITE_THROUGH)?;
    Ok(())
}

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

fn file_dacl(file: &File) -> Result<String> {
    let sd = GetSecurityInfo(file, SE_FILE_OBJECT, Security::Dacl)?;
    dacl(&sd)
}

fn set_dacl(file: &mut File, acl: &str) -> Result<()> {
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

fn private_acl() -> Result<String> {
    let token = HACCESSTOKEN::GetCurrentProcessToken();
    let TokenInfo::User(user) = token.GetTokenInformation(co::TOKEN_INFORMATION_CLASS::User)?
    else {
        bail!("无法获取当前 Windows 用户");
    };
    let sid = winsafe::ConvertSidToStringSid(user.User.Sid().context("缺少当前用户 SID")?)?;
    let sd = from_sddl(&format!("D:P(A;OICI;FA;;;{sid})"))?;
    dacl(&sd)
}

pub(super) fn create_private_dir(path: &Path) -> Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    // Set a protected, inheritable user-only ACL before writing any journal data.
    let mut dir = File::options()
        .access_mode(FILE_GENERIC_READ | WRITE_DAC)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = dir.metadata()?;
    ensure!(
        meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "事务目录不能是链接或重解析点"
    );
    set_dacl(&mut dir, &private_acl()?)
}

pub(super) fn check_private_dir(path: &Path) -> Result<File> {
    let dir = open_dir(path)?;
    let actual = file_dacl(&dir)?;
    let expected = private_acl()?;
    ensure!(actual == expected, "事务目录必须是私有目录");
    Ok(dir)
}

pub(super) fn lock_file(dir: &Path) -> Result<File> {
    // LockFileEx needs a regular file, not a directory handle. Never truncate it.
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir.join(".lock"))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && information(&file)?.number_of_links() == 1,
        "无效事务锁"
    );
    Ok(file)
}

fn identity(file: &File) -> Result<(u64, u64)> {
    let info = information(file)?;
    Ok((info.volume_serial_number(), info.file_index()))
}

#[derive(PartialEq)]
pub(super) struct Image {
    pub text: String,
    pub mode: Option<String>,
    pub identity: (u64, u64),
}

impl Image {
    fn read(file: &File) -> Result<Self> {
        ensure!(
            !file.metadata()?.permissions().readonly(),
            "不允许修改只读文件"
        );
        let mut text = String::new();
        file.take((LIMIT + 1) as u64).read_to_string(&mut text)?;
        ensure!(
            text.len() <= LIMIT && !text.contains('\0'),
            "仅支持 1 MiB 以内 UTF-8 文本"
        );
        Ok(Self {
            text,
            mode: Some(file_dacl(file)?),
            identity: identity(file)?,
        })
    }
}

pub(super) struct Target(Parent);

impl Target {
    pub fn open(root: &Path, path: &str) -> Result<Self> {
        Self::resolve(root, path, None)
    }

    pub fn resolve(
        root: &Path,
        path: &str,
        created: Option<&mut Vec<(String, u64, u64)>>,
    ) -> Result<Self> {
        ensure!(
            path.len() <= 4096
                && !path.contains('\\')
                && !path.split('/').any(|p| p.starts_with('.')),
            "仅允许工作区非隐藏相对路径，目录分隔符为 /"
        );
        Ok(Self(lock_parent(
            root,
            path,
            created.is_some(),
            created.unwrap_or(&mut Vec::new()),
        )?))
    }

    pub fn remove_empty(root: &Path, path: &str, volume: u64, index: u64) -> Result<()> {
        let target = Self::open(root, path)?;
        let path = target.0.path();
        let found = identity(&open_dir(path)?)?;
        if found == (volume, index) {
            fs::remove_dir(path)?;
        }
        Ok(())
    }

    pub fn read(&self) -> Result<Image> {
        Image::read(&self.0.read()?)
    }

    pub fn current(root: &Path, path: &str) -> Result<Option<Image>> {
        match Self::open(root, path).and_then(|target| target.read()) {
            Ok(image) => Ok(Some(image)),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub fn put(
        root: &Path,
        path: &str,
        expected: Option<&Image>,
        next: Option<&str>,
        mode: &Option<String>,
        swapped: &mut bool,
    ) -> Result<Option<String>> {
        let target = Self::open(root, path)?;
        let path = target.0.path();
        let backup = path.with_file_name(format!(".dimo-backup-{}", Uuid::new_v4()));
        let backup_matches = |expected: &Image| {
            read_file(&backup)
                .and_then(|f| Image::read(&f))
                .is_ok_and(|old| &old == expected)
        };
        let Some(text) = next else {
            let Some(expected) = expected else {
                return Ok(None);
            };
            let current = target.0.read()?;
            ensure!(&Image::read(&current)? == expected, "删除前文件变化");
            move_new(path, &backup)?;
            *swapped = true;
            if !backup_matches(expected) {
                move_new(&backup, path)
                    .with_context(|| format!("恢复冲突，保留 {}", backup.display()))?;
                *swapped = false;
                bail!("删除期间发生并发修改");
            }
            fs::remove_file(&backup)?;
            return Ok(None);
        };

        let mut temp = tempfile::Builder::new()
            .prefix(".dimo-stage-")
            .rand_bytes(16)
            .make_in(path.parent().context("缺少父目录")?, |stage| {
                File::options()
                    .create_new(true)
                    .write(true)
                    .access_mode(FILE_GENERIC_READ | FILE_GENERIC_WRITE | WRITE_DAC)
                    .share_mode(0)
                    .open(stage)
            })?;
        let file = temp.as_file_mut();
        if let Some(acl) = mode
            && file_dacl(file)? != *acl
        {
            set_dacl(file, acl)?;
            ensure!(file_dacl(file)? == *acl, "不能保留文件访问权限");
        }
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        let staged_id = identity(file)?;
        // ReplaceFile opens its replacement exclusively, so close our stage handle first.
        let mut stage = temp.into_temp_path();
        let current = if let Some(expected) = expected {
            let file = target.0.read()?;
            ensure!(&Image::read(&file)? == expected, "提交前文件变化");
            Some(file)
        } else {
            None
        };
        let prepared = Image::read(&read_file(&stage)?)?;
        ensure!(
            prepared.identity == staged_id
                && prepared.text == text
                && (mode.is_none() || prepared.mode == *mode),
            "临时文件被修改"
        );
        let Some(expected) = expected else {
            move_new(&stage, path)?;
            stage.disable_cleanup(true);
            *swapped = true;
            ensure!(target.read()? == prepared, "创建期间文件变化");
            return Ok(prepared.mode);
        };

        // Preserve DACLs, creation time, streams and compression. The original remains
        // available for identity/content validation even if another writer renamed it.
        if let Err(error) = ReplaceFile(
            name(path)?,
            name(&stage)?,
            Some(name(&backup)?),
            Default::default(),
        ) {
            if error.raw() == ERROR_UNABLE_TO_MOVE_REPLACEMENT_2 {
                *swapped = true;
                move_new(&backup, path)
                    .with_context(|| format!("无法恢复原文件，保留 {}", backup.display()))?;
                *swapped = false;
            }
            return Err(error.into());
        }
        stage.disable_cleanup(true);
        *swapped = true;
        let matches = backup_matches(expected);
        let mut live = File::options()
            .access_mode(FILE_GENERIC_READ | WRITE_DAC)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let actual = Image::read(&live)?;
        ensure!(
            actual.identity == prepared.identity
                && actual.text == prepared.text
                && information(&live)?.number_of_links() == 1,
            "交换期间文件变化，保留 {}",
            backup.display()
        );
        // ReplaceFile can merge inherited ACEs as explicit grants. Reapply the
        // staged DACL on the pinned new file and verify it before dropping the backup.
        let permissions = (|| -> Result<()> {
            if actual.mode != prepared.mode {
                let acl = prepared.mode.as_deref().context("缺少文件权限")?;
                set_dacl(&mut live, acl)?;
                ensure!(file_dacl(&live)? == acl, "不能保留文件访问权限");
            }
            Ok(())
        })();
        drop(live);
        if !matches || permissions.is_err() {
            drop(current);
            MoveFileEx(
                name(&backup)?,
                Some(name(path)?),
                co::MOVEFILE::REPLACE_EXISTING,
            )
            .with_context(|| format!("恢复并发修改失败，保留 {}", backup.display()))?;
            *swapped = false;
            permissions?;
            bail!("交换时检测到并发修改");
        }
        fs::remove_file(&backup)?;
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_acl_invalidates_an_edit_even_when_contents_match() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("file");
        fs::write(&path, "old")?;
        let target = Target::open(root.path(), "file")?;
        let before = target.read()?;
        let mut file = File::options()
            .access_mode(FILE_GENERIC_READ | WRITE_DAC)
            .open(&path)?;
        set_dacl(&mut file, &private_acl()?).context("设置测试文件权限")?;
        drop(file);
        let protected = target.read()?;
        assert_ne!(before.mode, protected.mode);
        let mut swapped = false;
        let result = Target::put(
            root.path(),
            "file",
            Some(&before),
            Some("new"),
            &before.mode,
            &mut swapped,
        );
        assert!(result.is_err() && !swapped);
        assert!(target.read()? == protected);
        Target::put(
            root.path(),
            "file",
            Some(&protected),
            Some("new"),
            &protected.mode,
            &mut swapped,
        )?;
        let changed = target.read()?;
        assert_eq!(changed.text, "new");
        assert_eq!(changed.mode, protected.mode);
        Ok(())
    }
}
