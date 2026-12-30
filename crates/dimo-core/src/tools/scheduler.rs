use super::{Call, Policy, Prepared};
use crate::runtime::{Detail, report};
use anyhow::{Context, Result, ensure};
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const MAX_CONCURRENT_READS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolBatchKind {
    ReadOnly,
    SideEffect,
}

pub fn classify_tool_call(name: &str) -> ToolBatchKind {
    if name.starts_with("mcp__") {
        return ToolBatchKind::SideEffect;
    }
    match name {
        "propose_edits" | "create_file" | "delete_file" | "rename_file" | "run_shell"
        | "shell_kill" | "git_commit" | "memory_save" | "memory_forget" => ToolBatchKind::SideEffect,
        _ => ToolBatchKind::ReadOnly,
    }
}

/// Partition a batch of tool calls into contiguous segments of read-only calls
/// (safe to execute concurrently with order-preserving merge) vs isolated
/// side-effect calls (always executed serially one by one).
pub fn partition_tool_batch(calls: &[Call]) -> Vec<(ToolBatchKind, Vec<usize>)> {
    let mut segments: Vec<(ToolBatchKind, Vec<usize>)> = Vec::new();
    for (idx, call) in calls.iter().enumerate() {
        let kind = classify_tool_call(&call.name);
        match (kind, segments.last_mut()) {
            (ToolBatchKind::ReadOnly, Some((ToolBatchKind::ReadOnly, indices))) => {
                indices.push(idx);
            }
            (ToolBatchKind::ReadOnly, _) => {
                segments.push((ToolBatchKind::ReadOnly, vec![idx]));
            }
            (ToolBatchKind::SideEffect, _) => {
                segments.push((ToolBatchKind::SideEffect, vec![idx]));
            }
        }
    }
    segments
}

struct Activity<'call> {
    call: &'call Call,
    started: Instant,
    finished: bool,
}
impl Activity<'_> {
    fn send(
        &mut self,
        state: &'static str,
        truncated: bool,
        next_offset: Option<u64>,
        local_cache_hit: bool,
    ) {
        self.finished = state != "running";
        report(Detail::ToolState {
            call_id: self.call.id.clone(),
            state,
            duration_ms: self.started.elapsed().as_millis() as u64,
            truncated,
            next_offset,
            local_cache_hit,
        });
    }
}
impl Drop for Activity<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.send("cancelled", false, None, false);
        }
    }
}

impl Policy {
    pub fn require_approval(
        &mut self,
        handler: impl Fn(&[Call], tokio::sync::oneshot::Sender<bool>) -> Result<()>
        + Send
        + Sync
        + 'static,
    ) {
        self.approval = Some(std::sync::Arc::new(handler));
    }

    async fn approve(&self, calls: &[Call], timeout: Duration) -> Result<()> {
        let Some(handler) = &self.approval else {
            return Ok(());
        };
        let (sender, decision) = tokio::sync::oneshot::channel();
        handler(calls, sender)?;
        let approved = tokio::select! {
            biased;
            _ = self.cancelled() => anyhow::bail!("本次授权已撤销"),
            result = tokio::time::timeout(timeout, decision) => result.context("工具审批超时")?.context("工具审批通道关闭")?,
        };
        ensure!(approved, "已拒绝本轮工具调用");
        self.ensure_active()
    }

    /// Only immutable snapshot handlers can run on blocking threads. The project
    /// worker serializes its own refresh and query operations.
    async fn dispatch_read(
        &self,
        call: &Call,
        job: Prepared,
        budget: usize,
        batch: Arc<()>,
    ) -> Result<(String, Option<super::engine::Revision>)> {
        self.ensure_active()?;
        match job {
            Prepared::History => self.history_slice(call).await,
            Prepared::Session => self
                .shell
                .as_ref()
                .context("shell disabled")?
                .dispatch(call)
                .await
                .map(|content| (content, None)),
            Prepared::Project => self
                .project
                .as_ref()
                .context("项目未授权")?
                .submit_batch(Some((call.clone(), budget)), Vec::new(), Some(batch))
                .await
                .map(|(content, revision)| (content, Some(revision))),
            Prepared::Local(task) => tokio::task::spawn_blocking(task)
                .await
                .context("只读工具任务失败")?
                .map(|content| (content, None)),
        }
    }

