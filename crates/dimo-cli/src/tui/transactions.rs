use super::{Approval, Feed, details::Detail, markdown::Rich, theme::Theme};
use anyhow::{Context, Result, bail, ensure};
use dimo_core::transaction::{self, FilePreview, Preview, Proposal, execute};
use ratatui::style::Modifier;
use serde_json::Value;
use std::{collections::HashSet, path::Path};
use unicode_width::UnicodeWidthStr;

const HELP: &str = "本地文件事务 · 不调用模型，独立保存事务日志\n/txn preview <计划路径>  审阅并批准编辑\n/txn list  历史与容量\n/txn undo <ID>  撤销    /txn redo <ID>  重做\n/txn recover <ID>  恢复中断操作\n/txn prune <保留数>  清理旧记录，不能撤回\n计划路径相对启动目录，目标路径相对工作区。";

struct FileStats {
    added: usize,
    removed: usize,
    first_changed: Option<usize>,
    changed_lines: HashSet<usize>,
}

fn analyze_patch(patch: &str) -> FileStats {
    let mut added = 0;
    let mut removed = 0;
    let mut first_changed: Option<usize> = None;
    let mut changed_lines = HashSet::new();
    let mut old_ln = 0usize;
    let mut new_ln = 0usize;
    for line in patch.split_terminator('\n').skip(2) {
        match line.as_bytes().first() {
            Some(b'@') => {
                let mut coords = line.split_whitespace().skip(1).take(2).map(|part| {
                    part.trim_start_matches(['-', '+'])
                        .split(',')
                        .next()
                        .and_then(|num| num.parse::<usize>().ok())
                        .unwrap_or_default()
                });
                old_ln = coords.next().unwrap_or_default();
                new_ln = coords.next().unwrap_or_default();
            }
            Some(b'+') => {
                added += 1;
                first_changed.get_or_insert(new_ln);
                changed_lines.insert(new_ln);
                new_ln += 1;
            }
            Some(b'-') => {
                removed += 1;
                first_changed.get_or_insert(new_ln.max(old_ln));
                old_ln += 1;
            }
            Some(b' ') => {
                old_ln += 1;
                new_ln += 1;
            }
            _ => {}
        }
    }
    FileStats {
        added,
        removed,
        first_changed,
        changed_lines,
    }
}

pub(super) struct DiffSnapshot {
    root_label: String,
    banner: String,
    diffs: Vec<String>,
    files: Vec<FilePreview>,
}

impl DiffSnapshot {
    pub(super) fn build_compact_feed(&self, theme: &Theme) -> Result<Feed> {
        ensure!(self.files.len() == self.diffs.len(), "预览文件数量不一致");
        let mut details = Feed::default();
        let stats: Vec<FileStats> = self.diffs.iter().map(|p| analyze_patch(p)).collect();
        let total_added: usize = stats.iter().map(|s| s.added).sum();
        let total_removed: usize = stats.iter().map(|s| s.removed).sum();

        details.push(theme.muted, &self.root_label);
        details.push(
            theme.warn,
            &format!(
                "{} · 共 {} 个文件（+{total_added} −{total_removed}） · 点击文件名或按 d / Tab 展开完整差异",
                self.banner,
                self.files.len()
            ),
        );
        details.push(theme.muted, "");

        let total = self.files.len();
        for (index, ((patch, file), st)) in
            self.diffs.iter().zip(&self.files).zip(stats).enumerate()
        {
            let path = visible(&file.path);
            let mut r = Rich::new(false);
            r.add("  ▸ ", theme.fg(theme.accent).add_modifier(Modifier::BOLD));
            r.add(&path, theme.fg(theme.text).add_modifier(Modifier::BOLD));
            r.add("   ", theme.fg(theme.muted));
            r.add(
                &format!("+{}", st.added),
                theme.fg(theme.diff_add_fg).add_modifier(Modifier::BOLD),
            );
            r.add("  ", theme.fg(theme.muted));
            r.add(
                &format!("−{}", st.removed),
                theme.fg(theme.diff_del_fg).add_modifier(Modifier::BOLD),
            );
            let idx_tag = if total > 1 {
                format!("   {}/{total} · ", index + 1)
            } else {
                "   ".to_owned()
            };
            r.add(&format!("{idx_tag}点击或 Tab 查看完整差异"), theme.fg(theme.muted));
            details.push_file_diff_card(
                r,
                Detail::file_with_diff(
                    path,
                    display_text(&file.after, true),
                    display_text(&file.before, true),
                    patch.clone(),
                    st.first_changed,
                    st.changed_lines,
                ),
            );
        }
        Ok(details)
    }

