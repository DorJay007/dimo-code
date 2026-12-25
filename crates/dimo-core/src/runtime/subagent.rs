use super::{
    Event, ExtendedDiagnostic, ModelRole, TextProvider, Turn, Usage, run_active,
};
use crate::tools::{Call, Policy};
use anyhow::{Context, Result, ensure};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub const SUBAGENT_TOOL_NAME: &str = "delegate_explore";
pub const MAX_SUBAGENT_DEPTH: u8 = 1;

const SUBAGENT_SYSTEM_PROMPT: &str = "You are a read-only exploration subagent for Dimo Code. Inspect the codebase using only the available read-only tools. You cannot edit files, run shell commands, or spawn subagents. When finished, reply ONLY with a compact JSON object having keys: summary (string), key_files (array of strings), symbols (array of strings), open_questions (array of strings). Keep output concise and factual.";

#[derive(Clone, Debug)]
pub struct SubagentConfig {
    pub enabled: bool,
    pub max_parallel: usize,
    pub default_max_turns: u32,
    pub timeout: Duration,
}

impl Default for SubagentConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_parallel: 4,
            default_max_turns: 6,
            timeout: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SubagentArgs {
    pub task: String,
    #[serde(default)]
    pub focus_paths: Vec<String>,
    pub max_turns: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentReport {
    pub status: String,
    pub model: String,
    pub summary: String,
    pub key_files: Vec<String>,
    pub symbols: Vec<String>,
    pub open_questions: Vec<String>,
    pub usage: Usage,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub(crate) fn schema() -> Value {
    json!({
        "name": SUBAGENT_TOOL_NAME,
        "description": "Spawn an isolated read-only subagent to explore modules, files, or symbols and return a compact structured summary (summary, key_files, symbols, open_questions). You may call this tool multiple times in the same turn to explore independent modules in parallel. Subagents cannot edit files, execute shell commands, or spawn nested subagents.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["task"],
            "properties": {
                "task": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 4096,
                    "description": "Focused read-only research/exploration question."
                },
                "focus_paths": {
                    "type": "array",
                    "items": {"type": "string"},
                    "maxItems": 16,
                    "description": "Optional list of relevant relative file/directory paths."
                },
                "max_turns": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 12,
                    "description": "Optional max model turns for this subagent (default 6)."
                }
            }
        }
    })
}

pub(crate) fn validate(call: &Call) -> Result<SubagentArgs> {
    let args: SubagentArgs = serde_json::from_value(call.arguments.clone())
        .map_err(|_| anyhow::anyhow!("delegate_explore 参数无效"))?;
    ensure!(
        !args.task.trim().is_empty() && args.task.len() <= 4096,
        "delegate_explore 需要非空 task（<= 4096 字节）"
    );
    ensure!(
        args.focus_paths.len() <= 16
            && args
                .focus_paths
                .iter()
                .all(|p| !p.trim().is_empty() && !p.chars().any(char::is_control)),
        "focus_paths 参数无效"
    );
    ensure!(
        args.max_turns.is_none_or(|n| (1..=12).contains(&n)),
        "subagent max_turns 应为 1–12"
    );
    Ok(args)
}

fn parse_structured_report(
    raw_text: &str,
    model: &str,
    usage: Usage,
    focus_paths: &[String],
) -> SubagentReport {
    let trimmed = raw_text.trim();
    let json_candidate = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|rest| rest.trim().strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);

    if let Ok(parsed) = serde_json::from_str::<Value>(json_candidate)
        && parsed.is_object()
    {
        let str_list = |key: &str| -> Vec<String> {
            parsed[key]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .take(24)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        let summary = parsed["summary"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| raw_text.chars().take(1200).collect());
        return SubagentReport {
            status: "completed".into(),
            model: model.to_owned(),
            summary,
            key_files: str_list("key_files"),
            symbols: str_list("symbols"),
            open_questions: str_list("open_questions"),
            usage,
            error: None,
        };
    }

    SubagentReport {
        status: "completed".into(),
        model: model.to_owned(),
        summary: raw_text.chars().take(1600).collect(),
        key_files: focus_paths.to_vec(),
        symbols: Vec::new(),
        open_questions: Vec::new(),
        usage,
        error: None,
    }
}

