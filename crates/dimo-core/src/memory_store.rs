use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::LazyLock,
};

pub const MEMORY_SEARCH_TOOL: &str = "memory_search";
pub const MEMORY_SAVE_TOOL: &str = "memory_save";
pub const MEMORY_FORGET_TOOL: &str = "memory_forget";

static SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----",
        r"\bsk-(?:proj-|live-|test-)?[A-Za-z0-9_-]{12,}",
        r"\bgh[pousr]_[A-Za-z0-9]{16,}",
        r"\bAIza[0-9A-Za-z_-]{20,}",
        r"\bAKIA[0-9A-Z]{16}\b",
        r"\bxox[baprs]-[A-Za-z0-9-]{12,}",
        r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]{16,}",
        r#"(?i)\b(?:api[_-]?key|secret[_-]?key|access[_-]?token|auth[_-]?token|password|passwd)\s*[:=]\s*["']?[^\s"']{8,}["']?"#,
    ]
    .into_iter()
    .map(|pat| Regex::new(pat).expect("valid secret regex"))
    .collect()
});

/// Returns true if `text` contains high-risk credentials, API keys, tokens, or private keys.
pub fn contains_secret(text: &str) -> bool {
    SECRET_PATTERNS.iter().any(|re| re.is_match(text))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryEntry {
    pub id: usize,
    pub date: String,
    pub tags: Vec<String>,
    pub content: String,
}

#[derive(Clone, Debug)]
pub struct MemoryStore {
    path: PathBuf,
    ephemeral: bool,
    initial_snapshot: String,
}

impl MemoryStore {
    pub fn open(root: &Path, home: &Path, ephemeral: bool) -> Result<Self> {
        let project_local = root.join(".dimo").join("memory.md");
        let path = if project_local.exists() {
            project_local
        } else {
            let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
            let hash = format!(
                "{:x}",
                Sha256::digest(canonical.as_os_str().as_encoded_bytes())
            );
            home.join("projects").join(&hash[..16]).join("memory.md")
        };
        let mut store = Self {
            path,
            ephemeral,
            initial_snapshot: String::new(),
        };
        store.initial_snapshot = store.build_index_snapshot();
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn ephemeral(&self) -> bool {
        self.ephemeral
    }

    /// Cache-safe startup index snapshot (captured once at session start; never mutated mid-turn).
    pub fn startup_snapshot(&self) -> &str {
        &self.initial_snapshot
    }

    pub fn list(&self) -> Result<Vec<MemoryEntry>> {
        let raw = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut entries = Vec::new();
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("- [")
                && let Some((date, after_date)) = rest.split_once("] ")
            {
                let (tags, content) = if let Some(tag_rest) = after_date.strip_prefix('[')
                    && let Some((tag_str, body)) = tag_rest.split_once("] ")
                {
                    let tags = tag_str
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect();
                    (tags, body.trim().to_owned())
                } else {
                    (Vec::new(), after_date.trim().to_owned())
                };
                if !content.is_empty() {
                    entries.push(MemoryEntry {
                        id: entries.len() + 1,
                        date: date.to_owned(),
                        tags,
                        content,
                    });
                }
            }
        }
        Ok(entries)
    }

    fn build_index_snapshot(&self) -> String {
        let Ok(entries) = self.list() else {
            return String::new();
        };
        if entries.is_empty() {
            return String::new();
        }
        let mut out = format!("Project memory ({} entries):\n", entries.len());
        for entry in entries.iter().take(8) {
            let preview: String = entry.content.chars().take(100).collect();
            out.push_str(&format!("- #{} [{}] {}\n", entry.id, entry.date, preview));
        }
        if entries.len() > 8 {
            out.push_str(&format!(
                "... ({} more; use memory_search)\n",
                entries.len() - 8
            ));
        }
        out
    }

    fn write_entries(&self, entries: &[MemoryEntry]) -> Result<()> {
        ensure!(!self.ephemeral, "ephemeral 模式禁止写入磁盘记忆");
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut tmp = tempfile::NamedTempFile::new_in(
            self.path.parent().context("无效记忆目录")?,
        )?;
        writeln!(tmp, "# Project Memory\n")?;
        for entry in entries {
            if entry.tags.is_empty() {
                writeln!(tmp, "- [{}] {}", entry.date, entry.content)?;
            } else {
                writeln!(
                    tmp,
                    "- [{}] [{}] {}",
                    entry.date,
                    entry.tags.join(", "),
                    entry.content
                )?;
            }
        }
        tmp.as_file().sync_all()?;
        tmp.persist(&self.path)?;
        Ok(())
    }

    pub fn save(&self, content: &str, tags: &[String]) -> Result<Value> {
        let cleaned = content
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        ensure!(
            !cleaned.is_empty() && cleaned.len() <= 2000,
            "记忆内容需为 1–2000 字节"
        );
        if contains_secret(&cleaned) || tags.iter().any(|t| contains_secret(t)) {
            return Ok(json!({
                "saved": false,
                "error": "secret_detected: refused to persist credential/API key/private key into project memory"
            }));
        }
        if self.ephemeral {
            return Ok(json!({
                "saved": false,
                "ephemeral": true,
                "notice": "Ephemeral mode active: project memory was not written to disk."
            }));
        }

        let mut entries = self.list()?;
        let norm = cleaned.to_ascii_lowercase();
        if let Some(existing) = entries
            .iter()
            .find(|e| e.content.to_ascii_lowercase() == norm)
        {
            return Ok(json!({
                "saved": false,
                "duplicate": true,
                "id": existing.id,
                "notice": "Identical memory entry already exists."
            }));
        }

        let date = chrono::Utc::now().format("%Y-%m-%d").to_string();
        let clean_tags: Vec<String> = tags
            .iter()
            .map(|t| t.trim().replace([',', '[', ']'], ""))
            .filter(|t| !t.is_empty() && t.len() <= 32)
            .take(6)
            .collect();
        let new_id = entries.len() + 1;
        entries.push(MemoryEntry {
            id: new_id,
            date: date.clone(),
            tags: clean_tags.clone(),
            content: cleaned,
        });
        self.write_entries(&entries)?;
        Ok(json!({
            "saved": true,
            "id": new_id,
            "date": date,
            "tags": clean_tags,
            "totalEntries": entries.len()
        }))
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Value> {
        let q = query.trim().to_ascii_lowercase();
        let entries = self.list()?;
        let terms: Vec<&str> = q.split_whitespace().collect();
        let mut matches: Vec<&MemoryEntry> = entries
            .iter()
            .filter(|entry| {
                if terms.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {}",
                    entry.date,
                    entry.tags.join(" "),
                    entry.content
                )
                .to_ascii_lowercase();
                terms.iter().all(|term| hay.contains(term))
            })
            .collect();
        matches.truncate(limit.clamp(1, 50));
        Ok(json!({
            "total": entries.len(),
            "matches": matches,
        }))
    }

    pub fn forget(&self, target: &str) -> Result<Value> {
        let target = target.trim();
        ensure!(!target.is_empty(), "需要指定记忆 ID 或匹配文本");
        if self.ephemeral {
            return Ok(json!({
                "removed": 0,
                "ephemeral": true,
                "notice": "Ephemeral mode active: project memory on disk was not modified."
            }));
        }
        let entries = self.list()?;
        let before = entries.len();
        let target_id = target.trim_start_matches('#').parse::<usize>().ok();
        let lower = target.to_ascii_lowercase();
        let mut kept: Vec<MemoryEntry> = entries
            .into_iter()
            .filter(|entry| {
                if let Some(id) = target_id {
                    entry.id != id
                } else {
                    !entry.content.to_ascii_lowercase().contains(&lower)
                }
            })
            .collect();
        let removed = before - kept.len();
        if removed > 0 {
            for (idx, entry) in kept.iter_mut().enumerate() {
                entry.id = idx + 1;
            }
            self.write_entries(&kept)?;
        }
        Ok(json!({
            "removed": removed,
            "remaining": kept.len()
        }))
    }
}

pub(crate) fn schemas(writable: bool) -> Vec<Value> {
    let mut tools = vec![json!({
        "name": MEMORY_SEARCH_TOOL,
        "description": "Search persistent project memory entries by keyword or tag. Empty query lists recent memories.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["query"],
            "properties": {
                "query": {"type": "string", "maxLength": 256},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50}
            }
        }
    })];
    if writable {
        tools.push(json!({
            "name": MEMORY_SAVE_TOOL,
            "description": "Persist a concise project fact, convention, or decision to project memory (deduplicated, dated; secrets/API keys are automatically blocked).",
            "parameters": {
                "type": "object",
                "additionalProperties": false,
                "required": ["content"],
                "properties": {
                    "content": {"type": "string", "minLength": 1, "maxLength": 2000},
                    "tags": {"type": "array", "items": {"type": "string"}, "maxItems": 6}
                }
            }
        }));
        tools.push(json!({
            "name": MEMORY_FORGET_TOOL,
            "description": "Remove outdated project memory entries by numeric ID (e.g. '2') or matching text.",
            "parameters": {
                "type": "object",
                "additionalProperties": false,
                "required": ["target"],
                "properties": {
                    "target": {"type": "string", "minLength": 1, "maxLength": 256}
                }
            }
        }));
    }
    tools
}

