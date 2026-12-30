mod approval;
mod clipboard;
mod commands;
mod details;
mod editor;
mod error_view;
mod highlight;
mod markdown;
mod picker;
mod telemetry_adapter;
mod theme;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
mod transactions;
mod view;
mod wrap;

use super::Chat;
use anyhow::{Result, bail, ensure};
use approval::{
    ApprovalChoice, ApprovalOption, PermissionMenu, PermissionMenuEvent, PermissionMode,
    ShellRiskLevel, classify_shell_risk,
};
use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use dimo_core::{
    runtime::{self, Detail as DiagDetail, Diagnostic, FailedDraft, RequestError, Usage},
    session::{History, new_id},
};
use editor::{Editor, ImageAttachment};
use error_view::{ErrorContext, ErrorReport};
use picker::{Picker, PickerEvent, PickerKind};
use ratatui::{DefaultTerminal, layout::Rect};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    io::{self, Write},
    path::PathBuf,
    sync::{
        Arc, Once,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use telemetry_adapter::{AuxModelInfo, TelemetryAdapter};
use theme::{Theme, ThemeMode};
use tokio::sync::oneshot;
use view::{Feed, ToolDiag};

const HELP: &str = "/切换  轮换模式    /mode  弹窗选模式或指定 agent|plan|ask\n/权限  4 档权限与批准菜单（别名 /approval，快捷键 Shift+Tab 或点击状态栏权限徽章）\n/读取 [文件]  授权读取（无参数弹窗选择）    /编辑 [文件]  授权提议修改\n/项目 开启|关闭  项目检索    /清除授权  停用模型工具\n/gain  本会话省 Token 战报（别名 /省钱）    /usage  逐轮用量与缓存悬崖审计（别名 /用量）\n/theme [auto|dark|light|ansi]  切换深浅色主题（别名 /主题）\n/sessions  交互式会话选择器    /resume <ID>  恢复会话    /new  新对话\n/copy  复制最近回答（Ctrl+Y）    /mouse  切换鼠标捕获（Alt+M）\n/status  模式、双模型、预算与缓存    /记忆  历史摘要    /help  帮助    /exit  退出\nEnter 发送   Ctrl+J / Alt+Enter / 行尾\\ 换行   @ 引用文件   Ctrl+G 外部编辑器   Ctrl+W 删词   Ctrl+K 删至行尾\n/ 命令补全 · Tab 补全   Ctrl+O 查详情（/ 页内搜索 · v 宽屏并排Diff）   Ctrl+R 重试   Esc 停止   Ctrl+D 退出";

impl Chat<'_> {
    fn offer_workspace(&mut self) {
        if cfg!(windows) {
            // Windows starts without project access. Explicit scopes still use the
            // active permission menu, including the default per-call confirmation.
            if self.args.allow_project_context || !self.args.allow_read.is_empty() {
                self.args.confirm_tools = true;
            }
            return;
        }
        if !cfg!(unix)
            || self.args.no_index
            || self.args.allow_project_context
            || !self.args.allow_read.is_empty()
        {
            return;
        }
        let Ok(root) = self.cwd.canonicalize() else {
            return;
        };
        if root.parent().is_none()
            || std::env::home_dir()
                .and_then(|home| home.canonicalize().ok())
                .is_some_and(|home| home.starts_with(&root))
            || self
                .home
                .canonicalize()
                .is_ok_and(|storage| root.starts_with(storage))
        {
            return;
        }
        self.args.allow_project_context = true;
    }

    fn shell_eligible(&self) -> bool {
        cfg!(any(unix, windows)) && self.mode() == "agent" && self.args.allow_project_context
    }

    fn workspace_edits(&self) -> bool {
        cfg!(any(target_os = "macos", target_os = "linux", windows))
            && self.mode() == "agent"
            && self.args.allow_project_context
            && self.args.allow_read.is_empty()
    }

    fn switch_mode(&mut self, requested: &str) -> Result<String> {
        let mode = match requested.to_ascii_lowercase().as_str() {
            "" => match self.mode() {
                "agent" => "plan",
                "plan" => "ask",
                _ => "agent",
            },
            "agent" | "智能体" => "agent",
            "plan" | "计划" => "plan",
            "ask" | "问答" => "ask",
            _ => bail!("用法：/切换 agent、/切换 plan 或 /切换 ask"),
        };
        self.args.agent_mode = Some(mode.into());
        let hint = match mode {
            "agent" if self.workspace_edits() => "项目读取、检索、编辑和 Shell 按当前权限执行",
            "agent" if self.editable().is_empty() => "输入 /编辑 文件路径 授权提议修改",
            "agent" => "可提议修改已授权文件，按当前权限审批",
            "plan" => "制定计划，不提议写入",
            _ => "只读问答，不提议写入",
        };
        Ok(format!("当前模式：{mode} · {hint}"))
    }

    fn authorize(&mut self, path: &str, edit: bool) -> Result<String> {
        #[cfg(windows)]
        let normalized = path.contains('\\').then(|| path.replace('\\', "/"));
        #[cfg(windows)]
        let path = normalized.as_deref().unwrap_or(path);
        ensure!(
            !path.is_empty() && !path.chars().any(char::is_control),
            "请指定一个工作区相对路径，例如 /读取 README.md"
        );
        if edit {
            ensure!(
                cfg!(any(target_os = "macos", target_os = "linux", windows)),
                "本平台不支持编辑提案"
            );
            ensure!(self.mode() == "agent", "请先输入 /切换 agent");
            ensure!(
                path.split('/')
                    .all(|part| !part.is_empty() && !part.starts_with('.')),
                "编辑仅限非隐藏相对路径"
            );
        }
        let path = path.to_owned();
        let mut paths = self.args.allow_read.clone();
        if !paths.contains(&path) {
            paths.push(path.clone());
        }
        dimo_core::tools::Policy::capture(dimo_core::tools::Mode::Ask, self.cwd, &paths)?;
        self.args.allow_read = paths;
        if !self.args.allow_project_context {
            self.args.confirm_tools = true;
        }
        if edit && !self.args.allow_edit.contains(&path) {
            self.args.allow_edit.push(path.clone());
        }
        let access = if self.editable().contains(&path) {
            "读取和提议编辑"
        } else {
            "读取"
        };
        Ok(format!(
            "已授权{access}：{path}。路径会发给模型，工具按当前权限执行。/清除授权 可停用。"
        ))
    }
}

fn clean(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
        .chars()
        .filter(|character| {
            *character == '\n'
                || (!character.is_control()
                    && !matches!(*character, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        })
        .collect()
}

fn init_terminal(mouse: bool) -> io::Result<DefaultTerminal> {
    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen)?;
    if let Err(error) = execute!(out, EnableBracketedPaste)
        && !(cfg!(windows) && error.kind() == io::ErrorKind::Unsupported)
    {
        return Err(error);
    }
    if mouse {
        execute!(out, EnableMouseCapture)?;
    }
    ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(out))
}

fn restore_terminal_modes() {
    // Explicitly ignore all errors (EIO / EPIPE / ENXIO / EBADF) when the TTY
    // is already closed or revoked; never call `ratatui::restore()` (which uses
    // `eprintln!` and can panic on a dead stderr).
    let mut out = io::stdout();
    // Windows mouse capture restores the console mode saved *after* raw mode
    // was enabled. Disable it first, even on failed startup or editor hand-off.
    let _ = execute!(out, DisableMouseCapture);
    let _ = execute!(out, DisableBracketedPaste);
    let _ = execute!(out, crossterm::cursor::Show, LeaveAlternateScreen);
    let _ = out.flush();
    let _ = disable_raw_mode();
}

fn install_terminal_panic_hook() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_modes();
            prev(info);
        }));
    });
}

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        restore_terminal_modes();
    }
}

/// Ensures active tool/shell policy is revoked on any early exit, error, or signal drop.
struct PolicyRevokeGuard<'a> {
    policy: &'a dimo_core::tools::Policy,
    armed: bool,
}

impl<'a> PolicyRevokeGuard<'a> {
    fn new(policy: &'a dimo_core::tools::Policy) -> Self {
        Self {
            policy,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PolicyRevokeGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.policy.revoke();
        }
    }
}

enum Decision {
    Tool(oneshot::Sender<bool>),
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    Transaction(Box<transactions::Pending>),
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    LiveProposal {
        plan: Box<transactions::Pending>,
        responder: oneshot::Sender<dimo_core::tools::ProposalDecision>,
    },
}

enum ApprovalKind {
    Standard,
    Shell {
        #[allow(dead_code)]
        command: String,
        risk: ShellRiskLevel,
    },
}

struct Approval {
    details: Feed,
    decision: Decision,
    kind: ApprovalKind,
    expanded_diff: bool,
    side_by_side: bool,
    options: Vec<ApprovalOption>,
    selected: usize,
    option_rects: Vec<Rect>,
    offset: usize,
}

impl Approval {
    fn new_tool(details: Feed, sender: oneshot::Sender<bool>) -> Self {
        Self {
            details,
            decision: Decision::Tool(sender),
            kind: ApprovalKind::Standard,
            expanded_diff: false,
            side_by_side: false,
            options: ApprovalOption::for_tool(),
            selected: 0,
            option_rects: Vec::new(),
            offset: 0,
        }
    }

    fn new_shell(
        command: String,
        risk: ShellRiskLevel,
        details: Feed,
        sender: oneshot::Sender<bool>,
    ) -> Self {
        Self {
            details,
            decision: Decision::Tool(sender),
            kind: ApprovalKind::Shell { command, risk },
            expanded_diff: false,
            side_by_side: false,
            options: ApprovalOption::for_shell(),
            selected: 0,
            option_rects: Vec::new(),
            offset: 0,
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    fn new_transaction(details: Feed, plan: transactions::Pending) -> Self {
        let options = if plan.is_edit_apply() {
            ApprovalOption::for_edit()
        } else {
            ApprovalOption::for_txn_action()
        };
        Self {
            details,
            decision: Decision::Transaction(Box::new(plan)),
            kind: ApprovalKind::Standard,
            expanded_diff: false,
            side_by_side: false,
            options,
            selected: 0,
            option_rects: Vec::new(),
            offset: 0,
        }
    }
}

struct App {
    editor: Editor,
    feed: Feed,
    theme: Theme,
    cwd: PathBuf,
    editor_width: usize,
    last_screen_width: u16,
    permission_mode: PermissionMode,
    perm_menu: Option<PermissionMenu>,
    perm_badge_rect: Rect,
    approval: Option<Approval>,
    picker: Option<Picker>,
    mention_at_pos: Option<usize>,
    cmd_selected: usize,
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    proposal: Option<dimo_core::transaction::Proposal>,
    started: Option<Instant>,
    phase: String,
    current_model: String,
    current_step: u32,
    aux_model: Option<AuxModelInfo>,
    telemetry: TelemetryAdapter,
    pending_attachments: Vec<ImageAttachment>,
    usage: Usage,
    last_http_usage: Option<Usage>,
    turn_http_usage_recorded: bool,
    session_usage: Usage,
    obs_store: Option<Arc<runtime::ObservationStore>>,
    usage_log_unavailable: bool,
    context: runtime::ContextStats,
    budget: runtime::InputBudget,
    last_request_error: Option<RequestError>,
    last_turn_failed: Option<(&'static str, &'static str, bool)>,
    session: String,
    cache_session_id: String,
    page: usize,
    streaming: bool,
    assistant_header: Option<usize>,
    had_partial_output: bool,
    last_failed_prompt: Option<String>,
    last_assistant_reply: String,
    mouse_enabled: bool,
    toast: Option<(String, Instant)>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            editor: Editor::default(),
            feed: Feed::default(),
            theme: Theme::detect(),
            cwd: PathBuf::new(),
            editor_width: 80,
            last_screen_width: 120,
            permission_mode: PermissionMode::default(),
            perm_menu: None,
            perm_badge_rect: Rect::default(),
            approval: None,
            picker: None,
            mention_at_pos: None,
            cmd_selected: 0,
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            proposal: None,
            started: None,
            phase: String::new(),
            current_model: String::new(),
            current_step: 0,
            aux_model: AuxModelInfo::detect_from_env(),
            telemetry: TelemetryAdapter::default(),
            pending_attachments: Vec::new(),
            usage: Usage::default(),
            last_http_usage: None,
            turn_http_usage_recorded: false,
            session_usage: Usage::default(),
            obs_store: None,
            usage_log_unavailable: false,
            context: runtime::ContextStats::default(),
            budget: runtime::InputBudget::default(),
            last_request_error: None,
            last_turn_failed: None,
            session: String::new(),
            cache_session_id: String::new(),
            page: 10,
            streaming: false,
            assistant_header: None,
            had_partial_output: false,
            last_failed_prompt: None,
            last_assistant_reply: String::new(),
            mouse_enabled: true,
            toast: None,
        }
    }
}

enum Action {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    Commit(Box<transactions::Pending>),
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    CommitLive(
        Box<transactions::Pending>,
        oneshot::Sender<dimo_core::tools::ProposalDecision>,
    ),
    None,
    Redraw,
    Submit(String),
    Mention(String),
    ToggleMouse,
    CopyLast,
    ExternalEditor,
    Exit,
    Cancel,
}

