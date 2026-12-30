use super::{clean, commands::list_workspace_files, theme::Theme};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use dimo_core::session::Store;
use ratatui::{
    Frame,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug)]
pub(super) struct PickerItem {
    pub value: String,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PickerKind {
    Sessions,
    Mode,
    Theme,
    ReadFile,
    EditFile,
    FileMention,
}

pub(super) struct Picker {
    pub kind: PickerKind,
    pub title: String,
    pub items: Vec<PickerItem>,
    pub query: String,
    pub selected: usize,
    pub popup_rect: Rect,
    pub row_rects: Vec<(Rect, String)>,
}

pub(super) enum PickerEvent {
    Handled,
    Cancelled,
    Selected(PickerKind, String),
}

impl Picker {
    pub(super) fn sessions(store: &Store) -> anyhow::Result<Self> {
        let summaries = store.list_summaries()?;
        let items = summaries
            .into_iter()
            .take(30)
            .map(|summary| {
                let short = &summary.id[..summary.id.len().min(8)];
                let title = clean(&summary.title).replace('\n', " ");
                let updated = format_timestamp(&summary.updated_at);
                let label = format!("{short}  {title}");
                let detail = if updated.is_empty() {
                    format!("{} 条消息", summary.message_count)
                } else {
                    format!("{updated} · {} 条", summary.message_count)
                };
                PickerItem {
                    value: summary.id,
                    label,
                    detail,
                }
            })
            .collect();
        Ok(Self {
            kind: PickerKind::Sessions,
            title: " 恢复历史会话 · 输入筛选 ".to_owned(),
            items,
            query: String::new(),
            selected: 0,
            popup_rect: Rect::default(),
            row_rects: Vec::new(),
        })
    }

    pub(super) fn mode(current: &str) -> Self {
        let entries = [
            ("agent", "智能体模式", "读取与编辑已授权文件，按权限审批"),
            ("plan", "计划模式", "只读分析代码并输出计划，不提议写入"),
            ("ask", "问答模式", "只读问答，不提议写入"),
        ];
        let mut selected = 0;
        let items = entries
            .into_iter()
            .enumerate()
            .map(|(i, (val, name, desc))| {
                if val == current {
                    selected = i;
                }
                let marker = if val == current { " (当前)" } else { "" };
                PickerItem {
                    value: val.to_owned(),
                    label: format!("{val:<6} {name}{marker}"),
                    detail: desc.to_owned(),
                }
            })
            .collect();
        Self {
            kind: PickerKind::Mode,
            title: " 切换工作模式 ".to_owned(),
            items,
            query: String::new(),
            selected,
            popup_rect: Rect::default(),
            row_rects: Vec::new(),
        }
    }

    pub(super) fn theme(current: &str) -> Self {
        let entries = [
            ("auto", "自动", "按终端真彩/背景明暗与 NO_COLOR 自动适配"),
            ("dark", "深色", "深色终端高对比护眼色板"),
            ("light", "浅色", "浅色/白色背景终端高可读色板"),
            ("ansi", "16色", "标准 ANSI 16 色兼容模式"),
        ];
        let mut selected = 0;
        let items = entries
            .into_iter()
            .enumerate()
            .map(|(i, (val, name, desc))| {
                if val == current {
                    selected = i;
                }
                let marker = if val == current { " (当前)" } else { "" };
                PickerItem {
                    value: val.to_owned(),
                    label: format!("{val:<6} {name}{marker}"),
                    detail: desc.to_owned(),
                }
            })
            .collect();
        Self {
            kind: PickerKind::Theme,
            title: " 切换界面主题 ".to_owned(),
            items,
            query: String::new(),
            selected,
            popup_rect: Rect::default(),
            row_rects: Vec::new(),
        }
    }

    pub(super) fn files(cwd: &Path, edit: bool) -> Self {
        let items = list_workspace_files(cwd, "", 120, edit)
            .into_iter()
            .map(|path| PickerItem {
                value: path.clone(),
                label: path,
                detail: if edit {
                    "授权读取+提议修改".to_owned()
                } else {
                    "授权只读".to_owned()
                },
            })
            .collect();
        Self {
            kind: if edit {
                PickerKind::EditFile
            } else {
                PickerKind::ReadFile
            },
            title: if edit {
                " 选择授权编辑文件（按当前权限审批） ".to_owned()
            } else {
                " 选择授权只读文件 ".to_owned()
            },
            items,
            query: String::new(),
            selected: 0,
            popup_rect: Rect::default(),
            row_rects: Vec::new(),
        }
    }

