use super::{highlight, theme::Theme};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub struct Markdown {
    pub pending: String,
    fenced: bool,
    fence_lang: String,
    fence_line: usize,
    pub table_rows: Vec<String>,
}

#[derive(Clone, Default)]
pub struct Rich {
    pub text: String,
    spans: Vec<(usize, Style)>,
    pub hanging: Option<(String, Style)>,
    pub word_wrap: bool,
}

impl Rich {
    pub fn new(word_wrap: bool) -> Self {
        Self {
            text: String::new(),
            spans: Vec::new(),
            hanging: None,
            word_wrap,
        }
    }

    pub fn add(&mut self, value: &str, style: Style) {
        if !value.is_empty() {
            self.text.push_str(value);
            self.spans.push((self.text.len(), style));
        }
    }

    pub fn set_hanging(&mut self, prefix: impl Into<String>, style: Style) {
        self.hanging = Some((prefix.into(), style));
    }

    pub fn hanging_width(&self) -> usize {
        self.hanging.as_ref().map_or(0, |(p, _)| p.width())
    }

    pub fn line<'a>(
        &'a self,
        text: &'a str,
        mut start: usize,
        end: usize,
        continuation: bool,
    ) -> Line<'a> {
        let mut spans = Vec::new();
        if continuation && let Some((prefix, style)) = &self.hanging {
            spans.push(Span::styled(prefix.as_str(), *style));
        }
        let first = self.spans.partition_point(|(limit, _)| *limit <= start);
        for &(limit, style) in &self.spans[first..] {
            if start >= end {
                break;
            }
            let stop = end.min(limit);
            spans.push(Span::styled(&text[start..stop], style));
            start = stop;
        }
        Line::from(spans)
    }

    pub fn inline(&mut self, mut text: &str, base: Style, theme: &Theme, complete: bool) {
        let code_style = theme.style(theme.code_fg, theme.code_bg);
        let link_label_style = base
            .fg(theme.accent)
            .add_modifier(Modifier::UNDERLINED);
        let link_url_style = theme.fg(theme.muted);

        while !text.is_empty() {
            let Some(pos) = text.find(['*', '`', '~', '[', '\\']) else {
                self.add(text, base);
                return;
            };
            if pos > 0 {
                self.add(&text[..pos], base);
                text = &text[pos..];
            }

            // Backslash escape for markdown punctuation
            if let Some(rest) = text.strip_prefix('\\') {
                if let Some(ch) = rest.chars().next()
                    && matches!(ch, '*' | '`' | '~' | '[' | ']' | '\\' | '_')
                {
                    let len = ch.len_utf8();
                    self.add(&rest[..len], base);
                    text = &rest[len..];
                    continue;
                }
                self.add("\\", base);
                text = rest;
                continue;
            }

            // Inline code (`...` or ``...``)
            if text.starts_with('`') {
                let ticks = text.bytes().take_while(|b| *b == b'`').count();
                let delim = &text[..ticks];
                let after = &text[ticks..];
                if let Some((body, rest)) = after.split_once(delim) {
                    self.add(body, code_style);
                    text = rest;
                    continue;
                } else if !complete {
                    self.add(after, code_style);
                    return;
                } else {
                    self.add(delim, base);
                    text = after;
                    continue;
                }
            }

            // Markdown link [label](https://...)
            if let Some(after_open) = text.strip_prefix('[') {
                if let Some((label, after_label)) = after_open.split_once("](")
                    && let Some((url, rest)) = after_label.split_once(')')
                    && !label.is_empty()
                    && !url.is_empty()
                    && !url.contains(char::is_whitespace)
                {
                    if theme.no_color {
                        self.add(label, base.add_modifier(Modifier::UNDERLINED));
                    } else {
                        self.add(label, link_label_style);
                    }
                    self.add(" (", link_url_style);
                    self.add(url, link_url_style);
                    self.add(")", link_url_style);
                    text = rest;
                    continue;
                }
                self.add("[", base);
                text = after_open;
                continue;
            }

            // Strikethrough ~~text~~
            if let Some(after) = text.strip_prefix("~~") {
                if let Some((body, rest)) = after.split_once("~~")
                    && !body.is_empty()
                {
                    self.add(body, base.add_modifier(Modifier::CROSSED_OUT));
                    text = rest;
                    continue;
                } else if !complete {
                    self.add(after, base.add_modifier(Modifier::CROSSED_OUT));
                    return;
                } else {
                    self.add("~~", base);
                    text = after;
                    continue;
                }
            }

            // ***bold italic***, **bold**, *italic*
            if text.starts_with("***") {
                let after = &text[3..];
                let style = base.add_modifier(Modifier::BOLD | Modifier::ITALIC);
                if let Some((body, rest)) = after.split_once("***")
                    && !body.is_empty()
                {
                    self.add(body, style);
                    text = rest;
                    continue;
                } else if !complete {
                    self.add(after, style);
                    return;
                }
            }
            if text.starts_with("**") {
                let after = &text[2..];
                let style = base.add_modifier(Modifier::BOLD);
                if let Some((body, rest)) = after.split_once("**")
                    && !body.is_empty()
                {
                    self.add(body, style);
                    text = rest;
                    continue;
                } else if !complete {
                    self.add(after, style);
                    return;
                } else {
                    self.add("**", base);
                    text = after;
                    continue;
                }
            }
            if let Some(after) = text.strip_prefix('*') {
                // Single * italic: require non-space after opening *
                if !after.starts_with(char::is_whitespace)
                    && let Some((body, rest)) = after.split_once('*')
                    && !body.is_empty()
                    && !body.ends_with(char::is_whitespace)
                {
                    self.add(body, base.add_modifier(Modifier::ITALIC));
                    text = rest;
                    continue;
                }
                self.add("*", base);
                text = after;
                continue;
            }

            // Fallback: emit single byte-char
            let Some(ch) = text.chars().next() else {
                break;
            };
            let len = ch.len_utf8();
            self.add(&text[..len], base);
            text = &text[len..];
        }
    }
}