    pub(super) fn build_feed(&self, side_by_side: bool, width: usize, theme: &Theme) -> Result<Feed> {
        let mut details = Feed::default();
        details.push(theme.muted, &self.root_label);
        details.push(theme.warn, &self.banner);
        if side_by_side {
            diff_side_by_side(&mut details, &self.diffs, &self.files, width, theme)?;
        } else {
            diff_unified(&mut details, &self.diffs, &self.files, theme)?;
        }
        Ok(details)
    }

    pub(super) fn push_applied_summary(
        &self,
        feed: &mut Feed,
        status_label: &str,
        receipt_hint: Option<&str>,
        theme: &Theme,
    ) -> Result<()> {
        ensure!(self.files.len() == self.diffs.len(), "预览文件数量不一致");
        feed.finish_thinking(theme);
        feed.finish_stream(theme);
        for (patch, file) in self.diffs.iter().zip(&self.files) {
            let st = analyze_patch(patch);
            let path = visible(&file.path);
            let mut r = Rich::new(false);
            r.add("  ▸ ", theme.fg(theme.muted));
            r.add("✓ ", theme.fg(theme.success).add_modifier(Modifier::BOLD));
            r.add(&path, theme.fg(theme.text).add_modifier(Modifier::BOLD));
            r.add("   ", theme.fg(theme.muted));
            r.add(
                &format!("+{}", st.added),
                theme.fg(theme.diff_add_fg).add_modifier(Modifier::BOLD),
            );
            r.add("  ", theme.fg(theme.muted));
            r.add(
                &format!("−{}", st.removed),
                theme.fg(theme.diff_del_fg).add_modifier(Modifier::BOLD),
            );
            r.add(
                &format!("   {status_label} · 点击或 Ctrl+O 查看差异"),
                theme.fg(theme.muted),
            );
            feed.push_file_diff_card(
                r,
                Detail::file_with_diff(
                    path,
                    display_text(&file.after, true),
                    display_text(&file.before, true),
                    patch.clone(),
                    st.first_changed,
                    st.changed_lines,
                ),
            );
        }
        if let Some(hint) = receipt_hint
            && !hint.is_empty()
        {
            let mut r = Rich::new(false);
            r.add("    ┆ ", theme.fg(theme.border));
            r.add(hint, theme.fg(theme.muted));
            feed.push_rich(r);
        }
        feed.scroll = 0;
        Ok(())
    }
}

pub(super) struct Pending {
    proposal: Option<Proposal>,
    operation: String,
    input: String,
    token: String,
    pub(super) diff_snapshot: Option<DiffSnapshot>,
}

impl Pending {
    pub(super) fn changes_files(&self) -> bool {
        self.operation != "prune"
    }

    pub(super) fn is_edit_apply(&self) -> bool {
        self.proposal.is_some() || self.operation == "apply"
    }

