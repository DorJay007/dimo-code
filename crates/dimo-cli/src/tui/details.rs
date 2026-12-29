use super::{clean, editor::rows, theme::Theme};
use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Paragraph},
};
use std::collections::{BTreeMap, HashSet};

pub const WIDE_DIFF_MIN_WIDTH: u16 = 120;

pub struct Detail {
    pub title: String,
    pub text: String,
    pub before: Option<String>,
    pub patch: Option<String>,
    pub focus_line: Option<usize>,
    pub changed_lines: HashSet<usize>,
}

impl Detail {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub fn bytes(&self) -> usize {
        self.text.len()
            + self.before.as_ref().map_or(0, String::len)
            + self.patch.as_ref().map_or(0, String::len)
    }

    pub fn activity(title: &str, text: &str) -> Self {
        Self {
            title: clean(title),
            text: clean(text),
            before: None,
            patch: None,
            focus_line: None,
            changed_lines: HashSet::new(),
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[allow(dead_code)]
    pub fn file(
        title: String,
        text: String,
        before: String,
        focus_line: Option<usize>,
        changed_lines: HashSet<usize>,
    ) -> Self {
        Self {
            title,
            text,
            before: Some(before),
            patch: None,
            focus_line,
            changed_lines,
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    pub fn file_with_diff(
        title: String,
        text: String,
        before: String,
        patch: String,
        focus_line: Option<usize>,
        changed_lines: HashSet<usize>,
    ) -> Self {
        Self {
            title,
            text,
            before: Some(before),
            patch: Some(patch),
            focus_line,
            changed_lines,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum TabAction {
    #[default]
    None,
    Close,
    Diff,
    Before,
    After,
    SideBySide,
}

#[derive(Default)]
struct Viewer {
    key: usize,
    tabs: [(Rect, TabAction); 5],
    diff_view: bool,
    original: bool,
    side_by_side: bool,
    last_area_width: u16,
    offset: usize,
    width: usize,
    length: usize,
    page: usize,
    lines: Vec<(usize, usize, usize)>,
    focused_once: bool,
    search_editing: bool,
    search_query: String,
    match_rows: Vec<usize>,
    active_match: Option<usize>,
    last_search_query: String,
    last_search_line_count: usize,
}

impl Viewer {
    fn open(key: usize, item: &Detail) -> Self {
        Self {
            key,
            diff_view: item.patch.is_some(),
            ..Self::default()
        }
    }

    fn reset_search(&mut self) {
        self.search_editing = false;
        self.search_query.clear();
        self.match_rows.clear();
        self.active_match = None;
        self.last_search_query.clear();
        self.last_search_line_count = 0;
    }

    fn refresh_matches_single(&mut self, text: &str) {
        if self.last_search_query == self.search_query
            && self.last_search_line_count == self.lines.len()
        {
            return;
        }
        self.last_search_query.clone_from(&self.search_query);
        self.last_search_line_count = self.lines.len();
        self.match_rows.clear();
        self.active_match = None;
        let q = self.search_query.to_ascii_lowercase();
        if q.is_empty() {
            return;
        }
        for (row_idx, &(_, start, end)) in self.lines.iter().enumerate() {
            if text[start..end].to_ascii_lowercase().contains(&q) {
                self.match_rows.push(row_idx);
            }
        }
        if !self.match_rows.is_empty() {
            let pos = self
                .match_rows
                .iter()
                .position(|&r| r >= self.offset)
                .unwrap_or(0);
            self.active_match = Some(pos);
            self.jump_to_active_match();
        }
    }

    fn refresh_matches_plain(&mut self, rows: &[String]) {
        if self.last_search_query == self.search_query && self.last_search_line_count == rows.len()
        {
            return;
        }
        self.last_search_query.clone_from(&self.search_query);
        self.last_search_line_count = rows.len();
        self.match_rows.clear();
        self.active_match = None;
        let q = self.search_query.to_ascii_lowercase();
        if q.is_empty() {
            return;
        }
        for (row_idx, row) in rows.iter().enumerate() {
            if row.to_ascii_lowercase().contains(&q) {
                self.match_rows.push(row_idx);
            }
        }
        if !self.match_rows.is_empty() {
            let pos = self
                .match_rows
                .iter()
                .position(|&r| r >= self.offset)
                .unwrap_or(0);
            self.active_match = Some(pos);
            self.jump_to_active_match();
        }
    }

    fn refresh_matches_side_by_side(&mut self, left: &[&str], right: &[&str]) {
        let total = left.len().max(right.len());
        if self.last_search_query == self.search_query && self.last_search_line_count == total {
            return;
        }
        self.last_search_query.clone_from(&self.search_query);
        self.last_search_line_count = total;
        self.match_rows.clear();
        self.active_match = None;
        let q = self.search_query.to_ascii_lowercase();
        if q.is_empty() {
            return;
        }
        for row_idx in 0..total {
            let l = left.get(row_idx).copied().unwrap_or_default();
            let r = right.get(row_idx).copied().unwrap_or_default();
            if l.to_ascii_lowercase().contains(&q) || r.to_ascii_lowercase().contains(&q) {
                self.match_rows.push(row_idx);
            }
        }
        if !self.match_rows.is_empty() {
            let pos = self
                .match_rows
                .iter()
                .position(|&r| r >= self.offset)
                .unwrap_or(0);
            self.active_match = Some(pos);
            self.jump_to_active_match();
        }
    }

    fn jump_to_active_match(&mut self) {
        if let Some(pos) = self.active_match
            && let Some(&row) = self.match_rows.get(pos)
        {
            self.offset = row.saturating_sub(3);
        }
    }

    fn step_match(&mut self, forward: bool) {
        if self.match_rows.is_empty() {
            return;
        }
        let len = self.match_rows.len();
        let next = match self.active_match {
            Some(cur) if forward => (cur + 1) % len,
            Some(cur) => cur.checked_sub(1).unwrap_or(len - 1),
            None => 0,
        };
        self.active_match = Some(next);
        self.jump_to_active_match();
    }
}

#[derive(Default)]
pub struct Details {
    pub items: BTreeMap<usize, Detail>,
    area: Rect,
    hits: Vec<usize>,
    viewer: Option<Viewer>,
}

impl Details {
    pub fn locate(&mut self, area: Rect, entries: impl Iterator<Item = usize>) {
        self.area = area;
        self.hits.clear();
        self.hits.extend(entries);
    }

    pub fn close(&mut self) {
        self.viewer = None;
    }

    pub fn opened(&self) -> bool {
        self.viewer.is_some()
    }

    pub fn open_latest(&mut self) -> bool {
        if self.viewer.is_some() {
            self.close();
            return true;
        }
        let visible = self
            .hits
            .iter()
            .rev()
            .find(|index| self.items.contains_key(index));
        if let Some(&key) = visible.or_else(|| self.items.keys().next_back()) {
            self.viewer = Some(Viewer::open(key, &self.items[&key]));
            return true;
        }
        false
    }

    pub fn input(&mut self, event: &Event, allow_tab_open: bool) -> bool {
        let (key, modifiers) = match event {
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) if self.opened() => {
                    let Some(viewer) = self.viewer.as_mut() else {
                        return false;
                    };
                    let action = viewer
                        .tabs
                        .iter()
                        .find_map(|&(area, act)| {
                            area.contains((mouse.column, mouse.row).into())
                                .then_some(act)
                        })
                        .unwrap_or(TabAction::None);
                    match action {
                        TabAction::Close => self.close(),
                        TabAction::Diff => {
                            viewer.diff_view = true;
                            viewer.original = false;
                            viewer.side_by_side = false;
                            viewer.offset = 0;
                            viewer.width = 0;
                            viewer.last_search_query.clear();
                        }
                        TabAction::Before => {
                            viewer.diff_view = false;
                            viewer.original = true;
                            viewer.side_by_side = false;
                            viewer.width = 0;
                            viewer.last_search_query.clear();
                        }
                        TabAction::After => {
                            viewer.diff_view = false;
                            viewer.original = false;
                            viewer.side_by_side = false;
                            viewer.width = 0;
                            viewer.focused_once = false;
                            viewer.last_search_query.clear();
                        }
                        TabAction::SideBySide
                            if viewer.last_area_width.saturating_add(2) >= WIDE_DIFF_MIN_WIDTH =>
                        {
                            viewer.side_by_side = !viewer.side_by_side;
                            if viewer.side_by_side {
                                viewer.diff_view = false;
                                viewer.original = false;
                            } else {
                                viewer.diff_view = self.items[&viewer.key].patch.is_some();
                                viewer.original = false;
                            }
                            viewer.width = 0;
                            viewer.last_search_query.clear();
                        }
                        _ => {}
                    }
                    return true;
                }
                MouseEventKind::Down(MouseButton::Left)
                    if self.area.contains((mouse.column, mouse.row).into()) =>
                {
                    if let Some(&key) = self.hits.get((mouse.row - self.area.y) as usize)
                        && let Some(item) = self.items.get(&key)
                    {
                        self.viewer = Some(Viewer::open(key, item));
                        return true;
                    }
                    return false;
                }
                MouseEventKind::ScrollUp => (KeyCode::Up, KeyModifiers::NONE),
                MouseEventKind::ScrollDown => (KeyCode::Down, KeyModifiers::NONE),
                _ => return self.opened(),
            },
            Event::Key(key) => (key.code, key.modifiers),
            _ => return self.opened(),
        };
        let Some(viewer) = self.viewer.as_mut() else {
            if allow_tab_open && matches!(key, KeyCode::Tab | KeyCode::BackTab) {
                let visible = self
                    .hits
                    .iter()
                    .find(|index| self.items.contains_key(index));
                if let Some(&key) = visible.or_else(|| self.items.keys().next_back()) {
                    self.viewer = Some(Viewer::open(key, &self.items[&key]));
                    return true;
                }
            }
            return false;
        };

        // In-page `/` search input mode
        if viewer.search_editing {
            match key {
                KeyCode::Esc => {
                    viewer.reset_search();
                }
                KeyCode::Enter => {
                    viewer.search_editing = false;
                }
                KeyCode::Backspace => {
                    viewer.search_query.pop();
                    viewer.last_search_query.clear();
                }
                KeyCode::Char(c)
                    if !modifiers.contains(KeyModifiers::CONTROL)
                        && !modifiers.contains(KeyModifiers::ALT) =>
                {
                    viewer.search_query.push(c);
                    viewer.last_search_query.clear();
                }
                _ => {}
            }
            return true;
        }

        let step = if matches!(event, Event::Mouse(_)) {
            3
        } else {
            1
        };
        match key {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => self.close(),
            KeyCode::Char('/') => {
                viewer.search_editing = true;
                viewer.search_query.clear();
                viewer.last_search_query.clear();
                viewer.match_rows.clear();
                viewer.active_match = None;
            }
            KeyCode::Char('n') if !viewer.search_query.is_empty() => {
                viewer.step_match(true);
            }
            KeyCode::Char('N') if !viewer.search_query.is_empty() => {
                viewer.step_match(false);
            }
            KeyCode::Char('d') | KeyCode::Char('D') if self.items[&viewer.key].patch.is_some() => {
                viewer.diff_view = true;
                viewer.side_by_side = false;
                viewer.original = false;
                viewer.offset = 0;
                viewer.width = 0;
                viewer.last_search_query.clear();
            }
            KeyCode::Char('v') | KeyCode::Char('V')
                if self.items[&viewer.key].before.is_some()
                    && viewer.last_area_width.saturating_add(2) >= WIDE_DIFF_MIN_WIDTH =>
            {
                viewer.side_by_side = !viewer.side_by_side;
                if viewer.side_by_side {
                    viewer.diff_view = false;
                    viewer.original = false;
                } else {
                    viewer.diff_view = self.items[&viewer.key].patch.is_some();
                    viewer.original = false;
                }
                viewer.width = 0;
                viewer.last_search_query.clear();
            }
            KeyCode::Char('s') | KeyCode::Char('S') if self.items[&viewer.key].before.is_some() => {
                viewer.diff_view = false;
                viewer.side_by_side = false;
                viewer.original = false;
                viewer.width = 0;
                viewer.focused_once = false;
                viewer.last_search_query.clear();
            }
            KeyCode::Up => viewer.offset = viewer.offset.saturating_sub(step),
            KeyCode::Down => viewer.offset = viewer.offset.saturating_add(step),
            KeyCode::PageUp => viewer.offset = viewer.offset.saturating_sub(viewer.page),
            KeyCode::PageDown => viewer.offset = viewer.offset.saturating_add(viewer.page),
            KeyCode::Home => viewer.offset = 0,
            KeyCode::End => viewer.offset = usize::MAX,
            KeyCode::Left | KeyCode::Right if self.items[&viewer.key].before.is_some() => {
                viewer.diff_view = false;
                viewer.side_by_side = false;
                viewer.original = key == KeyCode::Left;
                viewer.width = 0;
                viewer.focused_once = false;
                viewer.last_search_query.clear();
            }
            KeyCode::Tab | KeyCode::BackTab => {
                let next = if key == KeyCode::Tab {
                    self.items
                        .range(viewer.key + 1..)
                        .next()
                        .or_else(|| self.items.first_key_value())
                } else {
                    self.items
                        .range(..viewer.key)
                        .next_back()
                        .or_else(|| self.items.last_key_value())
                };
                if let Some((&key, item)) = next {
                    *viewer = Viewer::open(key, item);
                }
            }
            _ => {}
        }
        true
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        live_status: Option<&str>,
    ) -> bool {
        let Some(viewer) = &mut self.viewer else {
            return false;
        };
        let Some(item) = self.items.get(&viewer.key) else {
            self.viewer = None;
            return false;
        };
        viewer.last_area_width = area.width;
        let file = item.before.is_some();
        let has_patch = item.patch.is_some();
        let wide = file && area.width.saturating_add(2) >= WIDE_DIFF_MIN_WIDTH;
        if !wide {
            viewer.side_by_side = false;
        }
        if !has_patch {
            viewer.diff_view = false;
        }

        let color = if viewer.side_by_side || viewer.diff_view {
            theme.accent
        } else if viewer.original {
            theme.diff_del_fg
        } else if file {
            theme.diff_add_fg
        } else {
            theme.accent
        };

        viewer.tabs = [(Rect::default(), TabAction::None); 5];
        let mut title = Line::default();
        let tab_specs: &[(&str, bool, TabAction)] = if has_patch && wide {
            &[
                (" × 收起 ", false, TabAction::Close),
                (" 差异 Diff ", viewer.diff_view && !viewer.side_by_side, TabAction::Diff),
                (
                    " 修改前 ",
                    !viewer.diff_view && !viewer.side_by_side && viewer.original,
                    TabAction::Before,
                ),
                (
                    " 修改后 ",
                    !viewer.diff_view && !viewer.side_by_side && !viewer.original,
                    TabAction::After,
                ),
                (" 并排 Diff ", viewer.side_by_side, TabAction::SideBySide),
            ]
        } else if has_patch {
            &[
                (" × 收起 ", false, TabAction::Close),
                (" 差异 Diff ", viewer.diff_view, TabAction::Diff),
                (" 修改前 ", !viewer.diff_view && viewer.original, TabAction::Before),
                (" 修改后 ", !viewer.diff_view && !viewer.original, TabAction::After),
            ]
        } else if wide {
            &[
                (" × 收起 ", false, TabAction::Close),
                (" 修改前 ", viewer.original && !viewer.side_by_side, TabAction::Before),
                (" 修改后 ", !viewer.original && !viewer.side_by_side, TabAction::After),
                (" 并排 Diff ", viewer.side_by_side, TabAction::SideBySide),
            ]
        } else if file {
            &[
                (" × 收起 ", false, TabAction::Close),
                (" 修改前 ", viewer.original, TabAction::Before),
                (" 修改后 ", !viewer.original, TabAction::After),
            ]
        } else {
            &[(" × 收起 ", false, TabAction::Close)]
        };
        for (index, &(label, active, action)) in tab_specs.iter().enumerate() {
            let tab = if active {
                Span::styled(label, theme.pill(color))
            } else {
                Span::styled(label, theme.fg(theme.muted))
            };
            viewer.tabs[index] = (
                Rect::new(
                    area.x + 1 + title.width() as u16,
                    area.y,
                    tab.width() as u16,
                    1,
                ),
                action,
            );
            title.push_span(tab);
        }
        title.push_span(Span::styled(
            format!(" │ {} ", item.title),
            theme.fg(theme.text).add_modifier(Modifier::BOLD),
        ));
        if let Some(status) = live_status {
            title.push_span(Span::styled(format!(" · {status} "), theme.fg(theme.accent)));
        }
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(theme.fg(color))
            .title(title);
        let inner = block.inner(area);
        viewer.page = inner.height as usize;

        if viewer.side_by_side {
            let left_lines: Vec<&str> = item
                .before
                .as_deref()
                .unwrap_or_default()
                .split_terminator('\n')
                .collect();
            let right_lines: Vec<&str> = item.text.split_terminator('\n').collect();
            let total = left_lines.len().max(right_lines.len());
            if !viewer.focused_once
                && let Some(target_line) = item.focus_line
            {
                viewer.focused_once = true;
                viewer.offset = target_line.saturating_sub(5);
            }
            viewer.refresh_matches_side_by_side(&left_lines, &right_lines);
            viewer.offset = viewer.offset.min(total.saturating_sub(viewer.page));
            let end = (viewer.offset + viewer.page).min(total);

            let bottom = build_bottom_bar(viewer, item, end, total, wide, theme);
            frame.render_widget(block.title_bottom(bottom), area);

            if total == 0 {
                frame.render_widget(
                    Paragraph::new(Line::styled("  （空）", theme.fg(theme.muted))),
                    inner,
                );
                return true;
            }

            let divider_w = 3usize; // " │ "
            let pane_w = (inner.width as usize).saturating_sub(divider_w) / 2;
            let gutter_w = 6usize; // " 123 │"
            let code_w = pane_w.saturating_sub(gutter_w).max(1);
            let active_row = viewer
                .active_match
                .and_then(|pos| viewer.match_rows.get(pos).copied());

            let rendered: Vec<Line<'_>> = (viewer.offset..end)
                .map(|row_idx| {
                    let line_no = row_idx + 1;
                    let is_active = active_row == Some(row_idx);
                    let l_txt = left_lines.get(row_idx).copied().unwrap_or_default();
                    let r_txt = right_lines.get(row_idx).copied().unwrap_or_default();
                    let changed = item.changed_lines.contains(&line_no) || l_txt != r_txt;

                    let l_gutter = if row_idx < left_lines.len() {
                        format!(
                            "{}{:>4}│",
                            if is_active { "▶" } else { " " },
                            line_no
                        )
                    } else {
                        "     │".to_owned()
                    };
                    let r_gutter = if row_idx < right_lines.len() {
                        format!("{}{:>4}│", if changed { "┃" } else { " " }, line_no)
                    } else {
                        "     │".to_owned()
                    };

                    let l_style = if changed && row_idx < left_lines.len() {
                        theme.style(theme.diff_del_fg, theme.diff_del_bg)
                    } else {
                        theme.fg(theme.text)
                    };
                    let r_style = if changed && row_idx < right_lines.len() {
                        theme.style(theme.diff_add_fg, theme.diff_add_bg)
                    } else {
                        theme.fg(theme.text)
                    };

                    let l_clipped = pad_or_clip(l_txt, code_w);
                    let r_clipped = pad_or_clip(r_txt, code_w);

                    let mut spans = Vec::new();
                    spans.push(Span::styled(
                        l_gutter,
                        if is_active {
                            theme.fg(theme.warn).add_modifier(Modifier::BOLD)
                        } else if changed {
                            theme.fg(theme.diff_del_fg)
                        } else {
                            theme.fg(theme.muted)
                        },
                    ));
                    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                    if changed
                        && viewer.search_query.is_empty()
                        && row_idx < left_lines.len()
                        && row_idx < right_lines.len()
                    {
                        let (l_segs, _) =
                            super::transactions::inline_diff_pair(l_txt, r_txt);
                        let l_emph = theme
                            .style(theme.diff_del_fg, theme.diff_del_emph_bg)
                            .add_modifier(Modifier::BOLD);
                        push_inline_clipped_spans(&mut spans, &l_segs, code_w, l_style, l_emph);
                    } else {
                        push_highlighted_spans(
                            &mut spans,
                            &l_clipped,
                            l_style,
                            &viewer.search_query,
                            theme,
                        );
                    }
                    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
                    push_highlighted_spans(
                        &mut spans,
                        &l_clipped,
                        l_style,
                        &viewer.search_query,
                        theme,
                    );
                    spans.push(Span::styled(" │ ", theme.fg(theme.border)));
                    spans.push(Span::styled(
                        r_gutter,
                        if changed {
                            theme.fg(theme.diff_add_fg).add_modifier(Modifier::BOLD)
                        } else {
                            theme.fg(theme.muted)
                        },
                    ));
                    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
                    if changed
                        && viewer.search_query.is_empty()
                        && row_idx < left_lines.len()
                        && row_idx < right_lines.len()
                    {
                        let (_, r_segs) =
                            super::transactions::inline_diff_pair(l_txt, r_txt);
                        let r_emph = theme
                            .style(theme.diff_add_fg, theme.diff_add_emph_bg)
                            .add_modifier(Modifier::BOLD);
                        push_inline_clipped_spans(&mut spans, &r_segs, code_w, r_style, r_emph);
                    } else {
                        push_highlighted_spans(
                            &mut spans,
                            &r_clipped,
                            r_style,
                            &viewer.search_query,
                            theme,
                        );
                    }
                    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
                    push_highlighted_spans(
                        &mut spans,
                        &r_clipped,
                        r_style,
                        &viewer.search_query,
                        theme,
                    );
                    Line::from(spans)
                })
                .collect();
            frame.render_widget(Paragraph::new(rendered), inner);
            return true;
        }

        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        if viewer.diff_view
            && let Some(patch) = item.patch.as_deref()
        {
            let diff_rows = build_unified_diff_rows(patch, theme);
            let plain: Vec<String> = diff_rows.iter().map(|(raw, _)| raw.clone()).collect();
            let total = diff_rows.len();
            viewer.refresh_matches_plain(&plain);
            viewer.offset = viewer.offset.min(total.saturating_sub(viewer.page));
            let end = (viewer.offset + viewer.page).min(total);
            let bottom = build_bottom_bar(viewer, item, end, total, wide, theme);
            frame.render_widget(block.title_bottom(bottom), area);

            if total == 0 {
                frame.render_widget(
                    Paragraph::new(Line::styled("  （内容已一致）", theme.fg(theme.muted))),
                    inner,
                );
            } else {
                let active_row = viewer
                    .active_match
                    .and_then(|pos| viewer.match_rows.get(pos).copied());
                let rendered: Vec<Line<'_>> = diff_rows[viewer.offset..end]
                    .iter()
                    .enumerate()
                    .map(|(rel, (raw, line))| {
                        let row_idx = viewer.offset + rel;
                        if !viewer.search_query.is_empty() {
                            let is_active = active_row == Some(row_idx);
                            let mut spans = vec![Span::styled(
                                if is_active { "▶" } else { " " },
                                if is_active {
                                    theme.fg(theme.warn).add_modifier(Modifier::BOLD)
                                } else {
                                    theme.fg(theme.muted)
                                },
                            )];
                            push_highlighted_spans(
                                &mut spans,
                                raw,
                                theme.fg(theme.text),
                                &viewer.search_query,
                                theme,
                            );
                            Line::from(spans)
                        } else {
                            line.clone()
                        }
                    })
                    .collect();
                frame.render_widget(Paragraph::new(rendered), inner);
            }
            return true;
        }

        let text = if viewer.original {
            item.before.as_deref().unwrap_or_default()
        } else {
            item.text.as_str()
        };
        let gutter_width = 9usize;
        let width = (inner.width as usize).saturating_sub(gutter_width).max(1);
        if viewer.width != width || viewer.length != text.len() {
            viewer.width = width;
            viewer.length = text.len();
            viewer.lines.clear();
            let mut base = 0;
            for (index, line) in text.split_terminator('\n').enumerate() {
                for (start, segment) in rows(line, width) {
                    let number = if start == 0 { index + 1 } else { 0 };
                    viewer
                        .lines
                        .push((number, base + start, base + start + segment.len()));
                }
                base += line.len() + 1;
            }
            // Auto-jump to first changed line on first open of a file diff view.
            if !viewer.focused_once
                && let Some(target_line) = item.focus_line
            {
                viewer.focused_once = true;
                if let Some(pos) = viewer.lines.iter().position(|(n, _, _)| *n >= target_line) {
                    viewer.offset = pos.saturating_sub(4);
                }
            }
        }
        viewer.refresh_matches_single(text);
        let total = viewer.lines.len();
        viewer.offset = viewer.offset.min(total.saturating_sub(viewer.page));
        let end = (viewer.offset + viewer.page).min(total);
        let bottom = build_bottom_bar(viewer, item, end, total, wide, theme);
        frame.render_widget(block.title_bottom(bottom), area);

        if total == 0 {
            frame.render_widget(
                Paragraph::new(Line::styled("  （空）", theme.fg(theme.muted))),
                inner,
            );
        } else {
            let active_row = viewer
                .active_match
                .and_then(|pos| viewer.match_rows.get(pos).copied());
            let lines: Vec<_> = viewer.lines[viewer.offset..end]
                .iter()
                .enumerate()
                .map(|(rel, &(number, start, end))| {
                    let row_idx = viewer.offset + rel;
                    let is_active_match = active_row == Some(row_idx);
                    let is_changed =
                        file && !viewer.original && number > 0 && item.changed_lines.contains(&number);
                    let marker = if is_active_match {
                        "▶"
                    } else if is_changed {
                        "┃"
                    } else {
                        " "
                    };
                    let gutter = if number == 0 {
                        format!("       {marker}│")
                    } else {
                        format!("{number:>7}{marker}│")
                    };
                    let gutter_style = if is_active_match {
                        theme.fg(theme.warn).add_modifier(Modifier::BOLD)
                    } else if is_changed {
                        theme.fg(theme.diff_add_fg).add_modifier(Modifier::BOLD)
                    } else {
                        theme.fg(theme.muted)
                    };
                    let body_style = if is_changed {
                        theme.style(theme.text, theme.diff_add_bg)
                    } else {
                        theme.fg(theme.text)
                    };
                    let mut spans = vec![Span::styled(gutter, gutter_style)];
                    push_highlighted_spans(
                        &mut spans,
                        &text[start..end],
                        body_style,
                        &viewer.search_query,
                        theme,
                    );
                    Line::from(spans)
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), inner);
        }
        true
    }
}

fn build_bottom_bar<'a>(
    viewer: &Viewer,
    item: &Detail,
    end: usize,
    total: usize,
    wide: bool,
    theme: &Theme,
) -> Line<'a> {
    let file = item.before.is_some();
    let has_patch = item.patch.is_some();
    let focus_line = item.focus_line;
    if viewer.search_editing {
        let count_info = if viewer.search_query.is_empty() {
            "输入关键字搜索".to_owned()
        } else {
            format!("{} 处匹配", viewer.match_rows.len())
        };
        return Line::from(vec![
            Span::styled(" /", theme.fg(theme.warn).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("{}█ ", viewer.search_query),
                theme.fg(theme.text).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" ({count_info} · Enter 确认 · Esc 取消) "),
                theme.fg(theme.muted),
            ),
        ]);
    }
    if !viewer.search_query.is_empty() {
        let pos_label = match viewer.active_match {
            Some(pos) => format!("{}/{}", pos + 1, viewer.match_rows.len()),
            None => "0/0".to_owned(),
        };
        return Line::from(vec![
            Span::styled(
                format!(" 搜索 \"{}\" [{pos_label}] ", viewer.search_query),
                theme.fg(theme.warn).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" · n 下一处 · N 上一处 · / 新搜索 · {end}/{total} · Esc 返回 "),
                theme.fg(theme.muted),
            ),
        ]);
    }
    let controls = if has_patch && wide {
        "d 差异Diff  s/→ 完整源码  ← 原文  v 并排Diff  ·  "
    } else if has_patch {
        "d 差异Diff  s/→ 完整源码  ← 原文  ·  "
    } else if wide {
        "← 原文  → 新版  v 并排Diff  ·  "
    } else if file {
        "← 原文  → 新版  ·  "
    } else {
        ""
    };
    let focus_hint = if file && !viewer.diff_view && let Some(line) = focus_line {
        format!("已定位至第 {line} 行  ·  ")
    } else {
        String::new()
    };
    Line::styled(
        format!(" {end}/{total}  {focus_hint}/ 搜索  ·  {controls}Tab 下一项  ·  Esc 返回 "),
        theme.fg(theme.muted),
    )
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn push_inline_clipped_spans<'a>(
    spans: &mut Vec<Span<'a>>,
    segs: &[(&str, bool)],
    width: usize,
    base: Style,
    emph: Style,
) {
    let mut used = 0usize;
    for &(seg, is_emph) in segs {
        if used >= width {
            break;
        }
        let style = if is_emph { emph } else { base };
        let mut part = String::new();
        for ch in seg.chars() {
            let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if used + cw > width {
                break;
            }
            part.push(ch);
            used += cw;
        }
        if !part.is_empty() {
            spans.push(Span::styled(part, style));
        }
    }
    if used < width {
        spans.push(Span::styled(" ".repeat(width - used), base));
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn build_unified_diff_rows<'a>(patch: &str, theme: &Theme) -> Vec<(String, Line<'a>)> {
    let mut out = Vec::new();
    let patch_lines: Vec<&str> = patch.split_terminator('\n').skip(2).collect();
    let mut old_line = 0usize;
    let mut new_line = 0usize;
    let mut idx = 0usize;

    let gutter_style = theme.fg(theme.muted);
    let del_base = theme.style(theme.diff_del_fg, theme.diff_del_bg);
    let del_emph = theme
        .style(theme.diff_del_fg, theme.diff_del_emph_bg)
        .add_modifier(Modifier::BOLD);
    let add_base = theme.style(theme.diff_add_fg, theme.diff_add_bg);
    let add_emph = theme
        .style(theme.diff_add_fg, theme.diff_add_emph_bg)
        .add_modifier(Modifier::BOLD);

    while idx < patch_lines.len() {
        let line = patch_lines[idx];
        match line.as_bytes().first() {
            Some(b'@') => {
                let mut coords = line.split_whitespace().skip(1).take(2).map(|part| {
                    part.trim_start_matches(['-', '+'])
                        .split(',')
                        .next()
                        .and_then(|num| num.parse::<usize>().ok())
                        .unwrap_or_default()
                });
                old_line = coords.next().unwrap_or_default();
                new_line = coords.next().unwrap_or_default();
                let vis = clean(line);
                out.push((
                    vis.clone(),
                    Line::styled(
                        vis,
                        theme
                            .style(theme.diff_hunk_fg, theme.diff_hunk_bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                ));
                idx += 1;
            }
            Some(b'-') => {
                let del_start = idx;
                while idx < patch_lines.len() && patch_lines[idx].starts_with('-') {
                    idx += 1;
                }
                let del_end = idx;
                let add_start = idx;
                while idx < patch_lines.len() && patch_lines[idx].starts_with('+') {
                    idx += 1;
                }
                let add_end = idx;
                let dels = &patch_lines[del_start..del_end];
                let adds = &patch_lines[add_start..add_end];
                let paired = dels.len().min(adds.len());

                let mut del_inline: Vec<Option<Vec<(String, bool)>>> = vec![None; dels.len()];
                let mut add_inline: Vec<Option<Vec<(String, bool)>>> = vec![None; adds.len()];
                for p in 0..paired {
                    let ov = clean(&dels[p][1..]);
                    let nv = clean(&adds[p][1..]);
                    let (o_segs, n_segs) = super::transactions::inline_diff_pair(&ov, &nv);
                    del_inline[p] = Some(o_segs.into_iter().map(|(s, e)| (s.to_owned(), e)).collect());
                    add_inline[p] = Some(n_segs.into_iter().map(|(s, e)| (s.to_owned(), e)).collect());
                }

                for (i, dline) in dels.iter().enumerate() {
                    let body = clean(&dline[1..]);
                    let prefix = format!("{old_line:>6}        │ ");
                    let raw = format!("{prefix}-{body}");
                    let mut spans = vec![
                        Span::styled(prefix, gutter_style),
                        Span::styled("-", del_base.add_modifier(Modifier::BOLD)),
                    ];
                    if let Some(segs) = &del_inline[i] {
                        for (seg, emph) in segs {
                            spans.push(Span::styled(
                                seg.clone(),
                                if *emph { del_emph } else { del_base },
                            ));
                        }
                    } else {
                        spans.push(Span::styled(body, del_base));
                    }
                    out.push((raw, Line::from(spans)));
                    old_line += 1;
                }
                for (i, aline) in adds.iter().enumerate() {
                    let body = clean(&aline[1..]);
                    let prefix = format!("       {new_line:>6} │ ");
                    let raw = format!("{prefix}+{body}");
                    let mut spans = vec![
                        Span::styled(prefix, gutter_style),
                        Span::styled("+", add_base.add_modifier(Modifier::BOLD)),
                    ];
                    if let Some(segs) = &add_inline[i] {
                        for (seg, emph) in segs {
                            spans.push(Span::styled(
                                seg.clone(),
                                if *emph { add_emph } else { add_base },
                            ));
                        }
                    } else {
                        spans.push(Span::styled(body, add_base));
                    }
                    out.push((raw, Line::from(spans)));
                    new_line += 1;
                }
            }
            Some(b'+') => {
                let body = clean(&line[1..]);
                let prefix = format!("       {new_line:>6} │ ");
                let raw = format!("{prefix}+{body}");
                let spans = vec![
                    Span::styled(prefix, gutter_style),
                    Span::styled("+", add_base.add_modifier(Modifier::BOLD)),
                    Span::styled(body, add_base),
                ];
                out.push((raw, Line::from(spans)));
                new_line += 1;
                idx += 1;
            }
            Some(b' ') => {
                let body = clean(line);
                let prefix = format!("{old_line:>6} {new_line:>6} │ ");
                let raw = format!("{prefix}{body}");
                let spans = vec![
                    Span::styled(prefix, gutter_style),
                    Span::styled(body, theme.fg(theme.text)),
                ];
                out.push((raw, Line::from(spans)));
                old_line += 1;
                new_line += 1;
                idx += 1;
            }
            _ => {
                let vis = clean(line);
                out.push((vis.clone(), Line::styled(vis, theme.fg(theme.muted))));
                idx += 1;
            }
        }
    }
    out
}

fn push_highlighted_spans<'a>(
    spans: &mut Vec<Span<'a>>,
    line: &str,
    base_style: Style,
    query: &str,
    theme: &Theme,
) {
    if query.is_empty() {
        spans.push(Span::styled(line.to_owned(), base_style));
        return;
    }
    let q_lower = query.to_ascii_lowercase();
    let line_lower = line.to_ascii_lowercase();
    // Only highlight directly when byte lengths align (true for ASCII / standard UTF-8 case fold).
    if line_lower.len() != line.len() {
        spans.push(Span::styled(line.to_owned(), base_style));
        return;
    }
    let hl_style = theme.pill(theme.warn);
    let mut cursor = 0usize;
    while cursor < line.len() {
        if let Some(rel) = line_lower[cursor..].find(&q_lower) {
            let start = cursor + rel;
            let end = start + q_lower.len();
            if start > cursor {
                spans.push(Span::styled(line[cursor..start].to_owned(), base_style));
            }
            spans.push(Span::styled(line[start..end].to_owned(), hl_style));
            cursor = end;
        } else {
            spans.push(Span::styled(line[cursor..].to_owned(), base_style));
            break;
        }
    }
}

fn pad_or_clip(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut w = 0usize;
    for ch in text.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw > width {
            break;
        }
        out.push(ch);
        w += cw;
    }
    if w < width {
        out.push_str(&" ".repeat(width - w));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn details_viewer_supports_in_page_search_and_wide_side_by_side() {
        let mut details = Details::default();
        let mut changed = HashSet::new();
        changed.insert(2);
        details.items.insert(
            0,
            Detail {
                title: "demo.rs".into(),
                text: "fn alpha() {}\nfn target_new() {}\nfn beta() {}\nfn target_two() {}\n".into(),
                before: Some("fn alpha() {}\nfn target_old() {}\nfn beta() {}\nfn target_two() {}\n".into()),
                patch: None,
                focus_line: Some(2),
                changed_lines: changed,
            },
        );
        assert!(details.open_latest());

        let theme = Theme::dark(false);
        let mut term = Terminal::new(TestBackend::new(130, 12)).unwrap();
        term.draw(|f| {
            details.draw(f, f.area(), &theme, None);
        })
        .unwrap();

        // Press '/' and search "target"
        details.input(&Event::Key(KeyCode::Char('/').into()), false);
        for ch in "target".chars() {
            details.input(&Event::Key(KeyCode::Char(ch).into()), false);
        }
        details.input(&Event::Key(KeyCode::Enter.into()), false);
        term.draw(|f| {
            details.draw(f, f.area(), &theme, None);
        })
        .unwrap();
        let viewer = details.viewer.as_ref().unwrap();
        assert_eq!(viewer.match_rows.len(), 2);
        assert_eq!(viewer.active_match, Some(0));

        // 'n' advances to next match, 'N' returns
        details.input(&Event::Key(KeyCode::Char('n').into()), false);
        assert_eq!(details.viewer.as_ref().unwrap().active_match, Some(1));
        details.input(&Event::Key(KeyCode::Char('N').into()), false);
        assert_eq!(details.viewer.as_ref().unwrap().active_match, Some(0));

        // 'v' toggles widescreen side-by-side diff (>= 120 cols)
        details.input(&Event::Key(KeyCode::Char('v').into()), false);
        assert!(details.viewer.as_ref().unwrap().side_by_side);
        term.draw(|f| {
            details.draw(f, f.area(), &theme, None);
        })
        .unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("target_old") && text.contains("target_new"));
    }
}