async fn run_one(
    provider: &impl TextProvider,
    parent_turn: &Turn<'_>,
    parent_policy: &Policy,
    call: &Call,
    step: u32,
) -> Result<(Value, Usage)> {
    let args = validate(call)?;
    let cfg = parent_policy
        .subagent_config()
        .context("子代理未启用")?
        .clone();
    ensure!(
        parent_policy.subagent_depth() < MAX_SUBAGENT_DEPTH,
        "禁止子代理递归派生（max_depth=1）"
    );

    let sub_policy = parent_policy.subagent_readonly()?;
    let resolved_model = parent_policy
        .resolve_model(ModelRole::Subagent, parent_turn.model)
        .unwrap_or_else(|| provider.subagent_model(parent_turn).to_owned());
    let max_turns = args.max_turns.unwrap_or(cfg.default_max_turns).clamp(1, 12);
    let sub_timeout = cfg.timeout.min(parent_turn.timeout);

    parent_policy.diagnose(ExtendedDiagnostic::SubagentStart {
        step,
        call_id: call.id.clone(),
        model: resolved_model.clone(),
        task_preview: args.task.chars().take(120).collect(),
    });

    let mut prompt = format!("Task: {}", args.task.trim());
    if !args.focus_paths.is_empty() {
        prompt.push_str(&format!("\nFocus paths: {}", args.focus_paths.join(", ")));
    }
    let messages = vec![json!({"role": "user", "content": prompt})];
    let sub_turn = Turn {
        budget: Default::default(),
        context_window: parent_turn.context_window,
        policy: &sub_policy,
        max_turns,
        model: &resolved_model,
        system: SUBAGENT_SYSTEM_PROMPT,
        thinking: "off",
        messages: &messages,
        timeout: sub_timeout,
    };

    let started = Instant::now();
    let mut sub_usage = Usage::default();
    let run_result = tokio::time::timeout(
        sub_timeout,
        Box::pin(run_active(provider, sub_turn, |event| {
            if let Event::Usage(u) = event {
                sub_usage = u;
            }
            Ok(())
        })),
    )
    .await;

    parent_policy.record_role_usage(ModelRole::Subagent, sub_usage);

    let (report, is_error) = match run_result {
        Ok(Ok(final_msgs)) => {
            let text = final_msgs
                .last()
                .and_then(|m| m["content"].as_str())
                .unwrap_or_default();
            (
                parse_structured_report(text, &resolved_model, sub_usage, &args.focus_paths),
                false,
            )
        }
        Ok(Err(error)) => {
            let reason = error.to_string();
            let status = if reason.contains("未授权")
                || reason.contains("编辑")
                || reason.contains("递归")
                || reason.contains("Shell")
            {
                "denied"
            } else {
                "failed"
            };
            (
                SubagentReport {
                    status: status.into(),
                    model: resolved_model.clone(),
                    summary: String::new(),
                    key_files: Vec::new(),
                    symbols: Vec::new(),
                    open_questions: Vec::new(),
                    usage: sub_usage,
                    error: Some(reason),
                },
                true,
            )
        }
        Err(_) => (
            SubagentReport {
                status: "timeout".into(),
                model: resolved_model.clone(),
                summary: String::new(),
                key_files: Vec::new(),
                symbols: Vec::new(),
                open_questions: Vec::new(),
                usage: sub_usage,
                error: Some(format!(
                    "subagent timed out after {}ms",
                    sub_timeout.as_millis()
                )),
            },
            true,
        ),
    };

    parent_policy.diagnose(ExtendedDiagnostic::SubagentEnd {
        step,
        call_id: call.id.clone(),
        model: resolved_model,
        status: report.status.clone(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        usage: sub_usage,
    });

    let scope = parent_policy.scope(call)?;
    let msg = json!({
        "role": "tool",
        "toolCallId": call.id,
        "toolName": call.name,
        "content": serde_json::to_string(&report)?,
        "isError": is_error,
        "snapshotScope": scope
    });
    Ok((msg, sub_usage))
}

/// Execute a batch of read-only `delegate_explore` subagent calls concurrently
/// (bounded by `max_parallel`) and return tool results in **exact original call order**.
pub(crate) async fn run_batch(
    provider: &impl TextProvider,
    parent_turn: &Turn<'_>,
    parent_policy: &Policy,
    calls: &[Call],
    step: u32,
) -> Result<(Vec<Value>, Usage)> {
    ensure!(
        parent_policy.subagents_enabled(),
        "未授权子代理或超出最大嵌套深度"
    );
    let max_parallel = parent_policy
        .subagent_config()
        .map(|cfg| cfg.max_parallel.clamp(1, 8))
        .unwrap_or(4);
    let sem = Arc::new(tokio::sync::Semaphore::new(max_parallel));
    let futs = calls.iter().map(|call| {
        let sem = sem.clone();
        async move {
            let _permit = sem
                .acquire_owned()
                .await
                .map_err(|_| anyhow::anyhow!("子代理并发信号量已关闭"))?;
            run_one(provider, parent_turn, parent_policy, call, step).await
        }
    });
    let completed = join_all(futs).await;
    let mut results = Vec::with_capacity(calls.len());
    let mut batch_usage = Usage::default();
    for item in completed {
        let (msg, u) = item?;
        batch_usage.accumulate(u);
        results.push(msg);
    }
    Ok((results, batch_usage))
}