    pub(super) fn status_label(&self) -> &'static str {
        if self.proposal.is_some() {
            return "已写入";
        }
        match self.operation.as_str() {
            "undo" => "已撤销",
            "redo" => "已重做",
            "recover" => "已恢复",
            "prune" => "已清理",
            _ => "已写入",
        }
    }

    pub(super) fn title(&self) -> &'static str {
        if self.proposal.is_some() {
            return " 模型提案 · 批准后写入文件 ";
        }
        match self.operation.as_str() {
            "undo" => " 撤销文件修改 ",
            "redo" => " 重做文件修改 ",
            "recover" => " 恢复中断操作 ",
            "prune" => " 永久删除事务日志 ",
            _ => " 写入本地文件 · Diff 审批 ",
        }
    }

    pub(super) fn commit_with_snapshot(
        mut self,
        root: &Path,
        home: &Path,
    ) -> Result<(String, Option<DiffSnapshot>)> {
        let snapshot = self.diff_snapshot.take();
        let receipt = self.commit(root, home)?;
        Ok((receipt, snapshot))
    }

    pub(super) fn commit(self, root: &Path, home: &Path) -> Result<String> {
        let result = match self.proposal {
            Some(plan) => plan.review(home, Some(&self.token))?,
            None => execute(
                root,
                home,
                &self.operation,
                Some(&self.input),
                Some(&self.token),
            )?,
        };
        if self.operation == "prune" {
            return Ok(format!(
                "清理 {} 条，保留 {} 条，释放 {} 字节",
                result["removed"], result["kept"], result["freedBytes"]
            ));
        }
        Ok(format!("{} 个文件 · {}", result["files"], entry(&result)?))
    }
}

fn entry(record: &Value) -> Result<String> {
    let state = record["state"].as_str().context("缺少事务状态")?;
    let action = match state {
        "Applied" => "undo",
        "Undone" => "redo",
        "Applying" | "Undoing" => "recover",
        _ => bail!("未知事务状态"),
    };
    let id = record["id"].as_str().context("缺少事务 ID")?;
    Ok(format!("{state}  /txn {action} {id}"))
}

fn visible(text: &str) -> String {
    display_text(text, false)
}

fn display_text(text: &str, source: bool) -> String {
    let mut result = String::new();
    for character in text.chars() {
        if source && character == '\n' {
            result.push(character);
        } else if source && character == '\t' {
            result.push_str("    ");
        } else if (!source && character == '\\')
            || character.is_control()
            || matches!(character, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        {
            result.extend(character.escape_debug());
        } else {
            result.push(character);
        }
    }
    result
}

/// Tokenizes a line into ASCII words, whitespace runs, or single punctuation/non-ASCII chars
/// for crisp inline diff highlighting without external dependencies.
fn tokenize_for_diff(text: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        let start = i;
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || b == b'_' {
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
        } else if b == b' ' {
            i += 1;
            while i < len && bytes[i] == b' ' {
                i += 1;
            }
        } else {
            let Some(ch) = text[i..].chars().next() else {
                break;
            };
            i += ch.len_utf8();
        }
        tokens.push(&text[start..i]);
    }
    tokens
}

pub(super) type DiffSegments<'a> = Vec<(&'a str, bool)>;

/// Computes inline highlighted segments `(text, emphasized)` for a paired `(old_line, new_line)`.
pub(super) fn inline_diff_pair<'a>(
    old_line: &'a str,
    new_line: &'a str,
) -> (DiffSegments<'a>, DiffSegments<'a>) {
    let a = tokenize_for_diff(old_line);
    let b = tokenize_for_diff(new_line);
    if a.is_empty() || b.is_empty() {
        return (
            if old_line.is_empty() {
                vec![]
            } else {
                vec![(old_line, true)]
            },
            if new_line.is_empty() {
                vec![]
            } else {
                vec![(new_line, true)]
            },
        );
    }

    // Fast common prefix / suffix trim
    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (a.len() - prefix)
        && suffix < (b.len() - prefix)
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];

    let mut old_flags = vec![false; a.len()];
    let mut new_flags = vec![false; b.len()];

    if a_mid.len() * b_mid.len() <= 4096 {
        let m = a_mid.len();
        let n = b_mid.len();
        let mut dp = vec![vec![0u16; n + 1]; m + 1];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i][j] = if a_mid[i] == b_mid[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let mut i = 0;
        let mut j = 0;
        while i < m || j < n {
            if i < m && j < n && a_mid[i] == b_mid[j] {
                i += 1;
                j += 1;
            } else if i < m && (j == n || dp[i + 1][j] >= dp[i][j + 1]) {
                old_flags[prefix + i] = true;
                i += 1;
            } else {
                new_flags[prefix + j] = true;
                j += 1;
            }
        }
    } else {
        for flag in &mut old_flags[prefix..a.len() - suffix] {
            *flag = true;
        }
        for flag in &mut new_flags[prefix..b.len() - suffix] {
            *flag = true;
        }
    }

    (
        merge_segments(&a, &old_flags),
        merge_segments(&b, &new_flags),
    )
}