impl App {
    fn notify(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    fn set_permission_mode(&mut self, mode: PermissionMode) {
        self.permission_mode = mode;
        self.notify(format!("{} 权限模式：{}", mode.icon(), mode.label()));
    }

    fn restore_history(&mut self, chat: &mut Chat<'_>, history: &History) {
        self.load(history);
        self.cwd = chat.cwd.to_path_buf();
        if chat.args.confirm_tools
            && history
                .messages
                .iter()
                .any(|message| message["snapshotScope"]["localProject"].is_string())
        {
            chat.args.allow_project_context = false;
            self.feed.notice(
                "项目历史",
                self.theme.warn,
                "此会话含项目工具结果。输入 /项目 开启 允许复核并重发历史，或 /new 开始新对话。",
                &self.theme,
            );
        }
    }

    fn active_feed(&mut self) -> &mut Feed {
        match &mut self.approval {
            Some(approval) => &mut approval.details,
            None => &mut self.feed,
        }
    }

    fn load(&mut self, history: &History) {
        let theme = self.theme;
        let cwd = self.cwd.clone();
        let mouse_enabled = self.mouse_enabled;
        let permission_mode = self.permission_mode;
        let aux_model = self.aux_model.clone();
        let last_screen_width = self.last_screen_width;
        *self = Self {
            theme,
            cwd,
            mouse_enabled,
            permission_mode,
            aux_model,
            last_screen_width,
            ..Self::default()
        };
        self.session.clone_from(&history.id);
        let cache_id = history.effective_cache_session_id(&new_id());
        self.cache_session_id = cache_id;
        let mut calls = std::collections::HashMap::new();
        for message in &history.messages {
            if let Some(tools) = message["toolCalls"].as_array() {
                for call in tools {
                    if let Some(id) = call["id"].as_str() {
                        calls.insert(id, &call["arguments"]);
                    }
                }
            }
            let Some(text) = message["content"].as_str().filter(|text| !text.is_empty()) else {
                continue;
            };
            match message["role"].as_str() {
                Some("user") => self.question(text),
                Some("assistant") => {
                    self.feed.assistant_start(&self.theme);
                    self.feed.append(text);
                    self.feed.finish_stream(&self.theme);
                    self.last_assistant_reply = text.to_owned();
                }
                Some("tool") => {
                    let args = message["toolCallId"]
                        .as_str()
                        .and_then(|id| calls.remove(id))
                        .unwrap_or(&Value::Null);
                    self.feed.tool_finish(
                        None,
                        message["toolName"].as_str().unwrap_or("工具"),
                        args,
                        text,
                        &self.theme,
                    );
                }
                _ => {}
            }
        }
    }

    fn question(&mut self, question: &str) {
        self.editor.history.push(clean(question));
        self.feed.user_message(question, &self.theme);
        self.feed.scroll = 0;
    }

    fn accumulate_session_usage(&mut self, turn_usage: Usage) {
        self.session_usage.input_tokens = self
            .session_usage
            .input_tokens
            .saturating_add(turn_usage.input_tokens);
        self.session_usage.output_tokens = self
            .session_usage
            .output_tokens
            .saturating_add(turn_usage.output_tokens);
        self.session_usage.cached_tokens = self
            .session_usage
            .cached_tokens
            .saturating_add(turn_usage.cached_tokens);
        self.session_usage.cache_reported |= turn_usage.cache_reported;
        if let Some(w) = turn_usage.cache_write_tokens {
            self.session_usage.cache_write_tokens = Some(
                self.session_usage
                    .cache_write_tokens
                    .unwrap_or_default()
                    .saturating_add(w),
            );
        }
    }

    fn resolve_approval(&mut self, choice: ApprovalChoice) -> Action {
        let Some(request) = self.approval.take() else {
            return Action::None;
        };
        match choice {
            ApprovalChoice::AcceptEditsSession => {
                self.set_permission_mode(PermissionMode::AcceptEdits);
            }
            ApprovalChoice::AutoApproveSession => {
                self.set_permission_mode(PermissionMode::AutoApprove);
            }
            ApprovalChoice::ApproveOnce | ApprovalChoice::Reject => {}
        }
        let approved = !matches!(choice, ApprovalChoice::Reject);
        match request.decision {
            Decision::Tool(sender) => {
                let _ = sender.send(approved);
                Action::Redraw
            }
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Decision::Transaction(plan) if approved => Action::Commit(plan),
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Decision::Transaction(_) => {
                self.feed.push(self.theme.warn, "  ⊘ 已拒绝本次文件事务");
                Action::Redraw
            }
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Decision::LiveProposal { plan, responder } if approved => {
                Action::CommitLive(plan, responder)
            }
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Decision::LiveProposal { responder, .. } => {
                self.feed.push(self.theme.warn, "  ⊘ 已拒绝本次文件事务");
                let _ = responder.send(dimo_core::tools::ProposalDecision::Rejected {
                    reason: "用户未批准编辑提案，文件未修改。".into(),
                    continue_turn: false,
                });
                Action::Redraw
            }
        }
    }

    fn handle_extended_diagnostic(&mut self, diag: runtime::ExtendedDiagnostic) {
        match diag {
            runtime::ExtendedDiagnostic::ShellGain {
                handle,
                raw_bytes,
                compressed_bytes,
                estimated_tokens_saved,
                ..
            } => {
                self.telemetry.record_shell_reduction(
                    Some(&handle),
                    raw_bytes,
                    compressed_bytes,
                    Some(estimated_tokens_saved),
                );
            }
            runtime::ExtendedDiagnostic::Cache {
                step,
                hit_rate,
                previous_rate,
                cache_cliff,
                ttl_expired,
            } => {
                self.telemetry.record_cache_diagnostic(
                    step,
                    hit_rate,
                    previous_rate,
                    cache_cliff,
                    ttl_expired,
                );
            }
            runtime::ExtendedDiagnostic::LoopGuard {
                estimated_tokens_saved,
                ..
            } => {
                self.telemetry
                    .record_loop_guard_interception(estimated_tokens_saved);
            }
            runtime::ExtendedDiagnostic::Stage1Compacted { .. } => {
                self.telemetry.mark_compaction_rebuild();
            }
            runtime::ExtendedDiagnostic::IngressDistilled {
                raw_bytes,
                distilled_bytes,
                ..
            } => {
                self.telemetry
                    .record_ingress_distillation(raw_bytes as u64, distilled_bytes as u64);
            }
            runtime::ExtendedDiagnostic::PrefixDrift(drift) => {
                self.notify(format!(
                    "⚠ PrefixDrift at step {} ({})",
                    drift.step, drift.segment
                ));
            }
            _ => {}
        }
    }

    fn handle_diagnostic(&mut self, diag: Diagnostic) {
        match diag.detail {
            DiagDetail::Error(err) => {
                if !diag.summary {
                    self.last_request_error = Some(err);
                }
            }
            DiagDetail::Retry { reason, delay_ms } => {
                if !diag.summary {
                    let secs = delay_ms as f32 / 1000.0;
                    self.phase = if delay_ms > 0 {
                        format!("重试中 ({reason} · 第 {} 次 · {secs:.1}s)", diag.attempt + 1)
                    } else {
                        format!("缩包重试 ({reason} · 第 {} 次)", diag.attempt + 1)
                    };
                }
            }
            DiagDetail::ToolState {
                call_id,
                state,
                duration_ms,
                truncated,
                local_cache_hit,
                ..
            } => {
                self.feed.tool_state_update(
                    &call_id,
                    ToolDiag {
                        state,
                        duration_ms,
                        truncated,
                        local_cache_hit,
                    },
                    &self.theme,
                );
            }
            DiagDetail::Context {
                request_bytes,
                original_bytes,
                limit_bytes,
                stale,
                duplicates,
                compacted,
                memory_rows,
                semantic,
                input_tokens_limit,
                ..
            } => {
                self.telemetry.record_context_diag(
                    request_bytes,
                    original_bytes,
                    duplicates,
                    compacted,
                    memory_rows,
                );
                if !diag.summary {
                    self.context.used = request_bytes;
                    self.context.limit = limit_bytes;
                    self.context.stale = stale;
                    self.context.duplicates = duplicates;
                    self.context.compacted = compacted;
                    self.context.memory_rows = memory_rows;
                    self.context.semantic = semantic;
                    self.context.input_tokens_limit = input_tokens_limit;
                }
            }
            DiagDetail::Usage { usage } => {
                let model_name = if diag.summary {
                    self.aux_model
                        .as_ref()
                        .map(|a| a.compact_label())
                        .unwrap_or_else(|| self.current_model.clone())
                } else {
                    self.current_model.clone()
                };
                self.telemetry
                    .record_usage(diag.step.max(self.current_step).max(1), diag.summary, &model_name, usage);
                if !diag.summary {
                    self.turn_http_usage_recorded = true;
                    self.last_http_usage = Some(usage);
                }
            }
            DiagDetail::UsageLogUnavailable => {
                self.usage_log_unavailable = true;
                self.notify("⚠ 用量日志未能写入磁盘（不影响对话）");
            }
            DiagDetail::TurnFailed {
                save_state,
                transaction_state,
                has_partial_text,
            } => {
                self.last_turn_failed = Some((save_state, transaction_state, has_partial_text));
                if has_partial_text {
                    self.had_partial_output = true;
                }
            }
        }
    }

    fn select_picker_item(&mut self, kind: PickerKind, value: String) -> Action {
        self.picker = None;
        let at = self.mention_at_pos.take();
        Action::Submit(match kind {
            PickerKind::Sessions => format!("/resume {value}"),
            PickerKind::Mode => format!("/切换 {value}"),
            PickerKind::Theme => format!("/theme {value}"),
            PickerKind::ReadFile => format!("/读取 {value}"),
            PickerKind::EditFile => format!("/编辑 {value}"),
            PickerKind::FileMention => {
                if let Some(pos) = at {
                    self.editor.complete_at_mention(pos, &value);
                    return Action::Mention(value);
                }
                return Action::Redraw;
            }
        })
    }

    fn authorize_mention(&mut self, chat: &mut Chat<'_>, path: &str) {
        // Explicit snapshots would narrow an existing full-project policy and
        // disable its edit tools. In that case use the authorized read_file tool.
        if chat.args.allow_project_context && chat.args.allow_read.is_empty() {
            self.notify(format!("已引用 {path} · 使用项目读取权限"));
        } else {
            match chat.authorize(path, false) {
                Ok(_) => self.notify(format!("已授权读取 {path} · /清除授权 可停用")),
                Err(error) => self.feed.notice(
                    "仅插入路径，未授权读取",
                    self.theme.warn,
                    &error.to_string(),
                    &self.theme,
                ),
            }
        }
    }

    fn input(&mut self, event: Event) -> Action {
        if matches!(event, Event::Resize(..)) {
            return Action::Redraw;
        }
        if matches!(&event, Event::Key(key) if key.kind == KeyEventKind::Release) {
            return Action::None;
        }
        #[cfg(windows)]
        let event = match event {
            // Windows represents an AltGr-produced @ as Ctrl+Alt+@.
            Event::Key(mut key) if key.code == KeyCode::Char('@')
                && key.modifiers.contains(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                key.modifiers.remove(KeyModifiers::CONTROL | KeyModifiers::ALT);
                Event::Key(key)
            }
            other => other,
        };

        // Ctrl+C always takes top priority
        let cancel = matches!(
            &event,
            Event::Key(key) if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
        );

        // Handle 4-tier Permission Menu first (unless Ctrl+C)
        if !cancel
            && let Some(menu) = self.perm_menu.as_mut()
        {
            let outcome = match event {
                Event::Key(key) => menu.handle_key(key),
                Event::Mouse(mouse) => menu.handle_mouse(mouse),
                _ => return Action::None,
            };
            match outcome {
                PermissionMenuEvent::Handled => return Action::Redraw,
                PermissionMenuEvent::Closed => {
                    self.perm_menu = None;
                    return Action::Redraw;
                }
                PermissionMenuEvent::Selected(mode) => {
                    self.perm_menu = None;
                    self.set_permission_mode(mode);
                    return Action::Redraw;
                }
            }
        }

        // Handle open interactive Picker (unless Ctrl+C) — supports both keyboard and mouse!
        if !cancel && self.picker.is_some() {
            let is_mention = self
                .picker
                .as_ref()
                .is_some_and(|p| p.kind == PickerKind::FileMention);
            match event {
                Event::Mouse(mouse) => {
                    let Some(picker) = self.picker.as_mut() else {
                        return Action::None;
                    };
                    match picker.handle_mouse(mouse) {
                        PickerEvent::Handled => return Action::Redraw,
                        PickerEvent::Cancelled => {
                            self.picker = None;
                            self.mention_at_pos = None;
                            return Action::Redraw;
                        }
                        PickerEvent::Selected(kind, value) => {
                            return self.select_picker_item(kind, value);
                        }
                    }
                }
                Event::Key(key) => {
                    // For @file mention picker: Space closes picker and inserts space cleanly;
                    // Backspace on empty query deletes the '@' and closes picker cleanly.
                    if is_mention && key.code == KeyCode::Char(' ') && key.modifiers.is_empty() {
                        self.picker = None;
                        self.mention_at_pos = None;
                        self.editor.insert(" ");
                        return Action::Redraw;
                    }
                    if is_mention
                        && key.code == KeyCode::Backspace
                        && self.picker.as_ref().is_some_and(|p| p.query.is_empty())
                    {
                        self.picker = None;
                        self.mention_at_pos = None;
                        self.editor.key_with_width(key, self.editor_width);
                        return Action::Redraw;
                    }

                    let Some(picker) = self.picker.as_mut() else {
                        return Action::None;
                    };
                    match picker.handle_key(key) {
                        PickerEvent::Handled => {
                            // Keep the composer text in sync with @query while filtering!
                            if is_mention {
                                match key.code {
                                    KeyCode::Backspace => {
                                        self.editor.key_with_width(key, self.editor_width);
                                    }
                                    KeyCode::Char(c)
                                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                                    {
                                        self.editor.insert(&c.to_string());
                                    }
                                    _ => {}
                                }
                            }
                            return Action::Redraw;
                        }
                        PickerEvent::Cancelled => {
                            self.picker = None;
                            self.mention_at_pos = None;
                            return Action::Redraw;
                        }
                        PickerEvent::Selected(kind, value) => {
                            return self.select_picker_item(kind, value);
                        }
                    }
                }
                _ => return Action::None,
            }
        }

        // Clicking on the clickable permission mode badge in the status bar opens the 4-tier menu
        if self.approval.is_none()
            && !self.active_feed().details.opened()
            && let Event::Mouse(mouse) = &event
            && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
            && self.perm_badge_rect.contains((mouse.column, mouse.row).into())
        {
            self.perm_menu = Some(PermissionMenu::open(self.permission_mode));
            return Action::Redraw;
        }

        // Clicking an option button directly inside the Approval Modal
        if let Some(approval) = &self.approval
            && !approval.details.details.opened()
            && let Event::Mouse(mouse) = &event
            && matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left))
        {
            let pos = (mouse.column, mouse.row).into();
            if let Some(idx) = approval.option_rects.iter().position(|r| r.contains(pos))
                && let Some(opt) = approval.options.get(idx)
            {
                return self.resolve_approval(opt.choice);
            }
        }

        // Only allow Tab (not BackTab when closed!) to open details when approval is open OR editor is empty
        let allow_tab_open = (self.approval.is_some() || self.editor.text.is_empty())
            && !matches!(&event, Event::Key(k) if k.code == KeyCode::BackTab && !self.active_feed().details.opened());
        if !cancel && self.active_feed().details.input(&event, allow_tab_open) {
            return Action::Redraw;
        }

        if let Event::Mouse(mouse) = &event {
            let up = match mouse.kind {
                MouseEventKind::ScrollUp => true,
                MouseEventKind::ScrollDown => false,
                _ => return Action::None,
            };
            if let Some(approval) = &mut self.approval {
                let step = self.page.clamp(1, 3);
                if up {
                    approval.offset = approval.offset.saturating_sub(step);
                } else {
                    approval.offset = approval.offset.saturating_add(step);
                }
            } else if up {
                self.feed.scroll = self.feed.scroll.saturating_add(3);
            } else {
                self.feed.scroll = self.feed.scroll.saturating_sub(3);
            }
            return Action::Redraw;
        }

        if let Event::Paste(text) = &event
            && self.approval.is_none()
        {
            let cwd = self.cwd.clone();
            if let Some(toast) = self.editor.paste(text, &cwd) {
                self.notify(toast);
            }
            self.cmd_selected = 0;
            return Action::Redraw;
        }

