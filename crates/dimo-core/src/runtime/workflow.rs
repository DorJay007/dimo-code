use super::{ConstraintLedger, ExtendedDiagnostic};
use crate::tools::{Call, Policy, shell};
#[cfg(target_os = "macos")]
use anyhow::Context;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::Read,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

pub const PLAN_TOOL_NAME: &str = "update_plan";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPhase {
    #[default]
    Plan,
    Execute,
    Verify,
    Completed,
    Blocked,
}

impl TaskPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Execute => "execute",
            Self::Verify => "verify",
            Self::Completed => "completed",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Blocked,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanStep {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub status: StepStatus,
    #[serde(default)]
    pub files: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPlan {
    #[serde(default)]
    pub steps: Vec<PlanStep>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowSnapshot {
    #[serde(default)]
    pub phase: TaskPhase,
    #[serde(default)]
    pub plan: TaskPlan,
    #[serde(default)]
    pub modified_files: Vec<String>,
    #[serde(default)]
    pub verify_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verify_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verify_summary: Option<String>,
    #[serde(default)]
    pub constraints: ConstraintLedger,
}

impl WorkflowSnapshot {
    pub fn record_modified_files(&mut self, paths: &[String]) {
        for path in paths {
            if !self.modified_files.contains(path) {
                self.modified_files.push(path.clone());
            }
        }
        self.modified_files.sort();
    }

    pub fn completed_steps(&self) -> usize {
        self.plan
            .steps
            .iter()
            .filter(|s| matches!(s.status, StepStatus::Completed | StepStatus::Skipped))
            .count()
    }
}

#[derive(Clone, Debug)]
pub struct VerifyConfig {
    pub command: String,
    pub max_retries: u32,
    pub timeout: Duration,
}

impl VerifyConfig {
    pub fn new(command: impl Into<String>, max_retries: u32, timeout: Duration) -> Self {
        Self {
            command: command.into(),
            max_retries,
            timeout,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyOutcome {
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub raw_bytes: u64,
    pub compressed_bytes: u64,
    pub summary: String,
}

pub(crate) fn schema() -> Value {
    json!({
        "name": PLAN_TOOL_NAME,
        "description": "Update the structured task plan and current workflow phase (plan, execute, verify, completed, blocked). Append-only and cache-safe.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["steps"],
            "properties": {
                "phase": {
                    "type": "string",
                    "enum": ["plan", "execute", "verify", "completed", "blocked"]
                },
                "steps": {
                    "type": "array",
                    "maxItems": 32,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["id", "title", "status"],
                        "properties": {
                            "id": {"type": "string", "minLength": 1, "maxLength": 64},
                            "title": {"type": "string", "minLength": 1, "maxLength": 256},
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "completed", "blocked", "skipped"]
                            },
                            "files": {
                                "type": "array",
                                "items": {"type": "string"},
                                "maxItems": 32
                            }
                        }
                    }
                },
                "constraints": {
                    "type": "array",
                    "maxItems": 16,
                    "description": "Optional active constraints to add or supersede old conflicting constraints.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["id", "text"],
                        "properties": {
                            "id": {"type": "string", "minLength": 1, "maxLength": 64},
                            "text": {"type": "string", "minLength": 1, "maxLength": 240},
                            "supersedes": {"type": "string", "minLength": 1, "maxLength": 64},
                            "reason": {"type": "string", "maxLength": 160}
                        }
                    }
                }
            }
        }
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConstraintUpdateArg {
    id: String,
    text: String,
    supersedes: Option<String>,
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdatePlanArgs {
    phase: Option<TaskPhase>,
    steps: Vec<PlanStep>,
    #[serde(default)]
    constraints: Vec<ConstraintUpdateArg>,
}

pub(crate) fn validate(call: &Call) -> Result<()> {
    let args: UpdatePlanArgs = serde_json::from_value(call.arguments.clone())
        .map_err(|_| anyhow::anyhow!("update_plan 参数无效"))?;
    ensure!(args.steps.len() <= 32, "任务步骤不能超过 32 项");
    for step in &args.steps {
        ensure!(
            !step.id.trim().is_empty()
                && step.id.len() <= 64
                && !step.title.trim().is_empty()
                && step.title.len() <= 256
                && step.files.len() <= 32,
            "任务步骤字段无效"
        );
    }
    Ok(())
}

pub(crate) fn apply_update(policy: &Policy, call: &Call, step_num: u32) -> Result<Value> {
    let args: UpdatePlanArgs = serde_json::from_value(call.arguments.clone())
        .map_err(|_| anyhow::anyhow!("update_plan 参数无效"))?;
    validate(call)?;
    let snapshot = policy.update_workflow(|wf| {
        wf.plan.steps = args.steps;
        if let Some(phase) = args.phase {
            wf.phase = phase;
        } else if wf.phase == TaskPhase::Plan && !wf.plan.steps.is_empty() {
            wf.phase = TaskPhase::Execute;
        }
        for c in &args.constraints {
            wf.constraints.add_or_update(
                c.id.clone(),
                c.text.clone(),
                c.supersedes.as_deref(),
                c.reason.as_deref(),
                step_num,
            );
        }
    })?;
    for c in &args.constraints {
        policy.update_constraint(
            &c.id,
            &c.text,
            c.supersedes.as_deref(),
            c.reason.as_deref(),
            step_num,
        );
    }
    policy.diagnose(ExtendedDiagnostic::WorkflowPhase {
        step: step_num,
        phase: snapshot.phase,
        steps_total: snapshot.plan.steps.len(),
        steps_completed: snapshot.completed_steps(),
        verify_attempts: snapshot.verify_attempts,
    });
    let content = json!({
        "updated": true,
        "phase": snapshot.phase,
        "totalSteps": snapshot.plan.steps.len(),
        "completedSteps": snapshot.completed_steps(),
        "modifiedFiles": snapshot.modified_files,
    })
    .to_string();
    let scope = policy.scope(call)?;
    Ok(json!({
        "role": "tool",
        "toolCallId": call.id,
        "toolName": call.name,
        "content": content,
        "isError": false,
        "snapshotScope": scope
    }))
}

/// Run the configured verification command with timeout protection and RTK compression.
/// Strictly gated by `policy.can_run_verify_command()` (Agent mode + Shell enabled + active).
pub(crate) async fn run_verify_command(
    policy: &Policy,
    cfg: &VerifyConfig,
) -> Result<VerifyOutcome> {
    ensure!(
        policy.can_run_verify_command(),
        "当前权限模式不允许执行验证命令"
    );
    let root = policy.root_path().canonicalize()?;
    let cmd = cfg.command.clone();
    let timeout = cfg.timeout;
    let revoked = policy.revoked_receiver();
    tokio::task::spawn_blocking(move || -> Result<VerifyOutcome> {
        let temp = tempfile::NamedTempFile::new()?;
        let output_file = temp.reopen()?;
        let mut process = Command::new("/bin/sh");
        crate::process_group::configure_process_group(&mut process);
        process
            .current_dir(&root)
            .env("LANG", "en_US.UTF-8")
            .stdin(Stdio::null())
            .stdout(output_file.try_clone()?)
            .stderr(output_file);
        #[cfg(target_os = "macos")]
        process
            .args(["-c", r#"exec "$@""#, "dimo-verify"])
            .args(["/usr/bin/sandbox-exec", "-D"])
            .arg(format!(
                "ROOT={}",
                root.to_str().context("non UTF8 root")?
            ))
            .args([
                "-p",
                r#"(version 1)(allow default)(deny file-write*)(allow file-write* (subpath (param "ROOT")) (subpath "/private/tmp") (subpath "/private/var/folders") (literal "/dev/null"))"#,
            ])
            .args(["/bin/sh", "-c", &cmd]);
        #[cfg(not(target_os = "macos"))]
        process.args(["-c", &cmd]);

        let mut child = process.spawn()?;
        let pgid = child.id();
        let started = Instant::now();
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    crate::process_group::reap_lingering_process_group(
                        pgid,
                        Duration::from_millis(50),
                    );
                    break status;
                }
                Ok(None) => {}
                Err(err) => {
                    let _ = crate::process_group::terminate_child_process_group(
                        &mut child,
                        crate::process_group::DEFAULT_GRACE_PERIOD,
                    );
                    return Err(err.into());
                }
            }
            if *revoked.borrow() {
                let _ = crate::process_group::terminate_child_process_group(
                    &mut child,
                    crate::process_group::DEFAULT_GRACE_PERIOD,
                );
                anyhow::bail!("验证命令已取消");
            }
            if started.elapsed() >= timeout {
                timed_out = true;
                let terminated = crate::process_group::terminate_child_process_group(
                    &mut child,
                    crate::process_group::DEFAULT_GRACE_PERIOD,
                );
                break match terminated {
                    Some(status) => status,
                    None => child.wait()?,
                };
            }
            std::thread::sleep(Duration::from_millis(10));
        };

        let mut raw = Vec::new();
        let file = File::open(temp.path())?;
        let raw_bytes = file.metadata()?.len();
        file.take(512 * 1024).read_to_end(&mut raw)?;
        let mut compressed = shell::compress(&cmd, &String::from_utf8_lossy(&raw));
        if compressed.len() > 4000 {
            compressed = format!(
                "{}\n…\n{}",
                &compressed[..compressed.floor_char_boundary(1800)],
                &compressed[compressed.ceil_char_boundary(compressed.len() - 2000)..]
            );
        }
        let compressed_bytes = compressed.len() as u64;
        let passed = !timed_out && status.success();
        Ok(VerifyOutcome {
            passed,
            exit_code: status.code(),
            timed_out,
            raw_bytes,
            compressed_bytes,
            summary: compressed,
        })
    })
    .await?
}