fn merge_segments<'a>(tokens: &[&'a str], flags: &[bool]) -> Vec<(&'a str, bool)> {
    let mut out: Vec<(&'a str, bool)> = Vec::new();
    for (&tok, &emph) in tokens.iter().zip(flags) {
        if tok.is_empty() {
            continue;
        }
        out.push((tok, emph));
    }
    out
}

fn diff_unified(
    feed: &mut Feed,
    diffs: &[String],
    files: &[FilePreview],
    theme: &Theme,
) -> Result<()> {
    ensure!(files.len() == diffs.len(), "预览文件数量不一致");
    let mut count = 0;
    let mut bytes = 0;
    for (index, (patch, file)) in diffs.iter().zip(files).enumerate() {
        bytes += patch.len();
        ensure!(
            bytes <= 4 * 1024 * 1024,
            "Diff 超过 4 MiB，请拆分计划或用 txn 命令审阅"
        );
        let st = analyze_patch(patch);
        let path = visible(&file.path);
        if index > 0 {
            feed.push(theme.muted, "");
        }
        feed.card_styled(
            &format!(
                "{path}   +{}  −{}   ·   {}/{}   完整差异",
                st.added,
                st.removed,
                index + 1,
                diffs.len()
            ),
            theme.accent,
            Detail::file_with_diff(
                path,
                display_text(&file.after, true),
                display_text(&file.before, true),
                patch.clone(),
                st.first_changed,
                st.changed_lines,
            ),
        );
        if patch.is_empty() {
            feed.push(theme.muted, "  内容已一致");
            continue;
        }

        let patch_lines: Vec<&str> = patch.split_terminator('\n').skip(2).collect();
        let mut old_line = 0usize;
        let mut new_line = 0usize;
        let mut idx = 0usize;

        while idx < patch_lines.len() {
            let line = patch_lines[idx];
            count += 1;
            ensure!(
                count <= 100_000,
                "Diff 超过 10 万行，请拆分计划或用 txn 命令审阅"
            );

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
                    let mut r = Rich::new(false);
                    r.add(
                        &visible(line),
                        theme
                            .style(theme.diff_hunk_fg, theme.diff_hunk_bg)
                            .add_modifier(Modifier::BOLD),
                    );
                    feed.push_rich(r);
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
                    count += (del_end - del_start) + (add_end - add_start) - 1;
                    ensure!(
                        count <= 100_000,
                        "Diff 超过 10 万行，请拆分计划或用 txn 命令审阅"
                    );

                    let paired = dels.len().min(adds.len());
                    let mut del_inline: Vec<Option<Vec<(String, bool)>>> = vec![None; dels.len()];
                    let mut add_inline: Vec<Option<Vec<(String, bool)>>> = vec![None; adds.len()];
                    for p in 0..paired {
                        let old_vis = visible(&dels[p][1..]);
                        let new_vis = visible(&adds[p][1..]);
                        let (o_segs, n_segs) = inline_diff_pair(&old_vis, &new_vis);
                        del_inline[p] = Some(
                            o_segs
                                .into_iter()
                                .map(|(s, e)| (s.to_owned(), e))
                                .collect(),
                        );
                        add_inline[p] = Some(
                            n_segs
                                .into_iter()
                                .map(|(s, e)| (s.to_owned(), e))
                                .collect(),
                        );
                    }

                    let gutter_style = theme.fg(theme.muted);
                    let del_base = theme.style(theme.diff_del_fg, theme.diff_del_bg);
                    let del_emph = theme
                        .style(theme.diff_del_fg, theme.diff_del_emph_bg)
                        .add_modifier(Modifier::BOLD);
                    let add_base = theme.style(theme.diff_add_fg, theme.diff_add_bg);
                    let add_emph = theme
                        .style(theme.diff_add_fg, theme.diff_add_emph_bg)
                        .add_modifier(Modifier::BOLD);

                    for (i, dline) in dels.iter().enumerate() {
                        let mut r = Rich::new(false);
                        r.add(&format!("{old_line:>6}        │ "), gutter_style);
                        r.add("-", del_base.add_modifier(Modifier::BOLD));
                        if let Some(segs) = &del_inline[i] {
                            for (seg, emph) in segs {
                                r.add(seg, if *emph { del_emph } else { del_base });
                            }
                        } else {
                            r.add(&visible(&dline[1..]), del_base);
                        }
                        r.set_hanging("              │  ", gutter_style);
                        feed.push_rich(r);
                        old_line += 1;
                    }
                    for (i, aline) in adds.iter().enumerate() {
                        let mut r = Rich::new(false);
                        r.add(&format!("       {new_line:>6} │ "), gutter_style);
                        r.add("+", add_base.add_modifier(Modifier::BOLD));
                        if let Some(segs) = &add_inline[i] {
                            for (seg, emph) in segs {
                                r.add(seg, if *emph { add_emph } else { add_base });
                            }
                        } else {
                            r.add(&visible(&aline[1..]), add_base);
                        }
                        r.set_hanging("              │  ", gutter_style);
                        feed.push_rich(r);
                        new_line += 1;
                    }
                }
                Some(b'+') => {
                    let gutter_style = theme.fg(theme.muted);
                    let add_base = theme.style(theme.diff_add_fg, theme.diff_add_bg);
                    let mut r = Rich::new(false);
                    r.add(&format!("       {new_line:>6} │ "), gutter_style);
                    r.add("+", add_base.add_modifier(Modifier::BOLD));
                    r.add(&visible(&line[1..]), add_base);
                    r.set_hanging("              │  ", gutter_style);
                    feed.push_rich(r);
                    new_line += 1;
                    idx += 1;
                }
                Some(b' ') => {
                    let gutter_style = theme.fg(theme.muted);
                    let mut r = Rich::new(false);
                    r.add(&format!("{old_line:>6} {new_line:>6} │ "), gutter_style);
                    r.add(&visible(line), theme.fg(theme.text));
                    r.set_hanging("              │  ", gutter_style);
                    feed.push_rich(r);
                    old_line += 1;
                    new_line += 1;
                    idx += 1;
                }
                _ => {
                    feed.push(theme.muted, &visible(line));
                    idx += 1;
                }
            }
        }
    }
    Ok(())
}