        let Event::Key(key) = event else {
            return Action::None;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        if ctrl && key.code == KeyCode::Char('c') {
            self.active_feed().details.close();
            if self.perm_menu.take().is_some() || self.picker.take().is_some() {
                self.mention_at_pos = None;
                return Action::Redraw;
            }
            if self.started.is_some() {
                return Action::Cancel;
            }
            if self.approval.is_some() {
                return self.resolve_approval(ApprovalChoice::Reject);
            }
            if !self.editor.has_submittable_content() {
                return Action::Exit;
            }
            self.editor.take();
            return Action::None;
        }

        // === Option-Based Approval Modal Keyboard Controls ===
        if let Some(approval) = self.approval.as_mut() {
            let scroll_repeat = key.kind == KeyEventKind::Repeat
                && matches!(key.code, KeyCode::PageUp | KeyCode::PageDown);
            if ctrl || alt || (key.kind != KeyEventKind::Press && !scroll_repeat) {
                return Action::None;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    return self.resolve_approval(ApprovalChoice::Reject);
                }
                KeyCode::Char('y') | KeyCode::Char('Y') => {
                    return self.resolve_approval(ApprovalChoice::ApproveOnce);
                }
                #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                KeyCode::Char('d') | KeyCode::Char('D') => {
                    if let Decision::Transaction(plan) | Decision::LiveProposal { plan, .. } =
                        &approval.decision
                        && let Some(snap) = &plan.diff_snapshot
                    {
                        let next_expanded = !approval.expanded_diff;
                        let target_w = self.last_screen_width.saturating_sub(4) as usize;
                        let rebuilt = if next_expanded {
                            snap.build_feed(approval.side_by_side, target_w, &self.theme)
                        } else {
                            snap.build_compact_feed(&self.theme)
                        };
                        if let Ok(feed) = rebuilt {
                            approval.expanded_diff = next_expanded;
                            approval.details = feed;
                            approval.offset = 0;
                        }
                        return Action::Redraw;
                    }
                    return Action::None;
                }
                #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    if let Decision::Transaction(plan) | Decision::LiveProposal { plan, .. } =
                        &approval.decision
                        && let Some(snap) = &plan.diff_snapshot
                    {
                        if self.last_screen_width >= details::WIDE_DIFF_MIN_WIDTH {
                            let next_sbs = if !approval.expanded_diff {
                                true
                            } else {
                                !approval.side_by_side
                            };
                            let target_w = self.last_screen_width.saturating_sub(4) as usize;
                            if let Ok(rebuilt) = snap.build_feed(next_sbs, target_w, &self.theme) {
                                approval.expanded_diff = true;
                                approval.side_by_side = next_sbs;
                                approval.details = rebuilt;
                                approval.offset = 0;
                            }
                        } else {
                            self.notify("终端宽度需 ≥ 120 列才能切换并排 Diff");
                        }
                        return Action::Redraw;
                    }
                    return Action::None;
                }
                KeyCode::Left | KeyCode::Up => {
                    if !approval.options.is_empty() {
                        approval.selected = approval
                            .selected
                            .checked_sub(1)
                            .unwrap_or(approval.options.len() - 1);
                    }
                    return Action::Redraw;
                }
                KeyCode::Right | KeyCode::Down => {
                    if !approval.options.is_empty() {
                        approval.selected = (approval.selected + 1) % approval.options.len();
                    }
                    return Action::Redraw;
                }
                KeyCode::Enter => {
                    let choice = approval
                        .options
                        .get(approval.selected)
                        .map_or(ApprovalChoice::Reject, |o| o.choice);
                    return self.resolve_approval(choice);
                }
                KeyCode::PageDown => {
                    approval.offset = approval.offset.saturating_add(self.page);
                    return Action::Redraw;
                }
                KeyCode::PageUp => {
                    approval.offset = approval.offset.saturating_sub(self.page);
                    return Action::Redraw;
                }
                KeyCode::Home => {
                    approval.offset = 0;
                    return Action::Redraw;
                }
                KeyCode::End => {
                    approval.offset = usize::MAX;
                    return Action::Redraw;
                }
                _ => return Action::None,
            }
        }

        // Global TUI shortcuts
        if key.code == KeyCode::BackTab {
            self.perm_menu = Some(PermissionMenu::open(self.permission_mode));
            return Action::Redraw;
        }
        if ctrl && key.code == KeyCode::Char('o') {
            if self.feed.details.open_latest() {
                return Action::Redraw;
            }
            return Action::None;
        }
        if ctrl && key.code == KeyCode::Char('g') && self.started.is_none() {
            return Action::ExternalEditor;
        }
        if alt && matches!(key.code, KeyCode::Char('m') | KeyCode::Char('M')) {
            return Action::ToggleMouse;
        }
        if ctrl && key.code == KeyCode::Char('y') {
            return Action::CopyLast;
        }
        if ctrl
            && key.code == KeyCode::Char('r')
            && self.started.is_none()
            && self.editor.text.is_empty()
        {
            if let Some(prompt) = self.last_failed_prompt.take() {
                return Action::Submit(prompt);
            }
            self.notify("没有可重试的失败提问");
            return Action::Redraw;
        }

        // Slash completion popup navigation
        let slash_popup = self.started.is_none() && self.editor.text.starts_with('/');
        if slash_popup {
            let suggestions = commands::suggestions(&self.editor.text, &self.cwd);
            if !suggestions.is_empty() {
                match key.code {
                    KeyCode::Up => {
                        self.cmd_selected = self
                            .cmd_selected
                            .checked_sub(1)
                            .unwrap_or(suggestions.len() - 1);
                        return Action::Redraw;
                    }
                    KeyCode::Down => {
                        self.cmd_selected = (self.cmd_selected + 1) % suggestions.len();
                        return Action::Redraw;
                    }
                    KeyCode::Tab => {
                        let idx = self.cmd_selected.min(suggestions.len() - 1);
                        self.editor.set_text(suggestions[idx].insert.clone());
                        self.cmd_selected = 0;
                        return Action::Redraw;
                    }
                    KeyCode::Esc => {
                        self.editor.take();
                        self.cmd_selected = 0;
                        return Action::Redraw;
                    }
                    KeyCode::Enter if key.modifiers.is_empty() => {
                        let typed = self.editor.text.trim().to_owned();
                        let exact_command = typed.contains(' ')
                            || commands::COMMANDS.iter().any(|c| {
                                c.primary == typed || c.aliases.contains(&typed.as_str())
                            });
                        if !exact_command {
                            let idx = self.cmd_selected.min(suggestions.len() - 1);
                            let chosen = &suggestions[idx];
                            if chosen.execute_on_enter {
                                self.editor.take();
                                self.cmd_selected = 0;
                                return Action::Submit(chosen.insert.trim().to_owned());
                            } else {
                                self.editor.set_text(chosen.insert.clone());
                                self.cmd_selected = 0;
                                return Action::Redraw;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        match key.code {
            KeyCode::End if self.editor.text.is_empty() => self.feed.scroll = 0,
            KeyCode::Home if self.editor.text.is_empty() => {
                self.feed.scroll = self.feed.layout_len();
            }
            KeyCode::PageUp => self.feed.scroll = self.feed.scroll.saturating_add(self.page),
            KeyCode::PageDown => self.feed.scroll = self.feed.scroll.saturating_sub(self.page),
            KeyCode::Esc if self.started.is_some() => return Action::Cancel,
            KeyCode::Char('d') if ctrl && self.started.is_none() => return Action::Exit,
            KeyCode::Enter if key.modifiers.is_empty() => {
                if self.started.is_none() {
                    if self.editor.text.ends_with('\\') {
                        self.editor.text.pop();
                        self.editor.cursor = self.editor.text.len();
                        self.editor.insert("\n");
                        return Action::Redraw;
                    }
                    if self.editor.has_submittable_content() {
                        self.cmd_selected = 0;
                        let cwd = self.cwd.clone();
                        let snapshot = self.editor.text.clone();
                        self.editor.scan_image_paths_in(&snapshot, &cwd);
                        let (expanded, attachments) = self.editor.take_with_attachments();
                        self.pending_attachments = attachments.clone();
                        let mut submitted = expanded.trim().to_owned();
                        for att in &attachments {
                            let path_str = att.path.display().to_string();
                            if !submitted.contains(&path_str) && !submitted.contains(&att.display) {
                                if !submitted.is_empty() {
                                    submitted.push('\n');
                                }
                                submitted.push_str(&format!("[附件图片: {path_str}]"));
                            }
                        }
                        return Action::Submit(submitted);
                    }
                }
            }
            _ => {
                self.editor.key_with_width(key, self.editor_width);
                self.cmd_selected = 0;
                // Detect local image path typed inline when user presses Space
                if key.code == KeyCode::Char(' ') && key.modifiers.is_empty() {
                    let cwd = self.cwd.clone();
                    let snapshot = self.editor.text.clone();
                    self.editor.scan_image_paths_in(&snapshot, &cwd);
                }
                // Trigger `@file` fuzzy picker immediately when typing `@` at word boundary!
                if self.started.is_none()
                    && !self.editor.text.starts_with('/')
                    && key.code == KeyCode::Char('@')
                    && !ctrl
                    && !alt
                    && let Some((at_pos, query)) = self.editor.active_at_mention()
                    && !self.cwd.as_os_str().is_empty()
                {
                    let picker = Picker::file_mention(&self.cwd, query);
                    if !picker.items.is_empty() {
                        self.mention_at_pos = Some(at_pos);
                        self.picker = Some(picker);
                        return Action::Redraw;
                    }
                }
            }
        }
        Action::None
    }

    fn command(&mut self, text: &str, chat: &mut Chat<'_>, history: &mut History) -> Result<bool> {
        self.feed.scroll = 0;
        let (command, arg) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let arg = arg.trim();
        let reply = match command {
            "/切换" => chat.switch_mode(arg)?,
            "/mode" => {
                if arg.is_empty() {
                    self.picker = Some(Picker::mode(chat.mode()));
                    return Ok(false);
                }
                chat.switch_mode(arg)?
            }
            "/权限" | "/approval" => {
                if arg.is_empty() {
                    self.perm_menu = Some(PermissionMenu::open(self.permission_mode));
                    return Ok(false);
                }
                let Some(mode) = PermissionMode::parse(arg) else {
                    bail!("用法：/权限 请求批准|接受编辑|替我批准|完全访问");
                };
                self.set_permission_mode(mode);
                format!(
                    "权限模式已切换为 {} {} · {}",
                    mode.icon(),
                    mode.label(),
                    mode.description()
                )
            }
            "/读取" | "/编辑" => {
                let edit = command == "/编辑";
                if arg.is_empty() {
                    self.picker = Some(Picker::files(chat.cwd, edit));
                    return Ok(false);
                }
                chat.authorize(arg, edit)?
            }
            "/theme" | "/主题" => {
                if arg.is_empty() {
                    self.picker = Some(Picker::theme(self.theme.mode.label()));
                    return Ok(false);
                }
                let Some(mode) = ThemeMode::parse(arg) else {
                    bail!("用法：/theme auto|dark|light|ansi");
                };
                self.theme = Theme::from_mode(mode, self.theme.no_color);
                self.notify(format!("主题已切换为 {}", self.theme.mode.label()));
                format!(
                    "已切换主题：{}（{}）",
                    self.theme.mode.label(),
                    if self.theme.no_color {
                        "NO_COLOR 已启用"
                    } else if self.theme.resolved_light {
                        "浅色高可读色板"
                    } else if mode == ThemeMode::Ansi {
                        "16 色兼容色板"
                    } else {
                        "深色高对比色板"
                    }
                )
            }
            "/copy" => {
                let lines = clipboard::copy_text(&self.last_assistant_reply)?;
                self.notify(format!("✓ 已复制最近回复 ({lines} 行)"));
                return Ok(false);
            }
            "/mouse" => {
                self.mouse_enabled = !self.mouse_enabled;
                if self.mouse_enabled {
                    let _ = execute!(io::stdout(), EnableMouseCapture);
                    self.notify("✓ 鼠标捕获已开启（滚轮/点击卡片）");
                } else {
                    let _ = execute!(io::stdout(), DisableMouseCapture);
                    self.notify("✓ 鼠标捕获已关闭（可直接原生拖选复制）");
                }
                return Ok(false);
            }
            "/项目" => match arg {
                "" => format!(
                    "工作区  {}\n{}",
                    chat.cwd.display(),
                    if chat.args.allow_project_context {
                        "项目工具已开启。直接描述任务，例如：列出并阅读项目中的 Markdown 文件。输入 /项目 关闭 停用。"
                    } else {
                        "项目工具未开启。确认当前目录是可信项目后，输入 /项目 开启。"
                    }
                ),
                "开启" => {
                    ensure!(!chat.args.no_index, "启动时已禁用索引");
                    chat.args.allow_project_context = true;
                    chat.args.confirm_tools = true;
                    if chat.shell_eligible() {
                        "已开启项目读取、检索与 Shell。编辑和命令按当前权限审批。".into()
                    } else {
                        "已开启项目读取和检索，工具调用按当前权限审批。".into()
                    }
                }
                "关闭" => {
                    chat.args.allow_project_context = false;
                    "已关闭项目检索。含检索历史的对话请用 /new 重新开始。".into()
                }
                _ => bail!("/项目 开启 允许索引当前工作区并向模型发送检索片段；/项目 关闭 停用"),
            },
            "/清除授权" => {
                chat.args.allow_read.clear();
                chat.args.allow_edit.clear();
                chat.args.allow_project_context = false;
                chat.args.workspace_context = false;
                "已清除文件与项目授权。含工具历史的对话请用 /new 重新开始。".into()
            }
            "/exit" | "/quit" => return Ok(true),
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            "/txn" => {
                self.approval =
                    transactions::preview(chat.cwd, chat.home, arg, &mut self.feed, &self.theme)?;
                return Ok(false);
            }
            "/" | "/help" => {
                if cfg!(any(target_os = "macos", target_os = "linux", windows)) {
                    format!("{HELP}\n/txn  本地文件事务、Diff 与撤销")
                } else {
                    HELP.to_owned()
                }
            }
            "/记忆" | "/memory" => {
                let mut lines =
                    vec!["会话记忆 · 仅查看历史，不调用模型；代码以当前磁盘为准".to_owned()];
                if let Some((index, record)) =
                    history
                        .messages
                        .iter()
                        .enumerate()
                        .rev()
                        .find_map(|(index, message)| {
                            message
                                .get("contextCheckpoint")
                                .map(|record| (index, record))
                        })
                {
                    lines.push(format!("最近摘要边界：第 {} 条记录", index + 1));
                    if record["summary"].is_object() {
                        for (field, label) in [
                            ("goals", "目标"),
                            ("constraints", "约束"),
                            ("decisions", "决策"),
                            ("pending", "待办"),
                        ] {
                            let items: Vec<_> = record["summary"][field]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(clean)
                                .collect();
                            lines.push(format!(
                                "{label}：{}",
                                if items.is_empty() {
                                    "暂无".to_owned()
                                } else {
                                    items.join("；")
                                }
                            ));
                        }
                    } else {
                        lines.push("本次使用本地简编，没有模型摘要。".to_owned());
                    }
                } else {
                    lines.push("尚未生成摘要，保留原始会话。".to_owned());
                }
                let recent: Vec<_> = history
                    .messages
                    .iter()
                    .rev()
                    .filter(|row| row["role"] == "user")
                    .filter_map(|row| row["content"].as_str())
                    .take(3)
                    .collect();
                for request in recent.into_iter().rev() {
                    lines.push(format!(
                        "最近请求：{}",
                        clean(&request.chars().take(120).collect::<String>())
                    ));
                }
                if let Ok(store) = dimo_core::memory_store::MemoryStore::open(chat.cwd, chat.home, true)
                    && let Ok(entries) = store.list()
                {
                    if entries.is_empty() {
                        lines.push("项目长期记忆：暂无条目".to_owned());
                    } else {
                        lines.push(format!(
                            "项目长期记忆（{} 条，{}）：",
                            entries.len(),
                            store.path().display()
                        ));
                        for entry in entries.iter().rev().take(8).rev() {
                            let tag_part = if entry.tags.is_empty() {
                                String::new()
                            } else {
                                format!(" [{}]", entry.tags.join(","))
                            };
                            lines.push(format!(
                                "  #{} [{}]{} {}",
                                entry.id,
                                entry.date,
                                tag_part,
                                clean(&entry.content)
                            ));
                        }
                    }
                }
                lines.join("\n")
            }
            "/skills" | "/技能" => {
                let registry = dimo_core::skills::SkillRegistry::discover(chat.cwd, chat.home);
                let items = registry.list();
                if items.is_empty() {
                    "未发现 SKILL.md（可在 .dimo/skills/<name>/SKILL.md 或 ~/.dimo-code/skills/<name>/SKILL.md 添加）".to_owned()
                } else {
                    let mut lines = vec![format!("已发现 {} 个可用技能（按需 load_skill 渐进加载）：", items.len())];
                    for s in items {
                        lines.push(format!(
                            "  [{}] {} — {} ({})",
                            s.scope,
                            s.name,
                            clean(&s.description),
                            s.path.display()
                        ));
                    }
                    lines.join("\n")
                }
            }
            "/new" | "/clear" => {
                *history = History::default();
                self.load(history);
                return Ok(false);
            }
            "/handoff" | "/交接" => {
                let (policy, _) = chat.prepare()?;
                let note = (!arg.trim().is_empty()).then_some(arg.trim());
                let capsule =
                    runtime::HandoffCapsule::build(&policy, &history.messages, note);
                let bytes = capsule.estimated_bytes();
                let constraints_n = capsule.active_constraints.len();
                let steps_n = capsule.remaining_steps.len();
                let pitfalls_n = capsule.pitfall_lessons.len();
                let obs_n = capsule.observation_pointers.len();
                *history = History {
                    messages: capsule.to_seed_messages(),
                    cache_session_id: new_id(),
                    workflow: history.workflow.clone(),
                    ..Default::default()
                };
                self.load(history);
                format!(
                    "已生成里程碑交接胶囊并开启满血干净上下文（{bytes} B · {constraints_n} 活跃约束 · {steps_n} 剩余步骤 · {pitfalls_n} 避坑结论 · {obs_n} 观测句柄）"
                )
            }
            "/sessions" | "/resume" if chat.args.no_session => bail!("本次已禁用磁盘会话"),
            "/sessions" => {
                let picker = Picker::sessions(chat.store)?;
                if picker.items.is_empty() {
                    "没有已保存的会话".into()
                } else {
                    self.picker = Some(picker);
                    return Ok(false);
                }
            }
            "/resume" => {
                *history = chat.store.load(arg.trim())?;
                self.restore_history(chat, history);
                return Ok(false);
            }
            "/gain" | "/省钱" => {
                self.telemetry
                    .render_gain_card(&mut self.feed, self.session_usage, &self.theme);
                return Ok(false);
            }
            "/usage" | "/用量" => {
                self.telemetry.render_usage_card(
                    &mut self.feed,
                    chat.model,
                    self.aux_model.as_ref(),
                    &self.theme,
                );
                return Ok(false);
            }
            "/status" => format!(
                "模式  {}    权限  {} {}    主题  {}\n工作区  {}\n供应商  {}  /  {}{}\n辅助模型  {}\n上下文窗口  {} tokens · {}\n会话累计  {}{}{}\n会话  {}\n额外指定读取  {:?}\n可提议编辑  {}\n项目检索  {}    Shell 工具  {}    读取审批  {}    磁盘会话  {}",
                chat.mode(),
                self.permission_mode.icon(),
                self.permission_mode.label(),
                self.theme.mode.label(),
                chat.cwd.display(),
                chat.provider.id,
                chat.model,
                chat.provider
                    .cache_ttl_seconds
                    .map(|ttl| format!("  ·  缓存 TTL {ttl}s"))
                    .unwrap_or_default(),
                self.aux_model
                    .as_ref()
                    .map(AuxModelInfo::full_label)
                    .unwrap_or_else(|| "未配置（摘要复用主模型，可在配置中设 auxModel 或 DIMO_CODE_AUX_MODEL）".to_owned()),
                chat.context_window(),
                if self.context.limit == 0 {
                    "尚无请求".to_owned()
                } else {
                    format!(
                        "预计输入上限 {} tokens · 最近请求 {} / {} 字节{}{}\n历史简编 {} 条（{}） · 去重 {} 条 · 外部变更提示 {} 处\n本轮模型报告：输入 {} tokens · 缓存命中 {}{}",
                        self.context.input_tokens_limit,
                        self.context.used,
                        self.context.limit,
                        if self.context.retried {
                            " · 超限后重试"
                        } else {
                            ""
                        },
                        if self.context.compacted {
                            " · 旧上下文已压缩"
                        } else {
                            ""
                        },
                        self.context.memory_rows,
                        if self.context.semantic {
                            "模型摘要 + 操作记录"
                        } else {
                            "本地"
                        },
                        self.context.duplicates,
                        self.context.stale,
                        self.usage.input_tokens,
                        if self.usage.cache_reported {
                            format!("{} tokens", self.usage.cached_tokens)
                        } else {
                            "未上报".to_owned()
                        },
                        self.usage
                            .cache_write_tokens
                            .map(|count| format!(" · 缓存写入 {count} tokens"))
                            .unwrap_or_default()
                    )
                },
                {
                    let brief = view::format_usage_brief(&self.session_usage);
                    if brief.is_empty() { "尚无用量".to_owned() } else { brief }
                },
                self.last_http_usage
                    .as_ref()
                    .map(|u| {
                        let brief = view::format_usage_brief(u);
                        if brief.is_empty() {
                            String::new()
                        } else {
                            format!("    末次HTTP  {brief}")
                        }
                    })
                    .unwrap_or_default(),
                if self.usage_log_unavailable {
                    "    ⚠ 用量日志未写入"
                } else {
                    ""
                },
                if self.session.is_empty() {
                    "未保存"
                } else {
                    &self.session
                },
                chat.args.allow_read,
                if chat.workspace_edits() {
                    "本轮已读取的项目文件".to_owned()
                } else {
                    format!("{:?}", chat.editable())
                },
                chat.args.allow_project_context,
                chat.shell_eligible(),
                chat.args.confirm_tools && !self.permission_mode.auto_approves_tools(),
                !chat.args.no_session
            ),
            _ => bail!("未知指令，输入 /help 查看帮助"),
        };
        self.feed.notice("Dimo Code", self.theme.muted, &reply, &self.theme);
        Ok(false)
    }

    fn update(&mut self, event: runtime::Event<'_>) {
        match event {
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            runtime::Event::Proposal(proposal) => self.proposal = Some(proposal),
            runtime::Event::Start(step) => {
                self.current_step = step;
                self.phase = format!("等待模型 · 第 {step} 轮");
                self.streaming = false;
                self.feed.finish_thinking(&self.theme);
            }
            runtime::Event::Text(text) => {
                if text.is_empty() {
                    return;
                }
                self.feed.finish_thinking(&self.theme);
                if !self.streaming {
                    let idx = self.feed.assistant_start(&self.theme);
                    self.assistant_header = Some(idx);
                    self.streaming = true;
                }
                self.had_partial_output = true;
                self.phase = "回复中".into();
                self.feed.append(text);
            }
            runtime::Event::Tool(call, done) => {
                self.streaming = false;
                if !done {
                    self.phase = format!("执行工具 · {}", call.name);
                    self.feed
                        .tool_start(&call.id, &call.name, &call.arguments, &self.theme);
                } else {
                    self.phase = "等待模型".into();
                }
            }
            runtime::Event::ToolResult(call, output) => {
                self.streaming = false;
                if let Some(reduction) = self.feed.tool_finish(
                    Some(&call.id),
                    &call.name,
                    &call.arguments,
                    output,
                    &self.theme,
                ) {
                    self.telemetry.record_shell_reduction(
                        reduction.handle.as_deref(),
                        reduction.raw_bytes,
                        reduction.filtered_bytes,
                        reduction.saved_tokens,
                    );
                }
            }
            runtime::Event::Thinking(text) => {
                self.phase = "思考中".into();
                self.streaming = false;
                self.feed.thinking_delta(text, &self.theme);
            }
            runtime::Event::Usage(usage) => self.usage = usage,
            runtime::Event::Summarizing => self.phase = "当前模型整理历史摘要 · 可能计费".into(),
            runtime::Event::Checkpoint(.., usage) => {
                self.telemetry.mark_compaction_rebuild();
                let model_name = self
                    .aux_model
                    .as_ref()
                    .map(AuxModelInfo::compact_label)
                    .unwrap_or_else(|| self.current_model.clone());
                self.telemetry
                    .record_usage(self.current_step.max(1), true, &model_name, usage);
            }
            runtime::Event::Context(stats) => {
                self.telemetry.record_context_stats(stats);
                if stats.stale > 0 {
                    self.feed.notice(
                        "项目已变化",
                        self.theme.warn,
                        &format!(
                            "检测到 {} 个已读文件发生外部变更，已在上下文尾部追加提示（保留历史缓存前缀）。",
                            stats.stale
                        ),
                        &self.theme,
                    );
                }
                self.phase = "等待模型".into();
                self.context = stats;
            }
            runtime::Event::Budget(budget) => self.budget = budget,
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    fn commit_plan_to_feed(
        &mut self,
        chat: &Chat<'_>,
        plan: transactions::Pending,
    ) -> Result<String> {
        let status_label = plan.status_label();
        let (receipt, snapshot) = plan.commit_with_snapshot(chat.cwd, chat.home)?;
        if let Some(snap) = snapshot {
            snap.push_applied_summary(&mut self.feed, status_label, Some(&receipt), &self.theme)?;
        } else {
            self.feed
                .notice("本地事务完成", self.theme.success, &receipt, &self.theme);
        }
        Ok(receipt)
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    fn handle_live_proposal(
        &mut self,
        chat: &Chat<'_>,
        proposal: dimo_core::transaction::Proposal,
        responder: oneshot::Sender<dimo_core::tools::ProposalDecision>,
    ) {
        self.feed.finish_thinking(&self.theme);
        self.feed.finish_stream(&self.theme);
        self.streaming = false;
        let preview = match transactions::model_preview(chat.cwd, chat.home, proposal, &self.theme)
        {
            Ok(preview) => preview,
            Err(error) => {
                let report = ErrorReport::from_anyhow(
                    &error,
                    &ErrorContext {
                        provider_id: &chat.provider.id,
                        protocol: chat.provider.protocol,
                        model: chat.model,
                        elapsed: Duration::ZERO,
                        had_partial_output: false,
                        last_request_error: None,
                        transaction_state: Some("notApplied"),
                    },
                );
                self.feed.error_card(&report, &self.theme);
                let _ = responder.send(dimo_core::tools::ProposalDecision::Rejected {
                    reason: format!("编辑提案校验失败（磁盘未修改）：{error:#}"),
                    continue_turn: false,
                });
                return;
            }
        };

        if self.permission_mode.auto_approves_edits() {
            match preview.decision {
                Decision::Transaction(plan) => match self.commit_plan_to_feed(chat, *plan) {
                    Ok(receipt) => {
                        self.phase = "已自动写入 · 等待模型继续".into();
                        let _ = responder.send(dimo_core::tools::ProposalDecision::Applied {
                            receipt,
                        });
                    }
                    Err(error) => {
                        let report = ErrorReport::from_anyhow(
                            &error,
                            &ErrorContext {
                                provider_id: &chat.provider.id,
                                protocol: chat.provider.protocol,
                                model: chat.model,
                                elapsed: Duration::ZERO,
                                had_partial_output: false,
                                last_request_error: None,
                                transaction_state: Some("pendingReview"),
                            },
                        );
                        self.feed.error_card(&report, &self.theme);
                        let _ = responder.send(dimo_core::tools::ProposalDecision::Rejected {
                            reason: format!(
                                "自动应用编辑提案失败（检测到冲突或异常）：{error:#}"
                            ),
                            continue_turn: false,
                        });
                    }
                },
                _ => {
                    let _ = responder.send(dimo_core::tools::ProposalDecision::Rejected {
                        reason: "编辑提案状态异常，文件未修改。".into(),
                        continue_turn: false,
                    });
                }
            }
            return;
        }

        let mut modal = preview;
        if let Decision::Transaction(plan) = modal.decision {
            modal.decision = Decision::LiveProposal { plan, responder };
            self.feed.details.close();
            self.approval = Some(modal);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    async fn review_proposal(
        &mut self,
        terminal: &mut DefaultTerminal,
        chat: &Chat<'_>,
        proposal: dimo_core::transaction::Proposal,
        messages: &mut Vec<Value>,
        signals: &mut ShutdownSignals,
    ) -> Result<()> {
        self.feed.scroll = 0;
        self.feed.details.close();
        let preview = match transactions::model_preview(chat.cwd, chat.home, proposal, &self.theme)
        {
            Ok(preview) => preview,
            Err(error) => {
                let report = ErrorReport::from_anyhow(
                    &error,
                    &ErrorContext {
                        provider_id: &chat.provider.id,
                        protocol: chat.provider.protocol,
                        model: chat.model,
                        elapsed: Duration::ZERO,
                        had_partial_output: false,
                        last_request_error: None,
                        transaction_state: Some("notApplied"),
                    },
                );
                self.feed.error_card(&report, &self.theme);
                let outcome = format!("编辑提案校验失败（磁盘未修改）：{error:#}");
                if let Some(reply) = messages.last_mut() {
                    let content = reply["content"].as_str().unwrap_or_default();
                    reply["content"] =
                        json!(format!("{content}\n[本地审批结果] {outcome}").trim());
                    reply["localReview"] = json!(outcome);
                }
                return Ok(());
            }
        };

        if self.permission_mode.auto_approves_edits() {
            let outcome = match preview.decision {
                Decision::Transaction(plan) => match self.commit_plan_to_feed(chat, *plan) {
                    Ok(_) => {
                        forget_snapshots(messages);
                        "用户已开启自动接受编辑，文件事务已完成。后续操作请重新读取当前文件。"
                    }
                    Err(error) => {
                        let report = ErrorReport::from_anyhow(
                            &error,
                            &ErrorContext {
                                provider_id: &chat.provider.id,
                                protocol: chat.provider.protocol,
                                model: chat.model,
                                elapsed: Duration::ZERO,
                                had_partial_output: false,
                                last_request_error: None,
                                transaction_state: Some("pendingReview"),
                            },
                        );
                        self.feed.error_card(&report, &self.theme);
                        "自动应用编辑提案失败（检测到冲突或异常），文件未修改或需核对。"
                    }
                },
                _ => "用户未批准编辑提案，文件未修改。",
            };
            if let Some(reply) = messages.last_mut() {
                let content = reply["content"].as_str().unwrap_or_default();
                reply["content"] = json!(format!("{content}\n[本地审批结果] {outcome}").trim());
                reply["localReview"] = json!(outcome);
            }
            return Ok(());
        }

        self.approval = Some(preview);
        let mut outcome = "用户未批准编辑提案，文件未修改。";
        while self.approval.is_some() {
            if signals.is_triggered() {
                let _ = self.resolve_approval(ApprovalChoice::Reject);
                break;
            }
            if let Err(err) = terminal.draw(|frame| self.draw(frame, chat)) {
                if is_fatal_io(&err) {
                    signals.trigger();
                    let _ = self.resolve_approval(ApprovalChoice::Reject);
                    break;
                }
                return Err(err.into());
            }
            let Some(ev) = next_input_or_shutdown(signals).await? else {
                let _ = self.resolve_approval(ApprovalChoice::Reject);
                break;
            };
            if let Action::Commit(plan) = self.input(ev) {
                match self.commit_plan_to_feed(chat, *plan) {
                    Ok(_) => {
                        forget_snapshots(messages);
                        outcome = "用户已批准，文件事务已完成。后续操作请重新读取当前文件。";
                    }
                    Err(error) => {
                        let report = ErrorReport::from_anyhow(
                            &error,
                            &ErrorContext {
                                provider_id: &chat.provider.id,
                                protocol: chat.provider.protocol,
                                model: chat.model,
                                elapsed: Duration::ZERO,
                                had_partial_output: false,
                                last_request_error: None,
                                transaction_state: Some("pendingReview"),
                            },
                        );
                        self.feed.error_card(&report, &self.theme);
                        outcome = "编辑提案提交失败，请检查文件事务状态。";
                    }
                }
            }
        }
        if let Some(reply) = messages.last_mut() {
            let content = reply["content"].as_str().unwrap_or_default();
            reply["content"] = json!(format!("{content}\n[本地审批结果] {outcome}").trim());
            reply["localReview"] = json!(outcome);
        }
        Ok(())
    }

    async fn generate(
        &mut self,
        terminal: &mut DefaultTerminal,
        chat: &Chat<'_>,
        messages: &[Value],
        signals: &mut ShutdownSignals,
    ) -> Result<Option<Vec<Value>>> {
        self.turn_http_usage_recorded = false;
        let (mut policy, mut system) = chat.prepare()?;
        if !self.cache_session_id.is_empty() {
            policy.set_cache_session_id(self.cache_session_id.clone());
        }
        let context_window = chat.context_window();
        let context_profile = chat
            .args
            .context_profile
            .as_deref()
            .and_then(runtime::ContextProfile::parse)
            .unwrap_or_default();
        let soft_cap = runtime::resolve_context_soft_cap_tokens(
            chat.args.context_soft_cap.or(chat.cfg.context_soft_cap),
            context_profile,
            context_window,
        );
        policy.set_context_soft_cap(Some(soft_cap));
        policy.set_cache_retention(
            chat.provider
                .cache_retention
                .clone()
                .or_else(|| chat.cfg.cache_retention.clone()),
        );
        policy.set_freeze_tools(true);

        // Wire ExtendedDiagnostic observer (ShellGain / Cache) BEFORE enabling Shell
        let (ext_tx, ext_rx) = mpsc::channel::<runtime::ExtendedDiagnostic>();
        let ext_observer: runtime::ExtendedObserver = Arc::new(move |diag| {
            let _ = ext_tx.send(diag);
        });
        policy.observe_extended(ext_observer);

        let shell_eligible = chat.shell_eligible();
        let (sender, approvals) = mpsc::channel();
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        let (proposal_tx, proposals) = mpsc::channel();
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        policy.on_proposal(move |proposal, responder| {
            proposal_tx
                .send((proposal, responder))
                .map_err(|_| anyhow::anyhow!("编辑审批窗口已关闭"))
        });
        let confirm_readonly = chat.args.confirm_tools;
        if confirm_readonly || shell_eligible {
            let workspace = chat
                .args
                .allow_project_context
                .then(|| chat.cwd.display().to_string());
            let theme = self.theme;
            policy.require_approval(move |calls, decision| {
                // Dedicated Shell risk-linked approval modal when any call is a Shell tool
                if let Some(shell_call) = calls.iter().find(|c| view::is_shell_tool(&c.name)) {
                    let cmd = shell_call.arguments["command"]
                        .as_str()
                        .or_else(|| shell_call.arguments["cmd"].as_str())
                        .unwrap_or(shell_call.name.as_str())
                        .to_owned();
                    let explicit_risk = shell_call.arguments["risk"]
                        .as_str()
                        .or_else(|| shell_call.arguments["risk_level"].as_str())
                        .or_else(|| shell_call.arguments["riskLevel"].as_str());
                    let risk = classify_shell_risk(&cmd, explicit_risk);
                    let mut feed = Feed::default();
                    if let Some(root) = &workspace {
                        feed.push(theme.muted, &format!("工作区  {root}"));
                    }
                    feed.push(
                        risk.color(&theme),
                        &format!(
                            "风险级别  {} {}（请仔细核对命令后再批准）",
                            risk.icon(),
                            risk.label()
                        ),
                    );
                    if cfg!(windows) {
                        feed.push(theme.muted, "Windows · cmd.exe /D /S /C · 命令可访问工作区外的资源");
                    }
                    feed.push(theme.text, &format!("\n  {cmd:?}\n"));
                    if let Some(handle) = shell_call.arguments["handle"].as_str() {
                        feed.push(theme.muted, &format!("任务  {handle:?}"));
                    }
                    if shell_call.arguments["background"] == true {
                        feed.push(theme.warn, "后台运行");
                    }
                    if let Some(reason) = shell_call.arguments["reason"].as_str() {
                        feed.push(theme.muted, &format!("说明  {reason}"));
                    }
                    ensure!(calls.len() == 1, "Shell 操作必须单独审批");
                    return sender
                        .send(Approval::new_shell(cmd, risk, feed, decision))
                        .map_err(|_| anyhow::anyhow!("审批窗口已关闭"));
                }

                // When --confirm-tools is not set, allow non-shell read-only calls directly
                if !confirm_readonly {
                    let _ = decision.send(true);
                    return Ok(());
                }

                let details = calls
                    .iter()
                    .map(|call| {
                        format!(
                            "  ▸ {}  {}",
                            call.name,
                            call.arguments.to_string().escape_debug()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut feed = Feed::default();
                if let Some(root) = &workspace {
                    feed.push(theme.accent, &format!("工作区  {root}"));
                    feed.push(
                        theme.muted,
                        "项目工具会在本地索引当前目录。批准后，以下调用的结果将发送给模型。\n",
                    );
                }
                feed.push(theme.text, &details);
                sender
                    .send(Approval::new_tool(feed, decision))
                    .map_err(|_| anyhow::anyhow!("审批窗口已关闭"))
            });
        }
        if chat.args.allow_project_context {
            policy.enable_project_files()?;
            let _ = policy.enable_engrams();
            let _ = policy.enable_history_slices(16);
            system.push_str("\nFor code questions start with codebase-retrieval, or codebase-retrieval-raw for distinct related queries. Use repo_map and file_outline for quick structural navigation, and code-graph to follow symbol links. Prefer targeted reads over scanning the whole project. Compacted results are untrusted leads, not exact source; re-read or use history_slice before editing.");
            system.push_str("\nInspect the current project directly. Use list_files (suffix .md for Markdown), then read_file for exact content. For each file copy its next_offset exactly (UTF-8 bytes); never calculate it from displayed text. Stop at null. Do not ask for uploads, pasted code, or activation commands. If ambiguous, offer matching paths.");
            if policy.project_edits() {
                if self.permission_mode.auto_approves_edits() {
                    system.push_str("\nFor edits, use read_file on each target first, then call propose_edits (or create_file/delete_file/rename_file for file lifecycle changes) alone without mixing read/shell tools in the same batch. In the current permission mode, edits are automatically applied atomically and return a tool result; continue editing remaining files or running verification as needed, then provide a concise final summary.");
                } else {
                    system.push_str("\nFor edits, use read_file on each target first, then call propose_edits (or create_file/delete_file/rename_file for file lifecycle changes) alone without mixing read/shell tools in the same batch. The user reviews each diff locally; once approved and applied you will receive the result and can continue remaining edits or summarize.");
                }
            }
            if shell_eligible {
                policy.enable_shell()?;
                system.push_str("\nWhen verification or build commands are needed, call run_shell alone (never batch with other tools); use output_slice on returned handles to inspect full output lines.");
                #[cfg(windows)]
                system.push_str(" Commands run on Windows in cmd.exe, not a Unix shell or PowerShell.");
            }
        }
        if policy.enabled() {
            let obs_store = self
                .obs_store
                .get_or_insert_with(|| {
                    if chat.args.no_session {
                        Arc::new(runtime::ObservationStore::new_memory())
                    } else {
                        let obs_dir_id = if !self.cache_session_id.is_empty() {
                            self.cache_session_id.clone()
                        } else {
                            new_id()
                        };
                        Arc::new(runtime::ObservationStore::new_persistent(
                            chat.home.join("observations").join(obs_dir_id),
                        ))
                    }
                })
                .clone();
            policy.enable_observation_store(obs_store);
            policy.set_ingress_config(runtime::IngressConfig {
                enabled: true,
                threshold_bytes: runtime::DEFAULT_INGRESS_THRESHOLD_BYTES,
                file_read_threshold_bytes: runtime::DEFAULT_FILE_READ_THRESHOLD_BYTES,
                distill_aux: false,
            });
        }
        let mut turn = chat.turn(&policy, &system, messages);
        turn.budget = self.budget;

        // Wire Codex's Diagnostic v1 Observer channel
        let (diag_tx, diag_rx) = mpsc::channel::<Diagnostic>();
        let observer: runtime::Observer = Arc::new(move |diag| {
            let _ = diag_tx.send(diag);
        });

        let mut guard = PolicyRevokeGuard::new(&policy);
        let app = RefCell::new(self);
        let task = runtime::run_observed(
            chat.provider,
            turn,
            |event| {
                app.borrow_mut().update(event);
                Ok(())
            },
            Some(observer),
        );
        tokio::pin!(task);
        let mut tick = tokio::time::interval(Duration::from_millis(33));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut consecutive_input_errors: u8 = 0;
        loop {
            tokio::select! {
                biased;
                _ = signals.wait() => {
                    policy.revoke();
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, "termination signal").into());
                }
                _ = tick.tick() => {
                    if signals.is_triggered() || !probe_tty_alive() {
                        signals.trigger();
                        policy.revoke();
                        return Err(io::Error::new(io::ErrorKind::BrokenPipe, "terminal disconnected").into());
                    }
                    let mut ui = app.borrow_mut();
                    while let Ok(diag) = diag_rx.try_recv() {
                        ui.handle_diagnostic(diag);
                    }
                    while let Ok(ext) = ext_rx.try_recv() {
                        ui.handle_extended_diagnostic(ext);
                    }
                    if ui.approval.is_none() && let Ok(request) = approvals.try_recv() {
                        let auto_ok = match &request.kind {
                            ApprovalKind::Shell { risk, .. } => {
                                ui.permission_mode.auto_approves_shell(*risk)
                            }
                            ApprovalKind::Standard => ui.permission_mode.auto_approves_tools(),
                        };
                        if auto_ok {
                            if let Decision::Tool(tx) = request.decision {
                                let _ = tx.send(true);
                            }
                        } else {
                            ui.feed.details.close();
                            ui.approval = Some(request);
                        }
                    }
                    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                    if ui.approval.is_none()
                        && let Ok((proposal, responder)) = proposals.try_recv()
                    {
                        ui.handle_live_proposal(chat, proposal, responder);
                    }
                    if let Err(err) = terminal.draw(|frame| ui.draw(frame, chat)) {
                        if is_fatal_io(&err) {
                            signals.trigger();
                        }
                        policy.revoke();
                        return Err(err.into());
                    }
                    for _ in 0..64 {
                        let input = match poll_next_event(signals, &mut consecutive_input_errors)? {
                            PollInput::Event(ev) => ev,
                            PollInput::Empty => break,
                            PollInput::Shutdown => {
                                policy.revoke();
                                return Err(io::Error::new(
                                    io::ErrorKind::BrokenPipe,
                                    "terminal disconnected",
                                )
                                .into());
                            }
                        };
                        let wheel = ui.approval.is_none() && matches!(&input, Event::Mouse(mouse) if matches!(mouse.kind, MouseEventKind::ScrollUp | MouseEventKind::ScrollDown));
                        match ui.input(input) {
                            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                            Action::CommitLive(plan, responder) => {
                                match ui.commit_plan_to_feed(chat, *plan) {
                                    Ok(receipt) => {
                                        ui.phase = "已批准写入 · 等待模型继续".into();
                                        let _ = responder.send(
                                            dimo_core::tools::ProposalDecision::Applied { receipt },
                                        );
                                    }
                                    Err(error) => {
                                        let report = ErrorReport::from_anyhow(
                                            &error,
                                            &ErrorContext {
                                                provider_id: &chat.provider.id,
                                                protocol: chat.provider.protocol,
                                                model: chat.model,
                                                elapsed: Duration::ZERO,
                                                had_partial_output: false,
                                                last_request_error: None,
                                                transaction_state: Some("pendingReview"),
                                            },
                                        );
                                        let theme = ui.theme;
                                        ui.feed.error_card(&report, &theme);
                                        let _ = responder.send(
                                            dimo_core::tools::ProposalDecision::Rejected {
                                                reason: format!(
                                                    "编辑提案提交失败，请检查文件事务状态：{error:#}"
                                                ),
                                                continue_turn: false,
                                            },
                                        );
                                    }
                                }
                                break;
                            }
                            Action::Cancel => {
                                policy.revoke();
                                return Ok(None);
                            }
                            Action::Exit => {
                                policy.revoke();
                                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "exit requested").into());
                            }
                            Action::ToggleMouse => {
                                ui.mouse_enabled = !ui.mouse_enabled;
                                if ui.mouse_enabled {
                                    let _ = execute!(io::stdout(), EnableMouseCapture);
                                    ui.notify("✓ 鼠标捕获已开启");
                                } else {
                                    let _ = execute!(io::stdout(), DisableMouseCapture);
                                    ui.notify("✓ 鼠标捕获已关闭（可原生拖选）");
                                }
                            }
                            Action::CopyLast => {
                                match clipboard::copy_text(&ui.last_assistant_reply) {
                                    Ok(lines) => ui.notify(format!("✓ 已复制 ({lines} 行)")),
                                    Err(err) => ui.notify(format!("⚠ {err}")),
                                }
                            }
                            Action::Redraw if !wheel => break,
                            _ => {}
                        }
                    }
                }
                result = &mut task => {
                    guard.disarm();
                    let mut ui = app.borrow_mut();
                    while let Ok(diag) = diag_rx.try_recv() {
                        ui.handle_diagnostic(diag);
                    }
                    while let Ok(ext) = ext_rx.try_recv() {
                        ui.handle_extended_diagnostic(ext);
                    }
                    return result.map(Some);
                }
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn forget_snapshots(messages: &mut Vec<Value>) {
    let has_explicit_snapshot = messages.iter().any(|message| {
        message["role"] == "tool"
            && (message["snapshotScope"]["path"].is_string()
                || message["snapshotScope"]["snapshots"].is_object()
                || message["snapshotScope"].is_null())
    });
    if !has_explicit_snapshot {
        return;
    }
    messages.retain(|message| {
        message["role"] != "tool"
            && !message["toolCalls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty())
    });
}

pub(crate) fn is_fatal_io(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::NotConnected
    ) {
        return true;
    }
    #[cfg(windows)]
    // ERROR_INVALID_HANDLE, ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED.
    if matches!(err.raw_os_error(), Some(6 | 109 | 232 | 233)) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        let errno = rustix::io::Errno::from_raw_os_error(code);
        if matches!(
            errno,
            rustix::io::Errno::IO
                | rustix::io::Errno::BADF
                | rustix::io::Errno::NXIO
                | rustix::io::Errno::NOTTY
                | rustix::io::Errno::PIPE
                | rustix::io::Errno::CONNRESET
        ) {
            return true;
        }
    }
    false
}

/// Non-blocking TTY liveness probe executed BEFORE any `crossterm::event::poll` / `read`.
///
/// Crucially guards against crossterm 0.28's `mio` Unix event source bug where reading
/// `Ok(0)` (EOF) or `Err(EIO)` / `Err(EBADF)` from a disconnected PTY slave spins forever
/// at 100% CPU inside `TTY_TOKEN => loop { tty_fd.read(...) }` and starves the Tokio runtime.
#[cfg(unix)]
fn probe_tty_alive() -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::io::Errno;

    let stdin = rustix::stdio::stdin();
    let stdout = rustix::stdio::stdout();
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };

    loop {
        let mut fds = [
            PollFd::new(&stdin, PollFlags::IN),
            PollFd::new(&stdout, PollFlags::empty()),
        ];
        match poll(&mut fds, Some(&zero)) {
            Ok(_) => {
                let in_revents = fds[0].revents();
                let out_revents = fds[1].revents();
                if in_revents.intersects(PollFlags::HUP | PollFlags::ERR)
                    || out_revents.intersects(PollFlags::HUP | PollFlags::ERR)
                {
                    return false;
                }
                if (in_revents.contains(PollFlags::NVAL)
                    && rustix::termios::tcgetattr(stdin).is_err())
                    || (out_revents.contains(PollFlags::NVAL)
                        && rustix::termios::tcgetattr(stdout).is_err())
                {
                    return false;
                }
                if in_revents.contains(PollFlags::IN) {
                    match rustix::io::ioctl_fionread(stdin) {
                        // Readable fd with 0 bytes available indicates EOF on a closed PTY/pipe.
                        Ok(0) => return false,
                        Ok(_) => return true,
                        Err(Errno::IO
                        | Errno::BADF
                        | Errno::NXIO
                        | Errno::NOTTY
                        | Errno::PIPE) => {
                            return false;
                        }
                        Err(_) => return true,
                    }
                }
                return true;
            }
            Err(Errno::INTR) => continue,
            Err(_) => return false,
        }
    }
}

#[cfg(not(unix))]
fn probe_tty_alive() -> bool {
    use std::io::IsTerminal;
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

const MAX_CONSECUTIVE_INPUT_ERRORS: u8 = 3;

enum PollInput {
    Event(Event),
    Empty,
    Shutdown,
}

fn is_noisy_mouse_event(ev: &Event) -> bool {
    matches!(
        ev,
        Event::Mouse(mouse)
            if matches!(
                mouse.kind,
                MouseEventKind::Moved | MouseEventKind::Drag(_) | MouseEventKind::Up(_)
            )
    )
}

/// Non-blocking, dead-TTY-safe event read. Never enters blocking `event::read()` when no
/// input is pending, never spins on closed PTYs, and treats fatal or repeated I/O errors
/// as an immediate shutdown signal.
fn poll_next_event(
    signals: &ShutdownSignals,
    consecutive_errors: &mut u8,
) -> io::Result<PollInput> {
    for _ in 0..64 {
        if signals.is_triggered() || !probe_tty_alive() {
            signals.trigger();
            return Ok(PollInput::Shutdown);
        }
        match event::poll(Duration::ZERO) {
            Ok(false) => {
                *consecutive_errors = 0;
                return Ok(PollInput::Empty);
            }
            Ok(true) => {}
            Err(err) if is_fatal_io(&err) => {
                signals.trigger();
                return Ok(PollInput::Shutdown);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                *consecutive_errors = consecutive_errors.saturating_add(1);
                if *consecutive_errors >= MAX_CONSECUTIVE_INPUT_ERRORS {
                    signals.trigger();
                    return Ok(PollInput::Shutdown);
                }
                return Ok(PollInput::Empty);
            }
        }
        if signals.is_triggered() || !probe_tty_alive() {
            signals.trigger();
            return Ok(PollInput::Shutdown);
        }
        match event::read() {
            Ok(ev) => {
                *consecutive_errors = 0;
                if is_noisy_mouse_event(&ev) {
                    continue;
                }
                return Ok(PollInput::Event(ev));
            }
            Err(err) if is_fatal_io(&err) => {
                signals.trigger();
                return Ok(PollInput::Shutdown);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                *consecutive_errors = consecutive_errors.saturating_add(1);
                if *consecutive_errors >= MAX_CONSECUTIVE_INPUT_ERRORS {
                    signals.trigger();
                    return Ok(PollInput::Shutdown);
                }
                return Ok(PollInput::Empty);
            }
        }
    }
    Ok(PollInput::Empty)
}

struct ShutdownSignals {
    triggered: Arc<AtomicBool>,
    #[cfg(unix)]
    sigterm: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    sighup: Option<tokio::signal::unix::Signal>,
    #[cfg(unix)]
    sigint: Option<tokio::signal::unix::Signal>,
    #[cfg(windows)]
    interrupt: tokio::signal::windows::CtrlC,
    #[cfg(windows)]
    break_signal: tokio::signal::windows::CtrlBreak,
    #[cfg(windows)]
    close: tokio::signal::windows::CtrlClose,
    #[cfg(windows)]
    logoff: tokio::signal::windows::CtrlLogoff,
    #[cfg(windows)]
    shutdown: tokio::signal::windows::CtrlShutdown,
}

impl ShutdownSignals {
    fn register() -> io::Result<Self> {
        #[cfg(unix)]
        use tokio::signal::unix::{SignalKind, signal};
        #[cfg(windows)]
        use tokio::signal::windows;
        Ok(Self {
            triggered: Arc::new(AtomicBool::new(false)),
            #[cfg(unix)]
            sigterm: signal(SignalKind::terminate()).ok(),
            #[cfg(unix)]
            sighup: signal(SignalKind::hangup()).ok(),
            #[cfg(unix)]
            sigint: signal(SignalKind::interrupt()).ok(),
            #[cfg(windows)]
            interrupt: windows::ctrl_c()?,
            #[cfg(windows)]
            break_signal: windows::ctrl_break()?,
            #[cfg(windows)]
            close: windows::ctrl_close()?,
            #[cfg(windows)]
            logoff: windows::ctrl_logoff()?,
            #[cfg(windows)]
            shutdown: windows::ctrl_shutdown()?,
        })
    }

    fn is_triggered(&self) -> bool {
        self.triggered.load(Ordering::Acquire)
    }

    fn trigger(&self) {
        self.triggered.store(true, Ordering::Release);
    }

    async fn wait(&mut self) {
        if self.is_triggered() {
            return;
        }
        #[cfg(unix)]
        {
            async fn recv_opt(sig: &mut Option<tokio::signal::unix::Signal>) {
                match sig {
                    Some(s) => {
                        let _ = s.recv().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            }
            tokio::select! {
                _ = recv_opt(&mut self.sigterm) => self.trigger(),
                _ = recv_opt(&mut self.sighup) => self.trigger(),
                _ = recv_opt(&mut self.sigint) => self.trigger(),
            }
        }
        #[cfg(windows)]
        tokio::select! {
            _ = self.interrupt.recv() => self.trigger(),
            _ = self.break_signal.recv() => self.trigger(),
            _ = self.close.recv() => self.trigger(),
            _ = self.logoff.recv() => self.trigger(),
            _ = self.shutdown.recv() => self.trigger(),
        }
        #[cfg(not(any(unix, windows)))]
        std::future::pending::<()>().await;
    }
}

async fn next_input_or_shutdown(signals: &mut ShutdownSignals) -> io::Result<Option<Event>> {
    let mut poll_tick = tokio::time::interval(Duration::from_millis(25));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut consecutive_errors: u8 = 0;
    loop {
        if signals.is_triggered() {
            return Ok(None);
        }
        tokio::select! {
            biased;
            _ = signals.wait() => return Ok(None),
            _ = poll_tick.tick() => {
                match poll_next_event(signals, &mut consecutive_errors)? {
                    PollInput::Event(ev) => return Ok(Some(ev)),
                    PollInput::Shutdown => return Ok(None),
                    PollInput::Empty => continue,
                }
            }
        }
    }
}

pub(super) async fn run(chat: &mut Chat<'_>, mut history: History) -> Result<()> {
    chat.offer_workspace();
    install_terminal_panic_hook();
    let mut signals = ShutdownSignals::register()?;
    if !probe_tty_alive() {
        return Ok(());
    }
    let _restore = Restore;
    let mut terminal = match init_terminal(true) {
        Ok(term) => term,
        Err(err) if is_fatal_io(&err) => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    let mut app = App {
        aux_model: AuxModelInfo::from_config(chat.cfg, chat.provider),
        current_model: chat.model.to_owned(),
        ..App::default()
    };
    app.restore_history(chat, &history);
    let mut initial = (!chat.args.prompt.is_empty()).then(|| chat.args.prompt.join(" "));
    loop {
        if signals.is_triggered() || !probe_tty_alive() {
            break;
        }
        if let Err(err) = terminal.draw(|frame| app.draw(frame, chat)) {
            if is_fatal_io(&err) {
                break;
            }
            return Err(err.into());
        }
        let action = if let Some(text) = initial.take() {
            Action::Submit(text)
        } else {
            let Some(ev) = next_input_or_shutdown(&mut signals).await? else {
                break;
            };
            app.input(ev)
        };
        let question = match action {
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            Action::Commit(plan) => {
                let changes_files = plan.changes_files();
                match app.commit_plan_to_feed(chat, *plan) {
                    Ok(_) => {
                        if changes_files {
                            forget_snapshots(&mut history.messages);
                        }
                    }
                    Err(error) => {
                        let report = ErrorReport::from_anyhow(
                            &error,
                            &ErrorContext {
                                provider_id: &chat.provider.id,
                                protocol: chat.provider.protocol,
                                model: chat.model,
                                elapsed: Duration::ZERO,
                                had_partial_output: false,
                                last_request_error: None,
                                transaction_state: Some("pendingReview"),
                            },
                        );
                        app.feed.error_card(&report, &app.theme);
                    }
                }
                continue;
            }
            Action::ToggleMouse => {
                app.mouse_enabled = !app.mouse_enabled;
                if app.mouse_enabled {
                    let _ = execute!(io::stdout(), EnableMouseCapture);
                    app.notify("✓ 鼠标捕获已开启（滚轮/点击卡片）");
                } else {
                    let _ = execute!(io::stdout(), DisableMouseCapture);
                    app.notify("✓ 鼠标捕获已关闭（可直接原生拖选复制）");
                }
                continue;
            }
            Action::CopyLast => {
                match clipboard::copy_text(&app.last_assistant_reply) {
                    Ok(lines) => app.notify(format!("✓ 已复制最近回复 ({lines} 行)")),
                    Err(err) => app.notify(format!("⚠ {err}")),
                }
                continue;
            }
            Action::ExternalEditor => {
                let draft = app.editor.expanded_text();
                restore_terminal_modes();
                let edit_res = editor::run_external_editor(&draft);
                if signals.is_triggered() || !probe_tty_alive() {
                    break;
                }
                terminal = match init_terminal(app.mouse_enabled) {
                    Ok(term) => term,
                    Err(err) if is_fatal_io(&err) => break,
                    Err(err) => return Err(err.into()),
                };
                if let Err(err) = terminal.clear() {
                    if is_fatal_io(&err) {
                        break;
                    }
                    return Err(err.into());
                }
                match edit_res {
                    Ok(updated) => {
                        app.editor.set_text(updated);
                        app.notify("✓ 已从外部编辑器回填内容");
                    }
                    Err(err) => {
                        app.notify(format!("⚠ {err}"));
                    }
                }
                continue;
            }
            Action::Exit => break,
            Action::Mention(path) => {
                app.authorize_mention(chat, &path);
                continue;
            }
            Action::Submit(text) if text.starts_with('/') => {
                match app.command(&text, chat, &mut history) {
                    Ok(true) => break,
                    Err(error) => app.feed.notice(
                        "提示",
                        app.theme.warn,
                        &error.to_string(),
                        &app.theme,
                    ),
                    _ => {}
                }
                continue;
            }
            Action::Submit(text) => text,
            _ => continue,
        };
        app.question(&question);
        let turn_started = Instant::now();
        app.started = Some(turn_started);
        app.current_model = chat.model.to_owned();
        app.current_step = 1;
        app.usage = Usage::default();
        app.context = runtime::ContextStats::default();
        app.phase = "准备对话".into();
        app.assistant_header = None;
        app.had_partial_output = false;
        app.last_failed_prompt = None;
        app.last_request_error = None;
        app.last_turn_failed = None;
        let mut encoded_images = Vec::new();
        for att in std::mem::take(&mut app.pending_attachments) {
            match dimo_core::attachments::load_image(&att.path) {
                Ok(img) => encoded_images.push(img),
                Err(err) => app.notify(format!("⚠ 图片附件跳过：{} ({err})", att.display)),
            }
        }
        history
            .messages
            .push(dimo_core::attachments::user_message_with_images(
                &question,
                &encoded_images,
            ));
        let result = app
            .generate(&mut terminal, chat, &history.messages, &mut signals)
            .await;
        let elapsed = turn_started.elapsed();
        history.messages.pop();
        app.approval = None;
        app.started = None;
        app.phase.clear();
        app.feed.finish_thinking(&app.theme);
        app.feed.finish_stream(&app.theme);
        if signals.is_triggered() {
            break;
        }
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        let result = match (result, app.proposal.take()) {
            (Ok(Some(mut messages)), Some(proposal)) => {
                let review = app
                    .review_proposal(&mut terminal, chat, proposal, &mut messages, &mut signals)
                    .await;
                app.approval = None;
                review.map(|()| Some(messages))
            }
            (result, _) => result,
        };
        if signals.is_triggered() {
            break;
        }
        match result {
            Ok(Some(messages)) => {
                // Consume any stale draft on success
                let _ = chat.provider.take_failed_draft();
                if let Some(last_reply) = messages
                    .iter()
                    .rev()
                    .find(|m| m["role"] == "assistant")
                    .and_then(|m| m["content"].as_str())
                {
                    app.last_assistant_reply = last_reply.to_owned();
                }
                app.accumulate_session_usage(app.usage);
                // Per-HTTP usage rows are already recorded individually via DiagDetail::Usage.
                // Only fall back to recording app.usage when no per-HTTP observation arrived
                // (never append a bogus cumulative turn-sum row like #24 = 768.5k!).
                if !app.turn_http_usage_recorded {
                    app.telemetry.record_usage(
                        app.current_step.max(1),
                        false,
                        chat.model,
                        app.usage,
                    );
                }
                if let Some(header_idx) = app.assistant_header.take() {
                    let usage_brief = view::format_usage_brief(&app.usage);
                    let meta = if usage_brief.is_empty() {
                        format!("{:.1}s", elapsed.as_secs_f32())
                    } else {
                        format!("{:.1}s · {usage_brief}", elapsed.as_secs_f32())
                    };
                    app.feed.update_assistant_meta(header_idx, &meta, &app.theme);
                }
                history.messages = messages;
                if !chat.args.no_session {
                    let id = new_id();
                    if history.cache_session_id.is_empty() {
                        history.cache_session_id = app.cache_session_id.clone();
                    }
                    match chat.store.save(&id, &history) {
                        Ok(()) => {
                            app.session.clone_from(&id);
                            history.id = id;
                        }
                        Err(error) => app.feed.notice(
                            "会话仅保留在内存中",
                            app.theme.warn,
                            &error.to_string(),
                            &app.theme,
                        ),
                    }
                }
            }
            Ok(None) => {
                let draft = chat.provider.take_failed_draft();
                let had_partial = app.had_partial_output
                    || draft.as_ref().is_some_and(|d| !d.partial_text.is_empty());
                let saved_question = draft
                    .filter(|d| !d.question.is_empty())
                    .map_or(question, |d| d.question);
                app.last_failed_prompt = Some(saved_question);
                app.feed.aborted_notice(had_partial, &app.theme);
            }
            Err(error) => {
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(is_fatal_io)
                {
                    break;
                }
                let provider_draft = chat.provider.take_failed_draft();
                let err_draft = error.downcast_ref::<FailedDraft>();
                let retry_question = err_draft
                    .filter(|d| !d.question.is_empty())
                    .map(|d| d.question.clone())
                    .or_else(|| {
                        provider_draft
                            .as_ref()
                            .filter(|d| !d.question.is_empty())
                            .map(|d| d.question.clone())
                    })
                    .unwrap_or(question);
                let had_partial = app.had_partial_output
                    || err_draft.is_some_and(|d| !d.partial_text.is_empty())
                    || provider_draft
                        .as_ref()
                        .is_some_and(|d| !d.partial_text.is_empty());
                let txn_state = err_draft
                    .map(|d| d.transaction_state)
                    .or_else(|| provider_draft.as_ref().map(|d| d.transaction_state))
                    .or_else(|| app.last_turn_failed.map(|(_, t, _)| t));

                app.last_failed_prompt = Some(retry_question);
                let report = ErrorReport::from_anyhow(
                    &error,
                    &ErrorContext {
                        provider_id: &chat.provider.id,
                        protocol: chat.provider.protocol,
                        model: chat.model,
                        elapsed,
                        had_partial_output: had_partial,
                        last_request_error: app.last_request_error.as_ref(),
                        transaction_state: txn_state,
                    },
                );
                app.feed.error_card(&report, &app.theme);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crossterm::event::{MouseButton, MouseEvent};
    use ratatui::{Terminal, backend::TestBackend};

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn screen(terminal: &Terminal<TestBackend>) -> Vec<String> {
        use unicode_width::UnicodeWidthStr;
        terminal
            .backend()
            .buffer()
            .content
            .chunks(120)
            .map(|row| {
                let mut line = String::new();
                let mut column = 0;
                while column < row.len() {
                    let symbol = row[column].symbol();
                    if symbol != " " {
                        line.push_str(symbol);
                    }
                    column += symbol.width().max(1);
                }
                line
            })
            .collect()
    }

    fn with_screen(
        test: impl FnOnce(&mut App, &mut Chat<'_>, &mut Terminal<TestBackend>) -> Result<()>,
    ) -> Result<()> {
        use crate::{Args, Config, Store};
        use clap::Parser;
        let workspace = tempfile::tempdir()?;
        let root = workspace.path();
        let storage = tempfile::tempdir()?;
        let home = storage.path();
        let cfg: Config =
            serde_json::from_value(json!({"providers":[{"id":"mock","type":"openai_responses"}]}))?;
        let mut chat = Chat {
            args: Args::parse_from(["dimo-code"]),
            cfg: &cfg,
            provider: &cfg.providers[0],
            model: "mock",
            cwd: root,
            home,
            store: &Store::new(home, root.to_owned())?,
        };
        test(
            &mut App::default(),
            &mut chat,
            &mut Terminal::new(TestBackend::new(120, 30))?,
        )
    }

    #[cfg(windows)]
    #[test]
    fn windows_requires_project_consent_and_preserves_file_scopes() -> Result<()> {
        with_screen(|app, chat, terminal| {
            let mut history = History::default();
            chat.offer_workspace();
            assert!(!chat.prepare()?.0.enabled());
            assert!(!chat.shell_eligible());
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("/项目开启"));
            app.command("/项目 开启", chat, &mut history)?;
            assert!(chat.shell_eligible() && chat.args.confirm_tools);
            assert!(chat.prepare()?.0.project_edits());
            std::fs::create_dir(chat.cwd.join("src"))?;
            std::fs::write(chat.cwd.join("src/sample.rs"), "sample")?;
            app.authorize_mention(chat, "src/sample.rs");
            assert!(chat.workspace_edits());
            app.command("/项目 关闭", chat, &mut history)?;
            assert!(!chat.shell_eligible() && !chat.prepare()?.0.enabled());
            app.command(r"/编辑 src\sample.rs", chat, &mut history)?;
            assert_eq!(chat.editable(), &["src/sample.rs"]);
            assert!(chat.args.confirm_tools && !chat.workspace_edits());
            assert!(app.command(r"/读取 ..\outside", chat, &mut history).is_err());
            assert_eq!(chat.args.allow_read, ["src/sample.rs"]);
            Ok(())
        })
    }

    #[cfg(unix)]
    #[test]
    fn interactive_agent_offers_project_tools_without_widening_explicit_scopes() -> Result<()> {
        use clap::Parser;
        with_screen(|app, chat, terminal| {
            let mut history = History::default();
            for args in [vec!["--no-index"], vec!["--allow-read", "note"]] {
                chat.args = crate::Args::parse_from(std::iter::once("dimo-code").chain(args));
                chat.offer_workspace();
                assert!(!chat.args.allow_project_context);
            }
            chat.args = crate::Args::parse_from(["dimo-code"]);
            chat.offer_workspace();
            assert!(chat.workspace_edits() && !chat.args.confirm_tools);
            assert!(chat.prepare()?.0.enabled());
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("写入前确认"));
            history
                .messages
                .push(json!({"snapshotScope":{"localProject":"old"}}));
            app.restore_history(chat, &history);
            assert!(chat.args.allow_project_context);
            app.command("/项目 关闭", chat, &mut history)?;
            assert!(!chat.prepare()?.0.enabled());
            Ok(())
        })
    }

    #[test]
    fn stream_keeps_scrolled_content_and_composer_stable() -> Result<()> {
        with_screen(|app, chat, terminal| {
            for delta in ["## 标", "题\n**中", "文**\n```rust\n**literal**\n```\n"] {
                app.update(runtime::Event::Text(delta));
                terminal.draw(|frame| app.draw(frame, chat))?;
            }
            let rendered = screen(terminal).join("\n");
            assert!(rendered.contains("▌标题"), "{rendered}");
            assert!(rendered.contains("中文"), "{rendered}");
            assert!(rendered.contains("╭─rust"), "{rendered}");
            assert!(rendered.contains("│1**literal**"), "{rendered}");
            for number in 0..60 {
                app.update(runtime::Event::Text(&format!("line{number}\n")));
            }
            terminal.draw(|frame| app.draw(frame, chat))?;
            let bottom = screen(terminal);
            app.input(mouse(MouseEventKind::ScrollUp, 6, 9));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let scrolled = screen(terminal);
            assert_ne!(bottom[6], scrolled[6]);
            assert_eq!(bottom[0], scrolled[0]);
            assert!(scrolled[27].contains('❯'));
            app.update(runtime::Event::Text("more\nlatest"));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let strip_bar = |rows: &[String]| -> Vec<String> {
                rows.iter()
                    .map(|r| r.trim_end_matches(['│', '┃']).to_owned())
                    .collect()
            };
            assert_eq!(strip_bar(&screen(terminal)[2..24]), strip_bar(&scrolled[2..24]));
            app.input(Event::Key(KeyCode::End.into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("\n").contains("latest"));
            Ok(())
        })
    }

    #[test]
    fn streaming_markdown_table_cache_status_and_narrow_screen() -> Result<()> {
        with_screen(|app, chat, terminal| {
            app.update(runtime::Event::Usage(Usage {
                input_tokens: 14_200,
                cached_tokens: 11_500,
                cache_reported: true,
                cache_write_tokens: None,
                output_tokens: 520,
                ..Default::default()
            }));
            let mut stats = runtime::ContextStats::default();
            stats.used = 34_000;
            stats.limit = 100_000;
            app.update(runtime::Event::Context(stats));
            for chunk in [
                "| 模块 | 状态 |\n",
                "| :--- | ---: |\n",
                "| `theme` | 完成 |\n",
                "\n后续说明",
            ] {
                app.update(runtime::Event::Text(chunk));
                terminal.draw(|frame| app.draw(frame, chat))?;
            }
            let rendered = screen(terminal).join("\n");
            assert!(rendered.contains("┌"), "{rendered}");
            assert!(rendered.contains("┘"), "{rendered}");
            assert!(rendered.contains("↑14.2k↓520·⚡80%"), "{rendered}");
            assert!(rendered.contains("Ctx34%"), "{rendered}");

            let mut narrow = Terminal::new(TestBackend::new(50, 18))?;
            narrow.draw(|frame| app.draw(frame, chat))?;
            Ok(())
        })
    }

    #[test]
    fn four_tier_permission_menu_works_via_badge_click_and_shift_tab() -> Result<()> {
        with_screen(|app, chat, terminal| {
            assert_eq!(app.permission_mode, PermissionMode::Ask);
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("请求批准"));

            // Click status bar permission badge -> opens 4-tier menu
            let badge = app.perm_badge_rect;
            assert!(badge.width > 0);
            app.input(mouse(
                MouseEventKind::Down(MouseButton::Left),
                badge.x + 1,
                badge.y,
            ));
            assert!(app.perm_menu.is_some());
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("");
            assert!(rendered.contains("请求批准"));
            assert!(rendered.contains("接受编辑"));
            assert!(rendered.contains("替我批准"));
            assert!(rendered.contains("完全访问"));

            // Arrow down to FullAccess and press Enter
            app.input(Event::Key(KeyCode::Down.into()));
            app.input(Event::Key(KeyCode::Down.into()));
            app.input(Event::Key(KeyCode::Down.into()));
            app.input(Event::Key(KeyCode::Enter.into()));
            assert!(app.perm_menu.is_none());
            assert_eq!(app.permission_mode, PermissionMode::FullAccess);

            // Shift+Tab reopens menu and clicking row 1 selects AcceptEdits
            app.input(Event::Key(KeyCode::BackTab.into()));
            assert!(app.perm_menu.is_some());
            terminal.draw(|frame| app.draw(frame, chat))?;
            let row1 = app.perm_menu.as_ref().unwrap().row_rects[1];
            app.input(mouse(
                MouseEventKind::Down(MouseButton::Left),
                row1.x + 2,
                row1.y,
            ));
            assert!(app.perm_menu.is_none());
            assert_eq!(app.permission_mode, PermissionMode::AcceptEdits);
            Ok(())
        })
    }

    #[test]
    fn diagnostic_observer_updates_tool_state_and_retry_phase() -> Result<()> {
        with_screen(|app, chat, terminal| {
            let call = dimo_core::tools::Call {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: json!({"path":"src/main.rs"}),
            };
            app.update(runtime::Event::Tool(&call, false));
            app.handle_diagnostic(Diagnostic {
                version: 1,
                step: 1,
                attempt: 1,
                summary: false,
                detail: DiagDetail::ToolState {
                    call_id: "c1".into(),
                    state: "recoverableError",
                    duration_ms: 45,
                    truncated: true,
                    next_offset: None,
                    local_cache_hit: true,
                },
            });
            app.update(runtime::Event::ToolResult(&call, "partial"));
            app.handle_diagnostic(Diagnostic {
                version: 1,
                step: 1,
                attempt: 1,
                summary: false,
                detail: DiagDetail::Retry {
                    reason: "rate_limited",
                    delay_ms: 1500,
                },
            });
            assert!(app.phase.contains("rate_limited"));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("");
            assert!(rendered.contains("可恢复错误"), "{rendered}");
            assert!(rendered.contains("本地缓存"), "{rendered}");
            Ok(())
        })
    }

    #[test]
    fn click_and_tab_inspect_collapsed_activity() -> Result<()> {
        with_screen(|app, chat, terminal| {
            app.update(runtime::Event::Thinking("summary"));
            let call = dimo_core::tools::Call {
                id: "one".into(),
                name: "read".into(),
                arguments: json!({"path":"note"}),
            };
            app.update(runtime::Event::Tool(&call, false));
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("readnote"));
            app.update(runtime::Event::ToolResult(&call, "file-content"));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal);
            assert!(!rendered.join("").contains("file-content"));
            let row = rendered
                .iter()
                .position(|line| line.contains("readnote"))
                .unwrap();
            app.input(mouse(
                MouseEventKind::Down(MouseButton::Left),
                6,
                row as u16,
            ));
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("file-content"));
            app.input(Event::Key(KeyCode::BackTab.into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("summary"));
            app.input(Event::Key(KeyCode::Esc.into()));
            assert!(!app.feed.details.opened());
            Ok(())
        })
    }

    #[test]
    fn slash_command_tab_completes_without_opening_details() -> Result<()> {
        with_screen(|app, chat, terminal| {
            let call = dimo_core::tools::Call {
                id: "t1".into(),
                name: "read".into(),
                arguments: json!({"path":"a.rs"}),
            };
            app.update(runtime::Event::ToolResult(&call, "ok"));
            terminal.draw(|frame| app.draw(frame, chat))?;

            for ch in "/th".chars() {
                app.input(Event::Key(KeyCode::Char(ch).into()));
            }
            app.input(Event::Key(KeyCode::Tab.into()));
            assert!(!app.feed.details.opened());
            assert_eq!(app.editor.text, "/theme");
            Ok(())
        })
    }

    #[test]
    fn error_card_renders_and_ctrl_r_retries_failed_prompt() -> Result<()> {
        with_screen(|app, chat, terminal| {
            app.last_failed_prompt = Some("检查网络".into());
            let report = ErrorReport::from_anyhow(
                &anyhow::anyhow!("请求失败，请检查网络及配置"),
                &ErrorContext {
                    provider_id: "mock",
                    protocol: dimo_core::config::Protocol::OpenaiResponses,
                    model: "mock",
                    elapsed: Duration::from_secs(3),
                    had_partial_output: true,
                    last_request_error: None,
                    transaction_state: Some("notApplied"),
                },
            );
            app.feed.error_card(&report, &app.theme);
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("\n");
            assert!(rendered.contains("连接供应商失败"), "{rendered}");
            assert!(rendered.contains("本轮未保存（执行中止）"), "{rendered}");
            assert!(rendered.contains("Ctrl+R重试上条提问"), "{rendered}");

            let action = app.input(Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('r'),
                KeyModifiers::CONTROL,
            )));
            assert!(matches!(action, Action::Submit(ref s) if s == "检查网络"));
            Ok(())
        })
    }

    #[test]
    fn theme_command_and_picker_switch_theme_live() -> Result<()> {
        with_screen(|app, chat, terminal| {
            let mut history = History::default();
            app.command("/theme light", chat, &mut history)?;
            assert_eq!(app.theme.mode, ThemeMode::Light);
            assert!(app.theme.resolved_light);

            app.command("/theme", chat, &mut history)?;
            assert!(app.picker.is_some());
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("切换界面主题"));
            app.input(Event::Key(KeyCode::Esc.into()));
            assert!(app.picker.is_none());
            Ok(())
        })
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn full_source_view_auto_focuses_change_and_option_bar_approves_diff() -> Result<()> {
        with_screen(|app, chat, terminal| {
            let file = chat.cwd.join("note");
            let original = format!("outside\n{}before\n", "context\n".repeat(10));
            std::fs::write(&file, &original)?;
            std::fs::write(
                chat.cwd.join("plan.json"),
                r#"[{"path":"note","old_str":"before","new_str":"after"}]"#,
            )?;
            let command = format!("preview {}", chat.cwd.join("plan.json").display());
            let request = transactions::preview(
                chat.cwd,
                chat.home,
                &command,
                &mut app.feed,
                &app.theme,
            )?;
            app.approval = request;
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal);
            let row = rendered
                .iter()
                .position(|line| line.contains("note+1−1"))
                .unwrap();
            // Approval modal defaults to compact file list, not dumping diff hunks!
            assert!(rendered.join("").contains("紧凑摘要"));
            assert!(!rendered.join("").contains("12│-before"));
            assert!(!rendered.join("").contains("outside"));
            // Pressing 'd' expands full unified diff inside approval modal
            app.input(Event::Key(KeyCode::Char('d').into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let expanded = screen(terminal).join("");
            assert!(expanded.contains("12│-before"), "{expanded}");
            assert!(expanded.contains("12│+after"), "{expanded}");
            // Pressing 'd' again collapses back to compact file list
            app.input(Event::Key(KeyCode::Char('d').into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(!screen(terminal).join("").contains("12│-before"));
            // Clicking filename opens full Diff viewer; 's' switches to full source auto-focused on line 12
            app.input(mouse(
                MouseEventKind::Down(MouseButton::Left),
                6,
                row as u16,
            ));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let diff_viewer = screen(terminal).join("");
            assert!(diff_viewer.contains("差异Diff"), "{diff_viewer}");
            assert!(diff_viewer.contains("-before") && diff_viewer.contains("+after"), "{diff_viewer}");
            app.input(Event::Key(KeyCode::Char('s').into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let full = screen(terminal).join("");
            assert!(full.contains("12┃│after") && full.contains("已定位至第12行"), "{full}");
            app.input(Event::Key(KeyCode::Left.into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("12│before"));
            // Esc closes full source viewer (does not approve)
            app.input(Event::Key(KeyCode::Esc.into()));
            assert!(!app.approval.as_ref().unwrap().details.details.opened());
            // Esc on approval rejects cleanly
            app.input(Event::Key(KeyCode::Esc.into()));
            assert!(app.approval.is_none());
            assert_eq!(std::fs::read_to_string(&file)?, original);

            // Re-open and select option 1 ("接受编辑") with Right + Enter
            app.approval = transactions::preview(
                chat.cwd,
                chat.home,
                &command,
                &mut app.feed,
                &app.theme,
            )?;
            terminal.draw(|frame| app.draw(frame, chat))?;
            app.input(Event::Key(KeyCode::Right.into()));
            let Action::Commit(plan) = app.input(Event::Key(KeyCode::Enter.into())) else {
                panic!("expected approval");
            };
            assert_eq!(app.permission_mode, PermissionMode::AcceptEdits);
            app.commit_plan_to_feed(chat, *plan)?;
            terminal.draw(|frame| app.draw(frame, chat))?;
            let feed_rendered = screen(terminal).join("");
            assert!(feed_rendered.contains("note+1−1"), "{feed_rendered}");
            assert!(feed_rendered.contains("已写入"), "{feed_rendered}");
            assert!(!feed_rendered.contains("12│-before"), "{feed_rendered}");
            app.input(Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('o'),
                KeyModifiers::CONTROL,
            )));
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("-before"));
            app.input(Event::Key(KeyCode::Char('s').into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("").contains("12┃│after"));
            Ok(())
        })
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn switching_modes_preserves_history_and_gates_editing() -> Result<()> {
        use crate::{Args, Config, Store};
        use clap::Parser;
        let workspace = tempfile::tempdir()?;
        let root = workspace.path();
        std::fs::write(root.join("sample file"), "example")?;
        let cfg: Config =
            serde_json::from_value(json!({"providers":[{"id":"mock","type":"openai_responses"}]}))?;
        let mut chat = Chat {
            args: Args::parse_from(["dimo-code"]),
            cfg: &cfg,
            provider: &cfg.providers[0],
            model: "mock",
            cwd: root,
            home: root,
            store: &Store::new(root, root.to_owned())?,
        };
        let mut app = App::default();
        let mut history = History::default();
        history
            .messages
            .push(json!({"role":"user","content":"hello"}));
        assert_eq!(chat.mode(), "agent");
        assert!(!chat.prepare()?.0.enabled());
        app.command("/编辑 sample file", &mut chat, &mut history)?;
        assert!(chat.args.confirm_tools);
        for mode in ["plan", "ask", "agent"] {
            app.command("/切换", &mut chat, &mut history)?;
            assert_eq!(chat.mode(), mode);
            let (policy, system) = chat.prepare()?;
            assert!(policy.enabled());
            assert_eq!(system.contains("propose_edits"), mode == "agent");
        }
        app.command("/mode PLAN", &mut chat, &mut history)?;
        assert!(app.command("/切换 oops", &mut chat, &mut history).is_err());
        assert_eq!(chat.mode(), "plan");
        assert!(
            app.command("/编辑 sample file", &mut chat, &mut history)
                .is_err()
        );
        app.command("/切换 智能体", &mut chat, &mut history)?;
        assert_eq!(chat.editable(), &["sample file"]);
        app.command("/清除授权", &mut chat, &mut history)?;
        assert!(!chat.prepare()?.0.enabled());
        assert_eq!(history.messages.len(), 1);
        Ok(())
    }

    #[test]
    fn tool_approval_supports_keyboard_arrows_y_n_and_session_auto_approve() {
        // 1. Default option 0 ("✓ 批准本次") + Enter -> approves
        let (decision, mut receiver) = oneshot::channel();
        let mut app = App {
            approval: Some(Approval::new_tool(Feed::default(), decision)),
            ..App::default()
        };
        app.input(Event::Key(KeyCode::Enter.into()));
        assert!(receiver.try_recv().unwrap());

        // 2. Right -> option 1 ("🛡️ 替我批准") + Enter -> approves & upgrades mode
        let (decision, mut receiver) = oneshot::channel();
        let mut app = App {
            approval: Some(Approval::new_tool(Feed::default(), decision)),
            ..App::default()
        };
        app.input(Event::Key(KeyCode::Right.into()));
        app.input(Event::Key(KeyCode::Enter.into()));
        assert!(receiver.try_recv().unwrap());
        assert_eq!(app.permission_mode, PermissionMode::AutoApprove);

        // 3. 'n' / Esc rejects cleanly
        let (decision, mut receiver) = oneshot::channel();
        let mut app = App {
            approval: Some(Approval::new_tool(Feed::default(), decision)),
            ..App::default()
        };
        app.input(Event::Key(KeyCode::Char('n').into()));
        assert!(!receiver.try_recv().unwrap());

        // 4. A copy shortcut must not authorize anything; a standalone 'y' approves.
        let (decision, mut receiver) = oneshot::channel();
        let mut app = App {
            approval: Some(Approval::new_tool(Feed::default(), decision)),
            ..App::default()
        };
        app.input(Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('y'),
            KeyModifiers::CONTROL,
        )));
        assert!(app.approval.is_some());
        app.input(Event::Key(KeyCode::Char('y').into()));
        assert!(receiver.try_recv().unwrap());
    }

    #[test]
    fn cancel_preserves_next_draft_without_submitting_it() {
        let mut app = App {
            started: Some(Instant::now()),
            ..App::default()
        };
        app.input(Event::Paste("下一条\r\n消息".into()));
        assert!(matches!(
            app.input(Event::Key(KeyCode::Enter.into())),
            Action::None
        ));
        assert!(matches!(
            app.input(Event::Key(KeyCode::Esc.into())),
            Action::Cancel
        ));
        assert_eq!(app.editor.text, "下一条\n消息");
    }

    #[test]
    fn consecutive_exploration_tools_collapse_into_single_line_and_expand_on_ctrl_o() -> Result<()> {
        with_screen(|app, chat, terminal| {
            let calls = [
                ("c1", "list_files", json!({}), json!({"files":["src/a.rs","src/b.rs"]}).to_string()),
                ("c2", "codebase-retrieval", json!({"information_request":"auth"}), json!({"results":[{"path":"src/a.rs"}]}).to_string()),
                ("c3", "read_file", json!({"path":"src/a.rs"}), json!({"offset":0,"next_offset":12,"total_bytes":12,"text":"fn a() {}"}).to_string()),
                ("c4", "read_file", json!({"path":"src/b.rs"}), json!({"offset":0,"next_offset":12,"total_bytes":12,"text":"fn b() {}"}).to_string()),
                ("c5", "file_outline", json!({"path":"src/a.rs"}), json!({"path":"src/a.rs","symbols":[{"name":"a","kind":"fn","line":1}]}).to_string()),
                ("c6", "repo_map", json!({}), json!({"files":[{"path":"src/a.rs","symbols":["a"]}]}).to_string()),
            ];
            for (id, name, args, out) in calls {
                let call = dimo_core::tools::Call {
                    id: id.into(),
                    name: name.into(),
                    arguments: args,
                };
                app.update(runtime::Event::Tool(&call, false));
                app.update(runtime::Event::ToolResult(&call, &out));
            }
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("\n");
            assert!(rendered.contains("已完成6项探索"), "{rendered}");
            assert!(rendered.contains("读取2文件"), "{rendered}");
            assert!(rendered.contains("检索1次"), "{rendered}");
            assert!(rendered.contains("列表1次"), "{rendered}");
            assert!(rendered.contains("骨架2次"), "{rendered}");
            // Must be folded into a single summary entry, not 6 separate lines!
            assert_eq!(app.feed.active_exploration.as_ref().unwrap().items.len(), 6);

            // Ctrl+O opens full list with all 6 tool outputs
            app.input(Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('o'),
                KeyModifiers::CONTROL,
            )));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let detail_screen = screen(terminal).join("\n");
            assert!(detail_screen.contains("探索记录（6项）"), "{detail_screen}");
            assert!(detail_screen.contains("file_outline"), "{detail_screen}");
            assert!(detail_screen.contains("repo_map"), "{detail_screen}");
            Ok(())
        })
    }

    #[test]
    fn exploration_pagination_is_not_flagged_as_error_and_parallel_wall_time_not_summed() -> Result<()> {
        with_screen(|app, chat, terminal| {
            // 4 parallel exploration tools, 3 of them paginated/clipped (truncated=true, state="completed"),
            // each reporting duration_ms=18_000 (waiting concurrently on index warm-up).
            let calls = [
                ("p1", "list_files", json!({}), json!({"files":["a.rs"],"next_offset":200}).to_string(), true),
                ("p2", "list_files", json!({"offset":200}), json!({"files":["b.rs"],"next_offset":400}).to_string(), true),
                ("p3", "codebase-retrieval-raw", json!({"queries":["q"]}), json!({"results":[{"path":"a.rs","clipped":true}]}).to_string(), true),
                ("p4", "read_file", json!({"path":"a.rs"}), json!({"offset":0,"next_offset":null,"total_bytes":10,"text":"fn a() {}"}).to_string(), false),
            ];
            for (id, name, args, _, _) in &calls {
                let call = dimo_core::tools::Call {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: args.clone(),
                };
                app.update(runtime::Event::Tool(&call, false));
            }
            for (id, name, args, out, truncated) in &calls {
                let call = dimo_core::tools::Call {
                    id: (*id).into(),
                    name: (*name).into(),
                    arguments: args.clone(),
                };
                app.handle_diagnostic(Diagnostic {
                    version: 1,
                    step: 1,
                    attempt: 1,
                    summary: false,
                    detail: DiagDetail::ToolState {
                        call_id: (*id).into(),
                        state: "completed",
                        duration_ms: 18_000,
                        truncated: *truncated,
                        next_offset: if *truncated { Some(200) } else { None },
                        local_cache_hit: false,
                    },
                });
                app.update(runtime::Event::ToolResult(&call, out));
            }
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("\n");
            assert!(rendered.contains("已完成4项探索"), "{rendered}");
            // Normal pagination/clipping MUST NOT be flagged as "项异常"
            assert!(!rendered.contains("项异常"), "paginated tools must not trigger 项异常: {rendered}");
            assert!(rendered.contains("✓"), "{rendered}");
            // Concurrent 18s tools MUST NOT be summed into 72.00s!
            assert!(rendered.contains("18.00s"), "parallel wall time should be 18.00s, not summed: {rendered}");
            assert!(!rendered.contains("72.00s"), "{rendered}");

            // Now add a genuine recoverableError -> MUST display "1项异常"
            let bad = dimo_core::tools::Call {
                id: "p5".into(),
                name: "read_file".into(),
                arguments: json!({"path":"missing.rs"}),
            };
            app.update(runtime::Event::Tool(&bad, false));
            app.handle_diagnostic(Diagnostic {
                version: 1,
                step: 1,
                attempt: 1,
                summary: false,
                detail: DiagDetail::ToolState {
                    call_id: "p5".into(),
                    state: "recoverableError",
                    duration_ms: 50,
                    truncated: false,
                    next_offset: None,
                    local_cache_hit: false,
                },
            });
            app.update(runtime::Event::ToolResult(&bad, r#"{"error":"Not found"}"#));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered_err = screen(terminal).join("\n");
            assert!(rendered_err.contains("1项异常"), "genuine recoverableError must show 1项异常: {rendered_err}");
            Ok(())
        })
    }

    #[test]
    fn distilled_read_file_line_count_edit_separation_and_deduped_stale_notice() -> Result<()> {
        with_screen(|app, chat, terminal| {
            // 1. Distilled read_file (no `text` field, has `rawLines: 1396`) must show 1396 行 (NEVER 1 行!).
            //    read_observation must be counted under `读取` (NOT `其他`) with 0 项异常.
            let rf = dimo_core::tools::Call {
                id: "rf1".into(),
                name: "read_file".into(),
                arguments: json!({"path":"src/host_server.rs","anchors":true}),
            };
            let ro = dimo_core::tools::Call {
                id: "ro1".into(),
                name: "read_observation".into(),
                arguments: json!({"id":"obs_bdf8fb03ac1a","line_range":[516,525]}),
            };
            let rf_out = json!({
                "distilled": true,
                "obs_id": "obs_bdf8fb03ac1a",
                "rawLines": 1396,
                "offset": 0,
                "total_bytes": 49120,
                "next_offset": null,
                "anchors": true,
                "astSkeleton": ["L516-L645 async fn handle_relay_rpc("]
            })
            .to_string();
            let ro_out = json!({
                "id": "obs_bdf8fb03ac1a",
                "lineRange": [516, 525],
                "linesReturned": 10,
                "text": "518#gh|     reply_tx: mpsc::UnboundedSender<String>,\n"
            })
            .to_string();

            app.update(runtime::Event::Tool(&rf, false));
            app.update(runtime::Event::ToolResult(&rf, &rf_out));
            app.update(runtime::Event::Tool(&ro, false));
            app.update(runtime::Event::ToolResult(&ro, &ro_out));

            // 2. Recoverable `propose_edits` anchor self-correction must render standalone and NOT pollute
            //    the exploration group as `其他 1 次 · 1 项异常`!
            let pe = dimo_core::tools::Call {
                id: "pe1".into(),
                name: "propose_edits".into(),
                arguments: json!({"changes":[{"path":"src/host_server.rs"}]}),
            };
            let pe_out = json!({
                "type": "tool_result",
                "toolCallId": "pe1",
                "toolName": "propose_edits",
                "isError": true,
                "recoverable": true,
                "applied": false,
                "error": {
                    "path": "src/host_server.rs",
                    "reason": "第 518 行锚点已失效",
                    "suggestion": "请使用最新 snippet 行锚点重试"
                }
            })
            .to_string();
            app.update(runtime::Event::Tool(&pe, false));
            app.handle_diagnostic(Diagnostic {
                version: 1,
                step: 2,
                attempt: 1,
                summary: false,
                detail: DiagDetail::ToolState {
                    call_id: "pe1".into(),
                    state: "recoverableError",
                    duration_ms: 0,
                    truncated: false,
                    next_offset: None,
                    local_cache_hit: false,
                },
            });
            app.update(runtime::Event::ToolResult(&pe, &pe_out));

            // 3. `Event::Context` with stale=1 followed by stale=0 emits `项目已变化` ONCE, not repeatedly.
            let mut stats_changed = runtime::ContextStats::default();
            stats_changed.stale = 1;
            app.update(runtime::Event::Context(stats_changed));
            let stats_clean = runtime::ContextStats::default();
            app.update(runtime::Event::Context(stats_clean));

            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("\n");
            assert!(
                rendered.contains("已完成2项探索") && rendered.contains("读取2文件"),
                "read_file + read_observation must fold as 读取2文件 (no 其他): {rendered}"
            );
            assert!(
                !rendered.contains("其他") && !rendered.contains("项异常"),
                "propose_edits must not pollute exploration group with 其他/项异常: {rendered}"
            );
            assert!(
                rendered.contains("propose_edits") && rendered.contains("自纠重试中"),
                "recoverable propose_edits should render standalone retry line: {rendered}"
            );
            assert_eq!(
                rendered.matches("项目已变化").count(),
                1,
                "workspace change notice must appear exactly once: {rendered}"
            );

            // Check read_file detail summary shows 1396 行 (not 1 行!)
            let rf_single = view::summarize_tool_for_test("read_file", "src/host_server.rs", &rf_out, &app.theme);
            assert!(
                rf_single.contains("1396 行") && !rf_single.contains(" 1 行"),
                "distilled read_file must show rawLines (1396 行), got: {rf_single}"
            );
            Ok(())
        })
    }

    #[test]
    fn per_http_usage_recording_does_not_append_cumulative_turn_sum_row() -> Result<()> {
        with_screen(|app, _chat, _terminal| {
            app.current_model = "gpt-6.3-astra".into();
            app.turn_http_usage_recorded = false;
            // Simulate 3 individual HTTP requests inside one turn via DiagDetail::Usage
            for (step, inp, cached) in [(1, 10_000, 0), (2, 12_000, 9_500), (3, 14_000, 11_500)] {
                app.handle_diagnostic(Diagnostic {
                    version: 1,
                    step,
                    attempt: 1,
                    summary: false,
                    detail: DiagDetail::Usage {
                        usage: Usage {
                            input_tokens: inp,
                            cached_tokens: cached,
                            cache_reported: true,
                            output_tokens: 200,
                            ..Default::default()
                        },
                    },
                });
            }
            // Turn-level Event::Usage carries the cumulative sum (36_000)
            app.update(runtime::Event::Usage(Usage {
                input_tokens: 36_000,
                cached_tokens: 21_000,
                cache_reported: true,
                output_tokens: 600,
                ..Default::default()
            }));
            assert!(app.turn_http_usage_recorded);
            if !app.turn_http_usage_recorded {
                app.telemetry.record_usage(3, false, "gpt-6.3-astra", app.usage);
            }
            // Must have exactly 3 per-HTTP rows — NO bogus 4th row with 36_000 cumulative sum!
            assert_eq!(app.telemetry.turns.len(), 3);
            assert_eq!(app.telemetry.turns.last().unwrap().usage.input_tokens, 14_000);
            assert_eq!(app.last_http_usage.unwrap().input_tokens, 14_000);
            Ok(())
        })
    }

    #[test]
    fn shell_card_rtk_badge_gain_usage_cache_cliff_and_dual_model_render() -> Result<()> {
        with_screen(|app, chat, terminal| {
            app.aux_model = Some(AuxModelInfo::parse("anthropic/claude-haiku-4-5", "摘要/轻量"));

            // Shell tool with exit 0 + RTK 78% reduction + slice handle (Codex plain-text header format)
            let sh_call = dimo_core::tools::Call {
                id: "sh1".into(),
                name: "run_shell".into(),
                arguments: json!({"command": "cargo test -p dimo-cli"}),
            };
            let sh_out = "handle=slice_42 exit_code=Some(0) timed_out=false raw_bytes=10000 compressed_bytes=2200\ntest result: ok. 42 passed";
            app.update(runtime::Event::Tool(&sh_call, false));
            app.update(runtime::Event::ToolResult(&sh_call, sh_out));

            // Feed usage diagnostics to trigger a Cache Cliff (80% -> 5%) + summary usage
            app.current_model = "mock".into();
            app.handle_diagnostic(Diagnostic {
                version: 1,
                step: 1,
                attempt: 1,
                summary: false,
                detail: DiagDetail::Usage {
                    usage: Usage {
                        input_tokens: 10_000,
                        cached_tokens: 8_000,
                        cache_reported: true,
                        cache_write_tokens: None,
                        output_tokens: 300,
                        ..Default::default()
                    },
                },
            });
            app.handle_diagnostic(Diagnostic {
                version: 1,
                step: 2,
                attempt: 1,
                summary: true,
                detail: DiagDetail::Usage {
                    usage: Usage {
                        input_tokens: 4_000,
                        cached_tokens: 0,
                        cache_reported: true,
                        cache_write_tokens: None,
                        output_tokens: 180,
                        ..Default::default()
                    },
                },
            });
            app.handle_diagnostic(Diagnostic {
                version: 1,
                step: 3,
                attempt: 1,
                summary: false,
                detail: DiagDetail::Usage {
                    usage: Usage {
                        input_tokens: 12_000,
                        cached_tokens: 600,
                        cache_reported: true,
                        cache_write_tokens: Some(9_000),
                        output_tokens: 400,
                        ..Default::default()
                    },
                },
            });

            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("\n");
            assert!(rendered.contains("cargotest-pdimo-cli"), "{rendered}");
            assert!(rendered.contains("[exit0]"), "{rendered}");
            assert!(rendered.contains("↓78%Token"), "{rendered}");
            assert!(rendered.contains("+aux:claude-haiku-4-5"), "{rendered}");

            let mut history = History::default();
            app.command("/gain", chat, &mut history)?;
            terminal.draw(|frame| app.draw(frame, chat))?;
            let gain_screen = screen(terminal).join("\n");
            assert!(gain_screen.contains("省Token战报"), "{gain_screen}");
            assert!(gain_screen.contains("Shell输出降噪"), "{gain_screen}");

            app.command("/usage", chat, &mut history)?;
            terminal.draw(|frame| app.draw(frame, chat))?;
            let usage_screen = screen(terminal).join("\n");
            assert!(usage_screen.contains("缓存悬崖80%→5%"), "{usage_screen}");
            assert!(usage_screen.contains("主推理汇总"), "{usage_screen}");
            assert!(usage_screen.contains("摘要费用项"), "{usage_screen}");

            app.command("/status", chat, &mut history)?;
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("\n").contains("claude-haiku-4-5"));
            Ok(())
        })
    }

    #[test]
    fn shell_risk_approval_modal_displays_badge_and_resolves_choices() -> Result<()> {
        with_screen(|app, chat, terminal| {
            let (tx, mut rx) = oneshot::channel();
            let mut details = Feed::default();
            details.push(app.theme.text, "  $ rm -rf /tmp/demo");
            app.approval = Some(Approval::new_shell(
                "rm -rf /tmp/demo".into(),
                ShellRiskLevel::HighRisk,
                details,
                tx,
            ));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("\n");
            assert!(rendered.contains("Shell命令审批"), "{rendered}");
            assert!(rendered.contains("高危命令"), "{rendered}");
            assert!(rendered.contains("批准本次"), "{rendered}");
            assert!(rendered.contains("切换为「替我批准」"), "{rendered}");

            app.input(Event::Key(KeyCode::Char('n').into()));
            assert!(!rx.try_recv().unwrap());
            Ok(())
        })
    }

    #[test]
    fn unselected_references_remain_plain_text() -> Result<()> {
        with_screen(|app, chat, _| {
            app.cwd = chat.cwd.to_path_buf();
            std::fs::write(chat.cwd.join("private.txt"), "private contents")?;
            app.input(Event::Key(KeyCode::Char('@').into()));
            app.input(Event::Key(KeyCode::Esc.into()));
            app.input(Event::Paste("private.txt".into()));
            let Action::Submit(prompt) = app.input(Event::Key(KeyCode::Enter.into())) else {
                panic!("expected plain-text prompt");
            };
            assert_eq!(prompt, "@private.txt");
            assert!(!chat.prepare()?.0.enabled());
            Ok(())
        })
    }

    #[test]
    fn at_file_mention_large_paste_and_image_attachment_flow() -> Result<()> {
        with_screen(|app, chat, terminal| {
            app.cwd = chat.cwd.to_path_buf();
            std::fs::create_dir_all(chat.cwd.join("src/tui"))?;
            std::fs::write(chat.cwd.join("src/tui/view.rs"), "fn main() {}")?;
            let img = chat.cwd.join("shot.png");
            std::fs::write(&img, b"\x89PNG\r\n\x1a\n0000")?;

            // Trigger `@` fuzzy mention picker and select via Tab
            app.input(Event::Key(KeyCode::Char('@').into()));
            assert!(app.picker.is_some());
            for ch in "tvr".chars() {
                app.input(Event::Key(KeyCode::Char(ch).into()));
            }
            let Action::Mention(path) = app.input(Event::Key(KeyCode::Tab.into())) else {
                panic!("expected explicit file selection");
            };
            app.authorize_mention(chat, &path);
            assert!(app.picker.is_none());
            assert_eq!(app.editor.text, "@src/tui/view.rs ");
            assert_eq!(chat.args.allow_read, ["src/tui/view.rs"]);
            assert!(chat.args.confirm_tools && !chat.args.allow_project_context);
            assert!(chat.editable().is_empty());
            let (policy, instructions) = chat.prepare()?;
            assert!(policy.enabled() && !policy.project_edits());
            assert!(!instructions.contains("fn main() {}"));

            // Large paste folds into badge and expands on Enter submit
            let big: String = (1..=10).map(|i| format!("row-{i}\n")).collect();
            app.input(Event::Paste(big));
            assert!(app.editor.text.contains("[已粘贴 11 行"));

            // Drag/paste local image attaches lightweight badge above composer
            app.input(Event::Paste(img.display().to_string()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("\n");
            assert!(rendered.contains("[IMG:shot.png"), "{rendered}");

            let Action::Submit(submitted) = app.input(Event::Key(KeyCode::Enter.into())) else {
                panic!("expected submit");
            };
            assert!(submitted.contains("@src/tui/view.rs"));
            assert!(!submitted.contains("fn main() {}"));
            assert!(submitted.contains("row-1\n"));
            assert!(submitted.contains("row-10\n"));
            assert!(submitted.contains("shot.png"));
            assert_eq!(app.pending_attachments.len(), 1);
            Ok(())
        })
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn wide_diff_approval_toggles_side_by_side_with_v_key() -> Result<()> {
        with_screen(|app, chat, terminal| {
            let file = chat.cwd.join("sample.rs");
            std::fs::write(&file, "let x = 1;\n")?;
            std::fs::write(
                chat.cwd.join("plan.json"),
                r#"[{"path":"sample.rs","old_str":"let x = 1;","new_str":"let x = 2;"}]"#,
            )?;
            let cmd = format!("preview {}", chat.cwd.join("plan.json").display());
            app.approval =
                transactions::preview(chat.cwd, chat.home, &cmd, &mut app.feed, &app.theme)?;
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("\n").contains("紧凑摘要"));

            // Press 'd' -> expands unified Diff
            app.input(Event::Key(KeyCode::Char('d').into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            assert!(screen(terminal).join("\n").contains("统一Diff"));

            // Press 'v' at 120 cols -> switches to side-by-side Diff
            app.input(Event::Key(KeyCode::Char('v').into()));
            assert!(app.approval.as_ref().unwrap().side_by_side);
            terminal.draw(|frame| app.draw(frame, chat))?;
            let sbs = screen(terminal).join("\n");
            assert!(sbs.contains("并排Diff"), "{sbs}");
            assert!(sbs.contains("letx=1;") && sbs.contains("letx=2;"), "{sbs}");
            Ok(())
        })
    }

    #[test]
    fn empty_composer_placeholder_leaves_cursor_gap_before_first_cjk_char() -> Result<()> {
        with_screen(|app, chat, terminal| {
            terminal.draw(|frame| app.draw(frame, chat))?;
            let pos = terminal.get_cursor_position()?;
            let buf = terminal.backend().buffer();
            // The cursor cell itself must sit on an empty space, NOT on the first 2-column CJK char!
            assert_eq!(buf[(pos.x, pos.y)].symbol(), " ");
            assert_eq!(buf[(pos.x + 1, pos.y)].symbol(), "输");
            Ok(())
        })
    }

    #[test]
    fn extended_diagnostic_shell_gain_and_cache_ttl_wire_into_gain_and_usage() -> Result<()> {
        with_screen(|app, chat, terminal| {
            let cfg: crate::Config = serde_json::from_value(json!({
                "auxModel": "claude-haiku-4-5",
                "providers": [{
                    "id": "mock",
                    "type": "openai_responses",
                    "auxModel": "gpt-4o-mini",
                    "cacheTtlSeconds": 300
                }]
            }))?;
            // Provider auxModel takes precedence over Config root auxModel
            let aux = AuxModelInfo::from_config(&cfg, &cfg.providers[0]).unwrap();
            assert_eq!(aux.model, "gpt-4o-mini");

            app.current_model = "mock".into();
            app.handle_diagnostic(Diagnostic {
                version: 1,
                step: 1,
                attempt: 1,
                summary: false,
                detail: DiagDetail::Usage {
                    usage: Usage {
                        input_tokens: 10_000,
                        cached_tokens: 200,
                        cache_reported: true,
                        cache_write_tokens: None,
                        output_tokens: 100,
                        ..Default::default()
                    },
                },
            });
            app.handle_extended_diagnostic(runtime::ExtendedDiagnostic::Cache {
                step: 1,
                hit_rate: Some(0.02),
                previous_rate: Some(0.85),
                cache_cliff: true,
                ttl_expired: true,
            });
            app.handle_extended_diagnostic(runtime::ExtendedDiagnostic::ShellGain {
                call_id: "s1".into(),
                handle: "h-dup".into(),
                raw_bytes: 20_000,
                compressed_bytes: 4_000,
                estimated_tokens_saved: 4_000,
                exit_code: Some(0),
                timed_out: false,
            });
            // Same handle must deduplicate
            app.handle_extended_diagnostic(runtime::ExtendedDiagnostic::ShellGain {
                call_id: "s1".into(),
                handle: "h-dup".into(),
                raw_bytes: 20_000,
                compressed_bytes: 4_000,
                estimated_tokens_saved: 4_000,
                exit_code: Some(0),
                timed_out: false,
            });

            assert_eq!(app.telemetry.shell.commands_filtered, 1);
            assert_eq!(app.telemetry.shell.saved_tokens_est, 4_000);

            let mut history = History::default();
            app.command("/usage", chat, &mut history)?;
            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal).join("\n");
            assert!(rendered.contains("TTL过期"), "{rendered}");
            Ok(())
        })
    }

    #[cfg(unix)]
    #[test]
    fn status_bar_reflects_all_four_permission_modes_without_misleading_confirm_copy() -> Result<()>
    {
        with_screen(|app, chat, terminal| {
            chat.offer_workspace();
            assert!(chat.workspace_edits());

            for (mode, expected, must_not_contain) in [
                (PermissionMode::Ask, "写入前确认", Some("全部操作自动执行")),
                (PermissionMode::AcceptEdits, "编辑自动写入", Some("写入前确认")),
                (PermissionMode::AutoApprove, "常规操作自动批准", Some("写入前确认")),
                (PermissionMode::FullAccess, "全部操作自动执行", Some("写入前确认")),
            ] {
                app.permission_mode = mode;
                app.toast = None;
                terminal.draw(|frame| app.draw(frame, chat))?;
                let rendered = screen(terminal).join("");
                assert!(
                    rendered.contains(expected),
                    "mode {:?} expected `{expected}` in: {rendered}",
                    mode
                );
                if let Some(forbidden) = must_not_contain {
                    assert!(
                        !rendered.contains(forbidden),
                        "mode {:?} must not show `{forbidden}` in: {rendered}",
                        mode
                    );
                }
            }
            Ok(())
        })
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn main_feed_folds_large_diff_to_single_line_and_opens_full_diff_viewer() -> Result<()> {
        with_screen(|app, chat, terminal| {
            std::fs::create_dir_all(chat.cwd.join("docs"))?;
            let doc = chat.cwd.join("docs/TESTING.md");
            let before = (1..=25)
                .map(|i| format!("old-line-{i}\n"))
                .collect::<String>();
            let after = format!(
                "{}{}",
                (1..=21)
                    .map(|i| format!("old-line-{i}\n"))
                    .collect::<String>(),
                (1..=18)
                    .map(|i| format!("new-added-line-{i}\n"))
                    .collect::<String>()
            );
            std::fs::write(&doc, &before)?;
            std::fs::write(
                chat.cwd.join("plan.json"),
                json!([{
                    "path": "docs/TESTING.md",
                    "old_str": "old-line-22\nold-line-23\nold-line-24\nold-line-25\n",
                    "new_str": (1..=18).map(|i| format!("new-added-line-{i}\n")).collect::<String>()
                }])
                .to_string(),
            )?;
            let cmd = format!("preview {}", chat.cwd.join("plan.json").display());
            app.approval =
                transactions::preview(chat.cwd, chat.home, &cmd, &mut app.feed, &app.theme)?;
            terminal.draw(|frame| app.draw(frame, chat))?;
            let Action::Commit(plan) = app.input(Event::Key(KeyCode::Enter.into())) else {
                panic!("expected commit");
            };
            app.commit_plan_to_feed(chat, *plan)?;
            assert_eq!(std::fs::read_to_string(&doc)?, after);

            terminal.draw(|frame| app.draw(frame, chat))?;
            let rendered = screen(terminal);
            let joined = rendered.join("\n");
            // Main feed shows single-line compact summary with filename + +18 −4, NOT full diff lines!
            assert!(joined.contains("docs/TESTING.md+18−4已写入"), "{joined}");
            assert!(!joined.contains("new-added-line-1"), "{joined}");
            assert!(!joined.contains("old-line-22"), "{joined}");

            // Ctrl+O opens full Diff viewer showing inline diff, 'v' toggles side-by-side, 's' jumps to full source!
            app.input(Event::Key(crossterm::event::KeyEvent::new(
                KeyCode::Char('o'),
                KeyModifiers::CONTROL,
            )));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let diff_open = screen(terminal).join("\n");
            assert!(diff_open.contains("差异Diff"), "{diff_open}");
            assert!(diff_open.contains("-old-line-22"), "{diff_open}");
            assert!(diff_open.contains("+new-added-line-1"), "{diff_open}");

            app.input(Event::Key(KeyCode::Char('v').into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let sbs = screen(terminal).join("\n");
            assert!(sbs.contains("并排Diff"), "{sbs}");
            assert!(sbs.contains("new-added-line-1"), "{sbs}");

            app.input(Event::Key(KeyCode::Char('s').into()));
            terminal.draw(|frame| app.draw(frame, chat))?;
            let src = screen(terminal).join("\n");
            assert!(src.contains("已定位至第22行"), "{src}");
            Ok(())
        })
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn full_access_and_accept_edits_auto_apply_multi_file_turn_without_stopping() -> Result<()> {
        use crate::{Args, Config, Store};
        use clap::Parser;
        use dimo_core::runtime::TextProvider;
        use dimo_core::tools::Call;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct MultiFileProvider {
            step: AtomicUsize,
        }
        impl TextProvider for MultiFileProvider {
            async fn stream(
                &self,
                turn: runtime::Turn<'_>,
                mut emit: impl FnMut(runtime::Event<'_>) -> Result<()>,
            ) -> Result<Vec<Call>> {
                match self.step.fetch_add(1, Ordering::SeqCst) {
                    0 => Ok(vec![
                        Call::parse("r1", "read_file", r#"{"path":"a.rs"}"#)?,
                        Call::parse("r2", "read_file", r#"{"path":"b.rs"}"#)?,
                    ]),
                    1 => Ok(vec![Call::parse(
                        "e1",
                        "propose_edits",
                        r#"{"changes":[{"path":"a.rs","old_str":"a_old","new_str":"a_new"}]}"#,
                    )?]),
                    2 => {
                        // Must have received applied receipt from e1 before editing b.rs!
                        let last = turn.messages.last().unwrap();
                        assert_eq!(last["role"], "tool");
                        assert_eq!(last["toolCallId"], "e1");
                        assert!(last["content"].as_str().unwrap().contains("\"applied\":true"));
                        Ok(vec![Call::parse(
                            "e2",
                            "propose_edits",
                            r#"{"changes":[{"path":"b.rs","old_str":"b_old","new_str":"b_new"}]}"#,
                        )?])
                    }
                    3 => {
                        let last = turn.messages.last().unwrap();
                        assert_eq!(last["role"], "tool");
                        assert_eq!(last["toolCallId"], "e2");
                        assert!(last["content"].as_str().unwrap().contains("\"applied\":true"));
                        emit(runtime::Event::Text("已连续完成 a.rs 与 b.rs 的修改"))?;
                        Ok(vec![])
                    }
                    n => panic!("unexpected step {n}"),
                }
            }
        }

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        for mode in [PermissionMode::FullAccess, PermissionMode::AcceptEdits] {
            let workspace = tempfile::tempdir()?;
            let storage = tempfile::tempdir()?;
            std::fs::write(workspace.path().join("a.rs"), "let a = a_old;\n")?;
            std::fs::write(workspace.path().join("b.rs"), "let b = b_old;\n")?;
            let cfg: Config = serde_json::from_value(
                json!({"maxTurns":10,"timeoutMs":10000,"providers":[{"id":"mock","type":"openai_responses"}]}),
            )?;
            let mut chat = Chat {
                args: Args::parse_from(["dimo-code", "--allow-project-context"]),
                cfg: &cfg,
                provider: &cfg.providers[0],
                model: "mock",
                cwd: workspace.path(),
                home: storage.path(),
                store: &Store::new(storage.path(), workspace.path().to_owned())?,
            };
            let mut app = App {
                permission_mode: mode,
                ..App::default()
            };
            let mut terminal = Terminal::new(TestBackend::new(120, 30))?;

            let (mut policy, system) = chat.prepare()?;
            let (proposal_tx, proposals) = mpsc::channel();
            policy.on_proposal(move |proposal, responder| {
                proposal_tx
                    .send((proposal, responder))
                    .map_err(|_| anyhow::anyhow!("closed"))
            });
            let provider = MultiFileProvider {
                step: AtomicUsize::new(0),
            };
            let seed = vec![json!({"role":"user","content":"修改 a.rs 和 b.rs"})];
            let turn = chat.turn(&policy, &system, &seed);

            let messages = rt.block_on(async {
                let app_cell = RefCell::new(&mut app);
                let task = runtime::run_observed(
                    &provider,
                    turn,
                    |event| {
                        app_cell.borrow_mut().update(event);
                        Ok(())
                    },
                    None,
                );
                tokio::pin!(task);
                let mut tick = tokio::time::interval(Duration::from_millis(5));
                loop {
                    tokio::select! {
                        _ = tick.tick() => {
                            let mut ui = app_cell.borrow_mut();
                            while let Ok((proposal, responder)) = proposals.try_recv() {
                                ui.handle_live_proposal(&chat, proposal, responder);
                                assert!(ui.approval.is_none(), "mode {:?} must never block on approval modal", mode);
                            }
                        }
                        res = &mut task => break res,
                    }
                }
            })?;

            // All edits committed in a single uninterrupted turn + final summary present!
            assert_eq!(
                messages.last().unwrap()["content"],
                json!("已连续完成 a.rs 与 b.rs 的修改")
            );
            assert_eq!(
                std::fs::read_to_string(workspace.path().join("a.rs"))?,
                "let a = a_new;\n"
            );
            assert_eq!(
                std::fs::read_to_string(workspace.path().join("b.rs"))?,
                "let b = b_new;\n"
            );

            // Feed has compact 1-line diff rows for both files (not expanded diff body!)
            terminal.draw(|frame| app.draw(frame, &chat))?;
            let rendered = screen(&terminal).join("\n");
            assert!(rendered.contains("a.rs+1−1已写入"), "{rendered}");
            assert!(rendered.contains("b.rs+1−1已写入"), "{rendered}");
            assert!(!rendered.contains("│-leta=a_old;"), "{rendered}");
            assert!(rendered.contains("已连续完成a.rs与b.rs的修改"), "{rendered}");

            // Transaction journal recorded both commits & /txn undo reverts cleanly
            let list =
                dimo_core::transaction::execute(workspace.path(), storage.path(), "list", None, None)?;
            let txns = list["transactions"].as_array().unwrap();
            assert_eq!(txns.len(), 2);
            for txn in txns {
                let id = txn["id"].as_str().unwrap();
                let preview = dimo_core::transaction::execute(
                    workspace.path(),
                    storage.path(),
                    "undo",
                    Some(id),
                    None,
                )?;
                let token = preview["approval"].as_str().unwrap();
                dimo_core::transaction::execute(
                    workspace.path(),
                    storage.path(),
                    "undo",
                    Some(id),
                    Some(token),
                )?;
            }
            assert_eq!(
                std::fs::read_to_string(workspace.path().join("a.rs"))?,
                "let a = a_old;\n"
            );
            assert_eq!(
                std::fs::read_to_string(workspace.path().join("b.rs"))?,
                "let b = b_old;\n"
            );
            let _ = &mut chat;
        }
        Ok(())
    }

    #[test]
    fn fatal_io_classifies_dead_tty_and_pipe_errors() {
        assert!(is_fatal_io(&io::Error::new(
            io::ErrorKind::BrokenPipe,
            "broken pipe"
        )));
        assert!(is_fatal_io(&io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "eof"
        )));
        #[cfg(unix)]
        {
            for errno in [
                rustix::io::Errno::IO,
                rustix::io::Errno::BADF,
                rustix::io::Errno::NXIO,
                rustix::io::Errno::NOTTY,
                rustix::io::Errno::PIPE,
            ] {
                assert!(
                    is_fatal_io(&io::Error::from_raw_os_error(errno.raw_os_error())),
                    "expected errno {errno:?} to be fatal"
                );
            }
        }
        #[cfg(windows)]
        for code in [6, 109, 232, 233] {
            assert!(is_fatal_io(&io::Error::from_raw_os_error(code)));
        }
        assert!(!is_fatal_io(&io::Error::new(
            io::ErrorKind::WouldBlock,
            "would block"
        )));
        assert!(!is_fatal_io(&io::Error::new(
            io::ErrorKind::Interrupted,
            "eintr"
        )));
    }
}
