use crate::{
    runtime::ExtendedDiagnostic,
    tools::{Call, Policy},
};
use serde_json::{Value, json};
use std::collections::HashMap;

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
    obs_id: Option<String>,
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
    let anchors = call.arguments["anchors"] == true;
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

fn result_is_truncated(content: &str) -> bool {
    if content.ends_with("[truncated]")
        || content.contains("[truncated; next_offset=")
        || content.ends_with("\n<truncated>")
    {
        return true;
    }
    if let Ok(data) = serde_json::from_str::<Value>(content) {
        return data["next_offset"].is_number()
            || data["clipped"] == true
            || data["results"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["clipped"] == true));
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

impl LoopGuard {
    pub fn on_compaction(&mut self, cut_index: usize) {
        self.compaction_cut = self.compaction_cut.max(cut_index);
        self.active_reads
            .retain(|_, record| record.message_index >= self.compaction_cut);
        self.active_searches
            .retain(|_, record| record.message_index >= self.compaction_cut);
    }

    pub fn on_files_modified(&mut self, paths: &[String]) {
        if paths.is_empty() {
            self.active_reads.clear();
        } else {
            self.active_reads
                .retain(|key, _| !paths.iter().any(|p| p == &key.path));
        }
        self.active_searches.clear();
        self.failing_commands.clear();
    }

    /// Check whether a tool call should be intercepted without mutating any historical
    /// message. Returns a ready-to-append tool result JSON message if intercepted.
    pub fn intercept(&mut self, step: u32, policy: &Policy, call: &Call) -> Option<Value> {
        // 1. Redundant unchanged complete read still in active context.
        if let Some((key, _)) = read_key(call)
            && let Some(current_version) = policy.current_file_version(&key.path)
            && let Some(record) = self.active_reads.get_mut(&key)
            && record.message_index >= self.compaction_cut
            && record.version == current_version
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
                let notice = if let Some(ref obs_id) = record.obs_id {
                    format!(
                        "File `{}` is unchanged (version {}) and already archived in `{}` ({}). Use `read_observation(id=\"{}\", line_range=..., pattern=...)` to inspect lines directly instead of re-reading or calling history_slice.",
                        key.path, short_ver, obs_id, record.range_label, obs_id
                    )
                } else {
                    format!(
                        "File `{}` is unchanged (version {}) since earlier read ({}) which is still in active context. Reuse that content directly (do NOT pass call IDs to history_slice) or specify a new offset/range.",
                        key.path, short_ver, record.range_label
                    )
                };
                let mut payload = json!({
                    "deduplicated": true,
                    "unchanged": true,
                    "path": key.path,
                    "version": short_ver,
                    "previousCallId": record.call_id,
                    "range": record.range_label,
                    "estimatedTokensSaved": saved_tokens,
                    "notice": notice
                });
                if let Some(ref obs_id) = record.obs_id {
                    payload["obs_id"] = json!(obs_id);
                }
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

            if let Some((key, range_label)) = read_key(call) {
                if !is_error && !result_is_truncated(content) {
                    let version = result["snapshotScope"]["version"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| policy.current_file_version(&key.path));
                    if let Some(version) = version {
                        let obs_id = serde_json::from_str::<Value>(content)
                            .ok()
                            .and_then(|v| v["obs_id"].as_str().map(str::to_owned));
                        self.active_reads.insert(
                            key,
                            ReadRecord {
                                call_id: call.id.clone(),
                                obs_id,
                                version,
                                message_index,
                                raw_bytes: content.len(),
                                range_label,
                                repeat_count: 1,
                            },
                        );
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
