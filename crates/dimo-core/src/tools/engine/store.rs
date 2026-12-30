use super::{syntax, vector};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub type Key = [u8; 32];
pub fn digest(bytes: impl AsRef<[u8]>) -> Key {
    Sha256::digest(bytes).into()
}
pub fn identity(root: &Path) -> String {
    format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()))
}

#[derive(Serialize, Deserialize)]
pub struct Document {
    pub(super) syntax: syntax::Syntax,
    pub ranges: Vec<(usize, usize)>,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Cache {
    pub docs: HashMap<Key, Document>,
    pub paths: BTreeMap<String, Key>,
    pub vectors: vector::Vectors,
}
pub struct Workspace {
    #[cfg(windows)]
    _root_dir: fs::File,
    #[cfg(windows)]
    _cache_handles: (fs::File, fs::File),
    stamps: BTreeMap<PathBuf, Stamp>,
    refs: HashMap<Key, usize>,
    bytes: usize,
    pub delta: Vec<String>,
    pub structure_changed: bool,
    pub root: PathBuf,
    pub dir: PathBuf,
    pub cache: Cache,
    pub texts: BTreeMap<String, String>,
    pub parsed: usize,
    pub skipped: usize,
    pub needs_save: bool,
}

#[cfg(windows)]
#[derive(PartialEq, Eq, Clone, Copy)]
struct Stamp {
    volume: u64,
    file: u64,
    created: Option<u64>,
    modified: Option<u64>,
    size: u64,
    links: u64,
    attributes: u64,
    directory: bool,
    dirty: bool,
}

#[cfg(windows)]
fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES,
    };

    // Capture identity and attributes from the same handle, including for
    // replacements that preserve the previous file's size and timestamps.
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let info = winapi_util::file::information(&file).ok()?;
    Some(Stamp {
        volume: info.volume_serial_number(),
        file: info.file_index(),
        created: info.creation_time(),
        modified: info.last_write_time(),
        size: info.file_size(),
        links: info.number_of_links(),
        attributes: info.file_attributes(),
        directory: info.file_attributes() & u64::from(FILE_ATTRIBUTE_DIRECTORY) != 0,
        dirty: false,
    })
}

#[cfg(not(windows))]
#[derive(PartialEq, Eq, Clone, Copy)]
struct Stamp {
    mtime: std::time::SystemTime,
    size: u64,
    identity: (u64, i64, i64),
    directory: bool,
}
#[cfg(not(windows))]
fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = path.symlink_metadata().ok()?;
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        (metadata.ino(), metadata.ctime(), metadata.ctime_nsec())
    };
    #[cfg(not(unix))]
    let identity = (0, 0, 0);
    Some(Stamp {
        mtime: metadata.modified().ok()?,
        size: metadata.len(),
        identity,
        directory: metadata.is_dir(),
    })
}

// Verbatim Windows roots need native separators for watcher and stamp keys.
pub(super) fn join_relative(root: &Path, rel: &str) -> PathBuf {
    let mut path = root.to_owned();
    path.extend(rel.split('/'));
    path
}

fn relative(root: &Path, absolute: &Path) -> Result<String> {
    let path = absolute.strip_prefix(root)?.to_str().context("非 UTF8 路径")?;
    #[cfg(windows)]
    return Ok(path.replace('\\', "/"));
    #[cfg(not(windows))]
    Ok(path.to_owned())
}

fn load_text(root: &Path, path: &str) -> Option<(String, Key)> {
    let text = super::super::snapshot(root, path).ok()?;
    if sensitive(&text) || text.lines().any(|line| line.len() > 32768) {
        return None;
    }
    let ext = path.rsplit_once('.').map_or("", |pair| pair.1);
    let key = Sha256::new()
        .chain_update(ext)
        .chain_update([0])
        .chain_update(&text)
        .finalize()
        .into();
    Some((text, key))
}

pub(super) fn is_ignored_watch_path(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    for comp in rel.components() {
        let std::path::Component::Normal(os_name) = comp else {
            continue;
        };
        let Some(name) = os_name.to_str() else {
            continue;
        };
        // Keep ignore-rule files watched so changes to .gitignore/.dimoignore still trigger rescan.
        let lower = name.to_ascii_lowercase();
        if IGNORE_FILES.contains(&lower.as_str()) {
            continue;
        }
        if lower.starts_with('.')
            || matches!(
                lower.as_str(),
                "target"
                    | "dist"
                    | "build"
                    | "out"
                    | "coverage"
                    | "node_modules"
                    | "vendor"
                    | "__pycache__"
                    | "venv"
                    | "sessions"
                    | "checkpoints"
            )
        {
            return true;
        }
    }
    false
}