fn diff_side_by_side(
    feed: &mut Feed,
    diffs: &[String],
    files: &[FilePreview],
    total_width: usize,
    theme: &Theme,
) -> Result<()> {
    ensure!(files.len() == diffs.len(), "预览文件数量不一致");
    let divider_w = 3usize; // " │ "
    let col_w = total_width.saturating_sub(divider_w) / 2;
    let gutter_w = 7usize; // " 1234│-"
    let code_w = col_w.saturating_sub(gutter_w).max(10);

    let gutter_style = theme.fg(theme.muted);
    let del_base = theme.style(theme.diff_del_fg, theme.diff_del_bg);
    let del_emph = theme
        .style(theme.diff_del_fg, theme.diff_del_emph_bg)
        .add_modifier(Modifier::BOLD);
    let add_base = theme.style(theme.diff_add_fg, theme.diff_add_bg);
    let add_emph = theme
        .style(theme.diff_add_fg, theme.diff_add_emph_bg)
        .add_modifier(Modifier::BOLD);
    let normal = theme.fg(theme.text);
    let border = theme.fg(theme.border);

    for (index, (patch, file)) in diffs.iter().zip(files).enumerate() {
        let st = analyze_patch(patch);
        let path = visible(&file.path);
        if index > 0 {
            feed.push(theme.muted, "");
        }
        feed.card_styled(
            &format!(
                "{path}   +{}  −{}   ·   并排 Diff   ·   {}/{}   完整差异",
                st.added,
                st.removed,
                index + 1,
                diffs.len()
            ),
            theme.accent,
            Detail::file_with_diff(
                path,
                display_text(&file.after, true),
                display_text(&file.before, true),
                patch.clone(),
                st.first_changed,
                st.changed_lines,
            ),
        );
        if patch.is_empty() {
            feed.push(theme.muted, "  内容已一致");
            continue;
        }

        let patch_lines: Vec<&str> = patch.split_terminator('\n').skip(2).collect();
        let mut old_line = 0usize;
        let mut new_line = 0usize;
        let mut idx = 0usize;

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
                    let mut r = Rich::new(false);
                    r.add(
                        &visible(line),
                        theme
                            .style(theme.diff_hunk_fg, theme.diff_hunk_bg)
                            .add_modifier(Modifier::BOLD),
                    );
                    feed.push_rich(r);
                    idx += 1;
                }
                Some(b'-') | Some(b'+') => {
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
                    let rows_n = dels.len().max(adds.len());

                    for p in 0..rows_n {
                        let mut r = Rich::new(false);
                        let (l_segs, r_segs) = match (dels.get(p), adds.get(p)) {
                            (Some(d), Some(a)) => {
                                let ov = visible(&d[1..]);
                                let nv = visible(&a[1..]);
                                let (os, ns) = inline_diff_pair(&ov, &nv);
                                (
                                    Some(os.into_iter().map(|(s, e)| (s.to_owned(), e)).collect::<Vec<_>>()),
                                    Some(ns.into_iter().map(|(s, e)| (s.to_owned(), e)).collect::<Vec<_>>()),
                                )
                            }
                            (Some(d), None) => (Some(vec![(visible(&d[1..]), false)]), None),
                            (None, Some(a)) => (None, Some(vec![(visible(&a[1..]), false)])),
                            (None, None) => (None, None),
                        };

                        if let Some(segs) = l_segs {
                            r.add(&format!("{old_line:>5}│"), gutter_style);
                            r.add("-", del_base.add_modifier(Modifier::BOLD));
                            push_fixed_segs(&mut r, &segs, code_w, del_base, del_emph);
                            old_line += 1;
                        } else {
                            r.add(&" ".repeat(gutter_w + code_w), gutter_style);
                        }

                        r.add(" │ ", border);

                        if let Some(segs) = r_segs {
                            r.add(&format!("{new_line:>5}│"), gutter_style);
                            r.add("+", add_base.add_modifier(Modifier::BOLD));
                            push_fixed_segs(&mut r, &segs, code_w, add_base, add_emph);
                            new_line += 1;
                        }
                        feed.push_rich(r);
                    }
                }
                Some(b' ') => {
                    let body = visible(&line[1..]);
                    let mut r = Rich::new(false);
                    r.add(&format!("{old_line:>5}│ "), gutter_style);
                    r.add(&fit_width(&body, code_w), normal);
                    r.add(" │ ", border);
                    r.add(&format!("{new_line:>5}│ "), gutter_style);
                    r.add(&fit_width(&body, code_w), normal);
                    feed.push_rich(r);
                    old_line += 1;
                    new_line += 1;
                    idx += 1;
                }
                _ => {
                    feed.push(theme.muted, &visible(line));
                    idx += 1;
                }
            }
        }
    }
    Ok(())
}

