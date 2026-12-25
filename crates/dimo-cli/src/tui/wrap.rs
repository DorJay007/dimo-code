use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Wraps `text` into byte ranges `(start, end)` per visual line.
/// When `word_wrap` is true, prefers breaking at ASCII whitespace or `-`/`/`
/// boundaries so English words are not split mid-word unless longer than line width.
pub(super) fn wrap_ranges(
    text: &str,
    first_width: usize,
    cont_width: usize,
    word_wrap: bool,
) -> Vec<(usize, usize)> {
    let first_width = first_width.max(1);
    let cont_width = cont_width.max(1);
    let mut out = Vec::new();
    if text.is_empty() {
        out.push((0, 0));
        return out;
    }

    let mut line_start = 0usize;
    let mut line_col = 0usize;
    let mut current_limit = first_width;
    // Candidate break point: (end_of_line_before_break, start_of_next_line, col_at_break)
    let mut last_break: Option<(usize, usize, usize)> = None;

    for (idx, cluster) in text.grapheme_indices(true) {
        let next_idx = idx + cluster.len();
        if cluster == "\n" {
            out.push((line_start, idx));
            line_start = next_idx;
            line_col = 0;
            current_limit = cont_width;
            last_break = None;
            continue;
        }

        let w = cluster.width();
        if line_col > 0 && line_col + w > current_limit {
            if word_wrap && let Some((break_end, next_start, _)) = last_break {
                if break_end > line_start {
                    out.push((line_start, break_end));
                    line_start = next_start;
                    current_limit = cont_width;
                    // Recompute column width from new `line_start` up to `idx`.
                    line_col = text[line_start..idx].width();
                    last_break = None;
                    if line_col > 0 && line_col + w > current_limit {
                        out.push((line_start, idx));
                        line_start = idx;
                        line_col = 0;
                    }
                } else {
                    out.push((line_start, idx));
                    line_start = idx;
                    line_col = 0;
                    current_limit = cont_width;
                    last_break = None;
                }
            } else {
                out.push((line_start, idx));
                line_start = idx;
                line_col = 0;
                current_limit = cont_width;
                last_break = None;
            }
        }

        line_col += w;
        if word_wrap {
            if cluster == " " {
                // Break without keeping trailing space at start of next line.
                last_break = Some((idx, next_idx, line_col));
            } else if matches!(cluster, "-" | "/" | "，" | "。" | "、" | "；" | "：" | "）" | ")") {
                last_break = Some((next_idx, next_idx, line_col));
            }
        }
    }

    out.push((line_start, text.len()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_wrap_keeps_english_words_intact_and_handles_cjk() {
        let text = "hello world implementation test";
        let lines: Vec<&str> = wrap_ranges(text, 12, 12, true)
            .into_iter()
            .map(|(s, e)| &text[s..e])
            .collect();
        assert_eq!(lines, vec!["hello world", "implementati", "on test"]);

        let cjk = "中文排版自动换行测试";
        let cjk_lines: Vec<&str> = wrap_ranges(cjk, 8, 8, true)
            .into_iter()
            .map(|(s, e)| &cjk[s..e])
            .collect();
        assert_eq!(cjk_lines, vec!["中文排版", "自动换行", "测试"]);
    }

    #[test]
    fn hanging_width_applies_to_continuation_lines() {
        let text = "alpha beta gamma delta";
        let lines: Vec<&str> = wrap_ranges(text, 12, 8, true)
            .into_iter()
            .map(|(s, e)| &text[s..e])
            .collect();
        assert_eq!(lines, vec!["alpha beta", "gamma", "delta"]);
    }
}