const IGNORE_FILES: [&str; 3] = [".dimoignore", ".gitignore", ".ignore"];

#[cfg(windows)]
fn safe_ignore_files(dir: &Path) -> bool {
    // The ignore walker reads these itself, outside snapshot(). Do not let
    // a linked rule file direct it to read beyond the project.
    IGNORE_FILES.iter().all(|name| {
        match crate::windows_fs::read_file(&dir.join(name)) {
            Ok(_) => true,
            Err(err) => err
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        }
    })
}

#[cfg(windows)]
fn excluded(attributes: u64) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT,
    };
    attributes & u64::from(FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_HIDDEN) != 0
}

fn safe_entry(entry: &ignore::DirEntry) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    if !entry.file_name().to_str().is_some_and(safe) {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        entry.metadata().is_ok_and(|m| {
            !excluded(u64::from(m.file_attributes()))
                && (!m.is_dir() || safe_ignore_files(entry.path()))
        })
    }
    #[cfg(not(windows))]
    true
}

fn indexable_file(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        path.symlink_metadata()
            .is_ok_and(|m| m.is_file() && !excluded(u64::from(m.file_attributes())))
    }
    #[cfg(not(windows))]
    path.is_file()
}

fn safe(name: &str) -> bool {
    #[cfg(windows)]
    if !crate::windows_fs::valid_relative(name) {
        return false;
    }
    let n = name.to_ascii_lowercase();
    !n.starts_with('.')
        && !n.chars().any(char::is_control)
        && !matches!(
            n.as_str(),
            "target"
                | "dist"
                | "build"
                | "out"
                | "coverage"
                | "node_modules"
                | "vendor"
                | "__pycache__"
                | "venv"
                | "sessions"
                | "checkpoints"
                | "cli-config.json"
                | "id_rsa"
                | "id_ed25519"
                | "package-lock.json"
                | "cargo.lock"
                | "yarn.lock"
                | "pnpm-lock.yaml"
        )
        && ![
            "secret",
            "credential",
            "private_key",
            "private-key",
            "keystore",
            "password",
        ]
        .iter()
        .any(|s| n.contains(s))
        && ![
            ".env",
            ".key",
            ".pem",
            ".p12",
            ".pfx",
            ".jks",
            ".crt",
            ".log",
            ".jsonl",
            ".db",
            ".sqlite",
            ".map",
            ".min.js",
            ".lock",
            ".safetensors",
            ".bin",
        ]
        .iter()
        .any(|s| n.ends_with(s))
}
pub(in crate::tools) fn sensitive(text: &str) -> bool {
    static PAT: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)-----BEGIN [A-Z ]*PRIVATE KEY|(?:sk-|ghp_|AKIA)[a-z0-9_-]{16,}|(?:api[_-]?key|password|access[_-]?token|secret)["']?\s*[:=]\s*["'][^"'\n]{8,}["']"#).ok()
    });
    PAT.as_ref().is_some_and(|re| re.is_match(text))
}
const MAX: u64 = 512 << 20;
impl Workspace {
    pub(super) fn revision(&self) -> String {
        let mut digest = Sha256::new();
        for (path, key) in &self.cache.paths {
            digest.update(path);
            digest.update([0]);
            digest.update(key);
        }
        format!("{:x}", digest.finalize())
    }