pub enum FormatOutput {
    Lines(Vec<Rich>),
    TableUpdated,
}

impl Markdown {
    pub fn is_table_row(text: &str) -> bool {
        let trimmed = text.trim();
        trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 3
    }

    pub fn in_table(&self) -> bool {
        !self.table_rows.is_empty()
    }

    pub fn clear_table(&mut self) {
        self.table_rows.clear();
    }

    pub fn render_table(&self, width: usize, theme: &Theme) -> Vec<Rich> {
        render_table_block(&self.table_rows, width, theme)
    }

    pub fn format(&mut self, complete: bool, width: usize, theme: &Theme) -> FormatOutput {
        let text = self.pending.as_str();
        let trimmed = text.trim();
        let normal = theme.fg(theme.text);
        let muted = theme.fg(theme.muted);
        let border = theme.fg(theme.border);
        let accent = theme.fg(theme.accent).add_modifier(Modifier::BOLD);
        let accent_dim = theme.fg(theme.accent_dim).add_modifier(Modifier::BOLD);

        // Fenced code blocks
        if let Some(lang) = trimmed.strip_prefix("```") {
            let mut rich = Rich::new(false);
            let bar_total = width.saturating_sub(6).clamp(12, 76);
            if self.fenced {
                rich.add("  ╰", border);
                rich.add(&"─".repeat(bar_total), border);
            } else {
                let label = lang.trim();
                let label_text = if label.is_empty() { "code" } else { label };
                let tail = bar_total.saturating_sub(label_text.width() + 3).max(4);
                rich.add("  ╭─ ", border);
                rich.add(label_text, accent);
                rich.add(" ", border);
                rich.add(&"─".repeat(tail), border);
            }
            if complete {
                if self.fenced {
                    self.fenced = false;
                    self.fence_lang.clear();
                    self.fence_line = 0;
                } else {
                    self.fenced = true;
                    self.fence_lang = lang.trim().to_owned();
                    self.fence_line = 0;
                }
            }
            return FormatOutput::Lines(vec![rich]);
        }

        if self.fenced {
            let line_no = self.fence_line + 1;
            if complete {
                self.fence_line = line_no;
            }
            let mut rich = Rich::new(false);
            let gutter_style = theme.style(theme.muted, theme.code_bg);
            rich.add("  │ ", border);
            if width >= 48 {
                rich.add(&format!("{line_no:>3} "), gutter_style);
                rich.set_hanging("  │     ", border);
            } else {
                rich.set_hanging("  │ ", border);
            }
            if text.is_empty() {
                rich.add(" ", theme.style(theme.text, theme.code_bg));
            } else {
                for (segment, style) in highlight::highlight_line(&self.fence_lang, text, theme) {
                    rich.add(segment, style);
                }
            }
            return FormatOutput::Lines(vec![rich]);
        }

        // Markdown table rows (buffered)
        if Self::is_table_row(text) {
            if complete {
                self.table_rows.push(trimmed.to_owned());
            }
            return FormatOutput::TableUpdated;
        }

        // Horizontal rule (---, ***, ___)
        if is_horizontal_rule(trimmed) {
            let mut rich = Rich::new(false);
            let rule_len = width.saturating_sub(4).clamp(12, 76);
            rich.add("  ", normal);
            rich.add(&"─".repeat(rule_len), border);
            return FormatOutput::Lines(vec![rich]);
        }

        // Headings H1 - H6
        let depth = text.bytes().take_while(|byte| *byte == b'#').count();
        if (1..=6).contains(&depth) && text[depth..].starts_with(' ') {
            let heading_body = text[depth..].trim_start();
            return match depth {
                1 => {
                    let mut h1 = Rich::new(true);
                    h1.add("  ", normal);
                    h1.inline(heading_body, accent, theme, complete);
                    h1.set_hanging("  ", normal);

                    let mut rule = Rich::new(false);
                    let underline_len = (heading_body.width() + 2).min(width.saturating_sub(4).max(8));
                    rule.add("  ", normal);
                    rule.add(&"━".repeat(underline_len), theme.fg(theme.accent_dim));
                    FormatOutput::Lines(vec![h1, rule])
                }
                2 => {
                    let mut h2 = Rich::new(true);
                    h2.add("  ▌ ", accent);
                    h2.inline(heading_body, accent, theme, complete);
                    h2.set_hanging("    ", normal);
                    FormatOutput::Lines(vec![h2])
                }
                3 => {
                    let mut h3 = Rich::new(true);
                    h3.add("  ▸ ", accent_dim);
                    h3.inline(heading_body, accent_dim, theme, complete);
                    h3.set_hanging("    ", normal);
                    FormatOutput::Lines(vec![h3])
                }
                _ => {
                    let mut hx = Rich::new(true);
                    hx.add("  ", normal);
                    hx.inline(
                        heading_body,
                        muted.add_modifier(Modifier::BOLD),
                        theme,
                        complete,
                    );
                    hx.set_hanging("  ", normal);
                    FormatOutput::Lines(vec![hx])
                }
            };
        }

        // Blockquotes (supports nested `> > `)
        if trimmed.starts_with('>') {
            let mut rest = trimmed;
            let mut quote_depth = 0usize;
            while let Some(next) = rest.strip_prefix('>') {
                quote_depth += 1;
                rest = next.trim_start_matches(' ');
            }
            let prefix = format!("  {}", "│ ".repeat(quote_depth.min(4)));
            let mut rich = Rich::new(true);
            rich.add(&prefix, theme.fg(theme.accent_dim));
            rich.inline(
                rest,
                muted.add_modifier(Modifier::ITALIC),
                theme,
                complete,
            );
            rich.set_hanging(prefix, theme.fg(theme.accent_dim));
            return FormatOutput::Lines(vec![rich]);
        }

        // Unordered / Task list items
        let indent_len = text.len() - text.trim_start().len();
        let indent = &text[..indent_len];
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
        {
            let mut rich = Rich::new(true);
            rich.add("  ", normal);
            rich.add(indent, normal);
            if let Some(task) = item.strip_prefix("[ ] ") {
                rich.add("☐ ", theme.fg(theme.muted));
                rich.inline(task, normal, theme, complete);
            } else if let Some(task) = item
                .strip_prefix("[x] ")
                .or_else(|| item.strip_prefix("[X] "))
            {
                rich.add("☑ ", theme.fg(theme.success).add_modifier(Modifier::BOLD));
                rich.inline(task, muted, theme, complete);
            } else {
                let bullet = if indent_len >= 2 { "◦ " } else { "• " };
                rich.add(bullet, theme.fg(theme.accent));
                rich.inline(item, normal, theme, complete);
            }
            rich.set_hanging(format!("  {indent}  "), normal);
            return FormatOutput::Lines(vec![rich]);
        }

        // Ordered list items (1. , 2. , ...)
        if let Some((num, rest)) = parse_ordered_list(trimmed) {
            let marker = format!("{num}. ");
            let mut rich = Rich::new(true);
            rich.add("  ", normal);
            rich.add(indent, normal);
            rich.add(&marker, theme.fg(theme.accent).add_modifier(Modifier::BOLD));
            rich.inline(rest, normal, theme, complete);
            rich.set_hanging(format!("  {indent}{}", " ".repeat(marker.width())), normal);
            return FormatOutput::Lines(vec![rich]);
        }

        // Regular paragraph line
        let mut rich = Rich::new(true);
        if !text.is_empty() {
            rich.add("  ", normal);
            rich.inline(text, normal, theme, complete);
            rich.set_hanging("  ", normal);
        }
        FormatOutput::Lines(vec![rich])
    }
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && matches!(compact.as_bytes()[0], b'-' | b'*' | b'_')
        && compact.bytes().all(|b| b == compact.as_bytes()[0])
}

