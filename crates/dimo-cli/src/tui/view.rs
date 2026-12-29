use super::{
    App, ApprovalKind, Chat, clean,
    approval::{ApprovalChoice, PermissionMode},
    commands::Suggestion,
    details::{Detail, Details, WIDE_DIFF_MIN_WIDTH},
    editor::rows,
    error_view::{ErrorCategory, ErrorReport},
    markdown::{FormatOutput, Markdown, Rich},
    telemetry_adapter::format_bytes,
    theme::Theme,
    wrap::wrap_ranges,
};
use dimo_core::runtime::Usage;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};
use unicode_width::UnicodeWidthStr;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub(super) struct ActiveTool {
    pub entry_index: usize,
    pub started: Instant,
    pub name: String,
    pub brief: String,
    pub is_shell: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ExplorationCategory {
    Read,
    Search,
    List,
    Outline,
    Other,
}

#[derive(Clone, Debug)]
pub(super) struct ExplorationItem {
    pub call_id: Option<String>,
    pub name: String,
    pub brief: String,
    pub category: ExplorationCategory,
    pub running: bool,
    pub status_icon: &'static str,
    pub has_warn: bool,
    pub has_error: bool,
    pub summary: String,
    pub elapsed_ms: u64,
    pub detail_section: String,
}

pub(super) struct ExplorationGroup {
    pub entry_index: usize,
    pub started: Instant,
    pub burst_started: Option<Instant>,
    pub wall_ms: u64,
    pub items: Vec<ExplorationItem>,
}

/// Returned from `Feed::tool_finish` when a Shell tool output reports RTK reduction metrics.
#[derive(Clone, Debug)]
pub(super) struct ShellReductionReport {
    pub handle: Option<String>,
    pub raw_bytes: u64,
    pub filtered_bytes: u64,
    pub saved_tokens: Option<u64>,
}

#[derive(Clone, Debug)]
pub(super) struct ToolDiag {
    pub state: &'static str,
    pub duration_ms: u64,
    pub truncated: bool,
    pub local_cache_hit: bool,
}

pub(super) struct ActiveThinking {
    pub header_index: usize,
    pub preview_index: usize,
    pub started: Instant,
    pub chars: usize,
    pub tail_preview: String,
}

#[derive(Default)]
pub(super) struct Feed {
    pub details: Details,
    markdown: Markdown,
    incoming: String,
    rich: HashMap<usize, Rich>,
    entries: Vec<(Style, String)>,
    cards: HashSet<usize>,
    layout: Vec<(usize, usize, usize, bool)>,
    width: usize,
    dirty_layout: bool,
    pending_count: usize,
    table_start: Option<usize>,
    pub active_tools: HashMap<String, ActiveTool>,
    pub tool_diags: HashMap<String, ToolDiag>,
    pub tool_entries: HashMap<String, usize>,
    pub active_exploration: Option<ExplorationGroup>,
    pub active_thinking: Option<ActiveThinking>,
    pub scroll: usize,
}

impl Feed {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub fn push_file_diff_card(&mut self, mut rich: Rich, detail: Detail) -> usize {
        self.flush_with_default_theme();
        self.table_start = None;
        self.markdown.clear_table();
        self.pending_count = 0;
        let mut retained = detail.bytes();
        let mut expired = Vec::new();
        for (&index, existing) in self.details.items.iter().rev() {
            if existing.before.is_some() {
                retained += existing.bytes();
                if retained > 32 * 1024 * 1024 {
                    expired.push(index);
                }
            }
        }
        for index in expired {
            self.details.items.remove(&index);
            self.cards.remove(&index);
            let title = &mut self.entries[index].1;
            *title = title
                .replace('▸', " ")
                .trim_end_matches("· 点击或 Ctrl+O 查看差异")
                .trim_end_matches("完整代码")
                .trim_end()
                .to_owned();
            self.rich.remove(&index);
            self.dirty_layout = true;
        }
        let text = std::mem::take(&mut rich.text);
        let idx = self.push_entry(Style::default(), text, Some(rich), true);
        self.details.items.insert(idx, detail);
        idx
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[allow(dead_code)]
    pub fn applied(&mut self, mut review: Feed) {
        let Some(&first) = review.details.items.keys().next() else {
            return;
        };
        let mut retained = review
            .details
            .items
            .values()
            .map(Detail::bytes)
            .sum::<usize>();
        let mut expired = Vec::new();
        for (&index, detail) in self.details.items.iter().rev() {
            if detail.before.is_some() {
                retained += detail.bytes();
                if retained > 32 * 1024 * 1024 {
                    expired.push(index);
                }
            }
        }
        for index in expired {
            self.details.items.remove(&index);
            let title = &mut self.entries[index].1;
            *title = title
                .replace('▸', " ")
                .trim_end_matches("完整代码")
                .trim_end()
                .to_owned();
            self.dirty_layout = true;
        }
        for (index, entry) in review.entries.into_iter().enumerate().skip(first) {
            let new_idx = self.entries.len();
            if let Some(detail) = review.details.items.remove(&index) {
                self.details.items.insert(new_idx, detail);
            }
            if let Some(rich) = review.rich.remove(&index) {
                self.rich.insert(new_idx, rich);
            }
            if review.cards.contains(&index) {
                self.cards.insert(new_idx);
            }
            self.entries.push(entry);
        }
        self.dirty_layout = true;
        self.scroll = 0;
    }

    fn wrap_entry(&mut self, index: usize) {
        let text = &self.entries[index].1;
        let (word_wrap, hang_w) = self
            .rich
            .get(&index)
            .map_or((false, 0), |r| (r.word_wrap, r.hanging_width()));
        let first_w = self.width.max(1);
        let cont_w = self.width.saturating_sub(hang_w).max(1);
        let ranges = wrap_ranges(text, first_w, cont_w, word_wrap);
        for (i, (start, end)) in ranges.into_iter().enumerate() {
            self.layout.push((index, start, end, i > 0));
        }
    }

    fn push_entry(&mut self, style: Style, text: String, rich: Option<Rich>, is_card: bool) -> usize {
        let index = self.entries.len();
        self.entries.push((style, text));
        if let Some(r) = rich {
            self.rich.insert(index, r);
        }
        if is_card {
            self.cards.insert(index);
        }
        if self.width > 0 && !self.dirty_layout {
            let old = self.layout.len();
            self.wrap_entry(index);
            if self.scroll > 0 {
                self.scroll += self.layout.len().saturating_sub(old);
            }
        } else {
            self.dirty_layout = true;
        }
        index
    }

    fn replace_entry(
        &mut self,
        index: usize,
        style: Style,
        text: String,
        rich: Option<Rich>,
    ) {
        if index >= self.entries.len() {
            return;
        }
        self.entries[index] = (style, text);
        if let Some(r) = rich {
            self.rich.insert(index, r);
        } else {
            self.rich.remove(&index);
        }
        self.dirty_layout = true;
    }

    pub fn push(&mut self, color: Color, text: &str) {
        self.flush_with_default_theme();
        self.table_start = None;
        self.markdown.clear_table();
        self.pending_count = 0;
        let style = Style::default().fg(color);
        self.push_entry(style, clean(text), None, false);
    }

    pub fn push_rich(&mut self, mut rich: Rich) {
        self.flush_with_default_theme();
        self.table_start = None;
        self.markdown.clear_table();
        self.pending_count = 0;
        let text = std::mem::take(&mut rich.text);
        self.push_entry(Style::default(), text, Some(rich), false);
    }

    pub fn card_styled(&mut self, title: &str, color: Color, detail: Detail) -> usize {
        self.flush_with_default_theme();
        self.table_start = None;
        self.markdown.clear_table();
        self.pending_count = 0;
        let index = self.push_entry(
            Style::default().fg(color).add_modifier(Modifier::BOLD),
            format!("  ▸ {}", clean(title)),
            None,
            true,
        );
        self.details.items.insert(index, detail);
        index
    }

    pub fn user_message(&mut self, text: &str, theme: &Theme) {
        self.finish_stream(theme);
        if !self.entries.is_empty() {
            self.push(theme.muted, "");
        }
        let bar_style = theme
            .style(theme.user_accent, theme.user_bg)
            .add_modifier(Modifier::BOLD);
        let body_style = theme.style(theme.text, theme.user_bg);

        let mut header = Rich::new(false);
        header.add(" ▎ ", bar_style);
        header.add("❯ 你 ", bar_style);
        self.push_rich(header);

        for line in clean(text).split('\n') {
            let mut r = Rich::new(true);
            r.add(" ▎ ", bar_style);
            r.add(line, body_style);
            r.set_hanging(" ▎ ", bar_style);
            self.push_rich(r);
        }
    }

    pub fn assistant_start(&mut self, theme: &Theme) -> usize {
        self.finish_stream(theme);
        if !self.entries.is_empty() {
            self.push(theme.muted, "");
        }
        let mut r = Rich::new(false);
        r.add("● ", theme.fg(theme.accent).add_modifier(Modifier::BOLD));
        r.add("Dimo", theme.fg(theme.accent).add_modifier(Modifier::BOLD));
        let idx = self.push_entry(
            Style::default(),
            std::mem::take(&mut r.text),
            Some(r),
            false,
        );
        self.markdown = Markdown::default();
        self.table_start = None;
        self.pending_count = 0;
        idx
    }

    pub fn update_assistant_meta(&mut self, header_idx: usize, meta: &str, theme: &Theme) {
        let mut r = Rich::new(false);
        r.add("● ", theme.fg(theme.accent).add_modifier(Modifier::BOLD));
        r.add("Dimo", theme.fg(theme.accent).add_modifier(Modifier::BOLD));
        if !meta.is_empty() {
            r.add("   ", theme.fg(theme.muted));
            r.add(meta, theme.fg(theme.muted));
        }
        let text = std::mem::take(&mut r.text);
        self.replace_entry(header_idx, Style::default(), text, Some(r));
    }

    pub fn notice(&mut self, label: &str, color: Color, text: &str, theme: &Theme) {
        self.finish_stream(theme);
        if !self.entries.is_empty() {
            self.push(theme.muted, "");
        }
        let label_style = theme.fg(color).add_modifier(Modifier::BOLD);
        let mut h = Rich::new(false);
        h.add("┆ ", theme.fg(color));
        h.add(&clean(label), label_style);
        self.push_rich(h);

        let body_style = theme.fg(theme.text);
        let bar_style = theme.fg(theme.border);
        for line in clean(text).split('\n') {
            let mut r = Rich::new(true);
            r.add("┆ ", bar_style);
            r.add(line, body_style);
            r.set_hanging("┆ ", bar_style);
            self.push_rich(r);
        }
    }

    pub fn aborted_notice(&mut self, had_partial: bool, theme: &Theme) {
        self.finish_stream(theme);
        if had_partial {
            self.interrupted_banner(theme);
        }
        let mut r = Rich::new(true);
        r.add("  ⊘ ", theme.fg(theme.muted).add_modifier(Modifier::BOLD));
        r.add("已停止生成 · 本轮未保存", theme.fg(theme.muted));
        r.add("（按 ↑ 可找回原提问）", theme.fg(theme.muted));
        self.push_rich(r);
    }

    pub fn interrupted_banner(&mut self, theme: &Theme) {
        let mut r = Rich::new(false);
        r.add(
            "  ┈┈┈┈ 输出中断（以上内容未写入会话历史） ┈┈┈┈",
            theme.fg(theme.warn),
        );
        self.push_rich(r);
    }

    pub fn unsaved_turn_banner(&mut self, theme: &Theme) {
        let mut r = Rich::new(false);
        r.add(
            "  ┈┈┈┈ 本轮未保存（执行中止） ┈┈┈┈",
            theme.fg(theme.muted),
        );
        self.push_rich(r);
    }

    pub fn error_card(&mut self, report: &ErrorReport, theme: &Theme) {
        self.finish_stream(theme);
        if report.had_partial_output {
            if report.category == ErrorCategory::Interrupted {
                self.interrupted_banner(theme);
            } else {
                self.unsaved_turn_banner(theme);
            }
        }
        if !self.entries.is_empty() {
            self.push(theme.muted, "");
        }
        // Clean transparent background + crisp colored left border (no jagged stair-step bg fills)
        let accent = report.accent_color(theme);
        let border_style = theme.fg(accent);
        let title_style = theme.fg(accent).add_modifier(Modifier::BOLD);
        let text_style = theme.fg(theme.text);
        let muted_style = theme.fg(theme.muted);

        let bar_w = self.width.clamp(42, 78);
        let header_body = format!("{} {}  [{}] ", report.icon(), report.title, report.badge);
        let dash_count = bar_w.saturating_sub(header_body.width() + 5).max(3);
        let mut top = Rich::new(false);
        top.add("  ╭─ ", border_style);
        top.add(&format!("{} {}", report.icon(), report.title), title_style);
        top.add(&format!("  [{}] ", report.badge), report.badge_style(theme));
        top.add(&"─".repeat(dash_count), border_style);
        self.push_rich(top);

        let mut summary = Rich::new(true);
        summary.add("  │ ", border_style);
        summary.add(&report.summary, text_style);
        summary.set_hanging("  │ ", border_style);
        self.push_rich(summary);

        if !report.suggestions.is_empty() {
            let mut label = Rich::new(false);
            label.add("  │ ", border_style);
            label.add("建议操作：", muted_style.add_modifier(Modifier::BOLD));
            self.push_rich(label);
            for (i, item) in report.suggestions.iter().enumerate() {
                let mut line = Rich::new(true);
                line.add("  │ ", border_style);
                line.add(&format!(" {}. ", i + 1), title_style);
                line.add(item, text_style);
                line.set_hanging("  │     ", border_style);
                self.push_rich(line);
            }
        }

        // Collapsible diagnostic detail card embedded right inside the error box
        let mut diag_row = Rich::new(false);
        diag_row.add("  │ ", border_style);
        diag_row.add(&format!("▸ 诊断详情  {}", report.diagnostic_line), muted_style);
        let diag_text = std::mem::take(&mut diag_row.text);
        let diag_idx = self.push_entry(Style::default(), diag_text, Some(diag_row), true);
        self.details.items.insert(
            diag_idx,
            Detail::activity(&format!("错误诊断 · {}", report.title), &report.diagnostic_detail),
        );

        let action_hint = if report.retryable {
            " [Ctrl+R 重试上条提问] · [↑ 找回原提问] · [Ctrl+O 诊断] "
        } else {
            " [↑ 找回原提问] · [/status 检查配置] · [Ctrl+O 诊断] "
        };
        let foot_dashes = bar_w.saturating_sub(action_hint.width() + 4).max(3);
        let mut bottom = Rich::new(false);
        bottom.add("  ╰", border_style);
        bottom.add(&"─".repeat(foot_dashes), border_style);
        bottom.add(action_hint, muted_style);
        self.push_rich(bottom);
    }

    fn can_merge_exploration(&self) -> bool {
        self.active_exploration
            .as_ref()
            .is_some_and(|g| self.entries.len() == g.entry_index + 1)
    }

    fn render_exploration_group(&mut self, theme: &Theme) {
        let Some(group) = &self.active_exploration else {
            return;
        };
        let entry_idx = group.entry_index;
        let running_item = group.items.iter().rev().find(|it| it.running);
        let total = group.items.len();
        let done_count = group.items.iter().filter(|it| !it.running).count();

        let mut r = Rich::new(false);
        if let Some(active) = running_item {
            let elapsed = group.started.elapsed();
            let spin = SPINNER[(elapsed.as_millis() / 100) as usize % SPINNER.len()];
            r.add("  ", theme.fg(theme.text));
            r.add(&format!("{spin} "), theme.fg(theme.accent).add_modifier(Modifier::BOLD));
            if total == 1 {
                r.add(&active.name, theme.fg(theme.text));
                if !active.brief.is_empty() {
                    r.add("  ", theme.fg(theme.muted));
                    r.add(&active.brief, theme.fg(theme.muted));
                }
                r.add(&format!("  {:.1}s", elapsed.as_secs_f32()), theme.fg(theme.muted));
            } else {
                r.add(
                    &format!("探索中 · 已完成 {done_count} 项 · "),
                    theme.fg(theme.text),
                );
                r.add(&active.name, theme.fg(theme.text));
                if !active.brief.is_empty() {
                    r.add(" ", theme.fg(theme.muted));
                    r.add(&clip_text(&active.brief, 36), theme.fg(theme.muted));
                }
                r.add(&format!("  {:.1}s", elapsed.as_secs_f32()), theme.fg(theme.muted));
            }
        } else if total == 1 {
            let item = &group.items[0];
            let icon_color = if item.has_error {
                theme.error
            } else if item.has_warn {
                theme.warn
            } else {
                theme.success
            };
            // Quiet low-noise styling: ONLY status icon is colored; name is text, details muted.
            r.add("  ▸ ", theme.fg(theme.muted));
            r.add(
                &format!("{} ", item.status_icon),
                theme.fg(icon_color).add_modifier(Modifier::BOLD),
            );
            r.add(&item.name, theme.fg(theme.text));
            if !item.summary.is_empty() {
                r.add("  ", theme.fg(theme.muted));
                r.add(&item.summary, theme.fg(theme.muted));
            }
            if item.elapsed_ms > 0 {
                r.add(
                    &format!("  {:.2}s", item.elapsed_ms as f32 / 1000.0),
                    theme.fg(theme.muted),
                );
            }
        } else {
            let err_count = group.items.iter().filter(|it| it.has_error).count();
            let warn_count = group
                .items
                .iter()
                .filter(|it| !it.has_error && it.has_warn)
                .count();
            let issue_count = err_count + warn_count;
            let (icon, icon_color) = if err_count > 0 {
                ("✗", theme.error)
            } else if warn_count > 0 {
                ("⚠", theme.warn)
            } else {
                ("✓", theme.success)
            };
            let breakdown = format_exploration_breakdown(&group.items);
            let max_item_ms: u64 = group.items.iter().map(|it| it.elapsed_ms).max().unwrap_or(0);
            let effective_ms = group.wall_ms.max(max_item_ms);
            let wall_s = if effective_ms > 0 {
                effective_ms as f32 / 1000.0
            } else {
                group.started.elapsed().as_secs_f32()
            };
            r.add("  ▸ ", theme.fg(theme.muted));
            r.add(
                &format!("{icon} "),
                theme.fg(icon_color).add_modifier(Modifier::BOLD),
            );
            r.add(&format!("已完成 {total} 项探索"), theme.fg(theme.text));
            if !breakdown.is_empty() {
                r.add(&format!("（{breakdown}）"), theme.fg(theme.muted));
            }
            if issue_count > 0 {
                r.add(
                    &format!(" · {issue_count} 项异常"),
                    theme.fg(theme.warn),
                );
            }
            r.add(&format!("  {wall_s:.2}s"), theme.fg(theme.muted));
        }

        let detail = build_exploration_detail(group);
        let text = std::mem::take(&mut r.text);
        self.replace_entry(entry_idx, Style::default(), text, Some(r));
        self.details.items.insert(entry_idx, detail);
    }

    pub fn tool_start(
        &mut self,
        call_id: &str,
        name: &str,
        args: &serde_json::Value,
        theme: &Theme,
    ) {
        self.finish_stream(theme);
        self.finish_thinking(theme);
        let brief = tool_brief(args);
        let is_shell = is_shell_tool(name);
        let is_edit = is_edit_tool(name);

        if is_shell {
            let mut r = Rich::new(false);
            r.add("  ", theme.fg(theme.text));
            r.add("⠋ ", theme.fg(theme.accent).add_modifier(Modifier::BOLD));
            r.add("$ ", theme.fg(theme.accent_dim).add_modifier(Modifier::BOLD));
            let cmd_preview = if brief.is_empty() { name.to_owned() } else { brief.clone() };
            r.add(&cmd_preview, theme.fg(theme.text));
            r.add("  0.0s", theme.fg(theme.muted));
            let idx = self.push_entry(
                Style::default(),
                std::mem::take(&mut r.text),
                Some(r),
                true,
            );
            let params = serde_json::to_string_pretty(args).unwrap_or_default();
            self.details.items.insert(
                idx,
                Detail::activity(
                    &format!("Shell · {name}"),
                    &format!("命令参数\n{params}\n\n状态\n执行中…"),
                ),
            );
            self.active_tools.insert(
                call_id.to_owned(),
                ActiveTool {
                    entry_index: idx,
                    started: Instant::now(),
                    name: name.to_owned(),
                    brief,
                    is_shell: true,
                },
            );
            return;
        }

        if is_edit {
            let mut r = Rich::new(false);
            r.add("  ▸ ", theme.fg(theme.muted));
            r.add("⠋ ", theme.fg(theme.accent).add_modifier(Modifier::BOLD));
            r.add(name, theme.fg(theme.text));
            if !brief.is_empty() {
                r.add(&format!("  {brief}"), theme.fg(theme.muted));
            }
            let idx = self.push_entry(
                Style::default(),
                std::mem::take(&mut r.text),
                Some(r),
                true,
            );
            let params = serde_json::to_string_pretty(args).unwrap_or_default();
            self.details.items.insert(
                idx,
                Detail::activity(name, &format!("调用参数\n{params}\n\n状态\n校验中…")),
            );
            self.active_tools.insert(
                call_id.to_owned(),
                ActiveTool {
                    entry_index: idx,
                    started: Instant::now(),
                    name: name.to_owned(),
                    brief,
                    is_shell: false,
                },
            );
            return;
        }

        // Consecutive non-diff exploration tools collapse into a single quiet line!
        let params = serde_json::to_string_pretty(args).unwrap_or_default();
        let new_item = ExplorationItem {
            call_id: Some(call_id.to_owned()),
            name: name.to_owned(),
            brief: brief.clone(),
            category: classify_exploration(name),
            running: true,
            status_icon: "⠋",
            has_warn: false,
            has_error: false,
            summary: String::new(),
            elapsed_ms: 0,
            detail_section: format!("调用参数\n{params}\n\n状态\n执行中…"),
        };

        let entry_idx = if self.can_merge_exploration()
            && let Some(group) = self.active_exploration.as_mut()
        {
            if group.burst_started.is_none() {
                group.burst_started = Some(Instant::now());
            }
            group.items.push(new_item);
            group.entry_index
        } else {
            let idx = self.push_entry(Style::default(), String::new(), None, true);
            let now = Instant::now();
            self.active_exploration = Some(ExplorationGroup {
                entry_index: idx,
                started: now,
                burst_started: Some(now),
                wall_ms: 0,
                items: vec![new_item],
            });
            idx
        };

        self.active_tools.insert(
            call_id.to_owned(),
            ActiveTool {
                entry_index: entry_idx,
                started: Instant::now(),
                name: name.to_owned(),
                brief,
                is_shell: false,
            },
        );
        self.render_exploration_group(theme);
    }

    pub fn tool_state_update(&mut self, call_id: &str, diag: ToolDiag, theme: &Theme) {
        self.tool_diags.insert(call_id.to_owned(), diag.clone());

        // If this call lives inside the active exploration group, update it quietly and re-render.
        let mut updated_group = false;
        if let Some(group) = &mut self.active_exploration
            && let Some(item) = group
                .items
                .iter_mut()
                .find(|it| it.call_id.as_deref() == Some(call_id))
        {
            if let Some((icon, _)) = diag_icon_color(&diag, theme) {
                item.status_icon = icon;
                item.has_error = matches!(diag.state, "failed" | "timeout" | "cancelled");
                item.has_warn = diag.state == "recoverableError";
            }
            if diag.duration_ms > 0 {
                item.elapsed_ms = diag.duration_ms;
            }
            if diag.local_cache_hit && !item.summary.contains("本地缓存") {
                item.summary.push_str("  ·  本地缓存");
            }
            if diag.truncated && !item.summary.contains("已截断") {
                item.summary.push_str("  ·  已截断");
            }
            if diag.state == "recoverableError" && !item.summary.contains("可恢复错误") {
                item.summary.push_str("  ·  可恢复错误");
            }
            updated_group = true;
        }
        if updated_group {
            self.render_exploration_group(theme);
            return;
        }

        // Standalone tool card (e.g. Shell card): keep quiet styling, only status icon colored.
        if !self.active_tools.contains_key(call_id)
            && let Some(&entry_idx) = self.tool_entries.get(call_id)
            && entry_idx < self.entries.len()
        {
            let existing = self.entries[entry_idx].1.clone();
            if let Some((icon, color)) = diag_icon_color(&diag, theme) {
                let mut suffix = String::new();
                if diag.local_cache_hit && !existing.contains("本地缓存") {
                    suffix.push_str("  ·  本地缓存");
                }
                if diag.truncated && !existing.contains("已截断") {
                    suffix.push_str("  ·  已截断");
                }
                let body = existing
                    .trim_start_matches("  ▸ ")
                    .trim_start_matches(['✓', '⚠', '✗'])
                    .trim_start();
                let mut r = Rich::new(false);
                r.add("  ▸ ", theme.fg(theme.muted));
                r.add(&format!("{icon} "), theme.fg(color).add_modifier(Modifier::BOLD));
                r.add(body, theme.fg(theme.text));
                if !suffix.is_empty() {
                    r.add(&suffix, theme.fg(theme.muted));
                }
                let text = std::mem::take(&mut r.text);
                self.replace_entry(entry_idx, Style::default(), text, Some(r));
            }
        }
    }

    pub fn tool_finish(
        &mut self,
        call_id: Option<&str>,
        name: &str,
        args: &serde_json::Value,
        output: &str,
        theme: &Theme,
    ) -> Option<ShellReductionReport> {
        self.finish_stream(theme);
        self.finish_thinking(theme);

        let active = call_id.and_then(|id| self.active_tools.remove(id));
        let diag = call_id.and_then(|id| self.tool_diags.get(id).cloned());
        let brief = active
            .as_ref()
            .map(|a| a.brief.clone())
            .unwrap_or_else(|| tool_brief(args));
        let elapsed_ms = diag.as_ref().map_or_else(
            || {
                active
                    .as_ref()
                    .map_or(0, |a| a.started.elapsed().as_millis() as u64)
            },
            |d| d.duration_ms,
        );

        // === Specialized Shell Execution Collapsible Card ===
        if is_shell_tool(name) {
            let (rich, detail, reduction) =
                build_shell_card(name, &brief, args, output, elapsed_ms, diag.as_ref(), theme);
            let mut r = rich;
            let text = std::mem::take(&mut r.text);
            let final_idx = if let Some(running) = active {
                self.replace_entry(running.entry_index, Style::default(), text, Some(r));
                self.details.items.insert(running.entry_index, detail);
                running.entry_index
            } else {
                let idx = self.push_entry(Style::default(), text, Some(r), true);
                self.details.items.insert(idx, detail);
                idx
            };
            if let Some(id) = call_id {
                self.tool_entries.insert(id.to_owned(), final_idx);
            }
            return reduction;
        }

        // === Standalone Edit / File Lifecycle Tool Line (never folded into exploration) ===
        if is_edit_tool(name) {
            let (status_icon, status_color, summary_text, display_output) =
                summarize_tool(name, &brief, output, theme);
            let mut r = Rich::new(false);
            r.add("  ▸ ", theme.fg(theme.muted));
            r.add(
                &format!("{status_icon} "),
                theme.fg(status_color).add_modifier(Modifier::BOLD),
            );
            r.add(name, theme.fg(theme.text));
            if !summary_text.is_empty() {
                r.add(&format!("  {summary_text}"), theme.fg(theme.muted));
            }
            let text = std::mem::take(&mut r.text);
            let parameters = serde_json::to_string_pretty(args).unwrap_or_default();
            let detail = Detail::activity(
                name,
                &format!("调用参数\n{parameters}\n\n返回内容\n{display_output}"),
            );
            let final_idx = if let Some(running) = active {
                self.replace_entry(running.entry_index, Style::default(), text, Some(r));
                self.details.items.insert(running.entry_index, detail);
                running.entry_index
            } else {
                let idx = self.push_entry(Style::default(), text, Some(r), true);
                self.details.items.insert(idx, detail);
                idx
            };
            if let Some(id) = call_id {
                self.tool_entries.insert(id.to_owned(), final_idx);
            }
            return None;
        }

        // === Exploration / Read / Search / Code Skeleton Tool (folded single line!) ===
        let (mut status_icon, mut status_color, mut summary_text, display_output) =
            summarize_tool(name, &brief, output, theme);

        let mut has_error = status_icon == "✗";
        let mut has_warn = status_icon == "⚠";
        if let Some(d) = &diag {
            if let Some((icon, color)) = diag_icon_color(d, theme) {
                if (!has_error && !has_warn)
                    || matches!(d.state, "failed" | "timeout" | "cancelled")
                {
                    status_icon = icon;
                    status_color = color;
                }
                has_error = has_error || matches!(d.state, "failed" | "timeout" | "cancelled");
                has_warn = !has_error && (has_warn || d.state == "recoverableError");
            }
            if d.local_cache_hit && !summary_text.contains("本地缓存") {
                summary_text.push_str("  ·  本地缓存");
            }
            if d.truncated && !summary_text.contains("已截断") {
                summary_text.push_str("  ·  已截断");
            }
            if d.state == "recoverableError" && !summary_text.contains("可恢复错误") {
                summary_text.push_str("  ·  可恢复错误");
            }
        }
        let _ = status_color;

        let parameters = serde_json::to_string_pretty(args).unwrap_or_default();
        let detail_section = format!("调用参数\n{parameters}\n\n返回内容\n{display_output}");

        // Update existing running item inside active exploration group if present
        if let Some(group) = &mut self.active_exploration
            && let Some(cid) = call_id
            && let Some(item) = group
                .items
                .iter_mut()
                .find(|it| it.call_id.as_deref() == Some(cid))
        {
            item.running = false;
            item.status_icon = status_icon;
            item.has_warn = has_warn;
            item.has_error = has_error;
            item.summary = summary_text;
            item.elapsed_ms = elapsed_ms;
            item.detail_section = detail_section;
            if !group.items.iter().any(|it| it.running)
                && let Some(started) = group.burst_started.take()
            {
                group.wall_ms = group
                    .wall_ms
                    .saturating_add(started.elapsed().as_millis() as u64);
            }
            let entry_idx = group.entry_index;
            self.render_exploration_group(theme);
            self.tool_entries.insert(cid.to_owned(), entry_idx);
            return None;
        }

        // Otherwise merge into current tail exploration group or start a fresh 1-line group
        let completed_item = ExplorationItem {
            call_id: call_id.map(str::to_owned),
            name: name.to_owned(),
            brief,
            category: classify_exploration(name),
            running: false,
            status_icon,
            has_warn,
            has_error,
            summary: summary_text,
            elapsed_ms,
            detail_section,
        };
        let entry_idx = if self.can_merge_exploration()
            && let Some(group) = self.active_exploration.as_mut()
        {
            group.items.push(completed_item);
            group.entry_index
        } else {
            let idx = self.push_entry(Style::default(), String::new(), None, true);
            self.active_exploration = Some(ExplorationGroup {
                entry_index: idx,
                started: Instant::now(),
                burst_started: None,
                wall_ms: 0,
                items: vec![completed_item],
            });
            idx
        };
        self.render_exploration_group(theme);
        if let Some(id) = call_id {
            self.tool_entries.insert(id.to_owned(), entry_idx);
        }
        None
    }

    pub fn thinking_delta(&mut self, delta: &str, theme: &Theme) {
        if delta.is_empty() {
            return;
        }
        self.finish_stream(theme);
        let cleaned = clean(delta);
        if self.active_thinking.is_none() {
            let mut h = Rich::new(false);
            h.add("  ▾ ", theme.fg(theme.accent_dim));
            h.add("⠋ 思考中 · 0.0s · 0 字", theme.fg(theme.accent_dim).add_modifier(Modifier::BOLD));
            let header_index = self.push_entry(
                Style::default(),
                std::mem::take(&mut h.text),
                Some(h),
                true,
            );
            self.details
                .items
                .insert(header_index, Detail::activity("模型思考", ""));

            let mut p = Rich::new(true);
            p.add("    ┆ ", theme.fg(theme.border));
            p.set_hanging("    ┆ ", theme.fg(theme.border));
            let preview_index = self.push_entry(
                Style::default(),
                std::mem::take(&mut p.text),
                Some(p),
                false,
            );
            self.active_thinking = Some(ActiveThinking {
                header_index,
                preview_index,
                started: Instant::now(),
                chars: 0,
                tail_preview: String::new(),
            });
        }

        if let Some(thinking) = self.active_thinking.as_mut() {
            thinking.chars += cleaned.chars().count();
            if let Some(detail) = self.details.items.get_mut(&thinking.header_index) {
                detail.text.push_str(&cleaned);
                let tail: Vec<&str> = detail
                    .text
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .rev()
                    .take(2)
                    .collect();
                let joined: String = tail
                    .into_iter()
                    .rev()
                    .map(|l| l.trim())
                    .collect::<Vec<_>>()
                    .join(" · ");
                thinking.tail_preview = joined.chars().take(120).collect();
            }
            let elapsed = thinking.started.elapsed();
            let spin = SPINNER[(elapsed.as_millis() / 100) as usize % SPINNER.len()];
            let mut h = Rich::new(false);
            h.add("  ▾ ", theme.fg(theme.accent_dim));
            h.add(
                &format!(
                    "{spin} 思考中 · {:.1}s · {} 字",
                    elapsed.as_secs_f32(),
                    thinking.chars
                ),
                theme.fg(theme.accent_dim).add_modifier(Modifier::BOLD),
            );
            h.add("  (Ctrl+O 查看全文)", theme.fg(theme.muted));
            let h_idx = thinking.header_index;
            let p_idx = thinking.preview_index;
            let preview_text = thinking.tail_preview.clone();
            let h_str = std::mem::take(&mut h.text);
            self.replace_entry(h_idx, Style::default(), h_str, Some(h));

            let mut p = Rich::new(true);
            p.add("    ┆ ", theme.fg(theme.border));
            p.add(
                &preview_text,
                theme.fg(theme.muted).add_modifier(Modifier::ITALIC),
            );
            p.set_hanging("    ┆ ", theme.fg(theme.border));
            let p_str = std::mem::take(&mut p.text);
            self.replace_entry(p_idx, Style::default(), p_str, Some(p));
        }
    }

    pub fn finish_thinking(&mut self, theme: &Theme) {
        let Some(thinking) = self.active_thinking.take() else {
            return;
        };
        let elapsed = thinking.started.elapsed().as_secs_f32();
        let mut h = Rich::new(false);
        h.add("  ▸ ", theme.fg(theme.accent_dim));
        h.add(
            &format!("已思考 · {elapsed:.1}s · {} 字", thinking.chars),
            theme.fg(theme.accent_dim).add_modifier(Modifier::BOLD),
        );
        h.add("  (点击或 Ctrl+O 展开)", theme.fg(theme.muted));
        let h_str = std::mem::take(&mut h.text);
        self.replace_entry(thinking.header_index, Style::default(), h_str, Some(h));

        // Collapse preview line to subtle single summary line
        let summary_snip: String = thinking.tail_preview.chars().take(72).collect();
        if summary_snip.is_empty() {
            self.replace_entry(thinking.preview_index, theme.fg(theme.muted), String::new(), None);
        } else {
            let mut p = Rich::new(false);
            p.add("    ┆ ", theme.fg(theme.border));
            p.add(
                &format!("{summary_snip}…"),
                theme.fg(theme.muted).add_modifier(Modifier::ITALIC),
            );
            let p_str = std::mem::take(&mut p.text);
            self.replace_entry(thinking.preview_index, Style::default(), p_str, Some(p));
        }
    }

    pub fn tick_live(&mut self, theme: &Theme) {
        let shell_updates: Vec<(usize, String, String, Instant)> = self
            .active_tools
            .values()
            .filter(|t| t.is_shell)
            .map(|t| (t.entry_index, t.name.clone(), t.brief.clone(), t.started))
            .collect();
        for (idx, name, brief, started) in shell_updates {
            let elapsed = started.elapsed();
            let spin = SPINNER[(elapsed.as_millis() / 100) as usize % SPINNER.len()];
            let mut r = Rich::new(false);
            r.add("  ", theme.fg(theme.text));
            r.add(&format!("{spin} "), theme.fg(theme.accent).add_modifier(Modifier::BOLD));
            r.add("$ ", theme.fg(theme.accent_dim).add_modifier(Modifier::BOLD));
            let cmd = if brief.is_empty() { name.as_str() } else { brief.as_str() };
            r.add(cmd, theme.fg(theme.text));
            r.add(&format!("  {:.1}s", elapsed.as_secs_f32()), theme.fg(theme.muted));
            let text = std::mem::take(&mut r.text);
            self.replace_entry(idx, Style::default(), text, Some(r));
        }

        if self
            .active_exploration
            .as_ref()
            .is_some_and(|g| g.items.iter().any(|it| it.running))
        {
            self.render_exploration_group(theme);
        }

        if let Some(thinking) = &self.active_thinking {
            let elapsed = thinking.started.elapsed();
            let spin = SPINNER[(elapsed.as_millis() / 100) as usize % SPINNER.len()];
            let mut h = Rich::new(false);
            h.add("  ▾ ", theme.fg(theme.accent_dim));
            h.add(
                &format!(
                    "{spin} 思考中 · {:.1}s · {} 字",
                    elapsed.as_secs_f32(),
                    thinking.chars
                ),
                theme.fg(theme.accent_dim).add_modifier(Modifier::BOLD),
            );
            h.add("  (Ctrl+O 查看全文)", theme.fg(theme.muted));
            let h_idx = thinking.header_index;
            let h_str = std::mem::take(&mut h.text);
            self.replace_entry(h_idx, Style::default(), h_str, Some(h));
        }
    }

    pub fn append(&mut self, text: &str) {
        self.incoming.push_str(text);
    }

    pub fn finish_stream(&mut self, theme: &Theme) {
        self.flush(theme);
        if !self.markdown.pending.is_empty() {
            self.pop_pending();
            let target_w = self.effective_width();
            if Markdown::is_table_row(&self.markdown.pending) {
                let row = self.markdown.pending.trim().to_owned();
                self.markdown.table_rows.push(row);
                self.redraw_table(target_w, theme);
            } else {
                if self.markdown.in_table() {
                    self.markdown.clear_table();
                    self.table_start = None;
                }
                if let FormatOutput::Lines(lines) = self.markdown.format(true, target_w, theme) {
                    for line in lines {
                        self.push_rich_raw(line);
                    }
                }
            }
            self.markdown.pending.clear();
        }
        self.markdown.clear_table();
        self.table_start = None;
        self.pending_count = 0;
    }

    fn effective_width(&self) -> usize {
        if self.width > 0 { self.width } else { 80 }
    }

    fn pop_pending(&mut self) {
        for _ in 0..self.pending_count {
            if self.entries.pop().is_some() {
                let idx = self.entries.len();
                self.rich.remove(&idx);
                self.cards.remove(&idx);
            }
        }
        self.pending_count = 0;
        self.dirty_layout = true;
    }

    fn push_rich_raw(&mut self, mut rich: Rich) -> usize {
        let index = self.entries.len();
        let text = std::mem::take(&mut rich.text);
        self.entries.push((Style::default(), text));
        self.rich.insert(index, rich);
        self.dirty_layout = true;
        index
    }

    fn redraw_table(&mut self, target_w: usize, theme: &Theme) {
        let start = *self.table_start.get_or_insert(self.entries.len());
        while self.entries.len() > start {
            self.entries.pop();
            let idx = self.entries.len();
            self.rich.remove(&idx);
            self.cards.remove(&idx);
        }
        for row in self.markdown.render_table(target_w, theme) {
            self.push_rich_raw(row);
        }
        self.dirty_layout = true;
    }

    fn flush_with_default_theme(&mut self) {
        if !self.incoming.is_empty() {
            let theme = Theme::default();
            self.flush(&theme);
        }
    }

    pub fn flush(&mut self, theme: &Theme) {
        if self.incoming.is_empty() {
            return;
        }
        let target_w = self.effective_width();
        self.pop_pending();

        let incoming = std::mem::take(&mut self.incoming);
        for part in clean(&incoming).split_inclusive('\n') {
            let complete = part.ends_with('\n');
            self.markdown.pending.push_str(part.trim_end_matches('\n'));
            if complete {
                if !Markdown::is_table_row(&self.markdown.pending) && self.markdown.in_table() {
                    self.markdown.clear_table();
                    self.table_start = None;
                }
                match self.markdown.format(true, target_w, theme) {
                    FormatOutput::TableUpdated => self.redraw_table(target_w, theme),
                    FormatOutput::Lines(lines) => {
                        for line in lines {
                            self.push_rich_raw(line);
                        }
                    }
                }
                self.markdown.pending.clear();
            }
        }

        if !self.markdown.pending.is_empty() {
            if Markdown::is_table_row(&self.markdown.pending) {
                let mut r = Rich::new(false);
                r.add("  ", theme.fg(theme.text));
                r.add(self.markdown.pending.trim(), theme.fg(theme.muted));
                self.push_rich_raw(r);
                self.pending_count = 1;
            } else {
                match self.markdown.format(false, target_w, theme) {
                    FormatOutput::Lines(lines) => {
                        let count = lines.len();
                        for line in lines {
                            self.push_rich_raw(line);
                        }
                        self.pending_count = count;
                    }
                    FormatOutput::TableUpdated => {}
                }
            }
        }
        self.dirty_layout = true;
    }

    pub fn reflow(&mut self, width: usize, theme: &Theme) {
        self.flush(theme);
        if width != self.width || self.dirty_layout {
            let anchor = if self.scroll > 0 {
                self.layout
                    .get(self.layout.len().saturating_sub(self.scroll + 1))
                    .copied()
            } else {
                None
            };
            let old_len = self.layout.len();
            self.layout.clear();
            self.width = width;
            self.dirty_layout = false;
            for index in 0..self.entries.len() {
                self.wrap_entry(index);
            }
            if self.scroll > 0 {
                if let Some((index, start, _, _)) = anchor {
                    let pos = self
                        .layout
                        .partition_point(|entry| (entry.0, entry.1) <= (index, start));
                    self.scroll = self.layout.len().saturating_sub(pos);
                } else {
                    self.scroll = self
                        .scroll
                        .saturating_add(self.layout.len())
                        .saturating_sub(old_len);
                }
            }
        }
    }

    pub fn draw(&mut self, frame: &mut Frame, area: Rect, theme: &Theme, generating: bool) {
        // Reserve 1 rightmost column for scrollbar when content overflows
        let needs_scrollbar = area.width >= 20;
        let content_w = if needs_scrollbar {
            (area.width - 1) as usize
        } else {
            area.width as usize
        };
        self.reflow(content_w, theme);
        let height = area.height as usize;
        let total = self.layout.len();
        self.scroll = self.scroll.min(total.saturating_sub(height));
        let end = total - self.scroll;
        let start = end.saturating_sub(height);

        let content_area = Rect::new(area.x, area.y, content_w as u16, area.height);
        self.render(frame, content_area, start);

        if needs_scrollbar && total > height && height >= 3 {
            let bar_x = area.right() - 1;
            let thumb_h = ((height * height) / total).clamp(1, height);
            let max_scroll = total.saturating_sub(height).max(1);
            let top_ratio = start as f64 / max_scroll as f64;
            let thumb_y = ((height - thumb_h) as f64 * top_ratio).round() as usize;
            let track_style = theme.fg(theme.border);
            let thumb_style = theme.fg(theme.accent);
            for row in 0..height {
                let (ch, style) = if row >= thumb_y && row < thumb_y + thumb_h {
                    ("┃", thumb_style)
                } else {
                    ("│", track_style)
                };
                frame.render_widget(
                    Span::styled(ch, style),
                    Rect::new(bar_x, area.y + row as u16, 1, 1),
                );
            }
        }

        // Floating new-output pill when user scrolled up during generation
        if self.scroll > 0 && generating && area.height >= 4 && area.width >= 28 {
            let pill_text = format!(" ↓ 新输出到达 · ↑{} 行 · End 回到底部 ", self.scroll);
            let pill_w = (pill_text.width() as u16).min(content_area.width);
            let pill_x = content_area.right().saturating_sub(pill_w + 1);
            let pill_y = content_area.bottom().saturating_sub(1);
            let pill_rect = Rect::new(pill_x, pill_y, pill_w, 1);
            frame.render_widget(Clear, pill_rect);
            frame.render_widget(
                Paragraph::new(Line::styled(pill_text, theme.pill(theme.accent))),
                pill_rect,
            );
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, start: usize) {
        self.details.locate(
            area,
            self.layout[start..]
                .iter()
                .take(area.height as usize)
                .map(|entry| entry.0),
        );
        let visible = self.layout[start..]
            .iter()
            .take(area.height as usize)
            .map(|&(index, start, end, continuation)| {
                let (style, text) = &self.entries[index];
                if let Some(rich) = self.rich.get(&index) {
                    return rich.line(text, start, end, continuation);
                }
                let line = Line::styled(&text[start..end], *style);
                if self.cards.contains(&index) {
                    line.patch_style(Style::default().add_modifier(Modifier::BOLD))
                } else {
                    line
                }
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(visible), area);
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn layout_len(&self) -> usize {
        self.layout.len()
    }
}

fn diag_icon_color(diag: &ToolDiag, theme: &Theme) -> Option<(&'static str, Color)> {
    match diag.state {
        "completed" => Some(("✓", theme.success)),
        "recoverableError" => Some(("⚠", theme.warn)),
        "failed" | "timeout" | "cancelled" => Some(("✗", theme.error)),
        _ => None,
    }
}

pub(super) fn is_shell_tool(name: &str) -> bool {
    matches!(
        name,
        "run_shell" | "run-shell" | "shell_status" | "shell-status" | "shell_kill" | "shell-kill"
    )
}

pub(super) fn is_edit_tool(name: &str) -> bool {
    matches!(
        name,
        "propose_edits" | "create_file" | "delete_file" | "rename_file"
    )
}

fn classify_exploration(name: &str) -> ExplorationCategory {
    match name {
        "read" | "read_file" | "read_observation" | "view" | "output_slice" | "history_slice" => {
            ExplorationCategory::Read
        }
        "list_files" => ExplorationCategory::List,
        "file_outline" | "file-outline" | "repo_map" | "repo-map" => ExplorationCategory::Outline,
        "grep-search"
        | "codebase_search"
        | "codebase-retrieval"
        | "codebase-retrieval-raw"
        | "code-graph"
        | "index-status" => ExplorationCategory::Search,
        _ => ExplorationCategory::Other,
    }
}

fn format_exploration_breakdown(items: &[ExplorationItem]) -> String {
    let mut reads = 0usize;
    let mut searches = 0usize;
    let mut lists = 0usize;
    let mut outlines = 0usize;
    let mut others = 0usize;
    for item in items {
        match item.category {
            ExplorationCategory::Read => reads += 1,
            ExplorationCategory::Search => searches += 1,
            ExplorationCategory::List => lists += 1,
            ExplorationCategory::Outline => outlines += 1,
            ExplorationCategory::Other => others += 1,
        }
    }
    let mut parts = Vec::new();
    if reads > 0 {
        parts.push(format!("读取 {reads} 文件"));
    }
    if searches > 0 {
        parts.push(format!("检索 {searches} 次"));
    }
    if lists > 0 {
        parts.push(format!("列表 {lists} 次"));
    }
    if outlines > 0 {
        parts.push(format!("骨架 {outlines} 次"));
    }
    if others > 0 {
        parts.push(format!("其他 {others} 次"));
    }
    parts.join(" · ")
}

fn build_exploration_detail(group: &ExplorationGroup) -> Detail {
    if group.items.len() == 1 {
        let item = &group.items[0];
        return Detail::activity(&item.name, &item.detail_section);
    }
    let mut body = String::new();
    body.push_str(&format!(
        "共 {} 项工具调用（{}）\n\n",
        group.items.len(),
        format_exploration_breakdown(&group.items)
    ));
    for (i, item) in group.items.iter().enumerate() {
        let elapsed = if item.elapsed_ms > 0 {
            format!(" ({:.2}s)", item.elapsed_ms as f32 / 1000.0)
        } else {
            String::new()
        };
        body.push_str(&format!(
            "{:>2}. {} {}  {}{elapsed}\n",
            i + 1,
            item.status_icon,
            item.name,
            if item.summary.is_empty() {
                &item.brief
            } else {
                &item.summary
            }
        ));
    }
    for (i, item) in group.items.iter().enumerate() {
        body.push_str(&format!(
            "\n──────────────── [{}] {} {} ────────────────\n{}\n",
            i + 1,
            item.status_icon,
            item.name,
            item.detail_section
        ));
    }
    Detail::activity(&format!("探索记录（{} 项）", group.items.len()), &body)
}

fn build_shell_card(
    name: &str,
    brief: &str,
    args: &serde_json::Value,
    output: &str,
    elapsed_ms: u64,
    diag: Option<&ToolDiag>,
    theme: &Theme,
) -> (Rich, Detail, Option<ShellReductionReport>) {
    let parsed = serde_json::from_str::<serde_json::Value>(output).ok();
    // Also parse Codex's plain-text shell header:
    // `handle=<id> exit_code=Some(0) timed_out=false raw_bytes=1000 compressed_bytes=200\n<body>`
    let header_meta = parse_shell_header_line(output);

    let cmd = args["command"]
        .as_str()
        .or_else(|| args["cmd"].as_str())
        .or_else(|| parsed.as_ref().and_then(|v| v["command"].as_str()))
        .unwrap_or(brief);
    let cmd_single = clean(cmd).replace('\n', " ");
    let cmd_clipped = clip_text(&cmd_single, 56);

    let exit_code = parsed
        .as_ref()
        .and_then(|v| {
            v["exit_code"]
                .as_i64()
                .or_else(|| v["exitCode"].as_i64())
                .or_else(|| v["status"].as_i64())
        })
        .or_else(|| header_meta.as_ref().and_then(|m| m.exit_code));
    let timed_out = parsed
        .as_ref()
        .and_then(|v| v["timed_out"].as_bool())
        .or_else(|| header_meta.as_ref().map(|m| m.timed_out))
        .unwrap_or(false);
    let state_str = parsed
        .as_ref()
        .and_then(|v| {
            v["state"]
                .as_str()
                .or_else(|| v["status"].as_str())
                .or_else(|| (v["running"] == true).then_some("running"))
        })
        .or_else(|| timed_out.then_some("timeout"));
    let is_json_error = parsed.as_ref().is_some_and(|v| v["error"].is_string());

    // RTK noise-reduction metrics (supports JSON top-level/nested OR Codex plain-text header)
    let rtk_obj = parsed.as_ref().and_then(|v| {
        v.get("rtk")
            .or_else(|| v.get("compression"))
            .or_else(|| v.get("noise_reduction"))
            .filter(|o| o.is_object())
            .or(Some(v))
    });
    let raw_bytes = rtk_obj
        .and_then(|v| v["raw_bytes"].as_u64().or_else(|| v["rawBytes"].as_u64()))
        .or_else(|| header_meta.as_ref().and_then(|m| m.raw_bytes));
    let filtered_bytes = rtk_obj
        .and_then(|v| {
            v["filtered_bytes"]
                .as_u64()
                .or_else(|| v["compressed_bytes"].as_u64())
                .or_else(|| v["filteredBytes"].as_u64())
        })
        .or_else(|| header_meta.as_ref().and_then(|m| m.compressed_bytes));
    let saved_tokens = rtk_obj
        .and_then(|v| {
            v["saved_tokens"]
                .as_u64()
                .or_else(|| v["estimated_tokens_saved"].as_u64())
                .or_else(|| v["savedTokens"].as_u64())
        });
    let explicit_pct = rtk_obj.and_then(|v| {
        v["rtk_reduction_pct"]
            .as_u64()
            .or_else(|| v["reduction_pct"].as_u64())
            .or_else(|| v["saved_pct"].as_u64())
            .or_else(|| v["reductionPct"].as_u64())
    });
    let computed_pct = explicit_pct.or_else(|| {
        let (raw, filt) = (raw_bytes?, filtered_bytes?);
        if raw > 0 && raw > filt {
            Some(((raw - filt).saturating_mul(100) / raw).min(99))
        } else {
            None
        }
    });
    let slice_handle = parsed
        .as_ref()
        .and_then(|v| {
            v["slice_handle"]
                .as_str()
                .or_else(|| v["output_handle"].as_str())
                .or_else(|| v["handle"].as_str())
                .or_else(|| v["artifact_id"].as_str())
        })
        .or_else(|| header_meta.as_ref().and_then(|m| m.handle.as_deref()));
    let reduction = match (raw_bytes, filtered_bytes, saved_tokens) {
        (Some(raw), Some(filt), tok) if raw > filt || tok.unwrap_or(0) > 0 => {
            Some(ShellReductionReport {
                handle: slice_handle.map(str::to_owned),
                raw_bytes: raw,
                filtered_bytes: filt,
                saved_tokens: tok,
            })
        }
        (None, None, Some(tok)) if tok > 0 => Some(ShellReductionReport {
            handle: slice_handle.map(str::to_owned),
            raw_bytes: tok.saturating_mul(4),
            filtered_bytes: 0,
            saved_tokens: Some(tok),
        }),
        _ => None,
    };

    let (status_icon, status_color) = if timed_out {
        ("✗", theme.error)
    } else if let Some(code) = exit_code {
        if code == 0 {
            ("✓", theme.success)
        } else {
            ("✗", theme.error)
        }
    } else if is_json_error {
        ("✗", theme.error)
    } else if name.contains("kill") || state_str == Some("killed") {
        ("⚠", theme.warn)
    } else {
        ("✓", theme.success)
    };

    let mut r = Rich::new(false);
    r.add("  ▸ ", theme.fg(theme.muted));
    r.add(
        &format!("{status_icon} "),
        theme.fg(status_color).add_modifier(Modifier::BOLD),
    );
    r.add("$ ", theme.fg(theme.accent_dim).add_modifier(Modifier::BOLD));
    r.add(
        if cmd_clipped.is_empty() { name } else { &cmd_clipped },
        theme.fg(theme.text),
    );

    if let Some(code) = exit_code {
        let badge_color = if code == 0 { theme.success } else { theme.error };
        r.add("  ", theme.fg(theme.muted));
        r.add(
            &format!("[exit {code}]"),
            theme.fg(badge_color).add_modifier(Modifier::BOLD),
        );
    } else if let Some(st) = state_str {
        r.add("  ", theme.fg(theme.muted));
        r.add(&format!("[{st}]"), theme.fg(theme.accent));
    }

    if let Some(pct) = computed_pct
        && pct > 0
    {
        r.add("  ", theme.fg(theme.muted));
        r.add(
            &format!("↓{pct}% Token"),
            theme.fg(theme.accent).add_modifier(Modifier::BOLD),
        );
    }

    if slice_handle.is_some() {
        r.add("  · 切片句柄", theme.fg(theme.muted));
    }
    if diag.is_some_and(|d| d.truncated) {
        r.add("  · 已截断", theme.fg(theme.warn));
    }
    if elapsed_ms > 0 {
        r.add(
            &format!("  {:.2}s", elapsed_ms as f32 / 1000.0),
            theme.fg(theme.muted),
        );
    }

    // Build expanded detail viewer text
    let mut detail_body = format!("工具：{name}\n命令：{cmd_single}\n");
    if let Some(code) = exit_code {
        detail_body.push_str(&format!("退出码：{code}\n"));
    }
    if elapsed_ms > 0 {
        detail_body.push_str(&format!("耗时：{:.2}s\n", elapsed_ms as f32 / 1000.0));
    }
    if let Some(pct) = computed_pct {
        detail_body.push_str(&format!("RTK 输出降噪：↓{pct}% Token"));
        if let (Some(raw), Some(filt)) = (raw_bytes, filtered_bytes) {
            detail_body.push_str(&format!(
                " ({} → {})",
                format_bytes(raw),
                format_bytes(filt)
            ));
        }
        detail_body.push('\n');
    }
    if let Some(handle) = slice_handle {
        detail_body.push_str(&format!(
            "切片句柄：{handle}（可按需按偏移读取完整原始输出）\n"
        ));
    }
    detail_body.push('\n');
    if let Some(v) = &parsed {
        let stdout = v["stdout"].as_str().or_else(|| v["output"].as_str());
        let stderr = v["stderr"].as_str();
        if stdout.is_some() || stderr.is_some() {
            if let Some(out) = stdout
                && !out.is_empty()
            {
                detail_body.push_str("── stdout ──\n");
                detail_body.push_str(out);
                if !out.ends_with('\n') {
                    detail_body.push('\n');
                }
            }
            if let Some(err) = stderr
                && !err.is_empty()
            {
                detail_body.push_str("\n── stderr ──\n");
                detail_body.push_str(err);
                if !err.ends_with('\n') {
                    detail_body.push('\n');
                }
            }
        } else {
            detail_body.push_str("── 返回内容 ──\n");
            detail_body.push_str(output);
        }
    } else {
        detail_body.push_str("── 返回内容 ──\n");
        detail_body.push_str(output);
    }

    let title = format!("Shell · {}", clip_text(&cmd_single, 48));
    (r, Detail::activity(&title, &detail_body), reduction)
}

struct ShellHeaderMeta {
    handle: Option<String>,
    exit_code: Option<i64>,
    timed_out: bool,
    raw_bytes: Option<u64>,
    compressed_bytes: Option<u64>,
}

fn parse_shell_header_line(output: &str) -> Option<ShellHeaderMeta> {
    let first = output.lines().next()?;
    if !first.starts_with("handle=") {
        return None;
    }
    let mut meta = ShellHeaderMeta {
        handle: None,
        exit_code: None,
        timed_out: false,
        raw_bytes: None,
        compressed_bytes: None,
    };
    for token in first.split_whitespace() {
        if let Some(val) = token.strip_prefix("handle=") {
            meta.handle = Some(val.to_owned());
        } else if let Some(val) = token.strip_prefix("exit_code=") {
            let trimmed = val
                .strip_prefix("Some(")
                .and_then(|s| s.strip_suffix(')'))
                .unwrap_or(val);
            meta.exit_code = trimmed.parse::<i64>().ok();
        } else if let Some(val) = token.strip_prefix("timed_out=") {
            meta.timed_out = val == "true";
        } else if let Some(val) = token.strip_prefix("raw_bytes=") {
            meta.raw_bytes = val.parse::<u64>().ok();
        } else if let Some(val) = token.strip_prefix("compressed_bytes=") {
            meta.compressed_bytes = val.parse::<u64>().ok();
        }
    }
    Some(meta)
}

fn tool_brief(args: &serde_json::Value) -> String {
    if let Some(first_path) = args["changes"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|item| item["path"].as_str())
    {
        return first_path
            .replace(['\r', '\n'], " ")
            .chars()
            .take(52)
            .collect();
    }
    [
        "command",
        "cmd",
        "path",
        "file",
        "suffix",
        "query",
        "information_request",
        "pattern",
        "directory",
        "root",
        "job_id",
        "id",
    ]
    .iter()
    .find_map(|field| args[*field].as_str())
    .unwrap_or_default()
    .replace(['\r', '\n'], " ")
    .chars()
    .take(52)
    .collect()
}

#[cfg(test)]
pub(super) fn summarize_tool_for_test(
    name: &str,
    brief: &str,
    output: &str,
    theme: &Theme,
) -> String {
    summarize_tool(name, brief, output, theme).2
}

fn summarize_tool(
    name: &str,
    brief: &str,
    output: &str,
    theme: &Theme,
) -> (&'static str, Color, String, String) {
    let parsed = serde_json::from_str::<serde_json::Value>(output).ok();
    // Recoverable edit self-correction envelope from dimo-core (`EditValidationFailure`)
    if let Some(v) = &parsed
        && v["recoverable"] == true
        && v["isError"] == true
        && let Some(err_obj) = v["error"].as_object()
    {
        let path = err_obj
            .get("path")
            .and_then(|x| x.as_str())
            .unwrap_or(brief);
        let reason = err_obj
            .get("reason")
            .and_then(|x| x.as_str())
            .unwrap_or("校验未通过");
        let suggestion = err_obj
            .get("suggestion")
            .and_then(|x| x.as_str())
            .unwrap_or_default();
        let summary = format!("{path}  ·  {reason}  ·  自纠重试中");
        let detail = format!("目标路径：{path}\n原因：{reason}\n建议：{suggestion}\n状态：文件未写入，模型自纠中");
        return ("⚠", theme.warn, summary, detail);
    }
    // Applied edit transaction tool result when resuming a saved session
    if let Some(v) = &parsed
        && v["applied"] == true
        && let Some(receipt) = v["receipt"].as_str()
    {
        let summary = format!("已写入 · {receipt}");
        return ("✓", theme.success, summary, output.to_owned());
    }
    let is_json_error = parsed
        .as_ref()
        .is_some_and(|v| v["error"].is_string());

    if name == "list_files"
        && let Some(files) = parsed.as_ref().and_then(|v| v["files"].as_array())
    {
        let joined = files
            .iter()
            .filter_map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let summary = if brief.is_empty() {
            format!("{} 个文件", files.len())
        } else {
            format!("{brief}  ·  {} 个文件", files.len())
        };
        return ("✓", theme.success, summary, joined);
    }

    if name == "read_file"
        && let Some(page) = &parsed
    {
        if page["deduplicated"] == true {
            let summary = if let Some(obs_id) = page["obs_id"].as_str() {
                format!("{brief}  ·  未变更复用 ({obs_id})")
            } else {
                format!("{brief}  ·  未变更复用")
            };
            return ("✓", theme.success, summary, output.to_owned());
        }
        if let Some(total) = page["total_bytes"].as_u64() {
            if let Some(start) = page["offset"].as_u64() {
                let end = page["next_offset"].as_u64().unwrap_or(total);
                if page["distilled"] == true {
                    let lines = page["rawLines"].as_u64().unwrap_or(0);
                    let obs_id = page["obs_id"].as_str().unwrap_or_default();
                    let mut summary = format!("{brief}  ·  {lines} 行  ·  {end}/{total} B");
                    if !obs_id.is_empty() {
                        summary.push_str(&format!("  ·  {obs_id}"));
                    }
                    let mut detail = String::new();
                    if !obs_id.is_empty() {
                        detail.push_str(&format!("归档句柄：{obs_id}（{lines} 行，{total} B）\n"));
                    }
                    if let Some(skeleton) = page["astSkeleton"].as_array() {
                        detail.push_str("\n代码骨架：\n");
                        for item in skeleton {
                            if let Some(s) = item.as_str() {
                                detail.push_str("  ");
                                detail.push_str(s);
                                detail.push('\n');
                            }
                        }
                    } else {
                        detail.push_str(output);
                    }
                    return ("✓", theme.success, summary, detail);
                }
                let text = page["text"].as_str().unwrap_or(output);
                let lines = text.lines().count();
                let mut summary = format!("{brief}  ·  {lines} 行  ·  {end}/{total} B");
                if let Some(req) = page["requested_offset"].as_u64() {
                    summary.push_str(&format!("  ·  偏移对齐 {req}→{start}"));
                }
                return ("✓", theme.success, summary, text.to_owned());
            } else if is_json_error {
                let summary = format!("{brief}  ·  已超出文件末尾（共 {total} B）");
                return ("⚠", theme.warn, summary, output.to_owned());
            }
        }
    }

    if name == "read_observation"
        && let Some(v) = &parsed
        && let Some(returned) = v["linesReturned"].as_u64()
    {
        let text = v["text"].as_str().unwrap_or(output);
        let summary = if let Some(pat) = v["pattern"].as_str() {
            format!("{brief}  ·  匹配 {returned} 行 ({pat})")
        } else if let Some(range) = v["lineRange"].as_array()
            && range.len() == 2
        {
            format!(
                "{brief}  ·  L{}-L{} ({returned} 行)",
                range[0].as_u64().unwrap_or(0),
                range[1].as_u64().unwrap_or(0)
            )
        } else {
            format!("{brief}  ·  {returned} 行")
        };
        return ("✓", theme.success, summary, text.to_owned());
    }

    if matches!(
        name,
        "codebase-retrieval" | "codebase-retrieval-raw" | "codebase_search"
    ) && let Some(results) = parsed.as_ref().and_then(|v| v["results"].as_array())
    {
        let summary = format!("{brief}  ·  {} 条命中", results.len());
        return ("✓", theme.success, summary, output.to_owned());
    }

    // === Code Skeleton Cards: file_outline / repo_map ===
    if matches!(name, "file_outline" | "file-outline") {
        if let Some(v) = &parsed
            && let Some(symbols) = v["symbols"]
                .as_array()
                .or_else(|| v["items"].as_array())
                .or_else(|| v["outline"].as_array())
        {
            let mut by_kind: std::collections::BTreeMap<String, usize> =
                std::collections::BTreeMap::new();
            let mut tree_lines = Vec::with_capacity(symbols.len() + 2);
            let file_path = v["path"].as_str().unwrap_or(brief);
            if !file_path.is_empty() {
                tree_lines.push(format!("文件骨架：{file_path} ({} 个符号)", symbols.len()));
            }
            for sym in symbols {
                let kind = sym["kind"].as_str().unwrap_or("symbol");
                *by_kind.entry(kind.to_owned()).or_insert(0) += 1;
                let sname = sym["name"].as_str().unwrap_or("?");
                let line = sym["line"]
                    .as_u64()
                    .or_else(|| sym["start_line"].as_u64())
                    .or_else(|| sym["start"].as_u64())
                    .map(|l| format!("L{l:<5} "))
                    .unwrap_or_default();
                let sig = sym["signature"].as_str().unwrap_or("");
                if sig.is_empty() {
                    tree_lines.push(format!("  {line}[{kind}] {sname}"));
                } else {
                    tree_lines.push(format!("  {line}[{kind}] {sname}  {sig}"));
                }
            }
            let kind_summary: Vec<String> = by_kind
                .into_iter()
                .take(4)
                .map(|(k, c)| format!("{k} {c}"))
                .collect();
            let mut summary = if file_path.is_empty() {
                format!("{} 个符号", symbols.len())
            } else {
                format!("{file_path}  ·  {} 个符号", symbols.len())
            };
            if !kind_summary.is_empty() {
                summary.push_str(&format!(" ({})", kind_summary.join(" · ")));
            }
            return ("✓", theme.success, summary, tree_lines.join("\n"));
        }
        let sym_lines = output.lines().filter(|l| !l.trim().is_empty()).count();
        let summary = if brief.is_empty() {
            format!("代码骨架 · {sym_lines} 项")
        } else {
            format!("{brief}  ·  骨架 {sym_lines} 项")
        };
        return ("✓", theme.success, summary, output.to_owned());
    }

    if matches!(name, "repo_map" | "repo-map") {
        if let Some(v) = &parsed
            && let Some(map_text) = v["map"].as_str()
        {
            let lines: Vec<&str> = map_text.lines().filter(|l| !l.trim().is_empty()).collect();
            let mut files = std::collections::BTreeSet::new();
            for line in &lines {
                if let Some((path, _)) = line.split_once(": ") {
                    files.insert(path);
                }
            }
            let clipped = if v["clipped"] == true { " · 已截断" } else { "" };
            let summary = format!(
                "{} 个文件 · {} 个符号骨架{clipped}",
                files.len().max(1),
                lines.len()
            );
            return ("✓", theme.success, summary, map_text.to_owned());
        }
        if let Some(v) = &parsed
            && let Some(entries) = v["files"]
                .as_array()
                .or_else(|| v["modules"].as_array())
                .or_else(|| v["entries"].as_array())
        {
            let mut total_syms = v["total_symbols"].as_u64().unwrap_or(0) as usize;
            let mut map_lines = vec![format!("仓库骨架：{} 个文件/模块", entries.len())];
            for entry in entries {
                let path = entry["path"]
                    .as_str()
                    .or_else(|| entry["name"].as_str())
                    .unwrap_or("?");
                if let Some(syms) = entry["symbols"].as_array() {
                    if v["total_symbols"].is_null() {
                        total_syms += syms.len();
                    }
                    let names: Vec<&str> = syms
                        .iter()
                        .filter_map(|s| s.as_str().or_else(|| s["name"].as_str()))
                        .take(8)
                        .collect();
                    map_lines.push(format!(
                        "  ▸ {path} ({} 符号): {}",
                        syms.len(),
                        names.join(", ")
                    ));
                } else {
                    map_lines.push(format!("  ▸ {path}"));
                }
            }
            let summary = if total_syms > 0 {
                format!("{} 个文件 · {total_syms} 个符号骨架", entries.len())
            } else {
                format!("{} 个文件骨架", entries.len())
            };
            return ("✓", theme.success, summary, map_lines.join("\n"));
        }
        let count = output.lines().filter(|l| !l.trim().is_empty()).count();
        let summary = format!("仓库骨架 · {count} 行");
        return ("✓", theme.success, summary, output.to_owned());
    }

    let truncated = output.contains("[truncated]");
    let lines = output.lines().count();
    let (icon, color) = if is_json_error {
        ("✗", theme.error)
    } else {
        ("✓", theme.success)
    };
    let mut summary = if brief.is_empty() {
        format!("{lines} 行")
    } else {
        format!("{brief}  ·  {lines} 行")
    };
    if truncated {
        summary.push_str("  ·  已截断");
    }
    (icon, color, summary, output.to_owned())
}

pub(super) fn format_compact(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub(super) fn format_usage_brief(usage: &Usage) -> String {
    if usage.input_tokens == 0 && usage.output_tokens == 0 {
        return String::new();
    }
    let mut s = format!(
        "↑{} ↓{}",
        format_compact(usage.input_tokens),
        format_compact(usage.output_tokens)
    );
    if usage.cache_reported && usage.input_tokens > 0 {
        let pct = (usage.cached_tokens.saturating_mul(100) / usage.input_tokens).min(100);
        s.push_str(&format!(" · ⚡{pct}%"));
    }
    s
}

fn context_micro_bar(percent: usize) -> String {
    let filled = ((percent.min(100) * 8) + 50) / 100;
    let empty = 8usize.saturating_sub(filled);
    format!("{}{}", "▓".repeat(filled), "░".repeat(empty))
}

fn welcome(frame: &mut Frame, area: Rect, chat: &Chat<'_>, theme: &Theme) {
    let narrow = area.width < 52 || area.height < 10;
    let mut lines = Vec::new();
    if !narrow {
        lines.push(Line::from(vec![
            Span::styled("╭━━", theme.fg(theme.text).add_modifier(Modifier::BOLD)),
            Span::styled("━", theme.fg(theme.user_accent)),
            Span::styled("╸", theme.fg(theme.syn_keyword)),
            Span::raw("  "),
        ]));
        lines.push(Line::from(vec![
            Span::styled("┃ ❯ ", theme.fg(theme.text).add_modifier(Modifier::BOLD)),
            Span::styled("● ", theme.fg(theme.accent)),
            Span::styled("┃", theme.fg(theme.syn_keyword)),
        ]));
        lines.push(Line::from(vec![
            Span::styled("╰━━", theme.fg(theme.text).add_modifier(Modifier::BOLD)),
            Span::styled("━", theme.fg(theme.syn_keyword)),
            Span::styled("━", theme.fg(theme.peach)),
            Span::styled("╯ ", theme.fg(theme.accent)),
        ]));
        lines.push(Line::from(""));
    }
    lines.push(Line::styled(
        "Dimo Code",
        theme.fg(theme.text).add_modifier(Modifier::BOLD),
    ));
    lines.push(Line::styled(
        if narrow {
            "/mode 模式 · /theme 主题 · /help"
        } else {
            "输入 / 查看斜杠命令与补全  ·  /mode 模式  ·  /sessions 会话  ·  /theme 主题"
        },
        theme.fg(theme.muted),
    ));
    if !narrow {
        lines.push(Line::styled(
            "Enter 发送  ·  Ctrl+J / Alt+Enter 换行  ·  Ctrl+O 详情  ·  Ctrl+Y 复制  ·  Alt+M 鼠标开关",
            theme.fg(theme.muted),
        ));
    }
    if !chat.provider.ready() {
        lines.push(Line::from(""));
        lines.push(Line::styled(
            "⚠ 未配置供应商凭据，请先在终端运行 dimo-code doctor",
            theme.fg(theme.warn).add_modifier(Modifier::BOLD),
        ));
    }
    let offset = area.height.saturating_sub(lines.len() as u16) / 2;
    frame.render_widget(
        Paragraph::new(lines).centered(),
        Rect::new(area.x, area.y + offset, area.width, area.height - offset),
    );
}

fn draw_suggestions(
    frame: &mut Frame,
    body_area: Rect,
    suggestions: &[Suggestion],
    selected: usize,
    theme: &Theme,
) {
    if suggestions.is_empty() || body_area.height < 4 {
        return;
    }
    let max_rows = (body_area.height as usize).saturating_sub(2).clamp(1, 6);
    let visible = suggestions.len().min(max_rows);
    let height = (visible + 2) as u16;
    let popup_y = body_area.bottom().saturating_sub(height);
    let popup = Rect::new(body_area.x, popup_y, body_area.width, height);

    frame.render_widget(Clear, popup);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme.fg(theme.border_focus))
        .style(theme.style(theme.text, theme.surface))
        .title(Line::styled(
            format!(" 命令与路径补全 ({} 项) · Tab 补全 · ↑↓ 选择 ", suggestions.len()),
            theme.fg(theme.accent).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let start = selected.saturating_add(1).saturating_sub(visible);
    let inner_w = inner.width as usize;
    let label_col = (inner_w / 3).clamp(18, 34);
    let lines: Vec<Line<'_>> = suggestions
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(i, item)| {
            let is_sel = i == selected;
            let row_style = if is_sel {
                theme.selected()
            } else {
                theme.fg(theme.text)
            };
            let desc_style = if is_sel {
                theme.selected()
            } else {
                theme.fg(theme.muted)
            };
            let marker = if is_sel { " ▸ " } else { "   " };
            let label = clip_text(&item.label, label_col);
            let pad = label_col.saturating_sub(label.width());
            let mut spans = vec![
                Span::styled(marker, row_style),
                Span::styled(label, row_style),
            ];
            let remain = inner_w.saturating_sub(marker.width() + label_col + 2);
            if remain >= 8 {
                spans.push(Span::styled(" ".repeat(pad + 2), row_style));
                spans.push(Span::styled(clip_text(&item.description, remain), desc_style));
            }
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn clip_text(text: &str, max_w: usize) -> String {
    if text.width() <= max_w {
        return text.to_owned();
    }
    if max_w <= 1 {
        return "…".to_owned();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for ch in text.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw + 1 > max_w {
            break;
        }
        out.push(ch);
        w += cw;
    }
    out.push('…');
    out
}

impl App {
    pub(super) fn draw(&mut self, frame: &mut Frame, chat: &Chat<'_>) {
        self.cwd = chat.cwd.to_path_buf();
        let theme = self.theme;
        let screen = frame.area();
        self.last_screen_width = screen.width;
        if screen.width < 24 || screen.height < 9 {
            frame.render_widget("请放大终端 · Ctrl+C", screen);
            return;
        }
        let area = screen.inner(Margin::new(1, 0));

        // Update live tool/thinking timers on every frame while generating
        if self.started.is_some() {
            self.feed.tick_live(&theme);
        }

        // Fullscreen detail viewer preserves live background generation status in its title!
        let live_status = self.started.map(|start| {
            let elapsed = start.elapsed();
            let spin = SPINNER[(elapsed.as_millis() / 100) as usize % SPINNER.len()];
            format!("{spin} {} {:.1}s", self.phase, elapsed.as_secs_f32())
        });
        if self
            .active_feed()
            .details
            .draw(frame, area, &theme, live_status.as_deref())
        {
            return;
        }

        let editor_width = (area.width.saturating_sub(6) as usize).max(1);
        self.editor_width = editor_width;
        let mut input = rows(&self.editor.text, editor_width);
        let mut cursor_row = input
            .partition_point(|(offset, _)| *offset <= self.editor.cursor)
            .saturating_sub(1);
        let mut cursor_column = self.editor.text[input[cursor_row].0..self.editor.cursor].width();
        if cursor_column >= editor_width {
            cursor_row += 1;
            cursor_column = 0;
            if cursor_row >= input.len() {
                input.push((self.editor.cursor, ""));
            }
        }
        let input_height = if self.approval.is_some() {
            1
        } else {
            input.len().min(6).min((screen.height / 3).max(1) as usize)
        };
        let has_attachments = self.approval.is_none() && !self.editor.attachments.is_empty();
        let [header, body, status, attach_bar, composer, tips] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(u16::from(has_attachments)),
            Constraint::Length(input_height as u16 + 2),
            Constraint::Length(1),
        ])
        .areas(area);

        // === Responsive Header ===
        let model = clean(chat.model);
        let thinking_cfg = chat.args.thinking.as_deref().unwrap_or(&chat.cfg.thinking);
        let mut heading = vec![
            Span::styled(" ❯", theme.fg(theme.text).add_modifier(Modifier::BOLD)),
            Span::styled("● ", theme.fg(theme.accent)),
            Span::styled("Dimo Code", theme.fg(theme.text).add_modifier(Modifier::BOLD)),
        ];
        if area.width >= 52 {
            heading.push(Span::styled(
                format!(
                    "  {}",
                    clean(&chat.cwd.file_name().unwrap_or_default().to_string_lossy())
                ),
                theme.fg(theme.muted),
            ));
        }
        let mut right_spans = Vec::new();
        if area.width >= 96 {
            right_spans.push(Span::styled(
                format!("{}/", clean(&chat.provider.id)),
                theme.fg(theme.muted),
            ));
        }
        right_spans.push(Span::styled(model, theme.fg(theme.accent)));
        if let Some(aux) = &self.aux_model
            && area.width >= 92
        {
            right_spans.push(Span::styled(" + aux:", theme.fg(theme.muted)));
            right_spans.push(Span::styled(
                aux.compact_label(),
                theme.fg(theme.user_accent),
            ));
        }
        if area.width >= 78 && thinking_cfg != "off" {
            right_spans.push(Span::styled(
                format!(" · thinking:{thinking_cfg}"),
                theme.fg(theme.muted),
            ));
        }
        if area.width >= 104 {
            right_spans.push(Span::styled(
                format!(" · {}", theme.mode.label()),
                theme.fg(theme.muted),
            ));
        }
        right_spans.push(Span::raw(" "));
        let left = Line::from(heading);
        let right = Line::from(right_spans);
        let right_width = (right.width().min(header.width as usize / 2 + 10)) as u16;
        frame.render_widget(
            left,
            Rect {
                width: header.width.saturating_sub(right_width),
                ..header
            },
        );
        frame.render_widget(
            right,
            Rect {
                x: header.right().saturating_sub(right_width),
                width: right_width,
                ..header
            },
        );

        // === Option-Based Approval Modal View ===
        if let Some(request) = &mut self.approval {
            self.perm_badge_rect = Rect::default();
            let (
                border_color,
                title_line,
                has_diff,
                can_side_by_side,
                is_expanded,
                is_side_by_side,
            ) = match (&request.decision, &request.kind) {
                (_, ApprovalKind::Shell { risk, .. }) => {
                    let rc = risk.color(&theme);
                    let line = Line::from(vec![
                        Span::styled(
                            if cfg!(windows) { " Shell 命令审批 · cmd.exe  " } else { " Shell 命令审批  " },
                            theme.fg(rc).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(" {} {} ", risk.icon(), risk.label()),
                            theme.pill(rc),
                        ),
                        Span::raw(" "),
                    ]);
                    (rc, line, false, false, false, false)
                }
                (super::Decision::Tool(_), ApprovalKind::Standard) => (
                    theme.warn,
                    Line::styled(
                        " 只读工具审批 · 结果将发给模型 ",
                        theme.fg(theme.warn).add_modifier(Modifier::BOLD),
                    ),
                    false,
                    false,
                    false,
                    false,
                ),
                #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                (
                    super::Decision::Transaction(plan)
                    | super::Decision::LiveProposal { plan, .. },
                    _,
                ) => {
                    let has_diff = plan.diff_snapshot.is_some();
                    let wide = has_diff && screen.width >= WIDE_DIFF_MIN_WIDTH;
                    // Auto-fallback to unified diff if terminal narrowed below 120 cols
                    if request.expanded_diff && request.side_by_side && !wide {
                        request.side_by_side = false;
                        if let Some(snap) = &plan.diff_snapshot
                            && let Ok(rebuilt) =
                                snap.build_feed(false, inner_w_guess(body), &theme)
                        {
                            request.details = rebuilt;
                        }
                    }
                    let mut spans = vec![Span::styled(
                        plan.title(),
                        theme.fg(theme.warn).add_modifier(Modifier::BOLD),
                    )];
                    if has_diff {
                        let mode_badge = if !request.expanded_diff {
                            " 紧凑摘要 · d 展开Diff "
                        } else if request.side_by_side {
                            " 并排 Diff · d 收起 "
                        } else {
                            " 统一 Diff · d 收起 "
                        };
                        spans.push(Span::styled(mode_badge, theme.pill(theme.accent)));
                        spans.push(Span::raw(" "));
                    }
                    (
                        theme.warn,
                        Line::from(spans),
                        has_diff,
                        wide,
                        request.expanded_diff,
                        request.side_by_side,
                    )
                }
            };
            let block = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(theme.fg(border_color))
                .title(title_line);
            let inner = block.inner(body);
            frame.render_widget(block, body);
            request.details.reflow(inner.width as usize, &theme);
            let total = request.details.layout_len();
            self.page = usize::from(inner.height).max(1);
            request.offset = request.offset.min(total.saturating_sub(self.page));
            request.details.render(frame, inner, request.offset);

            let shown = (request.offset + self.page).min(total);
            let scroll_label = if total > self.page {
                format!("第 {shown}/{total} 行 · PgUp/PgDn/滚轮翻阅 · ")
            } else {
                String::new()
            };
            let expand_hint = if has_diff {
                if is_expanded {
                    "d 收起Diff · "
                } else {
                    "d 展开Diff · "
                }
            } else {
                ""
            };
            let diff_toggle_hint = if can_side_by_side {
                if is_expanded && is_side_by_side {
                    "v 切换统一Diff · "
                } else {
                    "v 并排Diff · "
                }
            } else {
                ""
            };
            frame.render_widget(
                Line::from(vec![
                    Span::styled(" 审批选项 ", theme.pill(border_color)),
                    Span::styled(
                        format!(
                            " {scroll_label}{expand_hint}{diff_toggle_hint}↑↓←→ 或鼠标点击选择 · Enter 确认 · y 批准 · n/Esc 拒绝"
                        ),
                        theme.fg(theme.muted),
                    ),
                ]),
                status,
            );

            // Render clickable option buttons inside composer box
            let opt_block = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(theme.fg(theme.border_focus))
                .style(theme.style(theme.text, theme.surface));
            let opt_inner = opt_block.inner(composer);
            frame.render_widget(opt_block, composer);

            request.option_rects.clear();
            let mut spans = Vec::new();
            let mut cur_x = opt_inner.x + 1;
            spans.push(Span::raw(" "));
            for (idx, opt) in request.options.iter().enumerate() {
                let is_sel = idx == request.selected;
                let text = format!(" {} ", opt.label);
                let w = text.width() as u16;
                let accent = match opt.choice {
                    ApprovalChoice::ApproveOnce => theme.success,
                    ApprovalChoice::AcceptEditsSession => theme.accent,
                    ApprovalChoice::AutoApproveSession => theme.user_accent,
                    ApprovalChoice::Reject => theme.error,
                };
                let style = if is_sel {
                    theme.pill(accent)
                } else {
                    theme.style(accent, theme.surface)
                };
                let rect = if cur_x < opt_inner.right() {
                    Rect::new(cur_x, opt_inner.y, w.min(opt_inner.right() - cur_x), 1)
                } else {
                    Rect::default()
                };
                request.option_rects.push(rect);
                spans.push(Span::styled(text, style));
                cur_x = cur_x.saturating_add(w);
                if idx + 1 < request.options.len() {
                    spans.push(Span::raw("  "));
                    cur_x = cur_x.saturating_add(2);
                }
            }
            frame.render_widget(Paragraph::new(Line::from(spans)), opt_inner);

            let tip_text = if !request.details.details.items.is_empty() {
                " 点击文件名或按 Tab 打开完整 Diff 查看器 · d 展开/收起差异 · 鼠标点击或 ↑↓←→+Enter 决定"
            } else {
                " 鼠标直接点击选项 或 ↑↓←→ 切换 + Enter 确认 · y 批准 · n/Esc 拒绝"
            };
            frame.render_widget(Line::styled(tip_text, theme.fg(theme.muted)), tips);
            return;
        }

        // === Main Feed Area ===
        let content = body.inner(Margin::new(1, u16::from(body.height >= 8)));
        self.page = usize::from(content.height).saturating_sub(1).max(1);
        if self.feed.is_empty() {
            welcome(frame, content, chat, &theme);
        } else {
            self.feed.draw(frame, content, &theme, self.started.is_some());
        }

        // Render Permission Menu, Picker, or Slash Completion Popup over the bottom of `body`
        if let Some(menu) = &mut self.perm_menu {
            menu.draw(frame, body, self.permission_mode, &theme);
        } else if let Some(picker) = &mut self.picker {
            picker.draw(frame, body, &theme);
        } else if self.started.is_none() && self.editor.text.starts_with('/') {
            let list = super::commands::suggestions(&self.editor.text, chat.cwd);
            if !list.is_empty() {
                if self.cmd_selected >= list.len() {
                    self.cmd_selected = 0;
                }
                draw_suggestions(frame, body, &list, self.cmd_selected, &theme);
            }
        }

        // === Priority-Budgeted Responsive Status Bar ===
        let status_w = status.width as usize;
        let mut used_w = 0usize;
        let mut state: Vec<Span<'_>> = Vec::new();
        let mut push_segment = |spans: Vec<Span<'static>>, required: bool| -> Option<Rect> {
            let seg_w: usize = spans.iter().map(Span::width).sum();
            if required || used_w + seg_w <= status_w {
                let start_x = status.x + used_w as u16;
                used_w += seg_w;
                state.extend(spans);
                Some(Rect::new(start_x, status.y, seg_w as u16, 1))
            } else {
                None
            }
        };

        // Priority 1: Mode capsule
        let mode_label = format!(" {} ", chat.mode().to_ascii_uppercase());
        let mode_color = match chat.mode() {
            "agent" => theme.accent,
            "plan" => theme.user_accent,
            _ => theme.muted,
        };
        push_segment(vec![Span::styled(mode_label, theme.pill(mode_color))], true);

        // Priority 1b: Permanent clickable 4-tier Permission Mode badge
        let perm = self.permission_mode;
        let perm_text = format!(" {} {} ", perm.icon(), perm.label());
        let perm_style = if perm == PermissionMode::FullAccess {
            theme.pill(theme.warn)
        } else {
            theme
                .fg(perm.badge_color(&theme))
                .add_modifier(Modifier::BOLD)
        };
        push_segment(vec![Span::raw(" ")], true);
        self.perm_badge_rect = push_segment(vec![Span::styled(perm_text, perm_style)], true)
            .unwrap_or_default();

        // Priority 2: Running phase spinner OR active toast OR compact access status
        let active_toast = self
            .toast
            .as_ref()
            .filter(|(_, ts)| ts.elapsed().as_secs() < 4)
            .map(|(msg, _)| msg.clone());
        if let Some(start) = self.started {
            let elapsed = start.elapsed();
            let spin = SPINNER[(elapsed.as_millis() / 100) as usize % SPINNER.len()];
            push_segment(
                vec![Span::styled(
                    format!(" {spin} {} {:.1}s", self.phase, elapsed.as_secs_f32()),
                    theme.fg(theme.accent).add_modifier(Modifier::BOLD),
                )],
                true,
            );
        } else if let Some(msg) = active_toast {
            push_segment(
                vec![Span::styled(
                    format!("  {msg}"),
                    theme.fg(theme.success).add_modifier(Modifier::BOLD),
                )],
                true,
            );
        } else {
            let perm_suffix = self.permission_mode.status_suffix();
            let perm_compact = self.permission_mode.status_suffix_compact();
            let access = match (chat.args.allow_project_context, chat.args.allow_read.len()) {
                (true, 0) if chat.workspace_edits() => {
                    if status_w >= 88 {
                        format!(" 项目读取/检索/编辑 · {perm_suffix}")
                    } else {
                        format!(" 项目读写({perm_compact})")
                    }
                }
                (true, 0) => " 项目只读".to_owned(),
                (true, count) => format!(" 项目+{count}文件"),
                (false, 0) => " 项目关闭".to_owned(),
                (false, count) if !chat.editable().is_empty() => format!(" 可读 {count} 文件"),
                (false, count) => format!(" 只读 {count} 文件"),
            };
            push_segment(vec![Span::styled(access, theme.fg(theme.muted))], false);
            if !chat.editable().is_empty() {
                push_segment(
                    vec![Span::styled(
                        format!(" · 可编辑 {}({perm_compact})", chat.editable().len()),
                        theme.fg(theme.peach),
                    )],
                    false,
                );
            }
            if chat.args.confirm_tools && !self.permission_mode.auto_approves_tools() {
                push_segment(
                    vec![Span::styled(" · 逐轮审批", theme.fg(theme.peach))],
                    false,
                );
            }
            if chat.args.no_session {
                push_segment(
                    vec![Span::styled(" · 不保存", theme.fg(theme.peach))],
                    false,
                );
            }
        }

        // Priority 3: Scroll offset indicator (important navigation feedback)
        if self.feed.scroll > 0 {
            push_segment(
                vec![Span::styled(
                    format!("  ↑{}行", self.feed.scroll),
                    theme.fg(theme.peach).add_modifier(Modifier::BOLD),
                )],
                false,
            );
        }

        // Priority 4: Context window usage + micro progress bar
        if let Some(percent) = self
            .context
            .used
            .saturating_mul(100)
            .checked_div(self.context.limit)
        {
            let ctx_color = if percent >= 92 {
                theme.error
            } else if percent >= 80 {
                theme.warn
            } else {
                theme.muted
            };
            let suffix = if self.context.compacted { " 压" } else { "" };
            let text = if status_w >= 92 {
                format!("  ·  Ctx {percent}%{} {}", suffix, context_micro_bar(percent))
            } else {
                format!("  ·  Ctx {percent}%{suffix}")
            };
            push_segment(vec![Span::styled(text, theme.fg(ctx_color))], false);
        }

        // Priority 5: Token & Cache hit indicator (clearly distinguish last HTTP vs turn/session total)
        let (usage_label, display_usage) = if let Some(last) = self.last_http_usage
            && (last.input_tokens > 0 || last.output_tokens > 0)
        {
            ("末次", last)
        } else if self.usage.input_tokens > 0 || self.usage.output_tokens > 0 {
            ("本轮", self.usage)
        } else {
            ("累计", self.session_usage)
        };
        let usage_text = format_usage_brief(&display_usage);
        if !usage_text.is_empty() {
            push_segment(
                vec![Span::styled(
                    format!("  ·  {usage_label} {usage_text}"),
                    theme.fg(theme.muted),
                )],
                false,
            );
        }

        if !self.mouse_enabled {
            push_segment(
                vec![Span::styled("  ·  选区模式", theme.fg(theme.warn))],
                false,
            );
        }

        frame.render_widget(Line::from(state), status);

        // === Local Image Attachment Badge Strip ===
        if has_attachments {
            let mut badge_spans = vec![Span::styled(" 附件 ", theme.pill(theme.user_accent))];
            for att in &self.editor.attachments {
                badge_spans.push(Span::raw(" "));
                badge_spans.push(Span::styled(
                    format!(" [IMG: {} · {}] ", att.display, format_bytes(att.bytes)),
                    theme
                        .style(theme.accent, theme.surface)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            badge_spans.push(Span::styled("  · 空输入时 Backspace 移除", theme.fg(theme.muted)));
            frame.render_widget(Line::from(badge_spans), attach_bar);
        }

        // === Composer ===
        let composer_border = if self.started.is_some() {
            theme.border
        } else {
            theme.border_focus
        };
        let mut composer_block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.fg(composer_border));
        if input.len() > 1 {
            composer_block = composer_block.title_bottom(
                Line::styled(
                    format!(" 行 {}/{} ", cursor_row + 1, input.len()),
                    theme.fg(theme.muted),
                )
                .right_aligned(),
            );
        }
        frame.render_widget(composer_block, composer);

        let line_start = cursor_row.saturating_add(1).saturating_sub(input_height);
        for (position, (_, text)) in input.iter().skip(line_start).take(input_height).enumerate() {
            let prompt = if position + line_start == 0 {
                " ❯ "
            } else {
                " · "
            };
            // Leading 1-cell space on placeholder so the terminal block cursor rests on
            // the space instead of splitting/swallowing the first 2-column CJK character!
            let value = if self.editor.text.is_empty() {
                let placeholder = if self.started.is_some() {
                    " 可以先输入下一条消息…"
                } else if self.last_failed_prompt.is_some() {
                    " 按 Ctrl+R 重试上条失败提问，或输入新问题 /help"
                } else if !chat.args.allow_project_context && chat.args.allow_read.is_empty() {
                    if chat.args.no_index {
                        " 输入问题 · 已禁用索引 · @ 授权读取 · /编辑 授权修改"
                    } else {
                        " 输入问题 · /项目 开启 授权可信项目 · @ 授权读取 · /编辑 授权修改"
                    }
                } else {
                    " 输入问题、@引用文件，或输入 / 查看命令"
                };
                Span::styled(placeholder, theme.fg(theme.muted))
            } else {
                Span::styled(*text, theme.fg(theme.text))
            };
            frame.render_widget(
                Line::from(vec![
                    Span::styled(prompt, theme.fg(theme.accent).add_modifier(Modifier::BOLD)),
                    value,
                ]),
                Rect::new(
                    composer.x + 1,
                    composer.y + 1 + position as u16,
                    composer.width.saturating_sub(2),
                    1,
                ),
            );
        }
        if self.picker.is_none() && self.perm_menu.is_none() {
            frame.set_cursor_position((
                composer.x + 4 + cursor_column as u16,
                composer.y + 1 + (cursor_row - line_start) as u16,
            ));
        }

        // === Contextual Bottom Tips ===
        let hint = if self.perm_menu.is_some() {
            " ↑↓←→ 或鼠标点击选择权限档位  ·  Enter 确认  ·  1-4 快选  ·  Esc 关闭"
        } else if self.picker.is_some() {
            " ↑↓/鼠标选择  ·  Tab/Enter 确认  ·  直接键入筛选  ·  Esc 关闭"
        } else if self.started.is_some() {
            " Esc 停止  ·  滚轮/PgUp 翻阅  ·  Ctrl+O 详情  ·  Alt+M 鼠标开关"
        } else if self.editor.text.starts_with('/') {
            " Tab 补全  ·  ↑↓ 选候选  ·  Enter 执行/填入  ·  Esc 清空"
        } else if area.width < 72 {
            " Enter 发送 · @引用 · Shift+Tab 权限 · Ctrl+O 详情 · /help"
        } else {
            " Enter 发送  @引用文件  Shift+Tab 权限  Ctrl+G 外部编辑器  Ctrl+O 详情  /gain 战报  /usage 用量"
        };
        frame.render_widget(Line::styled(hint, theme.fg(theme.muted)), tips);
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn inner_w_guess(body: Rect) -> usize {
    body.width.saturating_sub(2) as usize
}
