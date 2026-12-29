use super::LIMIT;
use anyhow::{Context, Result, ensure};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, openat, renameat_with, unlinkat};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

pub(super) struct Target {
    parent: File,
    name: String,
}

pub(super) struct Image {
    pub text: String,
    pub mode: u32,
    pub identity: (u64, u64),
}

const SAFE: OFlags = OFlags::NOFOLLOW
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

impl Target {
    pub fn open(root: &Path, path: &str) -> Result<Self> {
        Self::resolve(root, path, None)
    }

    pub fn resolve(
        root: &Path,
        path: &str,
        mut created: Option<&mut Vec<(String, u64, u64)>>,
    ) -> Result<Self> {
        ensure!(
            path.len() <= 4096 && !path.chars().any(char::is_control),
            "路径无效"
        );
        let mut parts = path.split('/');
        ensure!(
            parts
                .clone()
                .all(|part| !part.is_empty() && !part.starts_with('.')),
            "仅允许工作区非隐藏相对路径"
        );
        let name = parts.next_back().context("缺少文件名")?.to_owned();
        let mut parent = File::open(root)?;
        let mut length = 0;
        for part in parts {
            let mut made = false;
            if created.is_some() {
                match rustix::fs::mkdirat(&parent, part, Mode::from_raw_mode(0o755)) {
                    Ok(()) => {
                        parent.sync_all()?;
                        made = true;
                    }
                    Err(rustix::io::Errno::EXIST) => (),
                    Err(error) => return Err(error.into()),
                }
            }
            parent = openat(
                &parent,
                part,
                SAFE | OFlags::DIRECTORY | OFlags::RDONLY,
                Mode::empty(),
            )?
            .into();
            length += part.len();
            if made && let Some(dirs) = created.as_mut() {
                let meta = parent.metadata()?;
                dirs.push((path[..length].to_string(), meta.dev(), meta.ino()));
            }
            length += 1;
        }
        Ok(Self { parent, name })
    }

    pub fn remove_empty(root: &Path, path: &str, dev: u64, ino: u64) -> Result<()> {
        let target = Self::open(root, path)?;
        let dir = File::from(openat(
            &target.parent,
            target.name.as_str(),
            SAFE | OFlags::DIRECTORY | OFlags::RDONLY,
            Mode::empty(),
        )?);
        let metadata = dir.metadata()?;
        if metadata.dev() == dev && metadata.ino() == ino {
            unlinkat(&target.parent, target.name.as_str(), AtFlags::REMOVEDIR)?;
            target.parent.sync_all()?;
        }
        Ok(())
    }