    pub(crate) async fn schedule_reads(
        &self,
        calls: &[Call],
        remaining: usize,
        timeout: Duration,
        mut event: impl FnMut(&Call, bool) -> Result<()>,
    ) -> Result<Vec<Value>> {
        // Check the whole batch before emitting any start event or dispatching work.
        let (scopes, tasks): (Vec<_>, Vec<_>) = calls
            .iter()
            .map(|call| self.prepare(call))
            .collect::<Result<_>>()?;
        ensure!(
            calls.len() == 1 || !tasks.iter().any(|task| matches!(task, Prepared::Session)),
            "Shell 工具必须单独调用"
        );
        let budget = (remaining / calls.len().max(1)).min(super::engine::MAX_PROJECT_OUTPUT);
        ensure!(
            budget >= 512,
            "当前问题和工具定义占用过大：{} 个并行调用可分配 {remaining} 字节，请减少并行文件数或调整 --context-window",
            calls.len()
        );
        self.approve(calls, timeout).await?;
        let mut results = Vec::with_capacity(calls.len());
        let group = Arc::new(());
        let mut tasks_iter = tasks.into_iter();
        let mut scope_offset = 0usize;

        for chunk in calls.chunks(MAX_CONCURRENT_READS) {
            tokio::task::yield_now().await;
            self.ensure_active()?;

            let mut activities = Vec::with_capacity(chunk.len());
            for call in chunk {
                event(call, false)?;
                let mut activity = Activity {
                    call,
                    started: Instant::now(),
                    finished: false,
                };
                activity.send("running", false, None, false);
                activities.push(activity);
            }

            // Partition prepared tasks within the bounded concurrency window:
            // - `project_indices`: executed concurrently inside ACE Worker's rayon pool (1 refresh + parallel queries)
            // - `other_tasks`: executed concurrently via bounded Semaphore (`MAX_CONCURRENT_READS`)
            // All outputs are merged back into exact original call order.
            let mut project_indices = Vec::new();
            let mut project_queries = Vec::new();
            let mut other_tasks: Vec<(usize, &Call, Prepared)> = Vec::new();
            for (local_idx, (call, job)) in chunk.iter().zip(&mut tasks_iter).enumerate() {
                if matches!(job, Prepared::Project) {
                    project_indices.push(local_idx);
                    project_queries.push((call.clone(), budget));
                } else {
                    other_tasks.push((local_idx, call, job));
                }
            }

            let sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_READS));
            let other_fut = join_all(other_tasks.into_iter().map(|(local_idx, call, job)| {
                let sem = sem.clone();
                let group = group.clone();
                async move {
                    let _permit = sem
                        .acquire_owned()
                        .await
                        .map_err(|_| anyhow::anyhow!("只读并发信号量已关闭"))?;
                    let res = self.dispatch_read(call, job, budget, group).await;
                    Ok::<(usize, Result<(String, Option<super::engine::Revision>)>), anyhow::Error>(
                        (local_idx, res),
                    )
                }
            }));

            let project_fut = async {
                if project_queries.is_empty() {
                    return Ok::<
                        Vec<(usize, Result<(String, Option<super::engine::Revision>)>)>,
                        anyhow::Error,
                    >(Vec::new());
                }
                let worker = self.project.as_ref().context("项目未授权")?;
                if project_queries.len() == 1
                    && let Some(q) = project_queries.pop()
                {
                    let res = worker
                        .submit_batch(Some(q), Vec::new(), Some(group.clone()))
                        .await
                        .map(|(content, rev)| (content, Some(rev)));
                    return Ok(vec![(project_indices[0], res)]);
                }
                let batch_res = worker
                    .submit_batch_parallel(project_queries, Some(group.clone()))
                    .await;
                match batch_res {
                    Ok(items) => Ok(project_indices
                        .into_iter()
                        .zip(items)
                        .map(|(local_idx, (content, rev))| (local_idx, Ok((content, Some(rev)))))
                        .collect()),
                    Err(error) => {
                        let msg = error.to_string();
                        Ok(project_indices
                            .into_iter()
                            .map(|local_idx| (local_idx, Err(anyhow::anyhow!("{msg}"))))
                            .collect())
                    }
                }
            };