    pub fn open(root: &Path, home: &Path, rebuild: bool) -> Result<Self> {
        ensure!(cfg!(any(unix, windows)), "本平台尚未开放项目索引");
        #[cfg(windows)]
        let root_dir = crate::windows_fs::open_dir(root)?;
        let root = root.canonicalize()?;
        ensure!(root.parent().is_some(), "不允许索引系统根目录");
        let name = format!(".local-index-v1-{}", identity(&root));
        #[cfg(windows)]
        let (dir, cache_dir) = {
            fs::create_dir_all(home)?;
            let home_handle = crate::windows_fs::open_dir(home)?;
            let dir = home.canonicalize()?.join(name);
            crate::windows_fs::create_private_dir(&dir)?;
            let handle = crate::windows_fs::check_private_dir(&dir)?;
            (dir, (home_handle, handle))
        };
        #[cfg(not(windows))]
        let dir = home.join(name);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)?;
            let m = fs::symlink_metadata(&dir)?;
            ensure!(
                m.is_dir() && m.permissions().mode() & 0o077 == 0,
                "索引目录权限不安全"
            );
        }
        #[cfg(not(windows))]
        let dir = dir.canonicalize()?;
        let cache = if rebuild {
            None
        } else {
            load(&dir.join("index-v2.bin"))
        };
        Ok(Self {
            #[cfg(windows)]
            _root_dir: root_dir,
            #[cfg(windows)]
            _cache_handles: cache_dir,
            stamps: Default::default(),
            refs: Default::default(),
            bytes: 0,
            delta: vec![],
            structure_changed: true,
            root,
            dir,
            needs_save: cache.is_none(),
            cache: cache.unwrap_or_default(),
            texts: BTreeMap::new(),
            parsed: 0,
            skipped: 0,
        })
    }
    #[cfg(windows)]
    pub(super) fn invalidate(&mut self, full: bool, paths: &std::collections::BTreeSet<PathBuf>) {
        // A write notification can be the only evidence of an in-place edit
        // when an editor restores the timestamp or the volume has coarse time.
        if full {
            self.stamps.clear();
            return;
        }
        for path in paths {
            if let Some(mark) = self.stamps.get_mut(path) {
                mark.dirty = true;
            } else if let Some(root) = self.stamps.get_mut(&self.root) {
                root.dirty = true;
            }
        }
    }

    pub fn reconcile(&mut self, cancel: &AtomicBool) -> Result<bool> {
        let mut changes = Vec::new();
        for (path, old) in &self.stamps {
            if stamp(path) != Some(*old) {
                if old.directory
                    || path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
                {
                    return self.scan(cancel);
                }
                changes.push(path.clone());
            }
        }
        self.incremental(&changes, cancel)
    }

    pub fn incremental(&mut self, changes: &[PathBuf], cancel: &AtomicBool) -> Result<bool> {
        ensure!(self.root.canonicalize()? == self.root, "工作区路径已变更");
        self.delta.clear();
        self.parsed = 0;
        self.structure_changed = false;
        if changes.iter().any(|absolute| {
            self.stamps
                .get(absolute)
                .is_none_or(|before| before.directory)
                || absolute
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with('.'))
                || !indexable_file(absolute)
        }) {
            return self.scan(cancel);
        }
        for absolute in changes {
            ensure!(!cancel.load(Ordering::Relaxed), "已取消");
            let path = relative(&self.root, absolute)?;
            let current = stamp(absolute).context("索引期间文件消失")?;
            let loaded = load_text(&self.root, &path);
            ensure!(stamp(absolute) == Some(current), "索引期间文件变化");
            let old = self.cache.paths.get(&path).copied();
            if old == loaded.as_ref().map(|(_, key)| *key) {
                self.stamps.insert(absolute.clone(), current);
                continue;
            }
            let bytes = self.bytes - self.texts.get(&path).map_or(0, String::len)
                + loaded.as_ref().map_or(0, |(text, _)| text.len());
            ensure!(bytes <= 128 << 20, "项目文本超过 128 MiB");
            self.bytes = bytes;
            self.delta.push(path.clone());
            self.needs_save = true;
            if let Some((text, key)) = loaded {
                self.cache.docs.entry(key).or_insert_with(|| {
                    self.parsed += 1;
                    let syntax =
                        syntax::parse(path.rsplit_once('.').map_or("", |pair| pair.1), &text);
                    let ranges = syntax.ranges(&text);
                    Document { syntax, ranges }
                });
                self.structure_changed |= old.is_none_or(|previous| {
                    !super::outline::same(
                        &self.cache.docs[&previous].syntax,
                        &self.cache.docs[&key].syntax,
                    )
                });
                *self.refs.entry(key).or_default() += 1;
                self.texts.insert(path.clone(), text);
                self.cache.paths.insert(path, key);
            } else {
                self.structure_changed = true;
                self.texts.remove(&path);
                self.cache.paths.remove(&path);
            }
            if let Some(previous) = old {
                let refs = self.refs.get_mut(&previous).context("索引引用丢失")?;
                *refs -= 1;
                if *refs == 0 {
                    self.refs.remove(&previous);
                    self.cache.docs.remove(&previous);
                }
            }
            self.stamps.insert(absolute.clone(), current);
        }
        Ok(!self.delta.is_empty())
    }
    pub fn scan(&mut self, cancel: &AtomicBool) -> Result<bool> {
        ensure!(self.root.canonicalize()? == self.root, "工作区路径已变更");
        let mut paths = Vec::new();
        let mut stamps = BTreeMap::new();
        self.skipped = 0;
        #[cfg(windows)]
        ensure!(safe_ignore_files(&self.root), "忽略规则文件不安全");
        let walker = ignore::WalkBuilder::new(&self.root)
            .parents(false)
            .git_global(false)
            .git_exclude(false)
            .require_git(false)
            .follow_links(false)
            .add_custom_ignore_filename(".dimoignore")
            .ignore_case_insensitive(cfg!(windows))
            .filter_entry(safe_entry)
            .build();
        for e in walker {
            ensure!(!cancel.load(Ordering::Relaxed), "已取消");
            let e = e?;
            ensure!(e.error().is_none(), "忽略规则无效");
            if let Some(mark) = stamp(e.path()) {
                stamps.insert(e.path().to_owned(), mark);
            }
            if e.file_type().is_some_and(|kind| kind.is_dir()) {
                for ignore in IGNORE_FILES {
                    let path = e.path().join(ignore);
                    if let Some(mark) = stamp(&path) {
                        stamps.insert(path, mark);
                    }
                }
            }
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            if e.metadata()?.len() > 1048576 {
                self.skipped += 1;
                continue;
            }
            paths.push(relative(&self.root, e.path())?);
            ensure!(paths.len() <= 100000, "文件数超过 100000");
        }
        let mut live = BTreeMap::new();
        let mut bytes = 0;
        let mut unique = HashMap::new();
        let mut texts = BTreeMap::new();
        for batch in paths.chunks(32) {
            ensure!(!cancel.load(Ordering::Relaxed), "已取消");
            let data = batch
                .par_iter()
                .filter_map(|path| {
                    let absolute = join_relative(&self.root, path);
                    let (text, id) = if self
                        .stamps
                        .get(&absolute)
                        .is_some_and(|mark| Some(mark) == stamps.get(&absolute))
                    {
                        (self.texts.get(path)?.clone(), *self.cache.paths.get(path)?)
                    } else {
                        load_text(&self.root, path)?
                    };
                    let ext = path.rsplit_once('.').map_or("", |p| p.1);
                    Some((path, text, id, ext))
                })
                .collect::<Vec<_>>();
            self.skipped += batch.len() - data.len();
            for (path, text, id, ext) in data {
                bytes += text.len();
                ensure!(bytes <= 128 << 20, "项目文本超过 128 MiB，请缩小范围");
                unique.insert(id, (path, ext));
                live.insert(path.clone(), id);
                texts.insert(path.clone(), text);
            }
        }
        let changed = self.cache.paths != live;
        self.delta = live
            .keys()
            .chain(self.cache.paths.keys())
            .filter(|path| self.cache.paths.get(*path) != live.get(*path))
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        self.stamps = stamps;
        self.bytes = bytes;
        self.texts = texts;
        self.refs.clear();
        for key in live.values() {
            *self.refs.entry(*key).or_default() += 1;
        }
        self.needs_save |= changed;
        let new: Vec<_> = unique
            .par_iter()
            .filter(|(key, _)| !self.cache.docs.contains_key(*key))
            .map(|(&key, &(path, ext))| {
                ensure!(!cancel.load(Ordering::Relaxed), "已取消");
                let src = &self.texts[path];
                let syntax = syntax::parse(ext, src);
                let ranges = syntax.ranges(src);
                Ok((key, Document { syntax, ranges }))
            })
            .collect::<Result<_>>()?;
        self.parsed = new.len();
        self.cache.docs.extend(new);
        self.structure_changed = self.delta.iter().any(|path| {
            let Some((before, after)) = self.cache.paths.get(path).zip(live.get(path)) else {
                return true;
            };
            !super::outline::same(
                &self.cache.docs[before].syntax,
                &self.cache.docs[after].syntax,
            )
        });
        self.cache.docs.retain(|key, _| unique.contains_key(key));
        self.cache.paths = live;
        Ok(changed)
    }
    pub fn save(&self) -> Result<()> {
        ensure!(
            bincode::serialized_size(&self.cache)? <= MAX,
            "索引缓存过大"
        );
        let data = bincode::serialize(&self.cache)?;
        let mut f = tempfile::NamedTempFile::new_in(&self.dir)?;
        f.write_all(&digest(&data))?;
        f.write_all(&data)?;
        f.as_file().sync_all()?;
        f.persist(self.dir.join("index-v2.bin"))?;
        Ok(())
    }
}
fn load(p: &Path) -> Option<Cache> {
    use std::io::Read;
    #[cfg(windows)]
    let file = crate::windows_fs::read_file(p).ok()?;
    #[cfg(not(windows))]
    let file = {
        if !fs::symlink_metadata(p).ok()?.is_file() {
            return None;
        }
        fs::File::open(p).ok()?
    };
    let size = file.metadata().ok()?.len();
    if !(32..=MAX + 32).contains(&size) {
        return None;
    }
    let mut b = Vec::with_capacity(size as usize);
    file.take(size).read_to_end(&mut b).ok()?;
    let (sum, data) = b.split_at_checked(32)?;
    if digest(data) != sum {
        return None;
    }
    bincode::deserialize(data).ok()
}
