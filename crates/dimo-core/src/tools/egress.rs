use super::{Policy, snapshot};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::borrow::Cow;

impl Policy {
    pub fn revoke(&self) {
        self.revoked.send_replace(true);
        self.forget_history_slices();
        if let Some(session) = &self.shell {
            session.stop_all();
        }
        if let Some(worker) = &self.project {
            worker.cancel();
        }
    }

    pub(crate) fn ensure_active(&self) -> Result<()> {
        ensure!(!*self.revoked.borrow(), "本次授权已撤销");
        Ok(())
    }

    pub(crate) fn revoked_receiver(&self) -> tokio::sync::watch::Receiver<bool> {
        self.revoked.subscribe()
    }

    pub(crate) async fn cancelled(&self) {
        let mut receiver = self.revoked.subscribe();
        let _ = receiver.wait_for(|revoked| *revoked).await;
    }

    /// Detect externally modified previously-read tracked source files without mutating
    /// any historical message (preserving 100% Append-Only Prompt Cache prefix).
    /// Returns the list of newly changed read paths (deduplicated per project revision).
    async fn detect_external_read_changes(&self, history: &[Value]) -> Result<Vec<String>> {
        self.ensure_active()?;
        let project_result = |message: &Value| {
            message["role"] == "tool" && message["snapshotScope"]["localProject"].is_string()
        };
        if !self.project_files || !history.iter().any(project_result) {
            return Ok(Vec::new());
        }
        let worker = self.project.as_ref().context("未授权项目上下文")?;
        let call_paths: std::collections::HashMap<&str, &str> = history
            .iter()
            .filter_map(|message| message["toolCalls"].as_array())
            .flatten()
            .filter(|call| call["name"] == "read_file")
            .filter_map(|call| Some((call["id"].as_str()?, call["arguments"]["path"].as_str()?)))
            .collect();
        // Track the MOST RECENT `fileRevision` observed for each `read_file` path in history.
        let mut latest_read_revs: std::collections::BTreeMap<String, Value> =
            std::collections::BTreeMap::new();
        for message in history {
            if message["role"] == "tool"
                && message["toolName"] == "read_file"
                && !message["fileRevision"].is_null()
                && let Some(path) = message["toolCallId"]
                    .as_str()
                    .and_then(|id| call_paths.get(id))
            {
                latest_read_revs.insert((*path).to_owned(), message["fileRevision"].clone());
            }
        }
        let (_, revision) = worker
            .submit(None, latest_read_revs.keys().cloned().collect())
            .await?;

        let mut changed_paths = Vec::new();
        if let Ok(mut guard) = self.turn_project_revisions.lock() {
            for message in history {
                if project_result(message)
                    && let Some(rev) = message["projectRevision"].as_str()
                {
                    guard.accepted_prior.insert(rev.to_owned());
                }
            }
            guard.accepted_prior.insert(revision.project.clone());
            guard.last_observed = Some(revision.project.clone());

            // Same project revision already notified -> never spam duplicate notices.
            if guard.last_notified_revision.as_deref() == Some(revision.project.as_str()) {
                return Ok(Vec::new());
            }

            for (path, last_seen_rev) in &latest_read_revs {
                let live_key = revision.files.get(path).copied();
                // Skip files matching our own self-edits from this turn.
                if guard
                    .self_edited_files
                    .get(path)
                    .is_some_and(|self_key| *self_key == live_key)
                {
                    continue;
                }
                let matches_live = live_key.is_some_and(|key| json!(key) == *last_seen_rev);
                if !matches_live {
                    changed_paths.push(path.clone());
                }
            }
            if !changed_paths.is_empty() {
                guard.last_notified_revision = Some(revision.project);
            }
        }
        Ok(changed_paths)
    }

    fn build_workspace_change_notice(changed_paths: &[String]) -> Value {
        let preview = if changed_paths.len() <= 8 {
            changed_paths.join(", ")
        } else {
            format!(
                "{} (+{} more)",
                changed_paths[..8].join(", "),
                changed_paths.len() - 8
            )
        };
        json!({
            "role": "user",
            "content": format!(
                "[Workspace Notice] External change detected in previously read file(s): {preview}. Historical context is preserved for cache stability; re-read affected file(s) before relying on old anchors or calling propose_edits."
            ),
            "workspaceNotice": true
        })
    }

