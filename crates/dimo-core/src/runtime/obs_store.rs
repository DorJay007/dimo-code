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
        self.read_filtered(id, offset, limit, None, None)
    }

    pub fn read_filtered(
        &self,
        id: &str,
        offset: usize,
        limit: usize,
        line_range: Option<(usize, usize)>,
        pattern: Option<&str>,
    ) -> Result<Value> {
        let (start_line, end_line) = if let Some((start, end)) = line_range {
            ensure!(
                start >= 1 && end >= start && end.saturating_sub(start) < 20_000,
                "line_range 参数无效"
            );
            (start, Some(end))
        } else {
            ensure!(offset >= 1 && (1..=2000).contains(&limit), "行范围参数无效");
            (offset, None)
        };
        let raw = self.get_raw(id)?;
        let total_bytes = raw.len();
        let all_lines: Vec<&str> = raw.lines().collect();
        let total_lines = all_lines.len();
        let parse_anchor_line = |line: &str| -> Option<usize> {
            let (prefix, _) = line.split_once("| ")?;
            let (num, hash) = prefix.split_once('#')?;
            if hash.len() == 2 && !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
                num.parse::<usize>().ok()
            } else {
                None
            }
        };
        let first_anchor = all_lines
            .iter()
            .take(4)
            .find_map(|line| parse_anchor_line(line));
        // When an anchored read_file chunk starts past file line 1 (e.g. offset > 0 starting at L446)
        // and the caller asks for `line_range: [446, 515]`, map file line numbers cleanly onto the
        // chunk instead of returning lines 891..960.
        let use_file_line_range = first_anchor.is_some_and(|first| {
            first > 1 && line_range.is_some_and(|(s, _)| s >= first)
        });
        if total_lines == 0 || (!use_file_line_range && start_line > total_lines) {
            return Ok(json!({
                "id": id,
                "offset": start_line,
                "linesReturned": 0,
                "totalLines": total_lines,
                "totalBytes": total_bytes,
                "nextOffset": Value::Null,
                "text": ""
            }));
        }

        let effective_end = if use_file_line_range {
            total_lines
        } else {
            end_line.map_or(total_lines, |e| e.min(total_lines))
        };
        let iter_skip = if use_file_line_range {
            0
        } else {
            start_line - 1
        };
        let compiled_regex = pattern
            .filter(|p| !p.is_empty())
            .and_then(|p| {
                regex::RegexBuilder::new(p)
                    .case_insensitive(true)
                    .size_limit(64 * 1024)
                    .build()
                    .ok()
            });
        let needle_lower = pattern
            .filter(|p| !p.is_empty() && compiled_regex.is_none())
            .map(|p| p.to_ascii_lowercase());
        let has_pattern = pattern.is_some_and(|p| !p.is_empty());

        let mut text = String::new();
        let mut returned = 0usize;
        let mut matched_lines = 0usize;
        let mut last_scanned = if use_file_line_range { 0 } else { start_line - 1 };
        let mut hit_cap = false;

        for (idx, line) in all_lines
            .iter()
            .enumerate()
            .take(effective_end)
            .skip(iter_skip)
        {
            if use_file_line_range
                && let Some((req_start, req_end)) = line_range
            {
                let Some(file_ln) = parse_anchor_line(line) else {
                    last_scanned = idx + 1;
                    continue;
                };
                if file_ln < req_start {
                    last_scanned = idx + 1;
                    continue;
                }
                if file_ln > req_end {
                    break;
                }
            }
            if has_pattern {
                let matched = if let Some(ref re) = compiled_regex {
                    re.is_match(line)
                } else if let Some(ref lower) = needle_lower {
                    line.to_ascii_lowercase().contains(lower)
                } else {
                    true
                };
                if !matched {
                    last_scanned = idx + 1;
                    continue;
                }
                matched_lines += 1;
            }
            if !has_pattern && end_line.is_none() && returned >= limit {
                hit_cap = true;
                break;
            }
            if has_pattern && returned >= limit {
                hit_cap = true;
                break;
            }
            // Avoid double-prefixing lines that already carry exact `line#hash| ` anchors.
            let formatted = if parse_anchor_line(line).is_some() {
                format!("{line}\n")
            } else {
                format!("{}| {}\n", idx + 1, line)
            };
            if !text.is_empty() && text.len() + formatted.len() > MAX_SLICE_BYTES {
                hit_cap = true;
                break;
            }
            if formatted.len() > MAX_SLICE_BYTES {
                let cut = formatted.floor_char_boundary(MAX_SLICE_BYTES - 16);
                text.push_str(&formatted[..cut]);
                text.push_str("\n[truncated]\n");
                returned += 1;
                last_scanned = idx + 1;
                hit_cap = true;
                break;
            }
            text.push_str(&formatted);
            returned += 1;
            last_scanned = idx + 1;
        }

        let next_line = last_scanned + 1;
        let next_offset = ((hit_cap && next_line <= effective_end)
            || (end_line.is_none() && next_line <= total_lines))
        .then_some(next_line);
        let mut out = json!({
            "id": id,
            "offset": start_line,
            "linesReturned": returned,
            "totalLines": total_lines,
            "totalBytes": total_bytes,
            "nextOffset": next_offset,
            "text": text
        });
        if let Some((s, e)) = line_range {
            out["lineRange"] = json!([s, e]);
        }
        if let Some(pat) = pattern.filter(|p| !p.is_empty()) {
            out["pattern"] = json!(pat);
            out["matchedLines"] = json!(matched_lines);
        }
        Ok(out)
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
        "description": "Losslessly read back a masked or offloaded tool observation by its obs_<hash> handle. Supports 1-indexed offset/limit, inclusive line_range [start, end], and regex/substring pattern filtering.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["id"],
            "properties": {
                "id": {"type": "string", "minLength": 12, "maxLength": 72},
                "offset": {"type": "integer", "minimum": 1},
                "limit": {"type": "integer", "minimum": 1, "maximum": 2000},
                "line_range": {
                    "type": "array",
                    "minItems": 2,
                    "maxItems": 2,
                    "items": {"type": "integer", "minimum": 1}
                },
                "pattern": {"type": "string", "minLength": 1, "maxLength": 256}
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
            .all(|k| matches!(k.as_str(), "id" | "offset" | "limit" | "line_range" | "pattern")),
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
    if let Some(range) = args.get("line_range") {
        let arr = range.as_array().context("line_range 须为 [start, end]")?;
        ensure!(arr.len() == 2, "line_range 须恰好含两个行号");
        let start = arr[0].as_u64().context("line_range[0] 须为正整数")?;
        let end = arr[1].as_u64().context("line_range[1] 须为正整数")?;
        ensure!(
            start >= 1 && end >= start && end.saturating_sub(start) < 20_000,
            "line_range 范围无效"
        );
    }
    if let Some(pat) = args.get("pattern") {
        let s = pat.as_str().context("pattern 须为字符串")?;
        ensure!(!s.is_empty() && s.len() <= 256, "pattern 长度须在 1..=256");
    }
    Ok(())
}