fn parse_ordered_list(trimmed: &str) -> Option<(&str, &str)> {
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let after = &trimmed[digits..];
    let rest = after.strip_prefix(". ")?;
    Some((&trimmed[..digits], rest))
}

#[derive(Clone, Copy)]
enum Align {
    Left,
    Center,
    Right,
}

fn is_table_separator(row: &str) -> bool {
    let trimmed = row.trim();
    if !(trimmed.starts_with('|') && trimmed.ends_with('|') && trimmed.len() >= 3) {
        return false;
    }
    let cells = split_table_cells(trimmed);
    !cells.is_empty()
        && cells
            .iter()
            .all(|cell| cell.contains('-') && cell.chars().all(|c| matches!(c, '-' | ':' | ' ')))
}

fn split_table_cells(row: &str) -> Vec<&str> {
    let inner = &row[1..row.len() - 1];
    inner.split('|').map(str::trim).collect()
}

fn parse_alignments(sep: &str) -> Vec<Align> {
    split_table_cells(sep)
        .into_iter()
        .map(|cell| {
            let left = cell.starts_with(':');
            let right = cell.ends_with(':');
            if left && right {
                Align::Center
            } else if right {
                Align::Right
            } else {
                Align::Left
            }
        })
        .collect()
}

fn truncate_visual(text: &str, max_width: usize) -> String {
    if text.width() <= max_width {
        return text.to_owned();
    }
    if max_width <= 1 {
        return "…".to_owned();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for g in text.graphemes(true) {
        let gw = g.width();
        if w + gw + 1 > max_width {
            break;
        }
        out.push_str(g);
        w += gw;
    }
    out.push('…');
    out
}

pub(super) fn render_table_block(raw_rows: &[String], max_width: usize, theme: &Theme) -> Vec<Rich> {
    let mut parsed: Vec<Vec<&str>> = Vec::new();
    let mut has_header_sep = false;
    let mut alignments: Vec<Align> = Vec::new();

    for (i, row) in raw_rows.iter().enumerate() {
        if i == 1 && is_table_separator(row) {
            has_header_sep = true;
            alignments = parse_alignments(row);
            continue;
        }
        if is_table_separator(row) {
            continue;
        }
        parsed.push(split_table_cells(row));
    }

    if parsed.is_empty() {
        return Vec::new();
    }

    let col_count = parsed.iter().map(Vec::len).max().unwrap_or(0);
    if col_count == 0 {
        return Vec::new();
    }

    // Pre-format each cell to measure true visual width without markdown delimiters.
    let normal = theme.fg(theme.text);
    let header_style = theme.fg(theme.accent).add_modifier(Modifier::BOLD);
    let border = theme.fg(theme.border);

    let mut widths = vec![3usize; col_count];
    for row in &parsed {
        for (col, cell) in row.iter().enumerate() {
            let mut probe = Rich::new(false);
            probe.inline(cell, normal, theme, true);
            widths[col] = widths[col].max(probe.text.width());
        }
    }

    // Fit columns proportionally into available terminal width (2-space left margin + borders)
    let chrome = 2 + col_count * 3 + 1;
    let avail = max_width.saturating_sub(chrome).max(col_count * 4);
    let mut sum: usize = widths.iter().sum();
    if sum > avail {
        for w in &mut widths {
            *w = ((*w * avail) / sum.max(1)).max(4);
        }
        sum = widths.iter().sum();
        while sum > avail {
            if let Some((idx, _)) = widths.iter().enumerate().max_by_key(|&(_, w)| *w) {
                if widths[idx] <= 4 {
                    break;
                }
                widths[idx] -= 1;
                sum -= 1;
            } else {
                break;
            }
        }
    }

    let make_border = |left: &str, mid: &str, right: &str| -> Rich {
        let mut r = Rich::new(false);
        r.add("  ", normal);
        r.add(left, border);
        for (i, w) in widths.iter().enumerate() {
            if i > 0 {
                r.add(mid, border);
            }
            r.add(&"─".repeat(*w + 2), border);
        }
        r.add(right, border);
        r
    };

    let mut out = Vec::with_capacity(parsed.len() + 3);
    out.push(make_border("┌", "┬", "┐"));

    for (row_idx, row) in parsed.iter().enumerate() {
        let is_header = row_idx == 0 && has_header_sep;
        let base_style = if is_header { header_style } else { normal };
        let mut r = Rich::new(false);
        r.add("  ", normal);
        r.add("│", border);

        for (col, &col_width) in widths.iter().enumerate() {
            let raw_cell = row.get(col).copied().unwrap_or("");
            let align = alignments.get(col).copied().unwrap_or(Align::Left);

            let mut formatted = Rich::new(false);
            formatted.inline(raw_cell, base_style, theme, true);
            let visual_w = formatted.text.width();

            r.add(" ", normal);
            if visual_w > col_width {
                let clipped = truncate_visual(&formatted.text, col_width);
                let pad = col_width.saturating_sub(clipped.width());
                r.add(&clipped, base_style);
                if pad > 0 {
                    r.add(&" ".repeat(pad), normal);
                }
            } else {
                let gap = col_width - visual_w;
                let (left_pad, right_pad) = match align {
                    Align::Left => (0, gap),
                    Align::Right => (gap, 0),
                    Align::Center => (gap / 2, gap - gap / 2),
                };
                if left_pad > 0 {
                    r.add(&" ".repeat(left_pad), normal);
                }
                if is_header {
                    r.add(&formatted.text, header_style);
                } else {
                    r.inline(raw_cell, base_style, theme, true);
                }
                if right_pad > 0 {
                    r.add(&" ".repeat(right_pad), normal);
                }
            }
            r.add(" ", normal);
            r.add("│", border);
        }
        out.push(r);

        if is_header && parsed.len() > 1 {
            out.push(make_border("├", "┼", "┤"));
        }
    }

    out.push(make_border("└", "┴", "┘"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_table_fits_narrow_width_and_aligns_columns() {
        let theme = Theme::dark(false);
        let rows = vec![
            "| 字段 | 说明 | 状态 |".to_owned(),
            "| :--- | :---: | ---: |".to_owned(),
            "| `theme` | 支持深色、浅色与 ANSI 回退的语义令牌系统 | 100% |".to_owned(),
        ];
        let rendered = render_table_block(&rows, 46, &theme);
        assert!(rendered.len() == 5);
        assert!(rendered[0].text.contains('┌') && rendered[0].text.contains('┐'));
        assert!(rendered[4].text.contains('└') && rendered[4].text.contains('┘'));
        for row in &rendered {
            assert!(row.text.width() <= 46, "row too wide: {} ({})", row.text, row.text.width());
        }
    }

    #[test]
    fn renders_headings_lists_tasks_links_and_rules() {
        let theme = Theme::dark(false);
        let mut md = Markdown {
            pending: "# 一级标题".into(),
            ..Default::default()
        };
        let FormatOutput::Lines(h1) = md.format(true, 60, &theme) else {
            panic!("expected lines");
        };
        assert_eq!(h1.len(), 2);
        assert!(h1[1].text.contains('━'));

        md.pending = "- [x] 完成主题系统".into();
        let FormatOutput::Lines(task) = md.format(true, 60, &theme) else {
            panic!("expected lines");
        };
        assert!(task[0].text.contains("☑ 完成主题系统"));

        md.pending = "1. 查看 [文档](https://example.com) 与 ~~旧项~~".into();
        let FormatOutput::Lines(ol) = md.format(true, 60, &theme) else {
            panic!("expected lines");
        };
        assert!(ol[0].text.contains("1. 查看 文档 (https://example.com) 与 旧项"));

        md.pending = "---".into();
        let FormatOutput::Lines(hr) = md.format(true, 60, &theme) else {
            panic!("expected lines");
        };
        assert!(hr[0].text.contains("────"));
    }
}
