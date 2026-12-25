use super::{Call, Policy, engine::Revision, shell};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    io::Write,
    sync::{Arc, Mutex},
};

struct Entry {
    key: String,
    handle: String,
    file: tempfile::NamedTempFile,
    revision: Option<String>,
}
pub(super) struct Archive {
    pub id: String,
    capacity: usize,
    entries: Mutex<VecDeque<Entry>>,
}

impl Policy {
    pub fn enable_history_slices(&mut self, capacity: usize) -> Result<()> {
        self.ensure_active()?;
        ensure!((1..=16).contains(&capacity), "历史切片保留数量为 1–16");
        let root = self
            .root
            .canonicalize()
            .unwrap_or_else(|_| self.root.clone());
        let id = super::engine::store::identity(&root);
        self.archive = Some(Arc::new(Archive {
            id,
            capacity,
            entries: Default::default(),
        }));
        Ok(())
    }
    pub fn forget_history_slices(&self) {
        if let Some(archive) = &self.archive {
            archive
                .entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
    }
    pub(crate) async fn archive_history(
        &self,
        key: &str,
        rows: &[Value],
    ) -> Result<Option<String>> {
        let Some(archive) = self.archive.clone() else {
            return Ok(None);
        };
        self.ensure_active()?;
        if let Some(entry) = archive
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|entry| entry.key == key)
        {
            return Ok(Some(entry.handle.clone()));
        }
        let revision = rows
            .iter()
            .find_map(|row| row["projectRevision"].as_str())
            .map(str::to_owned);
        let rows = rows.to_vec();
        let key = key.to_string();
        let entry = tokio::task::spawn_blocking(move || -> Result<Entry> {
            let mut file = tempfile::NamedTempFile::new()?;
            for mut row in rows {
                if row["stagedLocally"] == true {
                    continue;
                }
                let content = row["content"].take();
                writeln!(file, "{row}\n{}", content.as_str().unwrap_or_default())?;
            }
            file.flush()?;
            let hash = format!("{:x}", Sha256::digest(key.as_bytes()));
            let handle = format!("hist_{}", &hash[..16]);
            Ok(Entry {
                key,
                handle,
                file,
                revision,
            })
        })
        .await??;
        self.ensure_active()?;
        let handle = entry.handle.clone();
        let mut entries = archive.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.push_back(entry);
        if entries.len() > archive.capacity {
            entries.pop_front();
        }
        Ok(Some(handle))
    }
    pub(super) async fn history_slice(&self, call: &Call) -> Result<(String, Option<Revision>)> {
        let args = &call.arguments;
        let archive = self.archive.as_ref().context("未开启历史切片")?;
        let revision = if let Some(worker) = &self.project {
            Some(worker.submit(None, Vec::new()).await?.1)
        } else {
            None
        };
        let file = {
            let entries = archive.entries.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = entries.iter().find(|entry| {
                args["handle"] == entry.handle
                    && entry.revision.as_ref().is_none_or(|version| {
                        Some(version) == revision.as_ref().map(|current| &current.project)
                    })
            }) else {
                return Ok((
                    json!({"error":"历史切片已遗忘或项目版本变化"}).to_string(),
                    revision,
                ));
            };
            entry.file.reopen()?
        };
        let start = args["start_line"].as_u64().context("行号无效")?;
        let count = args["line_count"].as_u64().context("行数无效")?;
        let content =
            tokio::task::spawn_blocking(move || shell::slice(file, start, count)).await??;
        Ok((content, revision))
    }
}

#[cfg(test)]
#[tokio::test]
async fn forget_and_isolate() -> Result<()> {
    let mut policy = Policy::capture(super::Mode::Ask, std::path::Path::new("."), &[])?;
    policy.enable_history_slices(1)?;
    let rows = [json!({"role":"user","content":"第一行\n第二行"})];
    let handle = policy.archive_history("key", &rows).await?.unwrap();
    let call = Call::parse(
        "slice",
        "history_slice",
        &json!({"handle":handle,"start_line":3,"line_count":1}).to_string(),
    )?;
    assert_eq!(policy.history_slice(&call).await?.0, "第二行\n");
    policy.forget_history_slices();
    assert!(policy.history_slice(&call).await?.0.contains("遗忘"));
    Ok(())
}