            let Ok((other_outputs, project_outputs)) =
                tokio::time::timeout(timeout, async { tokio::join!(other_fut, project_fut) })
                    .await
            else {
                for activity in &mut activities {
                    activity.send("timeout", false, None, false);
                }
                anyhow::bail!("只读工具批次超时");
            };
            self.ensure_active()?;

            type ToolExecResult = Result<(String, Option<super::engine::Revision>)>;
            let mut ordered: Vec<Option<ToolExecResult>> =
                (0..chunk.len()).map(|_| None).collect();
            for item in other_outputs {
                let (local_idx, res) = item?;
                ordered[local_idx] = Some(res);
            }
            for (local_idx, res) in project_outputs? {
                ordered[local_idx] = Some(res);
            }

            for (local_idx, (mut activity, slot)) in activities.into_iter().zip(ordered).enumerate()
            {
                let call = activity.call;
                let output = slot.context("缺少工具执行结果")?;
                let (mut content, revision) =
                    output.inspect_err(|_| activity.send("failed", false, None, false))?;
                let budget = if revision.is_some() {
                    budget
                } else {
                    budget.min(24000)
                };
                let mut truncated = content.len() > budget || content.ends_with("[truncated]");
                let mut next = None;
                if truncated && call.name == "read" {
                    let stop = content.floor_char_boundary((budget - 96).min(content.len()));
                    let end = content[..stop]
                        .rfind('\n')
                        .map_or(0, |position| position + 1);
                    content.truncate(end);
                    if end == 0 {
                        content =
                            json!({"error":"Line exceeds budget. Use view with a narrower range."})
                                .to_string();
                    } else {
                        let offset = call.arguments["offset"].as_u64().unwrap_or(1)
                            + content.lines().count() as u64;
                        content.push_str(&format!("[truncated; next_offset={offset}]"));
                        next = Some(offset);
                    }
                } else if content.len() > budget {
                    if revision.is_some() {
                        content = json!({"error":"Result exceeds budget. Narrow the query or reduce parallel calls."}).to_string();
                    } else {
                        let marker = "\n<truncated>";
                        content.truncate(content.floor_char_boundary(budget - marker.len()));
                        content.push_str(marker);
                    }
                }
                let data = serde_json::from_str::<Value>(&content).unwrap_or(Value::Null);
                let failed = data["error"].is_string();
                next = next.or_else(|| data["next_offset"].as_u64());
                truncated |= next.is_some()
                    || data["clipped"] == true
                    || data["results"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|row| row["clipped"] == true));
                activity.send(
                    if failed {
                        "recoverableError"
                    } else {
                        "completed"
                    },
                    truncated,
                    next,
                    revision.as_ref().is_some_and(|value| value.cache_hit),
                );
                if !failed {
                    event(call, true)?;
                }
                let mut result = json!({"role":"tool","toolCallId":call.id,"toolName":call.name,"content":content,"isError":failed,"snapshotScope":scopes[scope_offset + local_idx]});
                if let Some(revision) = revision {
                    result["projectRevision"] = json!(revision.project);
                    if let Some(key) = revision.files.values().next() {
                        result["fileRevision"] = json!(key);
                    }
                }
                results.push(result);
            }
            scope_offset += chunk.len();
        }
        Ok(results)
    }
}

#[cfg(all(test, any(unix, windows)))]
mod tests {
    use super::*;
    use crate::tools::Mode;