fn fit_width(text: &str, max_w: usize) -> String {
    let mut out = String::new();
    let mut w = 0usize;
    for ch in text.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if w + cw > max_w {
            break;
        }
        out.push(ch);
        w += cw;
    }
    if w < max_w {
        out.push_str(&" ".repeat(max_w - w));
    }
    out
}

fn push_fixed_segs(
    r: &mut Rich,
    segs: &[(String, bool)],
    max_w: usize,
    base: ratatui::style::Style,
    emph: ratatui::style::Style,
) {
    let mut used = 0usize;
    for (seg, is_emph) in segs {
        if used >= max_w {
            break;
        }
        let style = if *is_emph { emph } else { base };
        if used + seg.width() <= max_w {
            r.add(seg, style);
            used += seg.width();
        } else {
            let mut part = String::new();
            for ch in seg.chars() {
                let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if used + cw > max_w {
                    break;
                }
                part.push(ch);
                used += cw;
            }
            r.add(&part, style);
            break;
        }
    }
    if used < max_w {
        r.add(&" ".repeat(max_w - used), base);
    }
}

pub(super) fn preview(
    root: &Path,
    home: &Path,
    args: &str,
    feed: &mut Feed,
    theme: &Theme,
) -> Result<Option<Approval>> {
    let args = args.trim();
    if args.is_empty() || args == "help" {
        feed.notice("/txn", theme.accent, HELP, theme);
        return Ok(None);
    }
    if args == "list" {
        let result = execute(root, home, "list", None, None)?;
        let records = result["transactions"].as_array().context("缺少事务列表")?;
        let summary = format!(
            "{} / {} 条 · {} / {} 字节（含预留）",
            records.len(),
            result["maxEntries"],
            result["reservedBytes"],
            result["maxBytes"]
        );
        feed.notice("本地事务 · 最近更新在前", theme.accent, &summary, theme);
        for record in records {
            feed.push(theme.text, &format!("  {}", entry(record)?));
        }
        return Ok(None);
    }
    let (action, input) = args.split_once(' ').context(HELP)?;
    let input = input.trim();
    ensure!(
        matches!(action, "preview" | "undo" | "redo" | "recover" | "prune") && !input.is_empty(),
        "{HELP}"
    );
    let result = transaction::preview(root, home, action, input)?;
    Ok(Some(review(root, action, input, result, None, theme)?))
}

