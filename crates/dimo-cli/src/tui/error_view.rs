use super::{clean, theme::Theme};
use dimo_core::{
    config::Protocol,
    runtime::{FailedDraft, RequestError},
};
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use dimo_core::transaction::{EditValidationFailure, TransactionFailure};
use ratatui::style::{Color, Modifier, Style};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ErrorCategory {
    Auth,
    Config,
    Network,
    Timeout,
    RateLimit,
    Upstream,
    ContextLimit,
    Protocol,
    Policy,
    Interrupted,
    Transaction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ErrorSeverity {
    Error,
    Warn,
}

pub(super) struct ErrorContext<'a> {
    pub provider_id: &'a str,
    pub protocol: Protocol,
    pub model: &'a str,
    pub elapsed: Duration,
    pub had_partial_output: bool,
    pub last_request_error: Option<&'a RequestError>,
    pub transaction_state: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub(super) struct ErrorReport {
    pub category: ErrorCategory,
    pub severity: ErrorSeverity,
    pub title: String,
    pub badge: String,
    pub summary: String,
    pub suggestions: Vec<String>,
    pub diagnostic_line: String,
    pub diagnostic_detail: String,
    pub retryable: bool,
    pub had_partial_output: bool,
}

impl ErrorReport {
    /// Builds a structured error report by inspecting `dimo-core`'s typed diagnostics
    /// (`EditValidationFailure`, `TransactionFailure`, `RequestError`, `FailedDraft`)
    /// along the error chain before falling back to message classification.
    pub(super) fn from_anyhow(error: &anyhow::Error, ctx: &ErrorContext<'_>) -> Self {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if let Some(edit_err) = error.downcast_ref::<EditValidationFailure>() {
            return Self::from_edit_validation_failure(edit_err, error);
        }

        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if let Some(txn_err) = error.downcast_ref::<TransactionFailure>() {
            return Self::from_transaction_failure(txn_err, error);
        }

        let chain_preview = clean(&format_cause_chain(error));
        let is_local_edit_failure = is_edit_or_txn_message(&chain_preview);

        let draft = error.downcast_ref::<FailedDraft>();
        let req_err = error.downcast_ref::<RequestError>().or(if is_local_edit_failure {
            None
        } else {
            ctx.last_request_error
        });

        let had_partial = ctx.had_partial_output
            || draft.is_some_and(|d| !d.partial_text.is_empty())
            || req_err.is_some_and(|r| r.partial);
        let txn_state = draft
            .map(|d| d.transaction_state)
            .or(ctx.transaction_state)
            .unwrap_or("notApplied");

        if let Some(req) = req_err {
            return Self::from_request_error(req, ctx, had_partial, txn_state);
        }

        Self::from_message(error, ctx, had_partial, txn_state)
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub(super) fn from_edit_validation_failure(
        failure: &EditValidationFailure,
        error: &anyhow::Error,
    ) -> Self {
        let path = clean(&failure.path);
        let reason = clean(&failure.reason);
        let suggestion = clean(failure.suggestion);
        let raw_chain = clean(&format_cause_chain(error));
        let diagnostic_line = format!("edit_validation · path={path} · reason={reason}");
        let diagnostic_detail = format!(
            "目标路径：{path}\n失败原因：{reason}\n修复建议：{suggestion}\n磁盘状态：未修改（notApplied）\n\n完整错误链：\n{raw_chain}"
        );
        Self {
            category: ErrorCategory::Transaction,
            severity: ErrorSeverity::Warn,
            title: format!("编辑校验未通过 ({path})"),
            badge: "编辑提案未应用 · 磁盘未修改".to_owned(),
            summary: format!("编辑 {path} 失败：{reason}"),
            suggestions: vec![
                suggestion,
                "按 Ctrl+R 重试，或让模型先 read_file 核对最新内容后再生成替换".to_owned(),
            ],
            diagnostic_line,
            diagnostic_detail,
            retryable: true,
            had_partial_output: false,
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub(super) fn from_transaction_failure(
        failure: &TransactionFailure,
        error: &anyhow::Error,
    ) -> Self {
        let raw = clean(&format_cause_chain(error));
        let msg = clean(&failure.message);
        let detail_msg = if msg.is_empty() { raw.clone() } else { msg.clone() };
        let (title, badge, summary, suggestions) = match failure.state {
            None => (
                format!("本地文件事务状态未知 ({})", failure.id),
                "需人工核对 · 切勿视为已回滚".to_owned(),
                format!("事务提交过程中断且日志状态无法确认：{detail_msg}。切勿假定已自动回滚。"),
                vec![
                    "立即运行 /txn list 核对磁盘上的事务记录与文件状态".to_owned(),
                    format!("如存在未完成事务，运行 /txn recover {} 恢复", failure.id),
                ],
            ),
            Some(state) if failure.recovery_required => (
                format!("本地文件事务中断 ({state:?})"),
                "需恢复 · 事务未完成".to_owned(),
                format!("事务 {} 处于 {state:?} 中间态：{detail_msg}", failure.id),
                vec![
                    format!("运行 /txn recover {} 完成或回滚该事务", failure.id),
                    "运行 /txn list 查看所有本地事务记录".to_owned(),
                ],
            ),
            Some(state) => (
                format!("本地文件事务未应用 ({state:?})"),
                "冲突拦截 · 文件未修改".to_owned(),
                format!("事务 {} 未能提交（{state:?}）：{detail_msg}", failure.id),
                vec![
                    "重新读取最新文件后再次提议修改".to_owned(),
                    "运行 /txn list 查看最近事务状态".to_owned(),
                ],
            ),
        };
        let state_label = failure
            .state
            .map_or_else(|| "Unknown(无法确认)".to_owned(), |s| format!("{s:?}"));
        let diagnostic_line = format!(
            "txn={} · state={} · recoveryRequired={}",
            failure.id, state_label, failure.recovery_required
        );
        let diagnostic_detail = format!(
            "事务 ID：{}\n日志状态：{}\n需要恢复：{}\n失败消息：{detail_msg}\n\n完整错误链：\n{raw}",
            failure.id, state_label, failure.recovery_required
        );
        Self {
            category: ErrorCategory::Transaction,
            severity: if failure.state.is_none() || failure.recovery_required {
                ErrorSeverity::Error
            } else {
                ErrorSeverity::Warn
            },
            title,
            badge,
            summary,
            suggestions,
            diagnostic_line,
            diagnostic_detail,
            retryable: false,
            had_partial_output: false,
        }
    }

    fn from_request_error(
        req: &RequestError,
        ctx: &ErrorContext<'_>,
        had_partial: bool,
        txn_state: &str,
    ) -> Self {
        let proto = protocol_name(ctx.protocol);
        let safe_detail = clean(&req.safe_detail);
        let elapsed_s = format!("{:.1}s", req.elapsed_ms as f32 / 1000.0);
        let save_note = if txn_state == "pendingReview" {
            "本轮未保存 · 提案待审阅"
        } else {
            "本轮未保存 · 磁盘未修改"
        };

        let (category, severity, title, badge, suggestions) = match (req.stage, req.code, req.status) {
            (_, _, Some(401 | 403)) | ("build", "missing_credentials" | "auth", _) => (
                ErrorCategory::Auth,
                ErrorSeverity::Error,
                format!(
                    "供应商认证失败{}",
                    req.status.map(|s| format!(" (HTTP {s})")).unwrap_or_default()
                ),
                format!("认证错误 · {save_note}"),
                vec![
                    "在终端运行 dimo-code doctor 检查 API Key 与供应商配置".to_owned(),
                    "输入 /status 核对当前供应商、协议与模型名称".to_owned(),
                ],
            ),
            (_, _, Some(429)) | (_, "rate_limited", _) => (
                ErrorCategory::RateLimit,
                ErrorSeverity::Warn,
                "上游服务限流 (HTTP 429)".to_owned(),
                "服务繁忙 · 可重试".to_owned(),
                vec![
                    "等待数秒后按 Ctrl+R 重试上一条提问".to_owned(),
                    "若频繁限流，可切换备用供应商或模型".to_owned(),
                ],
            ),
            (_, _, Some(413)) | (_, "context_length_exceeded" | "context_rejected", _) => (
                ErrorCategory::ContextLimit,
                ErrorSeverity::Warn,
                "超出模型上下文窗口".to_owned(),
                format!("上下文超限 · {save_note}"),
                vec![
                    "输入 /new 开启新会话，或缩小大文件读取范围".to_owned(),
                    "输入 /status 查看字节预算与窗口配置".to_owned(),
                ],
            ),
            (_, _, Some(s)) if s >= 500 => (
                ErrorCategory::Upstream,
                ErrorSeverity::Warn,
                format!("上游服务暂时不可用 (HTTP {s})"),
                "上游异常 · 可重试".to_owned(),
                vec![
                    "按 Ctrl+R 直接重试上一条提问".to_owned(),
                    "持续失败时可凭诊断中的 requestId 向供应商/中转排查".to_owned(),
                ],
            ),
            ("authorization", "toolScopeMismatch", _) => (
                ErrorCategory::Policy,
                ErrorSeverity::Warn,
                format!("会话工具授权范围不匹配 [{}:{}]", req.stage, req.code),
                format!("授权作用域不匹配 · {save_note}"),
                vec![
                    "输入 /status 检查当前模式、项目检索、Shell 工具或 --allow-read 授权范围"
                        .to_owned(),
                    "若处于受限 --allow-read 模式，请使用相同的授权文件集；或输入 /new 开启新会话"
                        .to_owned(),
                ],
            ),
            ("authorization", _, _) => (
                ErrorCategory::Policy,
                ErrorSeverity::Warn,
                "发送前授权或版本复核未通过".to_owned(),
                format!("安全拦截 · {save_note}"),
                vec![
                    "输入 /status 检查授权范围；若文件已更新请 /new 或重新读取".to_owned(),
                ],
            ),
            (_, code, _) if code.contains("timeout") => (
                ErrorCategory::Timeout,
                ErrorSeverity::Error,
                format!("请求超时 [{}:{}]（{elapsed_s}）", req.stage, req.code),
                "网络超时 · 可重试".to_owned(),
                vec![
                    "按 Ctrl+R 重试，或在配置中调大 timeoutMs / streamIdleMs".to_owned(),
                    "检查本机代理、VPN 或中转链路延迟".to_owned(),
                ],
            ),
            ("connect" | "send", _, _) => (
                ErrorCategory::Network,
                ErrorSeverity::Error,
                format!("连接供应商失败 [{}:{}]", req.stage, req.code),
                format!("网络异常 · {}", if req.retryable { "可重试" } else { save_note }),
                vec![
                    "检查网络/代理连通性及供应商 Base URL 是否可达".to_owned(),
                    "输入 /status 核对配置，或按 Ctrl+R 重新发送".to_owned(),
                ],
            ),
            ("sse", _, _) => (
                if had_partial {
                    ErrorCategory::Interrupted
                } else {
                    ErrorCategory::Protocol
                },
                ErrorSeverity::Warn,
                if had_partial {
                    format!("流式输出意外中断 [sse:{}]", req.code)
                } else {
                    format!("上游响应流异常 [sse:{}]", req.code)
                },
                "回答不完整 · 可重试".to_owned(),
                vec![
                    "按 Ctrl+R 重新生成本轮回答".to_owned(),
                    "若中转不兼容 prompt_cache，可在配置中设 \"promptCache\": false".to_owned(),
                ],
            ),
            ("build", _, _) if is_tool_scope_or_policy_message(&safe_detail) => (
                ErrorCategory::Policy,
                ErrorSeverity::Warn,
                format!("会话工具授权范围不匹配 [{}:{}]", req.stage, req.code),
                format!("授权作用域不匹配 · {save_note}"),
                vec![
                    "输入 /status 检查当前模式、项目检索、Shell 工具或 --allow-read 授权范围"
                        .to_owned(),
                    "若处于受限 --allow-read 模式，请使用相同的授权文件集；或输入 /new 开启新会话"
                        .to_owned(),
                ],
            ),
            ("build", _, _)
                if safe_detail.contains("超出上下文") || safe_detail.contains("过长的上下文") =>
            {
                (
                    ErrorCategory::ContextLimit,
                    ErrorSeverity::Warn,
                    "超出模型上下文窗口".to_owned(),
                    format!("上下文超限 · {save_note}"),
                    vec![
                        "输入 /new 开启新会话，或缩小大文件读取范围".to_owned(),
                        "输入 /status 查看字节预算与窗口配置".to_owned(),
                    ],
                )
            }
            ("build", _, _) => (
                ErrorCategory::Config,
                ErrorSeverity::Error,
                format!("请求构建失败 [build:{}]", req.code),
                format!("配置错误 · {save_note}"),
                vec![
                    "输入 /status 核对当前供应商、协议、Base URL 与模型名".to_owned(),
                    "在终端运行 dimo-code doctor 排查配置".to_owned(),
                ],
            ),
            _ => (
                ErrorCategory::Upstream,
                ErrorSeverity::Error,
                format!("请求失败 [{}:{}]", req.stage, req.code),
                format!("执行失败 · {save_note}"),
                vec![
                    "按 Ctrl+R 重试，或按 ↑ 找回上条提问修改后发送".to_owned(),
                    "点击下方 ▸ 诊断详情查看阶段、原因链与 requestId".to_owned(),
                ],
            ),
        };

        let mut summary = safe_detail.clone();
        if !req.causes.is_empty() {
            summary.push_str(&format!("（原因链：{}）", req.causes.join(" → ")));
        }

        let mut diag_parts = vec![
            format!("{}:{}", req.stage, req.code),
            format!("provider={}", ctx.provider_id),
            format!("model={}", ctx.model),
            format!("{} B", req.request_bytes),
            format!("{} ms", req.elapsed_ms),
            format!("轮{}/试{}", req.step, req.attempt),
        ];
        if let Some(st) = req.status {
            diag_parts.push(format!("HTTP {st}"));
        }
        if let Some(id) = &req.request_id {
            diag_parts.push(format!("reqId={id}"));
        }
        let diagnostic_line = diag_parts.join(" · ");

        let diagnostic_detail = format!(
            "阶段/分类：{}:{}\n供应商：{} ({proto})\n模型：{}\nHTTP 状态：{}\nRequest ID：{}\n请求载荷：{} 字节\n耗时：{} ms（第 {} 轮 / 第 {} 次尝试）\n可重试：{}\n事务状态：{txn_state}\n部分输出：{}\n原因链：{}\n\n安全详情：\n{safe_detail}",
            req.stage,
            req.code,
            ctx.provider_id,
            ctx.model,
            req.status.map_or_else(|| "无".to_owned(), |s| s.to_string()),
            req.request_id.as_deref().unwrap_or("无"),
            req.request_bytes,
            req.elapsed_ms,
            req.step,
            req.attempt,
            if req.retryable { "是" } else { "否" },
            if had_partial { "是（未写入会话）" } else { "否" },
            if req.causes.is_empty() {
                "无".to_owned()
            } else {
                req.causes.join(" -> ")
            }
        );

        Self {
            category,
            severity,
            title,
            badge,
            summary,
            suggestions,
            diagnostic_line,
            diagnostic_detail,
            retryable: req.retryable,
            had_partial_output: had_partial,
        }
    }

    fn from_message(
        error: &anyhow::Error,
        ctx: &ErrorContext<'_>,
        had_partial: bool,
        txn_state: &str,
    ) -> Self {
        let raw = clean(&error.to_string());
        let chain = clean(&format_cause_chain(error));
        let lower = chain.to_ascii_lowercase();
        let proto = protocol_name(ctx.protocol);
        let elapsed_s = format!("{:.1}s", ctx.elapsed.as_secs_f32());

        let is_edit_or_txn_error = is_edit_or_txn_message(&chain) || is_edit_or_txn_message(&raw);
        let is_stream_break = lower.contains("stream")
            || lower.contains("sse")
            || lower.contains("eof")
            || lower.contains("broken")
            || lower.contains("reset")
            || lower.contains("closed")
            || chain.contains("中断")
            || chain.contains("断开")
            || chain.contains("流");

        let (category, severity, title, badge, summary, suggestions, retryable) =
            if is_edit_or_txn_error {
                (
                    ErrorCategory::Transaction,
                    ErrorSeverity::Warn,
                    "文件编辑未应用".to_owned(),
                    "编辑提案失败 · 磁盘未修改".to_owned(),
                    chain.clone(),
                    vec![
                        "按 Ctrl+R 重试，或提示模型先重新读取目标文件再精确替换".to_owned(),
                        "点击下方 ▸ 诊断详情查看完整底层错误原因链".to_owned(),
                    ],
                    true,
                )
            } else if raw.contains("DIMO_CODE_API_KEY")
                || raw.contains("HTTP 401")
                || raw.contains("HTTP 403")
                || lower.contains("unauthorized")
                || lower.contains("forbidden")
            {
                (
                    ErrorCategory::Auth,
                    ErrorSeverity::Error,
                    "供应商认证失败".to_owned(),
                    "认证错误 · 本轮未保存".to_owned(),
                    format!("当前供应商 `{}` 凭据缺失、失效或无权限（{chain}）。", ctx.provider_id),
                    vec![
                        "运行 dimo-code doctor 检查 API Key 与供应商配置".to_owned(),
                        "输入 /status 核对当前供应商与模型名称".to_owned(),
                    ],
                    false,
                )
            } else if raw.contains("HTTP 429") || lower.contains("rate limit") {
                (
                    ErrorCategory::RateLimit,
                    ErrorSeverity::Warn,
                    "上游服务限流 (HTTP 429)".to_owned(),
                    "服务繁忙 · 可重试".to_owned(),
                    "供应商请求配额或并发速率已达上限，请稍后重试。".to_owned(),
                    vec![
                        "等待数秒后按 Ctrl+R 重试上一条提问".to_owned(),
                        "若频繁限流，可在配置中切换备用供应商或模型".to_owned(),
                    ],
                    true,
                )
            } else if raw.contains("过长的上下文") || raw.contains("413") {
                (
                    ErrorCategory::ContextLimit,
                    ErrorSeverity::Warn,
                    "超出模型上下文窗口".to_owned(),
                    "上下文超限 · 本轮未保存".to_owned(),
                    chain.clone(),
                    vec![
                        "输入 /new 开启新会话，或精简当前提问/大文件读取范围".to_owned(),
                        "输入 /status 检查上下文窗口配置".to_owned(),
                    ],
                    false,
                )
            } else if raw.contains("超时") || lower.contains("timeout") {
                (
                    ErrorCategory::Timeout,
                    ErrorSeverity::Error,
                    format!("请求超时（已等待 {elapsed_s}）"),
                    "网络超时 · 可重试".to_owned(),
                    format!("供应商 `{}` 在限定时间内未完成响应（{chain}）。", ctx.provider_id),
                    vec![
                        "按 Ctrl+R 重试，或在配置中调大 timeoutMs".to_owned(),
                        "检查本机代理、VPN 或中转网络延迟".to_owned(),
                    ],
                    true,
                )
            } else if raw.contains("请求失败") || raw.contains("HTTP 初始化失败") {
                (
                    ErrorCategory::Network,
                    ErrorSeverity::Error,
                    "连接供应商失败".to_owned(),
                    "网络异常 · 本轮未保存".to_owned(),
                    format!(
                        "无法与供应商 `{}` 建立连接或网络中断（已耗时 {elapsed_s}）：{chain}",
                        ctx.provider_id
                    ),
                    vec![
                        "检查网络/代理连通性及供应商 Base URL 是否可达".to_owned(),
                        "输入 /status 核对配置，或按 Ctrl+R 重新发送".to_owned(),
                    ],
                    true,
                )
            } else if raw.contains("授权")
                || raw.contains("审批")
                || raw.contains("只读")
                || raw.contains("工具")
                || raw.contains("轮数")
            {
                (
                    ErrorCategory::Policy,
                    ErrorSeverity::Warn,
                    "操作被策略或授权拦截".to_owned(),
                    "安全拦截 · 本轮未保存".to_owned(),
                    chain.clone(),
                    vec![
                        "输入 /status 检查当前模式、授权文件与项目工具开关".to_owned(),
                        "文件变化导致旧快照失效时，可用 /new 开启新会话".to_owned(),
                    ],
                    false,
                )
            } else if had_partial && is_stream_break {
                (
                    ErrorCategory::Interrupted,
                    ErrorSeverity::Warn,
                    "流式输出意外中断".to_owned(),
                    "回答不完整 · 本轮未保存".to_owned(),
                    chain.clone(),
                    vec![
                        "按 Ctrl+R 重试，或按 ↑ 找回上条提问修改后发送".to_owned(),
                        "输入 /status 查看配置状态，或在终端运行 dimo-code doctor".to_owned(),
                    ],
                    true,
                )
            } else {
                (
                    ErrorCategory::Upstream,
                    ErrorSeverity::Error,
                    "执行失败".to_owned(),
                    "执行失败 · 本轮未保存".to_owned(),
                    chain.clone(),
                    vec![
                        "按 Ctrl+R 重试，或按 ↑ 找回上条提问修改后发送".to_owned(),
                        "点击下方 ▸ 诊断详情查看完整底层原因链".to_owned(),
                    ],
                    true,
                )
            };

        let diagnostic_line = format!(
            "provider={} · protocol={} · model={} · elapsed={elapsed_s} · txn={txn_state}",
            ctx.provider_id, proto, ctx.model
        );
        let diagnostic_detail = format!(
            "错误类别：{:?}\n供应商：{}\n协议：{proto}\n模型：{}\n耗时：{elapsed_s}\n事务状态：{txn_state}\n部分输出：{}\n\n原始错误（已脱敏）：\n{chain}",
            category,
            ctx.provider_id,
            ctx.model,
            if had_partial { "是（未保存）" } else { "否" }
        );

        Self {
            category,
            severity,
            title,
            badge,
            summary,
            suggestions,
            diagnostic_line,
            diagnostic_detail,
            retryable,
            had_partial_output: had_partial,
        }
    }

    pub(super) fn accent_color(&self, theme: &Theme) -> Color {
        match self.severity {
            ErrorSeverity::Error => theme.error,
            ErrorSeverity::Warn => theme.warn,
        }
    }

    pub(super) fn icon(&self) -> &'static str {
        match self.category {
            ErrorCategory::Interrupted => "┄",
            _ => match self.severity {
                ErrorSeverity::Error => "✗",
                ErrorSeverity::Warn => "⚠",
            },
        }
    }

    pub(super) fn badge_style(&self, theme: &Theme) -> Style {
        theme
            .fg(self.accent_color(theme))
            .add_modifier(Modifier::BOLD)
    }
}

fn is_tool_scope_or_policy_message(text: &str) -> bool {
    text.contains("历史工具需重新授权")
        || text.contains("工具历史需重新授权")
        || text.contains("相同文件集和内容版本")
        || text.contains("未授权的工具")
        || text.contains("文件未授权")
        || text.contains("项目未授权")
        || text.contains("本次授权已撤销")
        || text.contains("未开启 Shell 会话")
        || text.contains("未开启历史切片")
        || text.contains("只允许工作区相对路径")
        || text.contains("项目索引范围或内容已变化")
        || text.contains("授权文件已变化")
}

fn is_edit_or_txn_message(text: &str) -> bool {
    if is_tool_scope_or_policy_message(text) {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    text.contains("编辑")
        || text.contains("提案")
        || text.contains("事务")
        || text.contains("内容版本")
        || text.contains("未找到")
        || text.contains("多处匹配")
        || lower.contains("propose_edits")
        || lower.contains("old_str")
        || lower.contains("new_str")
}

/// Joins deduplicated causes along an `anyhow::Error` chain so `FailedDraft`
/// wrapping does not duplicate or swallow underlying edit/tool causes.
fn format_cause_chain(error: &anyhow::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    for cause in error.chain() {
        let s = cause.to_string();
        let trimmed = s.trim();
        if trimmed.is_empty() {
            continue;
        }
        if parts.last().is_some_and(|prev| prev == trimmed) {
            continue;
        }
        parts.push(trimmed.to_owned());
    }
    if parts.is_empty() {
        error.to_string()
    } else {
        parts.join(" → ")
    }
}

fn protocol_name(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::OpenaiResponses => "openai_responses",
        Protocol::OpenaiCompatible => "openai_compatible",
        Protocol::Anthropic => "anthropic",
        Protocol::GeminiAiStudio => "gemini_ai_studio",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ErrorContext<'static> {
        ErrorContext {
            provider_id: "openai",
            protocol: Protocol::OpenaiResponses,
            model: "gpt-5.3-codex",
            elapsed: Duration::from_millis(2400),
            had_partial_output: false,
            last_request_error: None,
            transaction_state: None,
        }
    }

    #[test]
    fn renders_typed_request_error_with_stage_causes_and_request_id() {
        let req = RequestError {
            stage: "connect",
            code: "tls_handshake",
            safe_detail: "TLS 握手失败".into(),
            causes: vec!["dns_ok".into(), "tls_eof".into()],
            request_bytes: 8420,
            elapsed_ms: 1520,
            status: None,
            request_id: Some("req_abc123".into()),
            step: 2,
            attempt: 3,
            retryable: true,
            partial: false,
        };
        let err: anyhow::Error = req.into();
        let report = ErrorReport::from_anyhow(&err, &ctx());
        assert_eq!(report.category, ErrorCategory::Network);
        assert!(report.retryable);
        assert!(report.title.contains("connect:tls_handshake"));
        assert!(report.summary.contains("dns_ok → tls_eof"));
        assert!(report.diagnostic_line.contains("8420 B"));
        assert!(report.diagnostic_line.contains("reqId=req_abc123"));
    }

    #[test]
    fn classifies_fallback_network_and_rate_limit_errors() {
        let net = ErrorReport::from_anyhow(&anyhow::anyhow!("请求失败，请检查网络及配置"), &ctx());
        assert_eq!(net.category, ErrorCategory::Network);
        assert!(net.retryable);

        let rl = ErrorReport::from_anyhow(&anyhow::anyhow!("供应商 HTTP 429"), &ctx());
        assert_eq!(rl.category, ErrorCategory::RateLimit);
        assert_eq!(rl.severity, ErrorSeverity::Warn);
    }

    #[test]
    fn edit_failure_with_partial_output_is_not_misclassified_as_stream_interrupted() {
        let err = anyhow::anyhow!("未找到唯一匹配片段")
            .context("编辑 docs/ARCHITECTURE.md 失败");
        let mut c = ctx();
        c.had_partial_output = true;
        c.transaction_state = Some("notApplied");

        let report = ErrorReport::from_anyhow(&err, &c);
        assert_eq!(report.category, ErrorCategory::Transaction);
        assert_eq!(report.title, "文件编辑未应用");
        assert!(!report.title.contains("流式输出"));
        assert!(report.summary.contains("编辑 docs/ARCHITECTURE.md 失败"));
        assert!(report.summary.contains("未找到唯一匹配片段"));

        // Generic non-stream failure with partial output also must NOT be misclassified as Interrupted.
        let generic = ErrorReport::from_anyhow(&anyhow::anyhow!("参数校验失败"), &c);
        assert_ne!(generic.category, ErrorCategory::Interrupted);
        assert_eq!(generic.title, "执行失败");

        // Real SSE stream break with partial output MUST classify as Interrupted.
        let sse = RequestError {
            stage: "sse",
            code: "unexpected_eof",
            safe_detail: "响应流意外断开".into(),
            causes: vec![],
            request_bytes: 2048,
            elapsed_ms: 900,
            status: Some(200),
            request_id: None,
            step: 1,
            attempt: 1,
            retryable: true,
            partial: true,
        };
        let sse_err: anyhow::Error = sse.into();
        let sse_report = ErrorReport::from_anyhow(&sse_err, &c);
        assert_eq!(sse_report.category, ErrorCategory::Interrupted);
        assert!(sse_report.title.contains("流式输出意外中断"));
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn transaction_failure_surfaces_full_message_even_with_stale_request_error() {
        let stale_req = RequestError {
            stage: "sse",
            code: "unexpected_eof",
            safe_detail: "stale".into(),
            causes: vec![],
            request_bytes: 100,
            elapsed_ms: 10,
            status: None,
            request_id: None,
            step: 1,
            attempt: 1,
            retryable: true,
            partial: true,
        };
        let mut c = ctx();
        c.had_partial_output = true;
        c.last_request_error = Some(&stale_req);

        let txn_err = anyhow::Error::msg(TransactionFailure {
            id: "txn-123".into(),
            state: Some(dimo_core::transaction::State::Undone),
            recovery_required: false,
            message: "docs/ARCHITECTURE.md 内容或权限冲突，未覆盖外部修改".into(),
        });
        let report = ErrorReport::from_anyhow(&txn_err, &c);
        assert_eq!(report.category, ErrorCategory::Transaction);
        assert!(!report.had_partial_output);
        assert!(report.summary.contains("docs/ARCHITECTURE.md 内容或权限冲突"));
    }

    #[test]
    fn tool_scope_mismatch_is_classified_as_policy_not_config_or_doctor() {
        let detail = "历史工具需重新授权相同文件集和内容版本；旧版工具会话请新建会话";

        // 1. Primary typed RequestError from runtime: authorization:toolScopeMismatch
        let auth_req = RequestError {
            stage: "authorization",
            code: "toolScopeMismatch",
            safe_detail: detail.into(),
            causes: vec![],
            request_bytes: 0,
            elapsed_ms: 0,
            status: None,
            request_id: None,
            step: 1,
            attempt: 0,
            retryable: false,
            partial: false,
        };
        let auth_report = ErrorReport::from_anyhow(&auth_req.into(), &ctx());
        assert_eq!(auth_report.category, ErrorCategory::Policy);
        assert_eq!(auth_report.severity, ErrorSeverity::Warn);
        assert!(!auth_report.badge.contains("配置错误"));
        assert!(auth_report.badge.contains("授权作用域不匹配"));
        for s in &auth_report.suggestions {
            assert!(!s.contains("Base URL"), "must not mislead about Base URL: {s}");
            assert!(!s.contains("dimo-code doctor"), "must not mislead with doctor: {s}");
        }

        // 2. Defense-in-depth: even if stage is "build" / code "requestInvalid", scope error
        //    must still classify as Policy instead of Config.
        let build_req = RequestError {
            stage: "build",
            code: "requestInvalid",
            safe_detail: detail.into(),
            causes: vec![],
            request_bytes: 0,
            elapsed_ms: 0,
            status: None,
            request_id: None,
            step: 1,
            attempt: 0,
            retryable: false,
            partial: false,
        };
        let build_report = ErrorReport::from_anyhow(&build_req.into(), &ctx());
        assert_eq!(build_report.category, ErrorCategory::Policy);
        assert!(!build_report.badge.contains("配置错误"));
        for s in &build_report.suggestions {
            assert!(!s.contains("Base URL"), "must not mislead about Base URL: {s}");
            assert!(!s.contains("dimo-code doctor"), "must not mislead with doctor: {s}");
        }

        // 3. Fallback anyhow error must NOT be misclassified as Transaction due to "内容版本".
        let raw_report = ErrorReport::from_anyhow(&anyhow::anyhow!("{detail}"), &ctx());
        assert_eq!(raw_report.category, ErrorCategory::Policy);
        assert_ne!(raw_report.category, ErrorCategory::Transaction);

        // 4. Genuine Base URL config error still classifies as Config.
        let cfg_req = RequestError {
            stage: "build",
            code: "requestInvalid",
            safe_detail: "无效的 Base URL".into(),
            causes: vec![],
            request_bytes: 0,
            elapsed_ms: 0,
            status: None,
            request_id: None,
            step: 1,
            attempt: 0,
            retryable: false,
            partial: false,
        };
        let cfg_report = ErrorReport::from_anyhow(&cfg_req.into(), &ctx());
        assert_eq!(cfg_report.category, ErrorCategory::Config);
        assert!(cfg_report.badge.contains("配置错误"));
    }
}
