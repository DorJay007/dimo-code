use crate::tools::hash;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::fmt;

#[derive(Debug)]
pub(super) struct EditError {
    pub reason: String,
    pub kind: &'static str,
    pub closest_line: Option<usize>,
    pub match_count: Option<usize>,
    pub match_lines: Option<Vec<usize>>,
    pub snippet: Option<String>,
    pub suggestion: Option<&'static str>,
}

impl EditError {
    fn simple(kind: &'static str, reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            kind,
            closest_line: None,
            match_count: None,
            match_lines: None,
            snippet: None,
            suggestion: None,
        }
    }
}

impl fmt::Display for EditError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for EditError {}

pub(super) fn format_anchor_snippet(
    lines: &[&str],
    center_zero_based: usize,
    radius: usize,
) -> Option<String> {
    if lines.is_empty() {
        return None;
    }
    let clamped = center_zero_based.min(lines.len() - 1);
    let start = clamped.saturating_sub(radius);
    let end = (clamped + radius).min(lines.len() - 1);
    let mut out = String::new();
    for (idx, line) in lines[start..=end].iter().enumerate() {
        let line_no = start + idx + 1;
        let clipped = if line.len() > 140 {
            format!("{}…", &line[..line.floor_char_boundary(140)])
        } else {
            (*line).to_owned()
        };
        let row = format!("{line_no}#{}| {clipped}\n", hash(line));
        if out.len() + row.len() > 640 {
            break;
        }
        out.push_str(&row);
    }
    if out.ends_with('\n') {
        out.pop();
    }
    (!out.is_empty()).then_some(out)
}