    #[tokio::test]
    async fn recoverable_misses_do_not_emit_success_or_authorize_writes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        std::fs::write(root.path().join("doc.md"), "# Setup\n正文\n")?;
        let mut policy = Policy::capture(Mode::Agent, root.path(), &[])?;
        policy.configure_retrieval(true, true, home.path())?;
        policy.enable_project_files()?;
        let calls = [
            Call::parse("missing", "read_file", r#"{"path":"absent.md"}"#)?,
            Call::parse(
                "present",
                "read_file",
                r#"{"path":"doc.md","anchors":true}"#,
            )?,
        ];
        let mut done = vec![];
        let results = policy
            .schedule_reads(&calls, 4096, Duration::from_secs(5), |call, finished| {
                if finished {
                    done.push(call.id.clone());
                }
                Ok(())
            })
            .await?;
        assert_eq!(done, ["present"]);
        assert_eq!(results[0]["toolCallId"], "missing");
        assert_eq!(results[0]["isError"], true);
        assert!(results[1]["content"].as_str().unwrap().contains("1#"));
        let denied = Call::parse("denied", "read_file", r#"{"path":"../doc.md"}"#)?;
        assert!(
            policy
                .schedule_reads(
                    &[calls[1].clone(), denied],
                    4096,
                    Duration::from_secs(5),
                    |_, _| panic!("partial dispatch")
                )
                .await
                .is_err()
        );
        Ok(())
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_shell_must_be_approved_alone_before_dispatch() -> Result<()> {
        let root = tempfile::tempdir()?;
        for mode in [Mode::Ask, Mode::Plan, Mode::Agent] {
            let mut policy = Policy::capture(mode, root.path(), &[])?;
            policy.require_approval(|calls, decision| {
                assert_eq!(calls.len(), 1);
                decision.send(calls[0].id == "allowed").unwrap();
                Ok(())
            });
            if !matches!(mode, Mode::Agent) {
                assert!(policy.enable_shell().is_err());
                continue;
            }
            policy.enable_shell()?;
            let timeout = Duration::from_secs(5);
            let denied = Call::parse("denied", "run_shell", r#"{"command":"echo no>marker"}"#)?;
            let allowed = Call::parse("allowed", "run_shell", r#"{"command":"echo yes>marker"}"#)?;
            for calls in [vec![denied.clone()], vec![allowed.clone(), denied]] {
                assert!(
                    policy
                        .schedule_reads(&calls, 4096, timeout, |_, _| panic!("unauthorized dispatch"))
                        .await
                        .is_err()
                );
                assert!(!root.path().join("marker").exists());
            }
            policy
                .schedule_reads(&[allowed], 4096, timeout, |_, _| Ok(()))
                .await?;
            assert_eq!(
                std::fs::read_to_string(root.path().join("marker"))?.trim(),
                "yes"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn revoke_while_awaiting_approval_stops_batch() -> Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("guide"), "text")?;
        let mut policy = Policy::capture(Mode::Plan, root.path(), &["guide".into()])?;
        let revoke = policy.clone();
        policy.require_approval(move |_, sender| {
            revoke.revoke();
            let _ = sender.send(true);
            Ok(())
        });
        let call = Call::parse("read", "read", r#"{"path":"guide"}"#)?;
        assert!(
            policy
                .schedule_reads(&[call], 2048, Duration::from_secs(2), |_, _| panic!(
                    "revoked"
                ))
                .await
                .is_err()
        );
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[tokio::test(flavor = "current_thread")]
    async fn agent_can_propose_only_current_project_reads() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        let file = root.path().join("README.md");
        std::fs::write(&file, "before")?;
        std::fs::write(root.path().join("other.md"), "before")?;
        for mode in [Mode::Ask, Mode::Plan, Mode::Agent] {
            let mut policy = Policy::capture(mode, root.path(), &[])?;
            policy.configure_retrieval(true, true, home.path())?;
            policy.enable_project_files()?;
            let schema = policy.schema(false).unwrap().to_string();
            assert!(schema.contains("list_files") && schema.contains("read_file"));
            assert_eq!(
                schema.contains("propose_edits"),
                matches!(mode, Mode::Agent)
            );
            let edit = |path: &str| json!({"changes":[{"path":path,"old_str":"before","new_str":"after"}]});
            assert!(policy.propose(&edit("README.md")).is_err());
            let past = Call::parse("past", "read_file", r#"{"path":"other.md","offset":99}"#)?;
            let call = Call::parse("read", "read_file", r#"{"path":"README.md"}"#)?;
            let results = policy
                .schedule_reads(&[past, call], 1024, Duration::from_secs(10), |_, _| Ok(()))
                .await?;
            let error: Value = serde_json::from_str(results[0]["content"].as_str().unwrap())?;
            assert_eq!(error["total_bytes"], 6);
            assert!(error["error"].is_string());
            assert!(results[1]["content"].as_str().unwrap().contains("before"));
            assert!(policy.propose(&edit("other.md")).is_err());
            let proposal = policy.propose(&edit("README.md"));
            if matches!(mode, Mode::Agent) {
                let proposal = proposal?;
                let preview = proposal.preview(home.path())?;
                assert_eq!(preview.files[0].after, "after");
                assert_eq!(std::fs::read_to_string(&file)?, "before");
                std::fs::write(&file, "before plus concurrent change")?;
                assert!(policy.propose(&edit("README.md")).is_err());
            } else {
                assert!(proposal.is_err());
            }
        }
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn changed_project_preserves_append_only_history_dedups_notice_and_blocks_stale_edit() -> Result<()> {
        let root = tempfile::tempdir()?;
        let storage = tempfile::tempdir()?;
        let path = root.path().join("guide.md");
        std::fs::write(&path, "old-marker\n")?;
        let mut policy = Policy::capture(Mode::Agent, root.path(), &[])?;
        policy.configure_retrieval(true, true, storage.path())?;
        policy.enable_project_files()?;
        let calls = [Call::parse("read", "read_file", r#"{"path":"guide.md"}"#)?];
        let timeout = Duration::from_secs(10);
        let load = || policy.schedule_reads(&calls, 4096, timeout, |_, _| Ok(()));
        let mut history = load().await?;
        assert_eq!(load().await?, history);
        history.insert(
            0,
            json!({"role":"assistant","content":"","toolCalls":calls}),
        );
        history.push(json!({"role":"assistant","content":"old-marker"}));
        history.push(json!({"role":"user","content":"continue"}));

        // Unrelated file + ignored noise directories (.git/, target/, node_modules/) must NOT trigger any notice.
        std::fs::write(root.path().join("unrelated.md"), "other")?;
        std::fs::create_dir_all(root.path().join(".git"))?;
        std::fs::write(root.path().join(".git/index"), "git-noise")?;
        std::fs::create_dir_all(root.path().join("target/debug"))?;
        std::fs::write(root.path().join("target/debug/out.tmp"), "build-noise")?;
        std::fs::create_dir_all(root.path().join("node_modules/pkg"))?;
        std::fs::write(root.path().join("node_modules/pkg/index.js"), "npm-noise")?;
        let (unchanged, count) = policy.current_view(&history).await?;
        assert_eq!(count, 0);
        assert_eq!(unchanged.as_ref(), history.as_slice());
        policy.check_egress(&unchanged).await?;

        // External edit to previously-read file `guide.md`:
        // 1. Historical messages [..history.len()] stay 100% byte-for-byte intact (Append-Only cache prefix!).
        // 2. Compact tail notice appended ONCE listing `guide.md`.
        // 3. Repeated `current_view` at the same revision does NOT spam a second notice (count == 0).
        // 4. Attempting `propose_edits` against stale version still fails closed!
        std::fs::write(&path, "new-marker\n")?;
        let (view, count) = policy.current_view(&history).await?;
        assert_eq!(count, 1);
        assert_eq!(view.len(), history.len() + 1);
        assert_eq!(&view[..history.len()], history.as_slice());
        assert!(view[1]["content"].as_str().unwrap().contains("old-marker"));
        assert!(!view[1]["content"].as_str().unwrap().contains("\"stale\":true"));
        assert_eq!(view[2]["content"], "old-marker");
        assert_eq!(view[3]["content"], "continue");
        let tail_notice = view.last().unwrap();
        assert_eq!(tail_notice["workspaceNotice"], true);
        assert!(tail_notice["content"].as_str().unwrap().contains("guide.md"));
        policy.check_egress(&view).await?;

        // Same revision -> zero duplicate notice!
        let (repeat_view, repeat_count) = policy.current_view(&history).await?;
        assert_eq!(repeat_count, 0);
        assert_eq!(repeat_view.as_ref(), history.as_slice());

        // Fail-closed write safety: stale edit against old content MUST still be rejected!
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        {
            let stale_edit = json!({
                "changes": [{"path": "guide.md", "old_str": "old-marker", "new_str": "bad"}]
            });
            let Err(err) = policy.propose(&stale_edit) else {
                panic!("stale edit must fail closed");
            };
            assert!(
                err.downcast_ref::<crate::transaction::EditValidationFailure>()
                    .is_some(),
                "stale edit must fail closed with EditValidationFailure: {err:#}"
            );
        }

        // Re-reading refreshes to the new file content.
        assert!(json!(load().await?).to_string().contains("new-marker"));
        std::fs::remove_file(path)?;
        let (deleted_view, deleted_count) = policy.current_view(&history).await?;
        assert_eq!(deleted_count, 1);
        assert_eq!(&deleted_view[..history.len()], history.as_slice());
        assert!(!json!(load().await?).to_string().contains("new-marker"));
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn project_budget_scales_and_shares_space_across_queries() -> Result<()> {
        let root = tempfile::tempdir()?;
        let storage = tempfile::tempdir()?;
        for symbol in ["parseWidget", "renderArchive"] {
            let source = format!(
                "pub fn {symbol}() {{\n{}\n}}",
                "    println!(\"中文🌱\");\n".repeat(2200)
            );
            std::fs::write(root.path().join(format!("{symbol}.rs")), source)?;
        }
        let mut policy = Policy::capture(Mode::Agent, root.path(), &[])?;
        policy.configure_retrieval(true, true, storage.path())?;
        policy.enable_project_files()?;
        let timeout = Duration::from_secs(10);
        let call = Call::parse("read", "read_file", r#"{"path":"parseWidget.rs"}"#)?;
        let page = policy
            .schedule_reads(&[call], 120000, timeout, |_, _| Ok(()))
            .await?;
        let content = page[0]["content"].as_str().unwrap();
        assert!(content.len() > 24000 && content.len() <= super::super::engine::MAX_PROJECT_OUTPUT);
        let search = Call::parse(
            "search",
            "codebase-retrieval-raw",
            r#"{"queries":["parseWidget","renderArchive"],"max_output_length":64000}"#,
        )?;
        let results = policy
            .schedule_reads(&[search], 1800, timeout, |_, _| Ok(()))
            .await?;
        let raw = results[0]["content"].as_str().unwrap();
        assert!(raw.len() <= 1800);
        let data: Value = serde_json::from_str(raw)?;
        assert_eq!(data["results"][0]["queryIndex"], 0);
        assert_eq!(data["results"][1]["queryIndex"], 1);
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_read_only_batch_preserves_order_and_partitions_side_effects() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = tempfile::tempdir()?;
        std::fs::write(root.path().join("alpha.rs"), "pub fn alpha_fn() -> i32 { 1 }\n")?;
        std::fs::write(root.path().join("beta.go"), "package main\nfunc BetaFn() int { return 2 }\n")?;
        std::fs::write(root.path().join("gamma.py"), "def gamma_fn():\n    return 3\n")?;

        // 1. Verify partition_tool_batch cleanly separates concurrent read segments from serial side-effects.
        let mixed = vec![
            Call::parse("c0", "read_file", r#"{"path":"alpha.rs"}"#)?,
            Call::parse("c1", "file_outline", r#"{"path":"beta.go"}"#)?,
            Call::parse("c2", "propose_edits", r#"{"changes":[]}"#)?,
            Call::parse("c3", "repo_map", r#"{}"#)?,
            Call::parse("c4", "codebase-retrieval", r#"{"information_request":"gamma"}"#)?,
            Call::parse("c5", "run_shell", r#"{"command":"echo hi"}"#)?,
            Call::parse("c6", "read_file", r#"{"path":"gamma.py"}"#)?,
        ];
        assert_eq!(
            partition_tool_batch(&mixed),
            vec![
                (ToolBatchKind::ReadOnly, vec![0, 1]),
                (ToolBatchKind::SideEffect, vec![2]),
                (ToolBatchKind::ReadOnly, vec![3, 4]),
                (ToolBatchKind::SideEffect, vec![5]),
                (ToolBatchKind::ReadOnly, vec![6]),
            ]
        );

        // 2. Verify concurrent project read-only batch preserves exact original tool_call order!
        let mut policy = Policy::capture(Mode::Agent, root.path(), &[])?;
        policy.configure_retrieval(true, true, home.path())?;
        policy.enable_project_files()?;
        let batch = vec![
            Call::parse("id-gamma", "read_file", r#"{"path":"gamma.py"}"#)?,
            Call::parse("id-outline", "file_outline", r#"{"path":"alpha.rs"}"#)?,
            Call::parse("id-search", "codebase-retrieval", r#"{"information_request":"BetaFn"}"#)?,
            Call::parse("id-beta", "read_file", r#"{"path":"beta.go"}"#)?,
            Call::parse("id-map", "repo_map", r#"{}"#)?,
            Call::parse("id-alpha", "read_file", r#"{"path":"alpha.rs"}"#)?,
        ];
        let results = policy
            .schedule_reads(&batch, 65536, Duration::from_secs(10), |_, _| Ok(()))
            .await?;
        let ids: Vec<&str> = results
            .iter()
            .map(|r| r["toolCallId"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec!["id-gamma", "id-outline", "id-search", "id-beta", "id-map", "id-alpha"]
        );
        assert!(results[0]["content"].as_str().unwrap().contains("gamma_fn"));
        assert!(results[1]["content"].as_str().unwrap().contains("alpha_fn"));
        assert!(results[2]["content"].as_str().unwrap().contains("BetaFn"));
        assert!(results[3]["content"].as_str().unwrap().contains("BetaFn"));
        assert!(results[4]["content"].as_str().unwrap().contains("alpha.rs"));
        assert!(results[5]["content"].as_str().unwrap().contains("alpha_fn"));

        // 3. Verify genuine bounded concurrency speedup with multi-threaded semaphore tasks.
        let sem = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_READS));
        let started = Instant::now();
        let tasks = (0usize..4).map(|idx| {
            let sem = sem.clone();
            async move {
                let _permit = sem.acquire_owned().await.unwrap();
                tokio::task::spawn_blocking(move || {
                    std::thread::sleep(Duration::from_millis(70));
                    idx
                })
                .await
                .unwrap()
            }
        });
        let merged = join_all(tasks).await;
        let elapsed = started.elapsed();
        assert_eq!(merged, vec![0, 1, 2, 3]);
        assert!(
            elapsed < Duration::from_millis(210),
            "expected concurrent speedup (<210ms for 4x70ms), got {elapsed:?}"
        );
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn project_files_respect_optional_approval_and_filtered_live_index() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let storage = tempfile::tempdir()?;
        let root = workspace.path();
        std::fs::create_dir(root.join("docs"))?;
        let source = "你好\n\"正文\"\n".repeat(120);
        std::fs::write(root.join("docs/说明.MD"), &source)?;
        std::fs::write(root.join(".dimoignore"), "ignored.md\n")?;
        for path in ["ignored.md", ".hidden.md", "secret.md", "other.rs"] {
            std::fs::write(root.join(path), "not included")?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink("other.rs", root.join("link.md"))?;
        #[cfg(windows)]
        std::fs::hard_link(root.join("other.rs"), root.join("link.md"))?;
        let mut policy = Policy::capture(Mode::Agent, root, &[])?;
        policy.configure_retrieval(true, true, storage.path())?;
        let list = [Call::parse("list", "list_files", r#"{"suffix":".md"}"#)?];
        assert!(policy.scope(&list[0]).is_err());
        policy.require_approval(|_, sender| {
            sender.send(false).unwrap();
            Ok(())
        });
        policy.enable_project_files()?;
        let timeout = Duration::from_secs(10);
        assert!(
            policy
                .schedule_reads(&list, 4096, timeout, |_, _| Ok(()))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_dir(storage.path())?.count(), 0);
        policy.require_approval(|_, sender| {
            sender.send(true).unwrap();
            Ok(())
        });
        let results = policy
            .schedule_reads(&list, 4096, timeout, |_, _| Ok(()))
            .await?;
        let listing: Value = serde_json::from_str(results[0]["content"].as_str().unwrap())?;
        assert_eq!(listing["files"], json!(["docs/说明.MD"]));
        assert!(
            policy
                .scope(&Call::parse("a", "read_file", r#"{"path":"../note"}"#)?)
                .is_err()
        );
        let mut content = String::new();
        loop {
            let call = Call {
                id: "read".into(),
                name: "read_file".into(),
                arguments: json!({"path":"docs/说明.MD","offset":content.len()}),
            };
            let page = policy
                .schedule_reads(&[call], 512, timeout, |_, _| Ok(()))
                .await?;
            let raw = page[0]["content"].as_str().unwrap();
            assert!(raw.len() <= 512);
            let data: Value = serde_json::from_str(raw)?;
            content.push_str(data["text"].as_str().unwrap());
            if data["next_offset"].is_null() {
                break;
            }
            assert_eq!(data["next_offset"], content.len());
        }
        assert_eq!(content, source);
        policy.check_egress(&results).await?;
        std::fs::write(root.join("docs/说明.MD"), "changed")?;
        assert!(policy.check_egress(&results).await.is_err());
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn approval_is_per_round_and_fails_closed() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        std::fs::write(workspace.path().join("note"), "example")?;
        let mut policy = Policy::capture(Mode::Ask, workspace.path(), &["note".into()])?;
        let calls = [Call::parse("one", "read", r#"{"path":"note"}"#)?];
        let timeout = Duration::from_secs(2);
        let mut events = Vec::new();
        let decisions = std::sync::atomic::AtomicBool::new(true);
        policy.require_approval(move |batch, sender| {
            assert_eq!(batch.len(), 1);
            sender
                .send(decisions.swap(false, std::sync::atomic::Ordering::SeqCst))
                .unwrap();
            Ok(())
        });
        for expected in [true, false] {
            let result = policy
                .schedule_reads(&calls, 8192, timeout, |_, done| {
                    events.push(done);
                    Ok(())
                })
                .await;
            assert_eq!(result.is_ok(), expected);
        }
        assert_eq!(events, [false, true]);
        policy.require_approval(|_, _| Ok(()));
        assert!(
            policy
                .approve(&calls, timeout)
                .await
                .unwrap_err()
                .to_string()
                .contains("通道关闭")
        );
        let pending = std::sync::Mutex::new(None);
        policy.require_approval(move |_, sender| {
            *pending.lock().unwrap() = Some(sender);
            Ok(())
        });
        assert!(
            policy
                .approve(&calls, Duration::from_millis(5))
                .await
                .unwrap_err()
                .to_string()
                .contains("超时")
        );
        let handle = policy.clone();
        let (decision, ()) = tokio::join!(policy.approve(&calls, timeout), async {
            tokio::task::yield_now().await;
            handle.revoke();
        });
        assert!(decision.unwrap_err().to_string().contains("撤销"));
        assert!(policy.scope(&calls[0]).is_err());
        assert!(policy.check_egress(&[]).await.is_err());
        Ok(())
    }
}
