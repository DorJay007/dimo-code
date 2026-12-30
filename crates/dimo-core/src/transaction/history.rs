use super::{Journal, LIMIT, State, digest};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{fs, path::Path};
use uuid::Uuid;

const MAX_ENTRIES: usize = 30;
const MAX_BYTES: usize = 64 * LIMIT;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    state: State,
    files: usize,
    bytes: usize,
    reserved_bytes: usize,
    modified_ns: i64,
    version: String,
}

pub(super) struct History {
    entries: Vec<Entry>,
    bytes: usize,
}

impl State {
    pub(super) fn headroom(self) -> usize {
        match self {
            State::Applying => 0,
            State::Applied | State::Undoing => 1,
            State::Undone => 2,
        }
    }
}

impl History {
    pub fn scan(dir: &Path, workspace: &str) -> Result<Self> {
        let mut entries = Vec::new();
        let mut bytes = 0usize;
        for item in fs::read_dir(dir)? {
            let item = item?;
            let path = item.path();
            let Some(extension) = path.extension() else {
                continue;
            };
            #[cfg(windows)]
            ensure!(
                !extension.as_encoded_bytes().eq_ignore_ascii_case(b"txn") || extension == "txn",
                "无效事务文件名"
            );
            if extension != "txn" {
                continue;
            }
            let id = path
                .file_stem()
                .and_then(|name| name.to_str())
                .context("无效事务文件名")?;
            let meta = item.metadata()?;
            ensure!(
                meta.is_file() && Uuid::parse_str(id)?.to_string() == id,
                "无效事务记录"
            );
            #[cfg(unix)]
            ensure!(meta.nlink() == 1, "无效事务记录");
            let (journal, version) =
                Journal::verified(&path).with_context(|| format!("事务 {id} 损坏"))?;
            ensure!(journal.workspace == workspace, "事务与工作区不匹配");
            let size = usize::try_from(meta.len())?;
            bytes = bytes.checked_add(size).context("事务日志总量溢出")?;
            entries.push(Entry {
                id: id.to_owned(),
                state: journal.state,
                files: journal.changes.len(),
                bytes: size,
                reserved_bytes: size + journal.state.headroom(),
                #[cfg(unix)]
                modified_ns: meta
                    .mtime()
                    .saturating_mul(1_000_000_000)
                    .saturating_add(meta.mtime_nsec()),
                #[cfg(windows)]
                modified_ns: i64::try_from(
                    meta.modified()?.duration_since(std::time::UNIX_EPOCH)?.as_nanos(),
                )?,
                version,
            });
        }
        entries.sort_unstable_by(|left, right| {
            right
                .modified_ns
                .cmp(&left.modified_ns)
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(Self { entries, bytes })
    }

    pub fn contains(&self, id: &str) -> bool {
        self.entries.iter().any(|entry| entry.id == id)
    }

    pub fn check_pending(&self, recovery: Option<&str>) -> Result<()> {
        ensure!(
            self.entries.iter().all(|entry| !matches!(
                entry.state,
                State::Applying | State::Undoing
            ) || recovery == Some(entry.id.as_str())),
            "有未完成的事务，请先执行 txn list 和 txn recover"
        );
        Ok(())
    }

    fn reserved(&self) -> usize {
        self.entries.iter().map(|entry| entry.reserved_bytes).sum()
    }

    pub fn summary(&self) -> Value {
        json!({"transactions":self.entries, "usedBytes":self.bytes, "reservedBytes":self.reserved(), "maxBytes":MAX_BYTES, "maxEntries":MAX_ENTRIES})
    }

    pub fn reserve(&self, required: usize) -> Result<()> {
        let mut used = self.reserved();
        let mut keep = self.entries.len();
        while keep > 0 && (keep >= MAX_ENTRIES || used.saturating_add(required) > MAX_BYTES) {
            keep -= 1;
            used -= self.entries[keep].reserved_bytes;
        }
        ensure!(
            keep == self.entries.len() && used.saturating_add(required) <= MAX_BYTES,
            "事务容量不足：已有 {} 条、预留 {} 字节，新事务需要 {required} 字节；请先用 txn prune {keep} 预览清理范围",
            self.entries.len(),
            self.reserved()
        );
        Ok(())
    }

    pub fn prune(
        &self,
        dir: &Path,
        workspace: &str,
        keep: usize,
        approval: Option<&str>,
    ) -> Result<Value> {
        self.check_pending(None)?;
        ensure!(keep < self.entries.len(), "没有需要清理的事务");
        let removed = &self.entries[keep..];
        let freed: usize = removed.iter().map(|entry| entry.bytes).sum();
        let token = digest(&serde_json::to_vec(&(
            "prune",
            workspace,
            keep,
            &self.entries,
        ))?);
        let Some(approval) = approval else {
            return Ok(
                json!({"operation":"prune", "keep":keep, "remove":removed, "freeBytes":freed, "approval":token}),
            );
        };
        ensure!(approval == token, "清理范围已变化，请重新预览");
        for entry in removed.iter().rev() {
            let path = dir.join(format!("{}.txn", entry.id));
            fs::remove_file(path)
                .with_context(|| format!("清理 {} 失败；请用 txn list 复核剩余记录", entry.id))?;
        }
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        Ok(json!({"removed":removed.len(), "kept":keep, "freedBytes":freed}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_budget_accounts_for_all_state_transitions() -> Result<()> {
        for state in [
            State::Applying,
            State::Applied,
            State::Undoing,
            State::Undone,
        ] {
            assert_eq!(
                serde_json::to_vec(&state)?.len() + state.headroom(),
                serde_json::to_vec(&State::Applying)?.len()
            );
        }
        let entry = |bytes| Entry {
            id: Uuid::new_v4().to_string(),
            state: State::Undone,
            files: 1,
            bytes,
            reserved_bytes: bytes + State::Undone.headroom(),
            modified_ns: 0,
            version: String::new(),
        };
        let history = History {
            entries: vec![entry(30 * LIMIT), entry(30 * LIMIT)],
            bytes: 60 * LIMIT,
        };
        history.reserve(4 * LIMIT - 4)?;
        assert!(
            history
                .reserve(4 * LIMIT - 3)
                .unwrap_err()
                .to_string()
                .contains("prune 1")
        );
        Ok(())
    }
}
