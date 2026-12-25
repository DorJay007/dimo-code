use crate::tools::hash;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;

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
    let (number, expected) = label.split_once('#').context("需要 行号#哈希")?;
    let index = number
        .parse::<usize>()?
        .checked_sub(1)
        .context("行号从 1 开始")?;
    let line = lines.get(index).context("锚点超出文件范围")?;
    ensure!(hash(line) == expected, "第 {} 行锚点已失效", index + 1);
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
            ensure!(count > 0, "未找到原文");
            ensure!(count == 1 || self.replace_all == Some(true), "原文不唯一");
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
            ensure!(end >= start, "锚点范围倒置");
            ranges.push((start, end, edit));
        }
        ranges.sort_by_key(|range| range.0);
        ensure!(
            ranges.windows(2).all(|pair| pair[0].1 < pair[1].0),
            "锚点范围重叠"
        );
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