pub(crate) fn execute_tool(
    store: &MemoryStore,
    name: &str,
    args: &Value,
    writable: bool,
) -> Result<(String, bool)> {
    match name {
        MEMORY_SEARCH_TOOL => {
            let query = args["query"].as_str().unwrap_or_default();
            let limit = args["limit"].as_u64().unwrap_or(12) as usize;
            let val = store.search(query, limit)?;
            Ok((val.to_string(), false))
        }
        MEMORY_SAVE_TOOL => {
            ensure!(writable, "只读模式禁止写入项目记忆");
            let content = args["content"].as_str().context("缺少 content")?;
            let tags: Vec<String> = args["tags"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let val = store.save(content, &tags)?;
            let is_err = val["error"].is_string();
            Ok((val.to_string(), is_err))
        }
        MEMORY_FORGET_TOOL => {
            ensure!(writable, "只读模式禁止修改项目记忆");
            let target = args["target"].as_str().context("缺少 target")?;
            let val = store.forget(target)?;
            Ok((val.to_string(), false))
        }
        _ => anyhow::bail!("未知记忆工具: {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_save_dedup_search_forget_ephemeral_and_secret_blocking() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;

        // 1. Ephemeral store never writes to disk.
        let eph = MemoryStore::open(root.path(), home.path(), true)?;
        let res = eph.save("Use cargo nextest for CI", &["ci".into()])?;
        assert_eq!(res["saved"], false);
        assert_eq!(res["ephemeral"], true);
        assert!(!eph.path().exists());

        // 2. Persistent store saves, deduplicates, searches, forgets, and blocks secrets.
        let store = MemoryStore::open(root.path(), home.path(), false)?;
        for secret in [
            "OpenAI key is sk-proj-abcdefghijklmnop12345",
            "GitHub token ghp_1234567890abcdefghij",
            "Google key AIzaSyD1234567890abcdefghijkl",
            "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA",
        ] {
            let blocked = store.save(secret, &[])?;
            assert_eq!(blocked["saved"], false, "secret was not blocked: {secret}");
            assert!(blocked["error"].as_str().unwrap().contains("secret_detected"));
        }
        assert!(!store.path().exists());

        let saved = store.save("Always run cargo test --workspace before merge", &["testing".into()])?;
        assert_eq!(saved["saved"], true);
        assert_eq!(saved["id"], 1);
        assert!(store.path().exists());

        // Deduplication
        let dup = store.save("always run cargo test --workspace before merge", &[])?;
        assert_eq!(dup["saved"], false);
        assert_eq!(dup["duplicate"], true);

        let saved2 = store.save("Prefer BTreeMap for deterministic JSON keys", &["cache".into()])?;
        assert_eq!(saved2["id"], 2);

        let found = store.search("btreemap", 10)?;
        assert_eq!(found["matches"].as_array().unwrap().len(), 1);
        assert_eq!(found["matches"][0]["id"], 2);

        let forgot = store.forget("1")?;
        assert_eq!(forgot["removed"], 1);
        assert_eq!(forgot["remaining"], 1);
        assert_eq!(store.list()?.len(), 1);
        Ok(())
    }
}