pub(crate) fn execute(store: &ObservationStore, call: &Call) -> Result<(String, bool)> {
    validate(call)?;
    let id = call.arguments["id"].as_str().context("缺少 id")?;
    let offset = call.arguments["offset"].as_u64().unwrap_or(1) as usize;
    let limit = call.arguments["limit"].as_u64().unwrap_or(200) as usize;
    let line_range = call
        .arguments
        .get("line_range")
        .and_then(Value::as_array)
        .and_then(|arr| Some((arr.first()?.as_u64()? as usize, arr.get(1)?.as_u64()? as usize)));
    let pattern = call.arguments.get("pattern").and_then(Value::as_str);
    match store.read_filtered(id, offset, limit, line_range, pattern) {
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

    #[test]
    fn read_observation_supports_line_range_and_pattern_filtering() -> Result<()> {
        let store = ObservationStore::new_memory();
        let content = (1..=50)
            .map(|i| {
                if i % 10 == 0 {
                    format!("ERROR code=E{i:04}: cache miss at step {i}")
                } else {
                    format!("INFO line-{i} normal payload")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let id = store.put(&content, ObservationMeta::default());

        // 1. Inclusive line_range
        let ranged = store.read_filtered(&id, 1, 200, Some((10, 12)), None)?;
        assert_eq!(ranged["linesReturned"], 3);
        assert_eq!(ranged["lineRange"], json!([10, 12]));
        let text = ranged["text"].as_str().unwrap();
        assert!(text.contains("10| ERROR code=E0010"));
        assert!(text.contains("12| INFO line-12"));
        assert!(!text.contains("13|"));

        // 2. Regex pattern filtering across full observation
        let pat = store.read_filtered(&id, 1, 200, None, Some(r"E00[23]0"))?;
        assert_eq!(pat["matchedLines"], 2);
        assert_eq!(pat["linesReturned"], 2);
        let pat_text = pat["text"].as_str().unwrap();
        assert!(pat_text.contains("20| ERROR code=E0020"));
        assert!(pat_text.contains("30| ERROR code=E0030"));
        assert!(!pat_text.contains("10|"));

        // 3. Invalid regex gracefully falls back to case-insensitive literal substring
        let literal_call = Call {
            id: "obs-1".into(),
            name: READ_OBSERVATION_TOOL.into(),
            arguments: json!({"id": id, "line_range": [15, 35], "pattern": "[unclosed_or_cache"}),
        };
        let (out_str, is_err) = execute(&store, &literal_call)?;
        assert!(!is_err);
        let parsed: Value = serde_json::from_str(&out_str)?;
        assert_eq!(parsed["matchedLines"], 0);

        let sub_call = Call {
            id: "obs-2".into(),
            name: READ_OBSERVATION_TOOL.into(),
            arguments: json!({"id": id, "line_range": [15, 35], "pattern": "CACHE MISS"}),
        };
        let (sub_str, sub_err) = execute(&store, &sub_call)?;
        assert!(!sub_err);
        let sub_val: Value = serde_json::from_str(&sub_str)?;
        assert_eq!(sub_val["matchedLines"], 2);
        assert!(sub_val["text"].as_str().unwrap().contains("20| ERROR"));
        assert!(sub_val["text"].as_str().unwrap().contains("30| ERROR"));

        // 4. Invalid line_range rejected by validate()
        let bad_call = Call {
            id: "obs-bad".into(),
            name: READ_OBSERVATION_TOOL.into(),
            arguments: json!({"id": id, "line_range": [30, 10]}),
        };
        assert!(validate(&bad_call).is_err());
        Ok(())
    }

    #[test]
    fn read_observation_maps_file_line_range_and_avoids_double_anchor_prefix() -> Result<()> {
        let store = ObservationStore::new_memory();
        // Simulate an anchored read_file chunk starting at file line 446 (offset > 0)
        let chunk = [
            "446#31| async fn run_relay_control_loop(",
            "447#qy|     ws_stream: WebSocketStream,",
            "448#b5|     state: Arc<HostRuntimeState>,",
            "449#gh|     reply_tx: mpsc::UnboundedSender<String>,",
            "450#7n| ) {",
        ]
        .join("\n");
        let id = store.put(&chunk, ObservationMeta::default());
        let sliced = store.read_filtered(&id, 1, 200, Some((446, 449)), None)?;
        assert_eq!(sliced["linesReturned"], 4);
        let text = sliced["text"].as_str().unwrap();
        assert!(text.contains("446#31| async fn run_relay_control_loop("));
        assert!(text.contains("449#gh|     reply_tx: mpsc::UnboundedSender<String>,"));
        assert!(!text.contains("450#7n|"));
        // Must NOT emit confusing double line prefixes like `1| 446#31|`
        assert!(!text.contains("1| 446#31|"), "double prefix leaked: {text}");
        Ok(())
    }
}
