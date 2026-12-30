use super::theme::Theme;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PermissionMode {
    #[default]
    Ask,
    AcceptEdits,
    AutoApprove,
    FullAccess,
}

impl PermissionMode {
    pub const ALL: [Self; 4] = [
        Self::Ask,
        Self::AcceptEdits,
        Self::AutoApprove,
        Self::FullAccess,
    ];

    pub fn parse(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "ask" | "request" | "请求批准" | "批准" | "1" => Some(Self::Ask),
            "edits" | "accept-edits" | "accept_edits" | "接受编辑" | "编辑" | "2" => {
                Some(Self::AcceptEdits)
            }
            "auto" | "approve" | "替我批准" | "自动" | "3" => Some(Self::AutoApprove),
            "full" | "full-access" | "full_access" | "完全访问" | "完全" | "4" => {
                Some(Self::FullAccess)
            }
            _ => None,
        }
    }

    pub fn icon(self) -> &'static str {
        // Stable single-width Unicode glyphs (no U+FE0F variation selector)
        // so status bar pills align crisply on macOS Terminal / iTerm2 / Ghostty.
        match self {
            Self::Ask => "◇",
            Self::AcceptEdits => "✎",
            Self::AutoApprove => "◆",
            Self::FullAccess => "▲",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "请求批准",
            Self::AcceptEdits => "接受编辑",
            Self::AutoApprove => "替我批准",
            Self::FullAccess => "完全访问",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Ask => "工具审批与文件写入弹出交互式选项卡片",
            Self::AcceptEdits => "工作区文件编辑自动原子写入，保留 Diff 与撤销",
            Self::AutoApprove if cfg!(windows) => "自动批准常规工具与编辑；非只读 Shell 仍需批准",
            Self::AutoApprove => "自动批准工作区常规工具与编辑，仅异常/冲突时提示",
            Self::FullAccess => "自动批准所有操作不弹窗打断（谨慎开启）",
        }
    }

    pub fn status_suffix(self) -> &'static str {
        match self {
            Self::Ask => "写入前确认",
            Self::AcceptEdits => "编辑自动写入",
            Self::AutoApprove => "常规操作自动批准",
            Self::FullAccess => "全部操作自动执行",
        }
    }

    pub fn status_suffix_compact(self) -> &'static str {
        match self {
            Self::Ask => "确认",
            Self::AcceptEdits => "自动写",
            Self::AutoApprove => "自动批",
            Self::FullAccess => "全自动",
        }
    }

    pub fn badge_color(self, theme: &Theme) -> Color {
        match self {
            Self::Ask => theme.muted,
            Self::AcceptEdits => theme.accent,
            Self::AutoApprove => theme.user_accent,
            Self::FullAccess => theme.warn,
        }
    }

    pub fn auto_approves_edits(self) -> bool {
        matches!(self, Self::AcceptEdits | Self::AutoApprove | Self::FullAccess)
    }

    pub fn auto_approves_tools(self) -> bool {
        matches!(self, Self::AutoApprove | Self::FullAccess)
    }

    pub fn auto_approves_shell(self, risk: ShellRiskLevel) -> bool {
        match self {
            Self::FullAccess => true,
            Self::AutoApprove if cfg!(windows) => matches!(risk, ShellRiskLevel::ReadOnly),
            Self::AutoApprove => !matches!(risk, ShellRiskLevel::HighRisk),
            Self::Ask | Self::AcceptEdits => false,
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }
}

pub(super) struct PermissionMenu {
    pub highlighted: usize,
    pub popup_rect: Rect,
    pub row_rects: [Rect; 4],
}

pub(super) enum PermissionMenuEvent {
    Handled,
    Closed,
    Selected(PermissionMode),
}

