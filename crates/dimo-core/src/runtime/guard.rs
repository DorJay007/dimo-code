use crate::{
    runtime::ExtendedDiagnostic,
    tools::{Call, Policy},
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

/// Minimum payload size (bytes) to immediately deduplicate an unchanged complete
/// file read on its 2nd call; smaller reads are still deduplicated on 3rd+ repeats
/// while letting wire-level `memory::duplicates` handle small 2-call reads.
const IMMEDIATE_READ_DEDUP_BYTES: usize = 1024;
/// Number of consecutive identical failing shell runs before intercepting the next retry.
const FAILING_SHELL_THRESHOLD: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ReadKey {
    tool: String,
    path: String,
    offset: u64,
    limit: Option<u64>,
    anchors: bool,
}

#[derive(Clone, Debug)]
struct ReadRecord {
    call_id: String,
    version: String,
    message_index: usize,
    raw_bytes: usize,
    range_label: String,
    repeat_count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SearchKey {
    tool: String,
    canonical_args: String,
    workspace_revision: String,
}

#[derive(Clone, Debug)]
struct SearchRecord {
    call_id: String,
    message_index: usize,
    raw_bytes: usize,
    repeat_count: u32,
}

#[derive(Clone, Debug)]
struct FailingCommand {
    consecutive_failures: u32,
    last_output_bytes: usize,
}

#[derive(Default)]
pub(super) struct LoopGuard {
    compaction_cut: usize,
    active_reads: HashMap<ReadKey, ReadRecord>,
    active_searches: HashMap<SearchKey, SearchRecord>,
    failing_commands: HashMap<String, FailingCommand>,
    /// Files whose latest `propose_edits` failed due to stale/missing/invalid anchor,
    /// version drift, or not_found. Cleared once a full anchored read succeeds or the file is edited.
    edit_anchor_failures: HashSet<String>,
    /// Files whose earlier read was distilled (ingress), masked (Stage 1 AST), or archived
    /// to `ObservationStore`, so a subsequent `read_file` returns anchored source text directly.
    distilled_or_masked_paths: HashSet<String>,
    pub intercepted_calls: u64,
    pub estimated_tokens_saved: u64,
}

fn read_key(call: &Call) -> Option<(ReadKey, String)> {
    if !matches!(
        call.name.as_str(),
        "read" | "read_file" | "view" | "file_outline"
    ) {
        return None;
    }
    let path = call.arguments["path"].as_str()?.to_owned();
    let offset = call.arguments["offset"]
        .as_u64()
        .or_else(|| call.arguments["start_line"].as_u64())
        .unwrap_or(if call.name == "read_file" { 0 } else { 1 });
    let limit = call.arguments["limit"]
        .as_u64()
        .or_else(|| call.arguments["end_line"].as_u64());
    let anchors = if call.name == "read" {
        true
    } else {
        call.arguments["anchors"] == true
    };
    let range_label = match limit {
        Some(lim) => format!("offset={offset}, limit={lim}"),
        None => format!("offset={offset}, full"),
    };
    Some((
        ReadKey {
            tool: call.name.clone(),
            path,
            offset,
            limit,
            anchors,
        },
        range_label,
    ))
}

fn is_search_tool(name: &str) -> bool {
    matches!(
        name,
        "grep-search"
            | "codebase_search"
            | "codebase-retrieval"
            | "codebase-retrieval-raw"
            | "code-graph"
    )
}

fn normalize_command(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_tail_anchor(content: &str) -> &str {
    content
        .split_once("\n\n[")
        .map(|(head, _)| head)
        .unwrap_or(content)
}

fn is_anchor_line(line: &str) -> bool {
    let Some((prefix, _)) = line.split_once("| ") else {
        return false;
    };
    let Some((num, hash)) = prefix.split_once('#') else {
        return false;
    };
    !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) && hash.len() == 2
}

fn result_is_truncated(content: &str) -> bool {
    let core = strip_tail_anchor(content);
    if core.ends_with("[truncated]")
        || core.contains("[truncated; next_offset=")
        || core.ends_with("\n<truncated>")
    {
        return true;
    }
    if let Ok(data) = serde_json::from_str::<Value>(core) {
        return data["next_offset"].is_number()
            || data["clipped"] == true
            || data["results"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["clipped"] == true));
    }
    false
}

fn result_is_distilled_or_masked(content: &str) -> bool {
    let core = strip_tail_anchor(content);
    serde_json::from_str::<Value>(core).ok().is_some_and(|v| {
        v["distilled"] == true
            || v["masked"] == true
            || v["obs_id"].is_string()
            || v["deduplicated"] == true
    })
}

/// Returns `true` ONLY when `content` is a verbatim, non-distilled, non-masked, non-archived,
/// non-truncated source read carrying complete `line#hash|` anchors in active context.
fn content_is_reusable_anchored_read(tool: &str, content: &str) -> bool {
    if !matches!(tool, "read" | "read_file") {
        return false;
    }
    if result_is_truncated(content) || result_is_distilled_or_masked(content) {
        return false;
    }
    let core = strip_tail_anchor(content);
    if tool == "read_file" {
        let Ok(v) = serde_json::from_str::<Value>(core) else {
            return false;
        };
        if v["error"].is_string() || v["anchors"] != true || !v["next_offset"].is_null() {
            return false;
        }
        let Some(text) = v["text"].as_str() else {
            return false;
        };
        if text.is_empty() {
            return true;
        }
        let lines: Vec<&str> = text.lines().collect();
        if lines.is_empty() {
            return true;
        }
        if v["offset"].as_u64().unwrap_or(0) == 0 {
            return lines.iter().all(|line| is_anchor_line(line));
        }
        // When `offset > 0` lands mid-line, only line 0 may lack an anchor prefix.
        return lines.iter().any(|line| is_anchor_line(line))
            && lines.iter().skip(1).all(|line| is_anchor_line(line));
    }
    // `read` tool returns raw anchored lines (`line#hash| content`).
    if core.trim().is_empty() {
        return true;
    }
    let lines: Vec<&str> = core.lines().collect();
    !lines.is_empty() && lines.iter().all(|line| is_anchor_line(line))
}

fn message_was_masked_or_compacted(messages: &[Value], msg_index: usize) -> bool {
    if msg_index >= messages.len() {
        return true;
    }
    let key_str = msg_index.to_string();
    for (idx, row) in messages.iter().enumerate() {
        let cp = &row["contextCheckpoint"];
        if !cp.is_object() {
            continue;
        }
        if cp["stage"] == 1 {
            if cp["maskedEntries"]
                .as_object()
                .is_some_and(|entries| entries.contains_key(&key_str))
            {
                return true;
            }
        } else if idx >= msg_index {
            return true;
        }
    }
    false
}

fn shell_output_failed(content: &str) -> bool {
    content.contains("timed_out=true")
        || (content.contains("exit_code=Some(") && !content.contains("exit_code=Some(0)"))
        || serde_json::from_str::<Value>(content)
            .ok()
            .is_some_and(|v| v["error"].is_string())
}

fn has_shell_file_read_command(command: &str) -> bool {
    for segment in command.split([';', '|', '&', '\n']) {
        for tok in segment.split_whitespace() {
            let trimmed = tok.trim_matches(|c| matches!(c, '(' | ')' | '{' | '}' | '"' | '\''));
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.contains('=') && !trimmed.starts_with('-') {
                continue;
            }
            let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
            if matches!(base, "env" | "command" | "time" | "nice" | "nohup") {
                continue;
            }
            if matches!(base, "sed" | "cat" | "head" | "tail" | "nl")
                || (cfg!(windows) && base.eq_ignore_ascii_case("type"))
            {
                return true;
            }
            break;
        }
    }
    false
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn is_anchor_or_match_edit_failure(failure: &crate::transaction::EditValidationFailure) -> bool {
    matches!(
        failure.kind,
        Some(
            "stale_anchor"
                | "invalid_anchor"
                | "anchor_out_of_range"
                | "version_drift"
                | "not_found"
                | "whitespace_mismatch"
                | "ambiguous_match"
        )
    ) || failure.reason.contains("锚点")
        || failure.reason.contains("行号#哈希")
        || failure.reason.contains("未找到原文")
        || failure.reason.contains("未读取")
        || failure.reason.contains("已变化")
}

impl LoopGuard {
    /// Seed recovery state from prior session messages so a new user turn (e.g. "重试")
    /// knows which files had earlier distilled or masked reads.
    pub fn from_history(messages: &[Value]) -> Self {
        let mut guard = Self::default();
        let mut call_paths: HashMap<String, (String, String)> = HashMap::new();
        for (idx, row) in messages.iter().enumerate() {
            if let Some(calls) = row["toolCalls"].as_array() {
                for call in calls {
                    if let (Some(id), Some(name), Some(path)) = (
                        call["id"].as_str(),
                        call["name"].as_str(),
                        call["arguments"]["path"].as_str(),
                    ) && matches!(name, "read" | "read_file")
                    {
                        call_paths.insert(id.to_owned(), (name.to_owned(), path.to_owned()));
                    }
                }
            }
            if row["contextCheckpoint"].is_object() {
                guard.compaction_cut = guard.compaction_cut.max(idx + 1);
                for (_, path) in call_paths.values() {
                    guard.distilled_or_masked_paths.insert(path.clone());
                }
            }
            if row["role"] == "tool"
                && let Some(tool_name) = row["toolName"].as_str()
                && matches!(tool_name, "read" | "read_file")
                && let Some(content) = row["content"].as_str()
            {
                let call_id = row["toolCallId"].as_str().unwrap_or_default();
                let path = call_paths
                    .get(call_id)
                    .map(|(_, p)| p.clone())
                    .or_else(|| {
                        serde_json::from_str::<Value>(strip_tail_anchor(content))
                            .ok()
                            .and_then(|v| {
                                v["target"]
                                    .as_str()
                                    .or_else(|| v["path"].as_str())
                                    .map(str::to_owned)
                            })
                    });
                if let Some(path) = path {
                    if result_is_distilled_or_masked(content) {
                        guard.distilled_or_masked_paths.insert(path);
                    } else if idx >= guard.compaction_cut
                        && content_is_reusable_anchored_read(tool_name, content)
                    {
                        guard.distilled_or_masked_paths.remove(&path);
                    }
                }
            }
        }
        guard
    }

    pub fn on_compaction(&mut self, cut_index: usize, messages: &[Value]) {
        self.compaction_cut = self.compaction_cut.max(cut_index);
        let cut = self.compaction_cut;
        let distilled_paths = &mut self.distilled_or_masked_paths;
        self.active_reads.retain(|key, record| {
            if record.message_index < cut {
                distilled_paths.insert(key.path.clone());
                false
            } else {
                true
            }
        });
        for row in messages.iter().take(cut.min(messages.len())) {
            if let Some(calls) = row["toolCalls"].as_array() {
                for call in calls {
                    if let (Some(name), Some(path)) =
                        (call["name"].as_str(), call["arguments"]["path"].as_str())
                        && matches!(name, "read" | "read_file")
                    {
                        self.distilled_or_masked_paths.insert(path.to_owned());
                    }
                }
            }
        }
        self.active_searches
            .retain(|_, record| record.message_index >= self.compaction_cut);
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub fn on_edit_validation_failure(
        &mut self,
        failure: &crate::transaction::EditValidationFailure,
    ) {
        let mut record_path = |f: &crate::transaction::EditValidationFailure| {
            if is_anchor_or_match_edit_failure(f) && !f.path.is_empty() {
                self.active_reads.retain(|key, _| key.path != f.path);
                self.edit_anchor_failures.insert(f.path.clone());
            }
        };
        if let Some(ref subs) = failure.file_failures {
            for sub in subs {
                record_path(sub);
            }
        } else {
            record_path(failure);
        }
    }

    pub fn needs_anchored_recovery(&self, path: &str) -> bool {
        self.edit_anchor_failures.contains(path) || self.distilled_or_masked_paths.contains(path)
    }

    pub fn shell_anchor_bypass_hint(&self, command: &str) -> Option<String> {
        if self.edit_anchor_failures.is_empty() || !has_shell_file_read_command(command) {
            return None;
        }
        #[cfg(windows)]
        let command = command.replace('\\', "/");
        let mut matched: Vec<&str> = self
            .edit_anchor_failures
            .iter()
            .filter_map(|path| {
                let norm = path.trim_start_matches("./");
                if !norm.is_empty() && command.contains(norm) {
                    Some(path.as_str())
                } else {
                    None
                }
            })
            .collect();
        matched.sort_unstable();
        let target = matched.first()?;
        Some(format!(
            "[提示] 编辑 `{target}` 需要 `行号#哈希` 锚点，shell（sed/cat）输出不带锚点；请直接调用 `read_file(path=\"{target}\", anchors=true)` 获取带 `行号#哈希` 的原文后再提交 `propose_edits`。"
        ))
    }

    pub fn on_files_modified(&mut self, paths: &[String]) {
        if paths.is_empty() {
            self.active_reads.clear();
            self.edit_anchor_failures.clear();
            self.distilled_or_masked_paths.clear();
        } else {
            self.active_reads
                .retain(|key, _| !paths.iter().any(|p| p == &key.path));
            self.edit_anchor_failures
                .retain(|path| !paths.iter().any(|p| p == path));
            self.distilled_or_masked_paths
                .retain(|path| !paths.iter().any(|p| p == path));
        }
        self.active_searches.clear();
        self.failing_commands.clear();
    }

    /// Check whether a tool call should be intercepted without mutating any historical
    /// message. Returns a ready-to-append tool result JSON message if intercepted.
    pub fn intercept(
        &mut self,
        step: u32,
        policy: &Policy,
        call: &Call,
        messages: &[Value],
    ) -> Option<Value> {
        // 1. Redundant unchanged complete anchored read STILL verbatim in active context.
        // Never intercept if:
        // - earlier read was distilled, masked, or archived to ObservationStore;
        // - recent `propose_edits` on this file failed with anchor/version/not_found error;
        // - model explicitly requested a different range (distinct ReadKey).
        if let Some((key, _)) = read_key(call)
            && matches!(key.tool.as_str(), "read" | "read_file")
            && !self.edit_anchor_failures.contains(&key.path)
            && let Some(current_version) = policy.current_file_version(&key.path)
            && let Some(record) = self.active_reads.get_mut(&key)
            && record.message_index >= self.compaction_cut
            && record.version == current_version
            && !message_was_masked_or_compacted(messages, record.message_index)
            && messages
                .get(record.message_index)
                .and_then(|msg| msg["content"].as_str())
                .is_some_and(|prior| content_is_reusable_anchored_read(&key.tool, prior))
        {
            let should_intercept =
                record.raw_bytes >= IMMEDIATE_READ_DEDUP_BYTES || record.repeat_count >= 2;
            record.repeat_count = record.repeat_count.saturating_add(1);
            if should_intercept {
                let scope = policy.scope(call).ok()?;
                let saved_tokens = ((record.raw_bytes / 4) as u64).max(1);
                self.intercepted_calls += 1;
                self.estimated_tokens_saved =
                    self.estimated_tokens_saved.saturating_add(saved_tokens);
                let short_ver = &current_version[..current_version.len().min(16)];
                let notice = format!(
                    "File `{}` is unchanged (version {}) since earlier anchored read ({}) which is still verbatim in active context. Reuse that anchored content directly (do NOT pass call IDs to history_slice) or specify a new offset/range.",
                    key.path, short_ver, record.range_label
                );
                let payload = json!({
                    "deduplicated": true,
                    "unchanged": true,
                    "path": key.path,
                    "version": short_ver,
                    "previousCallId": record.call_id,
                    "range": record.range_label,
                    "estimatedTokensSaved": saved_tokens,
                    "notice": notice
                });
                let content = payload.to_string();
                policy.diagnose(ExtendedDiagnostic::LoopGuard {
                    step,
                    call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    kind: "redundant_read",
                    estimated_tokens_saved: saved_tokens,
                    total_intercepted: self.intercepted_calls,
                    total_tokens_saved: self.estimated_tokens_saved,
                });
                let mut msg = json!({
                    "role": "tool",
                    "toolCallId": call.id,
                    "toolName": call.name,
                    "content": content,
                    "isError": false,
                    "snapshotScope": scope
                });
                if let Some(proj_rev) = policy.latest_project_revision() {
                    msg["projectRevision"] = json!(proj_rev);
                }
                return Some(msg);
            }
        }

        // 2. Repeated identical search on unchanged workspace revision.
        if is_search_tool(&call.name) {
            let ws_rev = policy.workspace_revision_fingerprint();
            let key = SearchKey {
                tool: call.name.clone(),
                canonical_args: call.arguments.to_string(),
                workspace_revision: ws_rev,
            };
            if let Some(record) = self.active_searches.get_mut(&key)
                && record.message_index >= self.compaction_cut
            {
                let scope = policy.scope(call).ok()?;
                record.repeat_count = record.repeat_count.saturating_add(1);
                let saved_tokens = ((record.raw_bytes / 4) as u64).max(1);
                self.intercepted_calls += 1;
                self.estimated_tokens_saved =
                    self.estimated_tokens_saved.saturating_add(saved_tokens);
                let content = json!({
                    "loopBreaker": true,
                    "deduplicated": true,
                    "previousCallId": record.call_id,
                    "repeatCount": record.repeat_count,
                    "estimatedTokensSaved": saved_tokens,
                    "notice": format!(
                        "Identical `{}` query already returned in `{}` on the current unchanged codebase. Refine the query/path or switch to `read_file`/`file_outline`/`repo_map` instead of repeating.",
                        call.name, record.call_id
                    )
                })
                .to_string();
                policy.diagnose(ExtendedDiagnostic::LoopGuard {
                    step,
                    call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    kind: "redundant_search",
                    estimated_tokens_saved: saved_tokens,
                    total_intercepted: self.intercepted_calls,
                    total_tokens_saved: self.estimated_tokens_saved,
                });
                let mut msg = json!({
                    "role": "tool",
                    "toolCallId": call.id,
                    "toolName": call.name,
                    "content": content,
                    "isError": false,
                    "snapshotScope": scope
                });
                if let Some(proj_rev) = policy.latest_project_revision() {
                    msg["projectRevision"] = json!(proj_rev);
                }
                return Some(msg);
            }
        }

        // 3. Repeated identical failing shell command loop breaker.
        if call.name == "run_shell"
            && let Some(cmd) = call.arguments["command"].as_str()
        {
            let norm = normalize_command(cmd);
            if let Some(entry) = self.failing_commands.get_mut(&norm)
                && entry.consecutive_failures >= FAILING_SHELL_THRESHOLD
            {
                let scope = policy.scope(call).ok()?;
                entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
                let saved_tokens = ((entry.last_output_bytes / 4) as u64).max(32);
                self.intercepted_calls += 1;
                self.estimated_tokens_saved =
                    self.estimated_tokens_saved.saturating_add(saved_tokens);
                let content = json!({
                    "loopBreaker": true,
                    "intercepted": true,
                    "command": norm,
                    "consecutiveFailures": entry.consecutive_failures,
                    "estimatedTokensSaved": saved_tokens,
                    "notice": "Loop breaker triggered: this exact shell command failed consecutively with no intervening file edits. Change strategy—inspect the error source, apply a targeted edit, or run a narrower diagnostic command."
                })
                .to_string();
                policy.diagnose(ExtendedDiagnostic::LoopGuard {
                    step,
                    call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    kind: "failing_command_loop",
                    estimated_tokens_saved: saved_tokens,
                    total_intercepted: self.intercepted_calls,
                    total_tokens_saved: self.estimated_tokens_saved,
                });
                return Some(json!({
                    "role": "tool",
                    "toolCallId": call.id,
                    "toolName": call.name,
                    "content": content,
                    "isError": true,
                    "snapshotScope": scope
                }));
            }
        }

        None
    }

    /// Observe live (non-intercepted) tool results after execution to update active fingerprints.
    pub fn observe(
        &mut self,
        policy: &Policy,
        calls: &[Call],
        results: &[Value],
        base_message_index: usize,
        was_intercepted: &[bool],
    ) {
        for (idx, (call, result)) in calls.iter().zip(results).enumerate() {
            if was_intercepted.get(idx).copied().unwrap_or(false) {
                continue;
            }
            let message_index = base_message_index + idx;
            let content = result["content"].as_str().unwrap_or_default();
            let is_error = result["isError"] == true;

            if let Some((mut key, range_label)) = read_key(call) {
                if !is_error && content_is_reusable_anchored_read(&key.tool, content) {
                    let version = result["snapshotScope"]["version"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| policy.current_file_version(&key.path));
                    if let Some(version) = version {
                        self.edit_anchor_failures.remove(&key.path);
                        self.distilled_or_masked_paths.remove(&key.path);
                        // If anchor recovery forced `anchors: true` on an unanchored call,
                        // record under `anchors: true` so matching anchored re-reads reuse it.
                        key.anchors = true;
                        self.active_reads.insert(
                            key,
                            ReadRecord {
                                call_id: call.id.clone(),
                                version,
                                message_index,
                                raw_bytes: content.len(),
                                range_label,
                                repeat_count: 1,
                            },
                        );
                    }
                } else if !is_error {
                    self.active_reads.remove(&key);
                    if result_is_distilled_or_masked(content) {
                        self.distilled_or_masked_paths.insert(key.path);
                    }
                }
                continue;
            }

            if is_search_tool(&call.name) && !is_error {
                let ws_rev = result["projectRevision"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| policy.workspace_revision_fingerprint());
                let key = SearchKey {
                    tool: call.name.clone(),
                    canonical_args: call.arguments.to_string(),
                    workspace_revision: ws_rev,
                };
                self.active_searches.insert(
                    key,
                    SearchRecord {
                        call_id: call.id.clone(),
                        message_index,
                        raw_bytes: content.len(),
                        repeat_count: 1,
                    },
                );
                continue;
            }

            if call.name == "run_shell"
                && let Some(cmd) = call.arguments["command"].as_str()
            {
                let norm = normalize_command(cmd);
                if is_error || shell_output_failed(content) {
                    let entry = self.failing_commands.entry(norm).or_insert(FailingCommand {
                        consecutive_failures: 0,
                        last_output_bytes: 0,
                    });
                    entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
                    entry.last_output_bytes = content.len();
                } else {
                    self.failing_commands.remove(&norm);
                }
            }
        }
    }
}
