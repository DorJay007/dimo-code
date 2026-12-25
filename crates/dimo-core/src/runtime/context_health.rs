use super::WorkflowSnapshot;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

// ---------------------------------------------------------------------------
// 1. Causal Failure Span Tracker (Anti Context Poisoning)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FailureStatus {
    Active,
    Resolved {
        cause: String,
        fix_receipt: String,
        resolved_step: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureSpan {
    pub id: u32,
    pub target: String,
    pub source: String,
    pub error_summary: String,
    pub start_step: u32,
    pub msg_indices: Vec<usize>,
    pub status: FailureStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PitfallLesson {
    pub target: String,
    pub cause: String,
    pub fix: String,
    pub start_step: u32,
    pub resolved_step: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureTracker {
    next_id: u32,
    spans: Vec<FailureSpan>,
}

impl FailureTracker {
    pub fn record_failure(
        &mut self,
        target: impl Into<String>,
        source: impl Into<String>,
        error_summary: impl Into<String>,
        step: u32,
        msg_index: usize,
    ) -> u32 {
        let target = target.into();
        let source = source.into();
        let summary: String = error_summary.into().chars().take(200).collect();

        // Merge into an existing Active span for the same target if present.
        if let Some(existing) = self
            .spans
            .iter_mut()
            .rev()
            .find(|s| s.target == target && matches!(s.status, FailureStatus::Active))
        {
            if !existing.msg_indices.contains(&msg_index) {
                existing.msg_indices.push(msg_index);
            }
            existing.error_summary = summary;
            return existing.id;
        }

        self.next_id += 1;
        let id = self.next_id;
        self.spans.push(FailureSpan {
            id,
            target,
            source,
            error_summary: summary,
            start_step: step,
            msg_indices: vec![msg_index],
            status: FailureStatus::Active,
        });
        id
    }

    /// Mark all active failure spans for `target` as Resolved WITHOUT mutating any message history!
    pub fn resolve_target(
        &mut self,
        target: &str,
        fix_receipt: impl Into<String>,
        resolved_step: u32,
    ) -> usize {
        let fix: String = fix_receipt.into().chars().take(160).collect();
        let mut count = 0usize;
        for span in &mut self.spans {
            if span.target == target && matches!(span.status, FailureStatus::Active) {
                span.status = FailureStatus::Resolved {
                    cause: span.error_summary.clone(),
                    fix_receipt: fix.clone(),
                    resolved_step,
                };
                count += 1;
            }
        }
        count
    }

    pub fn unresolved_failures(&self) -> Vec<&FailureSpan> {
        self.spans
            .iter()
            .filter(|s| matches!(s.status, FailureStatus::Active))
            .collect()
    }

    pub fn pitfall_lessons(&self) -> Vec<PitfallLesson> {
        self.spans
            .iter()
            .filter_map(|s| match &s.status {
                FailureStatus::Resolved {
                    cause,
                    fix_receipt,
                    resolved_step,
                } => Some(PitfallLesson {
                    target: s.target.clone(),
                    cause: cause.clone(),
                    fix: fix_receipt.clone(),
                    start_step: s.start_step,
                    resolved_step: *resolved_step,
                }),
                FailureStatus::Active => None,
            })
            .collect()
    }

    pub fn is_active_failure_msg(&self, msg_index: usize) -> bool {
        self.spans.iter().any(|s| {
            matches!(s.status, FailureStatus::Active) && s.msg_indices.contains(&msg_index)
        })
    }

    pub fn resolved_lesson_for_msg(&self, msg_index: usize) -> Option<String> {
        self.spans.iter().find_map(|s| {
            if !s.msg_indices.contains(&msg_index) {
                return None;
            }
            match &s.status {
                FailureStatus::Resolved {
                    cause,
                    fix_receipt,
                    resolved_step,
                } => Some(format!(
                    "[Resolved step {}->{}] {}: avoid `{}` (fixed via {})",
                    s.start_step, resolved_step, s.target, cause, fix_receipt
                )),
                FailureStatus::Active => None,
            }
        })
    }
}

// ---------------------------------------------------------------------------
// 2. Deterministic Constraint Conflict Ledger (Active / Superseded)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConstraintStatus {
    Active,
    Superseded { by: String, reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConstraintEntry {
    pub id: String,
    pub text: String,
    pub status: ConstraintStatus,
    pub turn_added: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConstraintLedger {
    #[serde(default)]
    pub entries: Vec<ConstraintEntry>,
}

impl ConstraintLedger {
    pub fn add_or_update(
        &mut self,
        id: impl Into<String>,
        text: impl Into<String>,
        supersedes: Option<&str>,
        reason: Option<&str>,
        turn: u32,
    ) {
        let id = id.into();
        let text: String = text.into().trim().chars().take(240).collect();
        if text.is_empty() {
            return;
        }
        if let Some(old_id) = supersedes.filter(|s| !s.trim().is_empty()) {
            let reason_str: String = reason
                .unwrap_or("superseded by newer requirement")
                .chars()
                .take(160)
                .collect();
            for entry in &mut self.entries {
                if entry.id == old_id && matches!(entry.status, ConstraintStatus::Active) {
                    entry.status = ConstraintStatus::Superseded {
                        by: id.clone(),
                        reason: reason_str.clone(),
                    };
                }
            }
        }
        if let Some(existing) = self.entries.iter_mut().find(|e| e.id == id) {
            existing.text = text;
            existing.status = ConstraintStatus::Active;
            existing.turn_added = turn;
        } else {
            self.entries.push(ConstraintEntry {
                id,
                text,
                status: ConstraintStatus::Active,
                turn_added: turn,
            });
        }
    }

    pub fn active(&self) -> Vec<&ConstraintEntry> {
        self.entries
            .iter()
            .filter(|e| matches!(e.status, ConstraintStatus::Active))
            .collect()
    }

    pub fn superseded_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e.status, ConstraintStatus::Superseded { .. }))
            .count()
    }
}

// ---------------------------------------------------------------------------
// 3. Cache-Safe Tail Attention Anchor (Anti Lost-in-the-Middle)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct TailAnchorTracker {
    pub last_anchor_step: u32,
    pub just_compacted: bool,
}

impl TailAnchorTracker {
    pub const CADENCE_STEPS: u32 = 8;

    pub fn note_compaction(&mut self) {
        self.just_compacted = true;
    }

    pub fn maybe_build_anchor(
        &mut self,
        step: u32,
        active_bytes: usize,
        soft_cap_bytes: usize,
        ledger: &ConstraintLedger,
        workflow: Option<&WorkflowSnapshot>,
    ) -> Option<String> {
        let active_constraints = ledger.active();
        let next_step = workflow.and_then(|wf| {
            wf.plan
                .steps
                .iter()
                .find(|s| matches!(s.status, super::StepStatus::InProgress | super::StepStatus::Pending))
        });
        if active_constraints.is_empty() && next_step.is_none() {
            return None;
        }
        let due_by_cadence = step.saturating_sub(self.last_anchor_step) >= Self::CADENCE_STEPS
            && active_bytes >= soft_cap_bytes / 2;
        if !self.just_compacted && !due_by_cadence {
            return None;
        }
        self.just_compacted = false;
        self.last_anchor_step = step;

        let mut lines = vec!["[Active Anchor]".to_owned()];
        if let Some(wf) = workflow {
            let phase = wf.phase.as_str();
            if let Some(step_item) = next_step {
                lines.push(format!("Phase: {phase} | Next: [{}] {}", step_item.id, step_item.title));
            } else {
                lines.push(format!("Phase: {phase}"));
            }
        }
        for c in active_constraints.into_iter().take(4) {
            lines.push(format!("- [{}] {}", c.id, c.text));
        }
        Some(lines.join("\n"))
    }
}

// ---------------------------------------------------------------------------
// 4. Offline Pre-Send PrefixDiffGuard
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefixDrift {
    pub step: u32,
    pub segment: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_index: Option<usize>,
    pub previous_hash: String,
    pub current_hash: String,
}

#[derive(Clone, Debug, Default)]
pub struct PrefixDiffGuard {
    previous: Option<PrefixSnapshot>,
}

#[derive(Clone, Debug)]
struct PrefixSnapshot {
    system_hash: String,
    tools_hash: String,
    row_hashes: Vec<String>,
}

fn sha256_short(bytes: &[u8]) -> String {
    let full = format!("{:x}", Sha256::digest(bytes));
    full[..16].to_owned()
}

impl PrefixDiffGuard {
    pub fn check_and_update(
        &mut self,
        step: u32,
        system_bytes: &[u8],
        tools_bytes: &[u8],
        rows: &[Vec<u8>],
        intentional_reset: bool,
    ) -> Option<PrefixDrift> {
        let current = PrefixSnapshot {
            system_hash: sha256_short(system_bytes),
            tools_hash: sha256_short(tools_bytes),
            row_hashes: rows.iter().map(|r| sha256_short(r)).collect(),
        };
        let drift = if intentional_reset {
            None
        } else if let Some(ref prev) = self.previous {
            if prev.system_hash != current.system_hash {
                Some(PrefixDrift {
                    step,
                    segment: "system",
                    message_index: None,
                    previous_hash: prev.system_hash.clone(),
                    current_hash: current.system_hash.clone(),
                })
            } else if prev.tools_hash != current.tools_hash {
                Some(PrefixDrift {
                    step,
                    segment: "tools",
                    message_index: None,
                    previous_hash: prev.tools_hash.clone(),
                    current_hash: current.tools_hash.clone(),
                })
            } else {
                let mut found = None;
                for (idx, prev_row) in prev.row_hashes.iter().enumerate() {
                    match current.row_hashes.get(idx) {
                        Some(curr_row) if curr_row == prev_row => {}
                        Some(curr_row) => {
                            found = Some(PrefixDrift {
                                step,
                                segment: "history",
                                message_index: Some(idx),
                                previous_hash: prev_row.clone(),
                                current_hash: curr_row.clone(),
                            });
                            break;
                        }
                        None => {
                            found = Some(PrefixDrift {
                                step,
                                segment: "history",
                                message_index: Some(idx),
                                previous_hash: prev_row.clone(),
                                current_hash: "<truncated>".to_owned(),
                            });
                            break;
                        }
                    }
                }
                found
            }
        } else {
            None
        };
        self.previous = Some(current);
        drift
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_spans_constraints_tail_anchor_and_prefix_diff_guard() {
        // 1. Causal failure spans resolve into compact pitfall lessons without mutating history.
        let mut tracker = FailureTracker::default();
        tracker.record_failure("src/lib.rs", "syntax", "missing semicolon at line 12", 2, 3);
        tracker.record_failure("src/lib.rs", "verify", "E0631 closure mismatch", 3, 5);
        assert_eq!(tracker.unresolved_failures().len(), 1);
        assert!(tracker.is_active_failure_msg(3));
        assert!(tracker.is_active_failure_msg(5));

        let resolved = tracker.resolve_target("src/lib.rs", "Applied /txn undo abc", 4);
        assert_eq!(resolved, 1);
        assert!(tracker.unresolved_failures().is_empty());
        assert!(!tracker.is_active_failure_msg(3));
        let lesson = tracker.resolved_lesson_for_msg(5).unwrap();
        assert!(lesson.contains("E0631"));
        assert!(lesson.contains("Applied /txn undo abc"));
        assert_eq!(tracker.pitfall_lessons().len(), 1);

        // 2. ConstraintLedger cleanly supersedes conflicting requirements.
        let mut ledger = ConstraintLedger::default();
        ledger.add_or_update("c1", "Use SQLite for storage", None, None, 1);
        ledger.add_or_update(
            "c2",
            "Use pure in-memory storage (no SQLite)",
            Some("c1"),
            Some("User switched requirement"),
            3,
        );
        let active = ledger.active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "c2");
        assert_eq!(ledger.superseded_count(), 1);

        // 3. TailAnchorTracker respects cadence & compaction trigger, <=6 lines, zero superseded noise.
        let mut anchor = TailAnchorTracker::default();
        assert!(anchor.maybe_build_anchor(3, 50_000, 60_000, &ledger, None).is_none());
        let emitted = anchor
            .maybe_build_anchor(8, 35_000, 60_000, &ledger, None)
            .expect("should emit at step 8 above 50% soft cap");
        assert!(emitted.lines().count() <= 6);
        assert!(emitted.contains("pure in-memory"));
        assert!(!emitted.contains("Use SQLite"));
        // Next turn does not spam!
        assert!(anchor.maybe_build_anchor(9, 40_000, 60_000, &ledger, None).is_none());
        // Compaction boundary immediately refreshes anchor!
        anchor.note_compaction();
        assert!(anchor.maybe_build_anchor(10, 10_000, 60_000, &ledger, None).is_some());

        // 4. PrefixDiffGuard: zero false positives on append-only & intentional reset; exact detection on drift!
        let mut guard = PrefixDiffGuard::default();
        let sys = b"system-v1";
        let tools = b"[tool1,tool2]";
        let r0 = b"{\"role\":\"user\",\"content\":\"hi\"}".to_vec();
        let r1 = b"{\"role\":\"assistant\",\"content\":\"hello\"}".to_vec();
        let r2 = b"{\"role\":\"user\",\"content\":\"next\"}".to_vec();
        assert!(guard.check_and_update(1, sys, tools, &[r0.clone()], false).is_none());
        assert!(guard.check_and_update(2, sys, tools, &[r0.clone(), r1.clone()], false).is_none());
        // Intentional compaction reset -> zero false positive!
        assert!(guard.check_and_update(3, sys, tools, &[r2.clone()], true).is_none());
        // Unintentional mutation of history index 0 -> pinpoints history[0]!
        let mutated = b"{\"role\":\"user\",\"content\":\"MUTATED\"}".to_vec();
        let drift = guard
            .check_and_update(4, sys, tools, &[mutated.clone(), r1.clone()], false)
            .expect("must detect history drift");
        assert_eq!(drift.segment, "history");
        assert_eq!(drift.message_index, Some(0));
        // Unintentional mutation of tools -> pinpoints tools!
        let tool_drift = guard
            .check_and_update(5, sys, b"[tool1]", &[mutated, r1], false)
            .expect("must detect tool list drift");
        assert_eq!(tool_drift.segment, "tools");
        assert_eq!(tool_drift.message_index, None);
    }
}