fn normalize_ws(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn find_whitespace_match(lines: &[&str], old: &str) -> Option<usize> {
    let old_lines: Vec<String> = old
        .replace("\r\n", "\n")
        .lines()
        .map(normalize_ws)
        .collect();
    if old_lines.is_empty() || old_lines.iter().all(|l| l.is_empty()) || old_lines.len() > lines.len()
    {
        return None;
    }
    let norm_src: Vec<String> = lines.iter().map(|line| normalize_ws(line)).collect();
    for start in 0..=norm_src.len() - old_lines.len() {
        if norm_src[start..start + old_lines.len()] == old_lines[..] {
            return Some(start);
        }
    }
    None
}

fn token_set(line: &str) -> Vec<String> {
    let mut tokens: Vec<String> = line
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .filter(|tok| !tok.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens
}

fn line_similarity(a: &str, b: &str) -> f64 {
    let na = normalize_ws(a);
    let nb = normalize_ws(b);
    if na.is_empty() || nb.is_empty() {
        return 0.0;
    }
    if na == nb {
        return 1.0;
    }
    if na.contains(&nb) || nb.contains(&na) {
        let min_len = na.len().min(nb.len()) as f64;
        let max_len = na.len().max(nb.len()) as f64;
        return 0.5 + 0.45 * (min_len / max_len);
    }
    let ta = token_set(&na);
    let tb = token_set(&nb);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let overlap = ta.iter().filter(|tok| tb.binary_search(tok).is_ok()).count();
    let union = ta.len() + tb.len() - overlap;
    if union == 0 {
        0.0
    } else {
        overlap as f64 / union as f64
    }
}

fn find_closest_line(lines: &[&str], old: &str) -> Option<usize> {
    let normalized = old.replace("\r\n", "\n");
    let probe = normalized
        .lines()
        .map(str::trim)
        .filter(|line| line.len() >= 3)
        .take(4)
        .max_by_key(|line| line.len())?;
    let mut best_idx = None;
    let mut best_score = 0.0f64;
    for (idx, line) in lines.iter().enumerate() {
        let score = line_similarity(probe, line);
        if score > best_score {
            best_score = score;
            best_idx = Some(idx);
        }
    }
    (best_score >= 0.35).then_some(best_idx?)
}

fn find_match_lines(source: &str, old: &str, limit: usize) -> Vec<usize> {
    source
        .match_indices(old)
        .take(limit)
        .map(|(offset, _)| source[..offset].bytes().filter(|&b| b == b'\n').count() + 1)
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    pub path: String,
    old_str: Option<String>,
    new_str: Option<String>,
    replace_all: Option<bool>,
    edits: Option<Vec<AnchorEdit>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    InsertBefore,
    InsertAfter,
    Replace,
    Delete,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AnchorEdit {
    op: Operation,
    start_anchor: String,
    end_anchor: Option<String>,
    content: Option<String>,
}

fn anchor(lines: &[&str], label: &str) -> Result<usize> {
    let (number, expected) = label
        .split_once('#')
        .ok_or_else(|| EditError::simple("invalid_anchor", "需要 行号#哈希"))?;
    let index = number
        .parse::<usize>()
        .map_err(|_| EditError::simple("invalid_anchor", "需要 行号#哈希"))?
        .checked_sub(1)
        .ok_or_else(|| EditError::simple("anchor_out_of_range", "行号从 1 开始"))?;
    let Some(line) = lines.get(index) else {
        let mut err = EditError::simple("anchor_out_of_range", "锚点超出文件范围");
        err.closest_line = Some(lines.len());
        err.snippet = if lines.is_empty() {
            None
        } else {
            format_anchor_snippet(lines, lines.len() - 1, 1)
        };
        err.suggestion = Some(
            "文件未写入。锚点行号超出总行数，请先 read_file（或 read）或使用 snippet 中的有效行号#哈希。",
        );
        return Err(err.into());
    };
    if hash(line) != expected {
        let mut err = EditError::simple("stale_anchor", format!("第 {} 行锚点已失效", index + 1));
        err.closest_line = Some(index + 1);
        err.snippet = format_anchor_snippet(lines, index, 2);
        err.suggestion = Some(
            "文件未写入。请先 read_file（或 read）核对变更，或直接使用上方 snippet 中最新的 行号#哈希 提交最小差量编辑。",
        );
        return Err(err.into());
    }
    Ok(index)
}

impl Edit {
    pub(super) fn is_anchored(&self) -> bool {
        self.edits.is_some()
            && self.old_str.is_none()
            && self.new_str.is_none()
            && self.replace_all.is_none()
    }
    pub(super) fn is_exact(&self) -> bool {
        self.old_str.is_some()
            && self.new_str.is_some()
            && self.replace_all.is_none()
            && self.edits.is_none()
    }

    pub fn apply(&self, source: &str) -> Result<String> {
        let Some(edits) = &self.edits else {
            let old = self
                .old_str
                .as_deref()
                .filter(|value| !value.is_empty())
                .context("需要非空 old_str")?;
            let new = self.new_str.as_deref().context("需要 new_str")?;
            let count = source.matches(old).count();
            if count == 0 {
                let lines: Vec<&str> = source.lines().collect();
                if let Some(ws_idx) = find_whitespace_match(&lines, old) {
                    let mut err = EditError::simple("whitespace_mismatch", "未找到原文");
                    err.closest_line = Some(ws_idx + 1);
                    err.snippet = format_anchor_snippet(&lines, ws_idx, 2);
                    err.suggestion = Some(
                        "文件未写入。检测到空白/缩进或换行差异（whitespace_mismatch），请先 read_file（或 read）或直接用上方 snippet 的精确缩进/行锚点提交最小差量编辑。",
                    );
                    return Err(err.into());
                }
                let mut err = EditError::simple("not_found", "未找到原文");
                if let Some(closest) = find_closest_line(&lines, old) {
                    err.closest_line = Some(closest + 1);
                    err.snippet = format_anchor_snippet(&lines, closest, 2);
                }
                err.suggestion = Some(
                    "文件未写入。请先 read_file（或 read）核对目标行（或使用上方 closest_line/snippet 行锚点），再提交最小差量编辑。",
                );
                return Err(err.into());
            }
            if count > 1 && self.replace_all != Some(true) {
                let match_lines = find_match_lines(source, old, 6);
                let lines: Vec<&str> = source.lines().collect();
                let mut err = EditError::simple("ambiguous_match", "原文不唯一");
                err.match_count = Some(count);
                err.closest_line = match_lines.first().copied();
                if let Some(&first_line) = match_lines.first() {
                    err.snippet = format_anchor_snippet(&lines, first_line.saturating_sub(1), 1);
                }
                err.match_lines = Some(match_lines);
                err.suggestion = Some(
                    "文件未写入。原文出现多处匹配，请先 read_file（或 read）并补充 1–2 行上下文使 old_str 唯一，或改用 match_lines 对应的 行号#哈希 锚点编辑。",
                );
                return Err(err.into());
            }
            let size =
                (source.len() - old.len() * count).saturating_add(new.len().saturating_mul(count));
            ensure!(size <= super::LIMIT, "替换结果超过文件限制");
            return Ok(source.replace(old, new));
        };
        ensure!(
            self.old_str.is_none() && self.new_str.is_none() && self.replace_all.is_none(),
            "不能混用编辑模式"
        );
        ensure!((1..=256).contains(&edits.len()), "锚点操作数量须为 1–256");
        let eol = if source.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        ensure!(
            !source.replace(eol, "").contains(['\r', '\n']),
            "混合换行请使用精确替换"
        );
        let lines: Vec<_> = source.lines().collect();
        let mut ranges = Vec::new();
        for edit in edits {
            let start = anchor(&lines, &edit.start_anchor)?;
            let end = edit
                .end_anchor
                .as_deref()
                .map(|label| anchor(&lines, label))
                .transpose()?
                .unwrap_or(start);
            if end < start {
                let mut err = EditError::simple("anchor_inverted", "锚点范围倒置");
                err.closest_line = Some(start + 1);
                err.snippet = format_anchor_snippet(&lines, start, 1);
                return Err(err.into());
            }
            ranges.push((start, end, edit));
        }
        ranges.sort_by_key(|range| range.0);
        if let Some(pair) = ranges.windows(2).find(|pair| pair[0].1 >= pair[1].0) {
            let mut err = EditError::simple("anchor_overlap", "锚点范围重叠");
            err.closest_line = Some(pair[1].0 + 1);
            err.snippet = format_anchor_snippet(&lines, pair[1].0, 1);
            return Err(err.into());
        }
        let mut result = Vec::new();
        let mut cursor = 0;
        for (start, end, edit) in ranges {
            let (left, right) = match edit.op {
                Operation::InsertBefore => (start, start),
                Operation::InsertAfter => (end + 1, end + 1),
                Operation::Replace | Operation::Delete => (start, end + 1),
            };
            result.extend_from_slice(&lines[cursor..left]);
            if matches!(edit.op, Operation::Delete) {
                ensure!(edit.content.is_none(), "删除操作不接受 content");
            } else {
                let content = edit.content.as_deref().context("缺少 content")?;
                ensure!(
                    !content.replace("\r\n", "").contains('\r'),
                    "不支持单独的 CR"
                );
                result.extend(
                    content
                        .split('\n')
                        .map(|line| line.strip_suffix('\r').unwrap_or(line)),
                );
            }
            cursor = right;
        }
        result.extend_from_slice(&lines[cursor..]);
        let mut output = result.join(eol);
        if !result.is_empty() && source.ends_with('\n') {
            output.push_str(eol);
        }
        Ok(output)
    }
}