    fn read_named(&self, name: &str) -> Result<Image> {
        let file = File::from(openat(
            &self.parent,
            name,
            SAFE | OFlags::RDONLY,
            Mode::empty(),
        )?);
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o7000 == 0,
            "仅支持无特殊权限的独立普通文件"
        );
        let mut text = String::new();
        file.take((LIMIT + 1) as u64).read_to_string(&mut text)?;
        ensure!(
            text.len() <= LIMIT && !text.contains('\0'),
            "仅支持 1 MiB 以内 UTF-8 文本"
        );
        Ok(Image {
            text,
            mode: meta.mode() & 0o777,
            identity: (meta.dev(), meta.ino()),
        })
    }

    pub fn read(&self) -> Result<Image> {
        self.read_named(&self.name)
    }

    pub fn current(root: &Path, path: &str) -> Result<Option<Image>> {
        match Self::open(root, path).and_then(|target| target.read()) {
            Ok(image) => Ok(Some(image)),
            Err(error)
                if error.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::NOENT) =>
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
        &mode: &u32,
        swapped: &mut bool,
    ) -> Result<()> {
        let target = Self::open(root, path)?;
        let stage = format!(".dimo-stage-{}", uuid::Uuid::new_v4());
        let rename = |from: &str, to: &str| {
            renameat_with(
                &target.parent,
                from,
                &target.parent,
                to,
                RenameFlags::NOREPLACE,
            )
        };
        match (expected, next) {
            (Some(image), Some(text)) => return target.exchange(image, text, swapped),
            (None, Some(text)) => {
                let mut file = File::from(openat(
                    &target.parent,
                    stage.as_str(),
                    SAFE | OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY,
                    Mode::from_raw_mode(0o600),
                )?);
                let result = (|| -> Result<()> {
                    file.write_all(text.as_bytes())?;
                    rustix::fs::fchmod(&file, Mode::from_raw_mode(mode as _))?;
                    file.sync_all()?;
                    let prepared = target.read_named(&stage)?;
                    let meta = file.metadata()?;
                    ensure!(
                        prepared.identity == (meta.dev(), meta.ino())
                            && prepared.text == text
                            && prepared.mode == mode,
                        "创建期间临时文件变化"
                    );
                    rename(&stage, &target.name)?;
                    Ok(())
                })();
                if result.is_err() {
                    let _ = unlinkat(&target.parent, stage.as_str(), AtFlags::empty());
                }
                result?;
            }
            (Some(image), None) => {
                let matches = |current: Image| {
                    current.identity == image.identity
                        && current.mode == mode
                        && current.text == image.text
                };
                ensure!(matches(target.read()?), "删除前文件变化");
                rename(&target.name, &stage)?;
                if !target.read_named(&stage).is_ok_and(matches) {
                    rename(&stage, &target.name)
                        .with_context(|| format!("恢复冲突，保留 {stage}"))?;
                    anyhow::bail!("删除期间发生并发修改");
                }
                *swapped = true;
                unlinkat(&target.parent, stage.as_str(), AtFlags::empty())?;
            }
            (None, None) => return Ok(()),
        }
        *swapped = true;
        target.parent.sync_all()?;
        Ok(())
    }

    pub fn exchange(&self, expected: &Image, replacement: &str, swapped: &mut bool) -> Result<()> {
        let stage = format!(".dimo-stage-{}", uuid::Uuid::new_v4());
        let mut file = File::from(openat(
            &self.parent,
            stage.as_str(),
            SAFE | OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY,
            Mode::from_raw_mode(0o600),
        )?);
        let swap = || {
            renameat_with(
                &self.parent,
                stage.as_str(),
                &self.parent,
                self.name.as_str(),
                RenameFlags::EXCHANGE,
            )
        };
        let mut remove = true;
        let result = (|| -> Result<()> {
            file.write_all(replacement.as_bytes())?;
            rustix::fs::fchmod(&file, Mode::from_raw_mode(expected.mode as _))?;
            file.sync_all()?;
            let matches = |image: &Image| {
                image.identity == expected.identity
                    && image.mode == expected.mode
                    && image.text == expected.text
            };
            ensure!(matches(&self.read()?), "提交前文件变化");
            let staged = file.metadata()?;
            let prepared = self.read_named(&stage)?;
            ensure!(
                prepared.identity == (staged.dev(), staged.ino())
                    && prepared.text == replacement
                    && prepared.mode == expected.mode,
                "临时文件被修改"
            );
            swap()?;
            *swapped = true;
            remove = false;
            if !self.read_named(&stage).is_ok_and(|image| matches(&image)) {
                let live = self.read()?;
                ensure!(
                    live.identity == (staged.dev(), staged.ino())
                        && live.text == replacement
                        && live.mode == expected.mode,
                    "交换期间发生并发修改，保留 {stage}"
                );
                swap().with_context(|| format!("恢复并发修改失败，保留 {stage}"))?;
                *swapped = false;
                remove = true;
                anyhow::bail!("交换时检测到并发修改");
            }
            remove = true;
            Ok(())
        })();
        if remove {
            unlinkat(&self.parent, stage.as_str(), AtFlags::empty())?;
        }
        self.parent.sync_all()?;
        result
    }
}