pub(super) fn model_preview(
    root: &Path,
    home: &Path,
    proposal: Proposal,
    theme: &Theme,
) -> Result<Approval> {
    let result = proposal.preview(home)?;
    review(root, "preview", "", result, Some(proposal), theme)
}

fn review(
    root: &Path,
    action: &str,
    input: &str,
    preview: Preview,
    proposal: Option<Proposal>,
    theme: &Theme,
) -> Result<Approval> {
    let result = preview.summary;
    let token = result["approval"].as_str().context("缺少审批摘要")?;
    ensure!(
        token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "审批摘要无效"
    );
    let root_label = format!("工作区 {}", visible(&root.to_string_lossy()));
    let banner = if proposal.is_some() {
        "模型提案 · 尚未写入 · 请核对所有文件和修改内容".to_owned()
    } else {
        format!("/txn {action} {}", visible(input))
    };
    let mut plan = Pending {
        proposal,
        operation: if action == "preview" { "apply" } else { action }.to_owned(),
        input: input.to_owned(),
        token: token.to_owned(),
        diff_snapshot: None,
    };
    let details = if action == "prune" {
        let mut details = Feed::default();
        details.push(theme.muted, &root_label);
        details.push(theme.warn, &banner);
        let records = result["remove"].as_array().context("缺少清理列表")?;
        details.push(
            theme.error,
            &format!(
                "将删除 {} 条日志，释放 {} 字节。文件不变，删除后无法通过这些记录撤销。",
                records.len(),
                result["freeBytes"]
            ),
        );
        for record in records {
            details.push(
                theme.error,
                &format!("- {} {}", record["id"], record["state"]),
            );
        }
        details
    } else {
        let raw_diffs = result["diffs"].as_array().context("缺少文件预览")?;
        let diffs: Vec<String> = raw_diffs
            .iter()
            .map(|v| v.as_str().map(str::to_owned).context("缺少 Diff"))
            .collect::<Result<_>>()?;
        let snapshot = DiffSnapshot {
            root_label,
            banner,
            diffs,
            files: preview.files,
        };
        let feed = snapshot.build_compact_feed(theme)?;
        plan.diff_snapshot = Some(snapshot);
        feed
    };
    Ok(Approval::new_transaction(details, plan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Args, Config, Store,
        tui::{Action, App, Chat, History},
    };
    use clap::Parser;
    use crossterm::event::{Event, KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::json;
    use std::fs;

    #[test]
    fn inline_diff_highlights_changed_tokens() {
        let (old_segs, new_segs) = inline_diff_pair(
            "let timeout = 3000;",
            "let timeout = 15000;",
        );
        assert!(old_segs.iter().any(|(t, e)| *t == "3000" && *e));
        assert!(old_segs.iter().any(|(t, e)| *t == "timeout" && !*e));
        assert!(new_segs.iter().any(|(t, e)| *t == "15000" && *e));
        assert!(new_segs.iter().any(|(t, e)| *t == "timeout" && !*e));
    }

    #[test]
    fn review_supports_arrow_and_mouse_option_approval_and_revalidates() -> Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path();
        let storage = tempfile::tempdir()?;
        let home = storage.path();
        let file = root.join("note");
        let path = root.join("edit plan.json");
        fs::write(&file, "before")?;
        let write_plan = |text: &str| {
            fs::write(
                &path,
                json!([{"path":"note", "old_str":"before", "new_str":text}]).to_string(),
            )
        };
        write_plan("after")?;
        let cfg: Config = serde_json::from_value(
            json!({"providers":[{"id":"mock", "type":"openai_responses"}]}),
        )?;
        let mut chat = Chat {
            args: Args::parse_from(["dimo-code"]),
            cfg: &cfg,
            provider: &cfg.providers[0],
            model: "mock",
            cwd: root,
            home,
            store: &Store::new(home, root.to_owned())?,
        };
        let mut history = History::default();
        let mut app = App::default();
        let mut terminal = Terminal::new(TestBackend::new(96, 20))?;

        let command = format!("/txn preview {}", path.display());

        // 1. Arrow right twice -> "✕ 拒绝" + Enter rejects without modifying disk
        assert!(!app.command(&command, &mut chat, &mut history)?);
        terminal.draw(|frame| app.draw(frame, &chat))?;
        app.input(Event::Key(KeyCode::Right.into()));
        app.input(Event::Key(KeyCode::Right.into()));
        let action = app.input(Event::Key(KeyCode::Enter.into()));
        assert!(app.approval.is_none());
        assert!(matches!(action, Action::None | Action::Redraw));
        assert_eq!(fs::read_to_string(&file)?, "before");

        // 2. Click directly on "✓ 批准本次" returns Commit, and stale file change is still rejected by dimo-core!
        assert!(!app.command(&command, &mut chat, &mut history)?);
        terminal.draw(|frame| app.draw(frame, &chat))?;
        let rect = app.approval.as_ref().unwrap().option_rects[0];
        let click = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x + 1,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        });
        let Action::Commit(stale) = app.input(click) else {
            panic!("expected commit from mouse click");
        };
        write_plan("changed")?;
        assert!(stale.commit(root, home).is_err());
        assert_eq!(fs::read_to_string(&file)?, "before");

        // 3. Approve via Enter immediately (no 6-digit hex code or forced scroll required)
        assert!(!app.command(&command, &mut chat, &mut history)?);
        terminal.draw(|frame| app.draw(frame, &chat))?;
        let Action::Commit(plan) = app.input(Event::Key(KeyCode::Enter.into())) else {
            panic!("expected commit from Enter");
        };
        plan.commit(root, home)?;
        assert_eq!(fs::read_to_string(&file)?, "changed");

        let list = execute(root, home, "list", None, None)?;
        let id = list["transactions"][0]["id"].as_str().unwrap();
        for (action_name, expected) in [
            ("undo", "before"),
            ("redo", "changed"),
            ("prune 0", "changed"),
        ] {
            let cmd = if action_name == "prune 0" {
                "/txn prune 0".to_owned()
            } else {
                format!("/txn {action_name} {id}")
            };
            assert!(!app.command(&cmd, &mut chat, &mut history)?);
            terminal.draw(|frame| app.draw(frame, &chat))?;
            let Action::Commit(plan) = app.input(Event::Key(KeyCode::Enter.into())) else {
                panic!("expected commit for {action_name}");
            };
            plan.commit(root, home)?;
            assert_eq!(fs::read_to_string(&file)?, expected);
        }
        assert_eq!(
            execute(root, home, "list", None, None)?["transactions"],
            json!([])
        );
        Ok(())
    }

    #[test]
    fn diff_escapes_controls_and_literal_escape_sequences_distinctly() {
        assert_eq!(
            visible("中\t\r\u{1b}\u{202e}\\t"),
            r"中\t\r\u{1b}\u{202e}\\t"
        );
    }
}