impl PermissionMenu {
    pub fn open(current: PermissionMode) -> Self {
        Self {
            highlighted: current.index(),
            popup_rect: Rect::default(),
            row_rects: [Rect::default(); 4],
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> PermissionMenuEvent {
        match key.code {
            KeyCode::Esc => PermissionMenuEvent::Closed,
            KeyCode::Up | KeyCode::Left => {
                self.highlighted = self
                    .highlighted
                    .checked_sub(1)
                    .unwrap_or(PermissionMode::ALL.len() - 1);
                PermissionMenuEvent::Handled
            }
            KeyCode::Down | KeyCode::Right | KeyCode::Tab => {
                self.highlighted = (self.highlighted + 1) % PermissionMode::ALL.len();
                PermissionMenuEvent::Handled
            }
            KeyCode::Enter => PermissionMenuEvent::Selected(PermissionMode::ALL[self.highlighted]),
            KeyCode::Char('1') => PermissionMenuEvent::Selected(PermissionMode::Ask),
            KeyCode::Char('2') => PermissionMenuEvent::Selected(PermissionMode::AcceptEdits),
            KeyCode::Char('3') => PermissionMenuEvent::Selected(PermissionMode::AutoApprove),
            KeyCode::Char('4') => PermissionMenuEvent::Selected(PermissionMode::FullAccess),
            _ => PermissionMenuEvent::Handled,
        }
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> PermissionMenuEvent {
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return PermissionMenuEvent::Handled;
        }
        let pos = (mouse.column, mouse.row).into();
        if let Some(idx) = self.row_rects.iter().position(|rect| rect.contains(pos)) {
            return PermissionMenuEvent::Selected(PermissionMode::ALL[idx]);
        }
        if !self.popup_rect.contains(pos) {
            return PermissionMenuEvent::Closed;
        }
        PermissionMenuEvent::Handled
    }

    pub fn draw(&mut self, frame: &mut Frame, anchor_area: Rect, current: PermissionMode, theme: &Theme) {
        let popup_h = 6u16; // 4 items + top/bottom border
        let popup_w = anchor_area.width.clamp(30, 74);
        let popup_y = anchor_area.bottom().saturating_sub(popup_h);
        let popup = Rect::new(anchor_area.x, popup_y, popup_w, popup_h);
        self.popup_rect = popup;

        frame.render_widget(Clear, popup);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.fg(theme.border_focus))
            .style(theme.style(theme.text, theme.surface))
            .title(Line::styled(
                " 权限与批准模式 · ↑↓←→/点击选择 · Enter 确认 ",
                theme.fg(theme.accent).add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);

        let inner_w = inner.width as usize;
        for (idx, mode) in PermissionMode::ALL.into_iter().enumerate() {
            if idx >= inner.height as usize {
                self.row_rects[idx] = Rect::default();
                continue;
            }
            let row_rect = Rect::new(inner.x, inner.y + idx as u16, inner.width, 1);
            self.row_rects[idx] = row_rect;

            let is_active = mode == current;
            let is_focused = idx == self.highlighted;
            let is_full = mode == PermissionMode::FullAccess;

            let dot = if is_active { " ● " } else { "   " };
            let head = format!("{} {} ", mode.icon(), mode.label());

            let base_style = if is_focused {
                if is_full && !theme.no_color {
                    theme
                        .style(theme.warn, theme.surface_highlight)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme.selected()
                }
            } else if is_full {
                theme.style(theme.warn, theme.surface).add_modifier(Modifier::BOLD)
            } else if is_active {
                theme.style(theme.accent, theme.surface).add_modifier(Modifier::BOLD)
            } else {
                theme.style(theme.text, theme.surface)
            };

            let desc_style = if is_focused {
                base_style
            } else {
                theme.style(theme.muted, theme.surface)
            };

            let head_col = 14usize;
            let head_w = head.width();
            let head_pad = head_col.saturating_sub(head_w);
            let mut spans = vec![
                Span::styled(dot, base_style),
                Span::styled(head, base_style),
                Span::styled(" ".repeat(head_pad), base_style),
            ];
            let used = dot.width() + head_w + head_pad;
            let remain = inner_w.saturating_sub(used + 1);
            if remain >= 8 {
                let desc = clip(mode.description(), remain);
                let tail_pad = remain.saturating_sub(desc.width());
                spans.push(Span::styled(desc, desc_style));
                if tail_pad > 0 {
                    spans.push(Span::styled(" ".repeat(tail_pad + 1), base_style));
                }
            }
            frame.render_widget(Paragraph::new(Line::from(spans)), row_rect);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShellRiskLevel {
    ReadOnly,
    WorkspaceWrite,
    ExternalNetwork,
    HighRisk,
}

impl ShellRiskLevel {
    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "只读命令",
            Self::WorkspaceWrite => "工作区写入",
            Self::ExternalNetwork => "外部或未分类",
            Self::HighRisk => "高危命令",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::ReadOnly => "◇",
            Self::WorkspaceWrite => "✎",
            Self::ExternalNetwork => "◈",
            Self::HighRisk => "▲",
        }
    }

    pub fn color(self, theme: &Theme) -> Color {
        match self {
            Self::ReadOnly => theme.accent,
            Self::WorkspaceWrite => theme.warn,
            Self::ExternalNetwork => theme.peach,
            Self::HighRisk => theme.error,
        }
    }

    pub fn parse_hint(hint: &str) -> Option<Self> {
        match hint.trim().to_ascii_lowercase().as_str() {
            "high" | "high_risk" | "high-risk" | "critical" | "destructive" | "danger"
            | "高危" | "高危命令" => Some(Self::HighRisk),
            "network" | "external_network" | "external-network" | "net" | "外部网络" => {
                Some(Self::ExternalNetwork)
            }
            "write" | "workspace_write" | "workspace-write" | "local" | "工作区写入" => {
                Some(Self::WorkspaceWrite)
            }
            _ => None,
        }
    }
}

/// A model-supplied hint cannot downgrade the local risk assessment.
pub(super) fn classify_shell_risk(command: &str, explicit_hint: Option<&str>) -> ShellRiskLevel {
    use dimo_core::tools::shell::Risk;
    let core = dimo_core::tools::shell::risk(command);
    let hint = explicit_hint.and_then(ShellRiskLevel::parse_hint);
    if core == Risk::Destructive || hint == Some(ShellRiskLevel::HighRisk) {
        return ShellRiskLevel::HighRisk;
    }
    let lower = command.to_ascii_lowercase();
    let high_patterns = [
        "rm -rf",
        "rm -fr",
        "rm -r /",
        "sudo ",
        "mkfs",
        "dd if=",
        "chmod 777",
        "chmod -r 777",
        "chown -r",
        "git push --force",
        "git push -f",
        "git reset --hard",
        "git clean -fd",
        "git clean -fx",
        "> /dev/",
        "kill -9",
        "pkill",
        "shutdown",
        "reboot",
        "| sh",
        "| bash",
        "| zsh",
    ];
    if high_patterns.iter().any(|p| lower.contains(p)) {
        return ShellRiskLevel::HighRisk;
    }

    let net_patterns = [
        "curl ",
        "wget ",
        "ssh ",
        "scp ",
        "rsync ",
        "nc ",
        "netcat ",
        "npm install",
        "npm publish",
        "pnpm install",
        "yarn add",
        "cargo publish",
        "pip install",
        "brew install",
        "git push",
        "git fetch",
        "git pull",
        "git clone",
        "docker push",
        "docker pull",
        "http://",
        "https://",
    ];
    if net_patterns.iter().any(|p| lower.contains(p))
        || hint == Some(ShellRiskLevel::ExternalNetwork)
        || (cfg!(windows) && core == Risk::NetworkOrExternal)
    {
        return ShellRiskLevel::ExternalNetwork;
    }
    if core == Risk::ReadOnly && hint.is_none() {
        ShellRiskLevel::ReadOnly
    } else {
        ShellRiskLevel::WorkspaceWrite
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApprovalChoice {
    ApproveOnce,
    AcceptEditsSession,
    AutoApproveSession,
    Reject,
}

#[derive(Clone, Copy)]
pub(super) struct ApprovalOption {
    pub choice: ApprovalChoice,
    pub label: &'static str,
}

impl ApprovalOption {
    pub fn for_edit() -> Vec<Self> {
        vec![
            Self {
                choice: ApprovalChoice::ApproveOnce,
                label: "✓ 批准本次",
            },
            Self {
                choice: ApprovalChoice::AcceptEditsSession,
                label: "✎ 接受编辑（本会话自动批准编辑）",
            },
            Self {
                choice: ApprovalChoice::Reject,
                label: "✕ 拒绝",
            },
        ]
    }

    pub fn for_tool() -> Vec<Self> {
        vec![
            Self {
                choice: ApprovalChoice::ApproveOnce,
                label: "✓ 批准本次",
            },
            Self {
                choice: ApprovalChoice::AutoApproveSession,
                label: "◆ 批准本次并切换为「替我批准」",
            },
            Self {
                choice: ApprovalChoice::Reject,
                label: "✕ 拒绝",
            },
        ]
    }

    pub fn for_shell() -> Vec<Self> {
        vec![
            Self {
                choice: ApprovalChoice::ApproveOnce,
                label: "✓ 批准本次",
            },
            Self {
                choice: ApprovalChoice::AutoApproveSession,
                label: "◆ 批准本次并切换为「替我批准」",
            },
            Self {
                choice: ApprovalChoice::Reject,
                label: "✕ 拒绝",
            },
        ]
    }

    pub fn for_txn_action() -> Vec<Self> {
        vec![
            Self {
                choice: ApprovalChoice::ApproveOnce,
                label: "✓ 确认执行",
            },
            Self {
                choice: ApprovalChoice::Reject,
                label: "✕ 取消",
            },
        ]
    }
}

fn clip(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_owned();
    }
    if max_width <= 1 {
        return "…".to_owned();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for ch in text.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > max_width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_menu_navigates_with_all_four_arrows_and_clicks() {
        let mut menu = PermissionMenu::open(PermissionMode::Ask);
        assert_eq!(menu.highlighted, 0);

        menu.handle_key(KeyCode::Right.into());
        assert_eq!(menu.highlighted, 1);
        menu.handle_key(KeyCode::Down.into());
        assert_eq!(menu.highlighted, 2);
        menu.handle_key(KeyCode::Down.into());
        assert_eq!(menu.highlighted, 3);
        menu.handle_key(KeyCode::Left.into());
        assert_eq!(menu.highlighted, 2);

        match menu.handle_key(KeyCode::Enter.into()) {
            PermissionMenuEvent::Selected(mode) => assert_eq!(mode, PermissionMode::AutoApprove),
            _ => panic!("expected AutoApprove"),
        }

        // Direct mouse click on row 3 -> FullAccess
        menu.popup_rect = Rect::new(0, 10, 60, 6);
        menu.row_rects[3] = Rect::new(1, 14, 58, 1);
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 10,
            row: 14,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        match menu.handle_mouse(click) {
            PermissionMenuEvent::Selected(mode) => assert_eq!(mode, PermissionMode::FullAccess),
            _ => panic!("expected FullAccess on click"),
        }
    }

    #[test]
    fn shell_risk_classifier_and_permission_icons_align_cleanly() {
        for mode in PermissionMode::ALL {
            assert_eq!(mode.icon().width(), 1, "icon must be single-width: {}", mode.icon());
        }
        assert_eq!(
            classify_shell_risk("rm -rf /tmp/foo", None),
            ShellRiskLevel::HighRisk
        );
        assert_eq!(
            classify_shell_risk("curl -s https://example.com", None),
            ShellRiskLevel::ExternalNetwork
        );
        #[cfg(unix)]
        assert_eq!(
            classify_shell_risk("cargo test -p dimo-cli", None),
            ShellRiskLevel::WorkspaceWrite
        );
        #[cfg(windows)]
        {
            let auto = PermissionMode::AutoApprove;
            for command in ["del /q report.txt", "dir & erase report.txt", "unknown.exe"] {
                assert!(!auto.auto_approves_shell(classify_shell_risk(command, Some("local"))));
            }
            assert!(auto.auto_approves_shell(classify_shell_risk("dir", None)));
        }
        assert_eq!(
            classify_shell_risk("echo hi", Some("high_risk")),
            ShellRiskLevel::HighRisk
        );
        assert!(!PermissionMode::AutoApprove.auto_approves_shell(ShellRiskLevel::HighRisk));
        assert_eq!(
            PermissionMode::AutoApprove.auto_approves_shell(ShellRiskLevel::WorkspaceWrite),
            !cfg!(windows)
        );
        assert!(PermissionMode::FullAccess.auto_approves_shell(ShellRiskLevel::HighRisk));
    }
}