    /// Append a compact tail notice directly to `messages` when previously-read tracked source
    /// files changed externally. Never mutates prior messages, keeping the prompt prefix
    /// 100% byte-for-byte Append-Only across subsequent steps.
    pub(crate) async fn append_workspace_change_notice(
        &self,
        messages: &mut Vec<Value>,
    ) -> Result<usize> {
        let changed = self.detect_external_read_changes(messages).await?;
        if changed.is_empty() {
            return Ok(0);
        }
        let count = changed.len();
        messages.push(Self::build_workspace_change_notice(&changed));
        if let Ok(mut guard) = self.turn_project_revisions.lock() {
            guard.pending_stale_count = guard.pending_stale_count.saturating_add(count);
        }
        Ok(count)
    }

    pub(crate) async fn current_view<'history>(
        &self,
        history: &'history [Value],
    ) -> Result<(Cow<'history, [Value]>, usize)> {
        self.ensure_active()?;
        let pending = self
            .turn_project_revisions
            .lock()
            .ok()
            .map(|mut guard| std::mem::take(&mut guard.pending_stale_count))
            .unwrap_or(0);
        let changed = self.detect_external_read_changes(history).await?;
        if changed.is_empty() {
            return Ok((Cow::Borrowed(history), pending));
        }
        // Append-Only: never mutate historical tool results or assistant answers in place.
        let mut view = history.to_vec();
        view.push(Self::build_workspace_change_notice(&changed));
        Ok((Cow::Owned(view), pending.saturating_add(changed.len())))
    }

    pub(crate) async fn check_egress(&self, messages: &[Value]) -> Result<()> {
        self.ensure_active()?;
        let mut project_results = messages
            .iter()
            .filter(|message| {
                message["role"] == "tool" && message["snapshotScope"]["localProject"].is_string()
            })
            .peekable();
        if project_results.peek().is_some() {
            let worker = self.project.as_ref().context("未授权项目上下文")?;
            let (_, revision) = worker.submit(None, Vec::new()).await?;
            let (observed_live, accepted_prior) = self
                .turn_project_revisions
                .lock()
                .ok()
                .map(|guard| {
                    let live_seen = guard.expected_live.as_deref()
                        == Some(revision.project.as_str())
                        || guard.last_observed.as_deref() == Some(revision.project.as_str());
                    (live_seen, guard.accepted_prior.clone())
                })
                .unwrap_or_default();
            ensure!(
                project_results.all(|message| {
                    message["projectRevision"] == revision.project
                        || (observed_live
                            && (message["projectRevision"].is_null()
                                || message["projectRevision"]
                                    .as_str()
                                    .is_some_and(|rev| accepted_prior.contains(rev))))
                }),
                "项目索引范围或内容已变化，或旧会话缺少版本，请新建会话"
            );
        }
        if !self.files.is_empty() {
            let root = self.root.clone();
            let files = self.files.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                for (path, text) in files.iter() {
                    ensure!(
                        snapshot(&root, path).is_ok_and(|live| live == *text),
                        "授权文件已变化或不可读取，请重新授权并新建会话"
                    );
                }
                Ok(())
            })
            .await
            .context("文件授权复核失败")??;
        }
        self.ensure_active()
    }
}

#[cfg(all(test, any(unix, windows)))]
#[tokio::test(flavor = "current_thread")]
async fn recheck_workspace_references_before_sending() -> Result<()> {
    let workspace = tempfile::tempdir()?;
    let path = workspace.path().join("AGENTS.md");
    std::fs::write(&path, "old")?;
    let mut policy = Policy::capture(super::Mode::Plan, workspace.path(), &["AGENTS.md".into()])?;
    policy.enable_workspace_context();
    policy.check_egress(&[]).await?;
    std::fs::write(&path, "new")?;
    assert!(policy.check_egress(&[]).await.is_err());
    std::fs::remove_file(&path)?;
    assert!(policy.check_egress(&[]).await.is_err());
    Ok(())
}