    pub(super) fn file_mention(cwd: &Path, initial_query: &str) -> Self {
        let items = list_workspace_files(cwd, "", 200, false)
            .into_iter()
            .map(|path| {
                let ext = Path::new(&path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("file")
                    .to_owned();
                PickerItem {
                    value: path.clone(),
                    label: path,
                    detail: format!("@{ext}"),
                }
            })
            .collect();
        Self {
            kind: PickerKind::FileMention,
            title: " @引用工作区文件 · 选择即授权读取 ".to_owned(),
            items,
            query: initial_query.to_owned(),
            selected: 0,
            popup_rect: Rect::default(),
            row_rects: Vec::new(),
        }
    }

    pub(super) fn filtered(&self) -> Vec<&PickerItem> {
        let q = self.query.trim().to_ascii_lowercase();
        #[cfg(windows)]
        let q = if q.contains('\\') { q.replace('\\', "/") } else { q };
        if q.is_empty() {
            return self.items.iter().collect();
        }
        let mut ranked: Vec<(u8, usize, &PickerItem)> = self
            .items
            .iter()
            .filter_map(|item| {
                let label_l = item.label.to_ascii_lowercase();
                let value_l = item.value.to_ascii_lowercase();
                let detail_l = item.detail.to_ascii_lowercase();
                if label_l.starts_with(&q) || value_l.starts_with(&q) {
                    Some((0, label_l.len(), item))
                } else if let Some(pos) = label_l.find(&q).or_else(|| value_l.find(&q)) {
                    Some((1, pos, item))
                } else if detail_l.contains(&q) {
                    Some((2, label_l.len(), item))
                } else if self.kind == PickerKind::FileMention
                    && let Some(gap) = fuzzy_subsequence_score(&value_l, &q)
                {
                    Some((3, gap, item))
                } else {
                    None
                }
            })
            .collect();
        ranked.sort_by_key(|(tier, penalty, item)| (*tier, *penalty, item.label.as_str()));
        ranked.into_iter().map(|(_, _, item)| item).collect()
    }

    pub(super) fn handle_mouse(&mut self, mouse: MouseEvent) -> PickerEvent {
        if !matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
            return PickerEvent::Handled;
        }
        let pos = (mouse.column, mouse.row).into();
        if let Some((_, value)) = self.row_rects.iter().find(|(rect, _)| rect.contains(pos)) {
            return PickerEvent::Selected(self.kind, value.clone());
        }
        if !self.popup_rect.contains(pos) {
            return PickerEvent::Cancelled;
        }
        PickerEvent::Handled
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> PickerEvent {
        let list = self.filtered();
        match key.code {
            KeyCode::Esc => PickerEvent::Cancelled,
            KeyCode::Up => {
                if !list.is_empty() {
                    self.selected = self.selected.checked_sub(1).unwrap_or(list.len() - 1);
                }
                PickerEvent::Handled
            }
            KeyCode::Down => {
                if !list.is_empty() {
                    self.selected = (self.selected + 1) % list.len();
                }
                PickerEvent::Handled
            }
            KeyCode::Enter | KeyCode::Tab if self.kind == PickerKind::FileMention => {
                if let Some(item) = list.get(self.selected) {
                    PickerEvent::Selected(self.kind, item.value.clone())
                } else {
                    PickerEvent::Cancelled
                }
            }
            KeyCode::Enter => {
                if let Some(item) = list.get(self.selected) {
                    PickerEvent::Selected(self.kind, item.value.clone())
                } else {
                    PickerEvent::Cancelled
                }
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
                PickerEvent::Handled
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.query.push(c);
                self.selected = 0;
                PickerEvent::Handled
            }
            _ => PickerEvent::Handled,
        }
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, anchor_area: Rect, theme: &Theme) {
        let count = self.filtered().len();
        if self.selected >= count {
            self.selected = count.saturating_sub(1);
        }
        let max_rows = (anchor_area.height as usize).saturating_sub(4).clamp(3, 10);
        let visible_rows = count.clamp(1, max_rows);
        let popup_height = (visible_rows + 3) as u16;
        let popup_y = anchor_area.bottom().saturating_sub(popup_height);
        let popup = Rect::new(anchor_area.x, popup_y, anchor_area.width, popup_height);
        self.popup_rect = popup;
        self.row_rects.clear();

        let list = self.filtered();
        frame.render_widget(Clear, popup);
        let filter_label = if self.query.is_empty() {
            format!("{} ({} 项) ", self.title, list.len())
        } else {
            format!("{} [筛选: {} · {} 项] ", self.title, self.query, list.len())
        };
        let bottom_hint = if self.kind == PickerKind::FileMention {
            " Tab/Enter 或点击授权读取 · 只插入 @路径，不附加内容 · Esc 取消 "
        } else {
            " ↑↓/鼠标选择 · Enter 确认 · 输入关键字筛选 · Esc 关闭 "
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.fg(theme.border_focus))
            .style(theme.style(theme.text, theme.surface))
            .title(Line::styled(
                filter_label,
                theme.fg(theme.accent).add_modifier(Modifier::BOLD),
            ))
            .title_bottom(Line::styled(bottom_hint, theme.fg(theme.muted)));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);

        if list.is_empty() {
            frame.render_widget(
                Paragraph::new(Line::styled("  没有匹配项", theme.fg(theme.muted))),
                inner,
            );
            return;
        }

        let start = self.selected.saturating_add(1).saturating_sub(visible_rows);
        let inner_w = inner.width as usize;
        let mut lines: Vec<Line<'_>> = Vec::with_capacity(visible_rows);
        let mut rects = Vec::with_capacity(visible_rows);
        for (row_offset, (idx, item)) in list
            .iter()
            .enumerate()
            .skip(start)
            .take(visible_rows)
            .enumerate()
        {
            let row_rect = Rect::new(inner.x, inner.y + row_offset as u16, inner.width, 1);
            rects.push((row_rect, item.value.clone()));

            let is_sel = idx == self.selected;
            let marker = if is_sel { " ▸ " } else { "   " };
            let detail_budget = if inner_w >= 54 {
                item.detail.width().min(inner_w / 3)
            } else {
                0
            };
            let label_budget = inner_w.saturating_sub(
                marker.width() + detail_budget + if detail_budget > 0 { 2 } else { 1 },
            );
            let label_text = clip(&item.label, label_budget);
            let pad = label_budget.saturating_sub(label_text.width());

            let row_style = if is_sel {
                theme.selected()
            } else {
                theme.fg(theme.text)
            };
            let detail_style = if is_sel {
                theme.selected()
            } else {
                theme.fg(theme.muted)
            };
            let mut spans = vec![
                Span::styled(marker, row_style),
                Span::styled(label_text, row_style),
            ];
            if detail_budget > 0 {
                spans.push(Span::styled(" ".repeat(pad + 2), row_style));
                spans.push(Span::styled(clip(&item.detail, detail_budget), detail_style));
            }
            lines.push(Line::from(spans));
        }

        self.row_rects = rects;
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

/// Fuzzy subsequence matcher returning total gap penalty (lower is tighter match).
fn fuzzy_subsequence_score(haystack: &str, needle: &str) -> Option<usize> {
    let mut chars = needle.chars();
    let mut current = chars.next()?;
    let mut gaps = 0usize;
    let mut matched_any = false;
    for ch in haystack.chars() {
        if ch == current {
            matched_any = true;
            if let Some(next) = chars.next() {
                current = next;
            } else {
                return Some(gaps);
            }
        } else if matched_any {
            gaps += 1;
        }
    }
    None
}

fn format_timestamp(rfc3339: &str) -> String {
    // Format "YYYY-MM-DDTHH:MM:..." -> "MM-DD HH:MM"
    if rfc3339.len() >= 16 && rfc3339.as_bytes()[4] == b'-' && rfc3339.as_bytes()[10] == b'T' {
        format!("{} {}", &rfc3339[5..10], &rfc3339[11..16])
    } else {
        String::new()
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
    fn picker_filters_navigates_and_selects() {
        let mut picker = Picker::theme("dark");
        assert_eq!(picker.selected, 1);

        picker.handle_key(KeyCode::Char('l').into());
        picker.handle_key(KeyCode::Char('i').into());
        assert_eq!(picker.filtered().len(), 1);
        assert_eq!(picker.filtered()[0].value, "light");

        match picker.handle_key(KeyCode::Enter.into()) {
            PickerEvent::Selected(PickerKind::Theme, val) => assert_eq!(val, "light"),
            _ => panic!("expected light theme selected"),
        }
    }

    #[test]
    fn file_mention_picker_supports_fuzzy_subsequence_tab_and_mouse() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("src/tui")).unwrap();
        std::fs::write(tmp.path().join("src/tui/view.rs"), "").unwrap();
        std::fs::write(tmp.path().join("README.md"), "").unwrap();

        let mut picker = Picker::file_mention(tmp.path(), "");
        for ch in "tvr".chars() {
            picker.handle_key(KeyCode::Char(ch).into());
        }
        let filtered = picker.filtered();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].value, "src/tui/view.rs");

        match picker.handle_key(KeyCode::Tab.into()) {
            PickerEvent::Selected(PickerKind::FileMention, val) => {
                assert_eq!(val, "src/tui/view.rs");
            }
            _ => panic!("expected Tab to select file mention"),
        }

        picker.popup_rect = Rect::new(0, 5, 60, 6);
        picker.row_rects = vec![(Rect::new(1, 6, 58, 1), "src/tui/view.rs".to_owned())];
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: 6,
            modifiers: KeyModifiers::NONE,
        };
        match picker.handle_mouse(click) {
            PickerEvent::Selected(PickerKind::FileMention, val) => {
                assert_eq!(val, "src/tui/view.rs");
            }
            _ => panic!("expected mouse click to select file mention"),
        }
    }
}
