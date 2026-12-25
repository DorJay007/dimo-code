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

    pub(crate) async fn current_view<'history>(
        &self,
        history: &'history [Value],
    ) -> Result<(Cow<'history, [Value]>, usize)> {
        self.ensure_active()?;
        let project_result = |message: &Value| {
            message["role"] == "tool" && message["snapshotScope"]["localProject"].is_string()
        };
        if !self.project_files || !history.iter().any(project_result) {
            return Ok((Cow::Borrowed(history), 0));
        }
        let worker = self.project.as_ref().context("未授权项目上下文")?;
        let paths: std::collections::HashMap<_, _> = history
            .iter()
            .filter_map(|message| message["toolCalls"].as_array())
            .flatten()
            .filter(|call| call["name"] == "read_file")
            .filter_map(|call| Some((call["id"].as_str()?, call["arguments"]["path"].as_str()?)))
            .collect();
        let (_, revision) = worker
            .submit(None, paths.values().map(|path| path.to_string()).collect())
            .await?;
        let self_edit_clean = self
            .turn_project_revisions
            .lock()
            .ok()
            .is_some_and(|guard| {
                guard.expected_live.as_deref() == Some(revision.project.as_str())
                    && history.iter().filter(|m| project_result(m)).all(|m| {
                        m["projectRevision"] == revision.project
                            || m["projectRevision"]
                                .as_str()
                                .is_some_and(|rev| guard.accepted_prior.contains(rev))
                    })
            });
        if self_edit_clean {
            return Ok((Cow::Borrowed(history), 0));
        }
        let stale = |message: &Value| {
            project_result(message) && message["projectRevision"] != revision.project
        };
        let Some(first) = history.iter().position(stale) else {
            return Ok((Cow::Borrowed(history), 0));
        };
        let mut view = history.to_vec();
        let mut count = 0;
        let mut invalidate_answer = false;
        for message in &mut view[first..] {
            if message["role"] == "user" {
                invalidate_answer = false;
            } else if stale(message) {
                message["projectRevision"] = json!(revision.project);
                if message["toolName"] == "read_file"
                    && let Some(path) = message["toolCallId"].as_str().and_then(|id| paths.get(id))
                    && let Some(key) = revision.files.get(*path)
                    && message["fileRevision"] == json!(key)
                {
                    continue;
                }
                invalidate_answer = true;
                count += 1;
                message["content"] = json!(json!({"stale":true,"notice":"Workspace changed. This result was withheld. Search again or re-read the current file before relying on it."}).to_string());
            } else if invalidate_answer
                && message["role"] == "assistant"
                && message["content"] != ""
            {
                let review = message["localReview"].as_str().unwrap_or_default();
                message["content"] = json!(format!(
                    "[Earlier answer omitted after a workspace change. Verify current source.] {review}"
                ));
            }
        }
        Ok((Cow::Owned(view), count))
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
            let (expected_live_matches, accepted_prior) = self
                .turn_project_revisions
                .lock()
                .ok()
                .map(|guard| {
                    (
                        guard.expected_live.as_deref() == Some(revision.project.as_str()),
                        guard.accepted_prior.clone(),
                    )
                })
                .unwrap_or_default();
            ensure!(
                project_results.all(|message| {
                    message["projectRevision"] == revision.project
                        || (expected_live_matches
                            && message["projectRevision"]
                                .as_str()
                                .is_some_and(|rev| accepted_prior.contains(rev)))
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

#[cfg(all(test, unix))]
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
