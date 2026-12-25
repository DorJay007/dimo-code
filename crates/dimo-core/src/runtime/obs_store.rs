use crate::tools::Call;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const READ_OBSERVATION_TOOL: &str = "read_observation";
const MAX_SLICE_BYTES: usize = 24_000;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObservationMeta {
    pub tool: String,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub bytes: usize,
    pub lines: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObservationPointer {
    pub id: String,
    pub tool: String,
    pub target: String,
    pub bytes: usize,
    pub lines: usize,
}

#[derive(Clone, Debug)]
struct StoredObservation {
    meta: ObservationMeta,
    content: String,
}

/// Content-addressed lossless observation archive (`obs_<sha256_prefix>`).
/// - Automatic deduplication by content SHA-256.
/// - In `--ephemeral` mode, strictly in-memory with zero disk writes.
/// - In persistent mode, lazily writes to `<dir>/<obs_id>.txt` inside session storage.
pub struct ObservationStore {
    dir: Option<PathBuf>,
    entries: Mutex<BTreeMap<String, StoredObservation>>,
}

impl ObservationStore {
    pub fn new_memory() -> Self {
        Self {
            dir: None,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn new_persistent(dir: PathBuf) -> Self {
        Self {
            dir: Some(dir),
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn is_ephemeral(&self) -> bool {
        self.dir.is_none()
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    pub fn put(&self, content: &str, mut meta: ObservationMeta) -> String {
        let hash = format!("{:x}", Sha256::digest(content.as_bytes()));
        let id = format!("obs_{}", &hash[..12]);
        meta.bytes = content.len();
        meta.lines = content.lines().count();
        if let Ok(mut map) = self.entries.lock() {
            if map.contains_key(&id) {
                return id;
            }
            if let Some(ref dir) = self.dir
                && fs::create_dir_all(dir).is_ok()
            {
                let file_path = dir.join(format!("{id}.txt"));
                if !file_path.exists() {
                    let _ = fs::write(&file_path, content);
                }
            }
            map.insert(
                id.clone(),
                StoredObservation {
                    meta,
                    content: content.to_owned(),
                },
            );
        }
        id
    }

    pub fn get_raw(&self, id: &str) -> Result<String> {
        ensure!(is_valid_obs_id(id), "无效的观测句柄：{id}");
        if let Ok(map) = self.entries.lock()
            && let Some(entry) = map.get(id)
        {
            return Ok(entry.content.clone());
        }
        if let Some(ref dir) = self.dir {
            let file_path = dir.join(format!("{id}.txt"));
            if file_path.is_file() {
                return fs::read_to_string(&file_path)
                    .with_context(|| format!("读取归档观测失败：{id}"));
            }
        }
        anyhow::bail!("未找到观测句柄：{id}")
    }

    pub fn read_slice(&self, id: &str, offset: usize, limit: usize) -> Result<Value> {
        ensure!(offset >= 1 && (1..=2000).contains(&limit), "行范围参数无效");
        let raw = self.get_raw(id)?;
        let total_bytes = raw.len();
        let all_lines: Vec<&str> = raw.lines().collect();
        let total_lines = all_lines.len();
        if total_lines == 0 || offset > total_lines {
            return Ok(json!({
                "id": id,
                "offset": offset,
                "linesReturned": 0,
                "totalLines": total_lines,
                "totalBytes": total_bytes,
                "nextOffset": Value::Null,
                "text": ""
            }));
        }
        let mut text = String::new();
        let mut returned = 0usize;
        for (idx, line) in all_lines.iter().enumerate().skip(offset - 1).take(limit) {
            let formatted = format!("{}| {}\n", idx + 1, line);
            if !text.is_empty() && text.len() + formatted.len() > MAX_SLICE_BYTES {
                break;
            }
            if formatted.len() > MAX_SLICE_BYTES {
                let cut = formatted.floor_char_boundary(MAX_SLICE_BYTES - 16);
                text.push_str(&formatted[..cut]);
                text.push_str("\n[truncated]\n");
                returned += 1;
                break;
            }
            text.push_str(&formatted);
            returned += 1;
        }
        let next_line = offset + returned;
        let next_offset = (next_line <= total_lines).then_some(next_line);
        Ok(json!({
            "id": id,
            "offset": offset,
            "linesReturned": returned,
            "totalLines": total_lines,
            "totalBytes": total_bytes,
            "nextOffset": next_offset,
            "text": text
        }))
    }

    pub fn len(&self) -> usize {
        self.entries.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn pointers(&self, max: usize) -> Vec<ObservationPointer> {
        let Ok(map) = self.entries.lock() else {
            return Vec::new();
        };
        map.iter()
            .take(max)
            .map(|(id, stored)| ObservationPointer {
                id: id.clone(),
                tool: stored.meta.tool.clone(),
                target: stored.meta.target.clone(),
                bytes: stored.meta.bytes,
                lines: stored.meta.lines,
            })
            .collect()
    }
}

pub fn is_valid_obs_id(id: &str) -> bool {
    let Some(hex) = id.strip_prefix("obs_") else {
        return false;
    };
    (8..=64).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn schema() -> Value {
    json!({
        "name": READ_OBSERVATION_TOOL,
        "description": "Losslessly read back a masked or offloaded tool observation by its obs_<hash> handle. Lines are 1-indexed.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["id"],
            "properties": {
                "id": {"type": "string", "minLength": 12, "maxLength": 72},
                "offset": {"type": "integer", "minimum": 1},
                "limit": {"type": "integer", "minimum": 1, "maximum": 2000}
            }
        }
    })
}

pub(crate) fn validate(call: &Call) -> Result<()> {
    let args = call
        .arguments
        .as_object()
        .context("read_observation 参数必须为对象")?;
    ensure!(
        args.keys()
            .all(|k| matches!(k.as_str(), "id" | "offset" | "limit")),
        "read_observation 含未知参数"
    );
    let id = args.get("id").and_then(Value::as_str).context("缺少 id")?;
    ensure!(is_valid_obs_id(id), "无效的观测句柄");
    if let Some(off) = args.get("offset") {
        ensure!(off.as_u64().is_some_and(|v| v >= 1), "offset 须 >= 1");
    }
    if let Some(lim) = args.get("limit") {
        ensure!(
            lim.as_u64().is_some_and(|v| (1..=2000).contains(&v)),
            "limit 须在 1..=2000"
        );
    }
    Ok(())
}

pub(crate) fn execute(store: &ObservationStore, call: &Call) -> Result<(String, bool)> {
    validate(call)?;
    let id = call.arguments["id"].as_str().context("缺少 id")?;
    let offset = call.arguments["offset"].as_u64().unwrap_or(1) as usize;
    let limit = call.arguments["limit"].as_u64().unwrap_or(200) as usize;
    match store.read_slice(id, offset, limit) {
        Ok(val) => Ok((val.to_string(), false)),
        Err(err) => Ok((json!({"error": err.to_string()}).to_string(), true)),
    }
}

/// Strip Hashline prefixes (`12#ab| code`) or JSON `read_file` envelopes to recover raw source text,
/// then extract compact Tree-sitter AST symbol signatures (Lstart-Lend sig).
pub(crate) fn extract_ast_skeleton(path: &str, raw_observation: &str, max_symbols: usize) -> Vec<String> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default();
    if ext.is_empty() {
        return Vec::new();
    }
    let body = serde_json::from_str::<Value>(raw_observation)
        .ok()
        .and_then(|v| v["text"].as_str().map(str::to_owned))
        .unwrap_or_else(|| raw_observation.to_owned());

    // Strip `123#ab| ` hashline anchors if present.
    let mut cleaned = String::with_capacity(body.len());
    for line in body.lines() {
        if let Some((prefix, rest)) = line.split_once("| ")
            && let Some((num, hash)) = prefix.split_once('#')
            && !num.is_empty()
            && num.bytes().all(|b| b.is_ascii_digit())
            && hash.len() == 2
        {
            cleaned.push_str(rest);
        } else {
            cleaned.push_str(line);
        }
        cleaned.push('\n');
    }
    crate::tools::engine::syntax::extract_symbol_skeleton(ext, &cleaned, max_symbols)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_store_dedups_ephemeral_zero_disk_and_lossless_readback() -> Result<()> {
        let content = (1..=60)
            .map(|i| format!("line-{i}: payload value"))
            .collect::<Vec<_>>()
            .join("\n");

        // 1. Ephemeral in-memory store: deduplicates by content hash & zero disk I/O.
        let mem = ObservationStore::new_memory();
        assert!(mem.is_ephemeral());
        let id1 = mem.put(
            &content,
            ObservationMeta {
                tool: "run_shell".into(),
                target: "cargo test".into(),
                ..Default::default()
            },
        );
        let id2 = mem.put(&content, ObservationMeta::default());
        assert_eq!(id1, id2);
        assert!(is_valid_obs_id(&id1));
        assert_eq!(mem.len(), 1);

        let page1 = mem.read_slice(&id1, 1, 20)?;
        assert_eq!(page1["linesReturned"], 20);
        assert_eq!(page1["totalLines"], 60);
        assert_eq!(page1["nextOffset"], 21);
        assert!(page1["text"].as_str().unwrap().contains("1| line-1: payload value"));

        let page3 = mem.read_slice(&id1, 41, 30)?;
        assert_eq!(page3["linesReturned"], 20);
        assert!(page3["nextOffset"].is_null());

        // 2. Persistent store writes to dir and survives reload from disk.
        let dir = tempfile::tempdir()?;
        let p_store = ObservationStore::new_persistent(dir.path().to_path_buf());
        let pid = p_store.put(&content, ObservationMeta::default());
        assert!(dir.path().join(format!("{pid}.txt")).is_file());
        let reloaded = ObservationStore::new_persistent(dir.path().to_path_buf());
        assert_eq!(reloaded.get_raw(&pid)?, content);

        // 3. AST skeleton extraction works on Hashline-anchored Rust/Go/Python code!
        let anchored_rust = "1#aa| pub struct Engine {\n2#bb|     pub count: usize,\n3#cc| }\n4#dd| pub fn compute_total(a: i32, b: i32) -> i32 {\n5#ee|     a + b\n6#ff| }\n";
        let syms = extract_ast_skeleton("src/engine.rs", anchored_rust, 8);
        assert!(syms.iter().any(|s| s.contains("pub struct Engine")));
        assert!(syms.iter().any(|s| s.contains("pub fn compute_total")));
        Ok(())
    }
}
