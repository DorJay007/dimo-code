use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value};
use std::ops::Range;

#[derive(Clone, Copy, Default)]
pub struct ContextStats {
    pub stale: usize,
    pub duplicates: usize,
    pub memory_rows: usize,
    pub semantic: bool,
    pub(super) original: usize,
    pub used: usize,
    pub limit: usize,
    pub compacted: bool,
    pub input_tokens_limit: usize,
    pub retried: bool,
    pub(super) pinned: usize,
    pub(super) required: usize,
}

#[derive(Clone, Copy, Default)]
pub struct InputBudget {
    pub(super) scope: Option<[u8; 32]>,
    pub(super) retrying: bool,
    bytes_per_thousand: Option<usize>,
    ceiling: Option<usize>,
}

impl InputBudget {
    pub(super) fn calibration(self) -> Self {
        Self {
            ceiling: None,
            retrying: false,
            ..self
        }
    }
    pub(super) fn for_attempt(self, retrying: bool) -> Self {
        Self { retrying, ..self }
    }

    pub(super) fn limit(self, tokens: usize) -> usize {
        let density = self.bytes_per_thousand.unwrap_or(3000);
        (tokens.saturating_mul(density) / 1000).min(self.ceiling.unwrap_or(usize::MAX))
    }

    pub(super) fn observe(&mut self, bytes: usize, tokens: u64) {
        if bytes < 2048 || tokens < 256 {
            return;
        }
        let measured = bytes.saturating_mul(1000) / usize::try_from(tokens).unwrap_or(usize::MAX);
        let prior = self.bytes_per_thousand.unwrap_or(3000);
        self.bytes_per_thousand = Some(measured.clamp(1000, 4000).min(prior + 250));
    }

    pub(super) fn shrink(&mut self, stats: ContextStats) -> bool {
        let smaller = (stats.used / 3 * 2).max(stats.required);
        if smaller >= stats.used || stats.used == 0 {
            return false;
        }
        self.ceiling = Some(smaller);
        true
    }
}

pub(super) fn input_tokens(window: usize, body: &Map<String, Value>) -> usize {
    let explicit = ["max_output_tokens", "max_completion_tokens", "max_tokens"]
        .iter()
        .filter_map(|key| body.get(*key))
        .chain(
            body.get("generationConfig")
                .and_then(|config| config.get("maxOutputTokens")),
        )
        .filter_map(Value::as_u64)
        .max()
        .unwrap_or(0) as usize;
    let reserve = explicit.max((window / 5).min(16_384));
    window.saturating_sub(reserve).saturating_mul(15) / 16
}

#[derive(Default)]
pub(super) struct Layout {
    pub users: Vec<usize>,
    pub batches: Vec<Range<usize>>,
}

fn excerpt(text: &str, terms: &[&str]) -> String {
    if text.len() <= 512 {
        return text.to_owned();
    }
    let head = text.floor_char_boundary(144);
    let tail = text.ceil_char_boundary(text.len() - 96);
    let middle = &text[head..tail];
    let focus = terms
        .iter()
        .find_map(|term| middle.find(term))
        .map(|offset| {
            let start = middle.floor_char_boundary(offset.saturating_sub(72));
            let end = middle.floor_char_boundary((offset + 120).min(middle.len()));
            format!("\n{}\n…", &middle[start..end])
        })
        .unwrap_or_default();
    format!(
        "{}\n[… context shortened …]{focus}\n{}",
        &text[..head],
        &text[tail..]
    )
}

fn tool_excerpt(text: &str, terms: &[&str]) -> String {
    if text.starts_with('{')
        && let Ok(mut data) = serde_json::from_str::<Value>(text)
    {
        if let Some(results) = data["results"].as_array()
            && results
                .iter()
                .all(|hit| hit["path"].is_string() && hit["snippet"].is_string())
        {
            let mut ranked: Vec<_> = results.iter().collect();
            ranked.sort_by_cached_key(|hit| {
                let matches = terms
                    .iter()
                    .filter(|term| {
                        ["path", "symbol", "snippet"].iter().any(|field| {
                            hit[*field]
                                .as_str()
                                .is_some_and(|value| value.contains(**term))
                        })
                    })
                    .count();
                std::cmp::Reverse(matches)
            });
            let hits: Vec<_> = ranked.into_iter().take(8).enumerate().map(|(index, hit)| {
                let mut item = serde_json::json!({"path":hit["path"],"offset":hit["offset"],"start":hit["start"],"end":hit["end"],"symbol":hit["symbol"],"queryIndex":hit["queryIndex"]});
                if index < 2 {
                    item["snippet"] = Value::String(excerpt(hit["snippet"].as_str().unwrap_or_default(), terms));
                }
                item
            }).collect();
            return serde_json::json!({"compacted":true,"total":results.len(),"results":hits})
                .to_string();
        }
        if let Some(source) = data["text"].as_str()
            && data.get("next_offset").is_some()
        {
            data["text"] = Value::String(excerpt(source, terms));
            data["compacted"] = Value::Bool(true);
            return data.to_string();
        }
        if data["files"].is_array() && data.get("next_offset").is_some() {
            return serde_json::json!({"compacted":true,"next_offset":data["next_offset"],"excerpt":excerpt(&data["files"].to_string(),terms)}).to_string();
        }
        return serde_json::json!({"compacted":true,"excerpt":excerpt(text,terms)}).to_string();
    }
    excerpt(text, terms)
}

impl Layout {
    pub fn pack(
        mut self,
        mut body: Map<String, Value>,
        key: &str,
        limit: usize,
    ) -> Result<(Vec<u8>, ContextStats)> {
        let mut rows = body
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .map(std::mem::take)
            .context("请求缺少消息列表")?;
        let mut size = serde_json::to_vec(&body)?.len();
        let current = self.users.pop().unwrap_or(0);
        let fixed = self.users.first().copied().unwrap_or(current);
        let mut pinned = size;
        let mut sizes = Vec::with_capacity(rows.len());
        for (index, row) in rows.iter().enumerate() {
            let bytes = serde_json::to_vec(row)?.len() + 1;
            sizes.push(bytes);
            size += bytes;
            if index < fixed
                || (index >= current
                    && row["role"] == "user"
                    && row["content"][0]["type"] != "tool_result"
                    && row["parts"][0]["functionResponse"].is_null())
            {
                pinned += bytes;
            }
        }
        size = size.saturating_sub(usize::from(!rows.is_empty()));
        let mut required = pinned;
        if let Some(batch) = self.batches.last().filter(|batch| batch.start >= current) {
            required += sizes[batch.clone()].iter().sum::<usize>();
        }
        required = required.saturating_sub(usize::from(!rows.is_empty()));
        let compacted = size > limit;
        let original = size;
        if compacted {
            let prompt = rows[current..]
                .iter()
                .rev()
                .find(|row| row["role"] == "user")
                .and_then(|row| {
                    row["content"]
                        .as_str()
                        .or_else(|| {
                            row["content"].as_array().and_then(|parts| {
                                parts.iter().find_map(|p| p["text"].as_str())
                            })
                        })
                        .or_else(|| row["parts"][0]["text"].as_str())
                })
                .unwrap_or_default()
                .to_owned();
            let mut terms: Vec<_> = prompt
                .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                .filter(|term| (4..=96).contains(&term.len()))
                .take(24)
                .collect();
            terms.sort_by_key(|term| std::cmp::Reverse(term.len()));
            let target = limit - limit / 8;
            if self
                .batches
                .last()
                .is_some_and(|batch| batch.start >= current)
            {
                self.batches.pop();
            }
            for batch in &self.batches {
                if size <= target {
                    break;
                }
                for index in batch.clone() {
                    let row = &mut rows[index];
                    let field = if row["role"] == "tool" {
                        "content"
                    } else {
                        "output"
                    };
                    if let Some(text) = row[field].as_str().filter(|text| text.len() > 640) {
                        let replacement = tool_excerpt(text, &terms);
                        if replacement.len() >= text.len() {
                            continue;
                        }
                        row[field] = Value::String(replacement);
                        let new_size = serde_json::to_vec(row)?.len() + 1;
                        size = size - sizes[index] + new_size;
                        sizes[index] = new_size;
                    }
                }
            }
            for index in fixed..current {
                if size <= target {
                    break;
                }
                let row = &mut rows[index];
                if !matches!(row["role"].as_str(), Some("user" | "assistant" | "model")) {
                    continue;
                }
                let field = if key == "contents" {
                    let Some(field) = row.pointer_mut("/parts/0/text") else {
                        continue;
                    };
                    field
                } else {
                    &mut row["content"]
                };
                if let Some(text) = field.as_str().filter(|text| text.len() > 1024) {
                    *field = Value::String(excerpt(text, &terms));
                    let new_size = serde_json::to_vec(row)?.len() + 1;
                    size = size - sizes[index] + new_size;
                    sizes[index] = new_size;
                }
            }
            let mut remove = |range: Range<usize>, mut size: usize| {
                for index in range {
                    rows[index] = Value::Null;
                    size -= std::mem::take(&mut sizes[index]);
                }
                size
            };
            if size > limit {
                self.users.push(current);
                for pair in self.users.windows(2) {
                    size = remove(pair[0]..pair[1], size);
                    if size <= target {
                        break;
                    }
                }
            }
            if size > limit {
                for batch in self
                    .batches
                    .into_iter()
                    .filter(|batch| batch.start >= current)
                {
                    size = remove(batch, size);
                    if size <= target {
                        break;
                    }
                }
            }
            rows.retain(|row| !row.is_null());
        }
        ensure!(
            size <= limit,
            "请求超出上下文预算：当前问题、工具定义和最新结果需要 {size} 字节，上限 {limit}。请缩短本次输入或配置实际 --context-window"
        );
        body.insert(key.to_owned(), Value::Array(rows));
        let payload = serde_json::to_vec(&body)?;
        debug_assert_eq!(size, payload.len());
        Ok((
            payload,
            ContextStats {
                used: size,
                limit,
                compacted,
                original,
                pinned,
                required,
                ..Default::default()
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn calibrated_density_is_per_model_and_shrink_is_session_local() -> Result<()> {
        use crate::{
            config::Provider,
            runtime::{TextProvider, Turn},
            tools::{Mode, Policy},
        };
        let provider: Provider =
            serde_json::from_value(json!({"id":"mock","type":"openai_responses"}))?;
        let root = tempfile::tempdir()?;
        let policy = Policy::capture(Mode::Ask, root.path(), &[])?;
        let mut turn = Turn {
            policy: &policy,
            messages: &[],
            model: "first",
            thinking: "off",
            system: "",
            context_window: 128000,
            timeout: std::time::Duration::from_secs(5),
            max_turns: 1,
            budget: InputBudget::default(),
        };
        let mut budget = provider.calibrated_budget(&turn);
        budget.observe(4000, 2000);
        assert!(budget.shrink(ContextStats {
            used: 1500,
            ..Default::default()
        }));
        provider.remember_budget(&turn, budget);
        turn.budget = budget;
        assert_eq!(provider.calibrated_budget(&turn).limit(1000), 1000);
        turn.model = "second";
        assert_eq!(provider.calibrated_budget(&turn).limit(1000), 3000);
        turn.budget = InputBudget::default();
        turn.model = "first";
        assert_eq!(provider.calibrated_budget(&turn).limit(1000), 2000);
        Ok(())
    }

    #[test]
    fn budget_reserves_output_and_learns_from_reported_usage() {
        let mut budget = InputBudget::default();
        assert_eq!(input_tokens(5000, &Map::new()), 3750);
        assert!(input_tokens(1_000_000, &Map::new()) > 900_000);
        for defaults in [
            json!({"max_tokens":32000}),
            json!({"max_completion_tokens":32000}),
            json!({"max_output_tokens":32000}),
            json!({"generationConfig":{"maxOutputTokens":32000}}),
        ] {
            assert_eq!(input_tokens(128000, defaults.as_object().unwrap()), 90000);
        }
        budget.observe(12000, 6000);
        assert_eq!(budget.limit(10000), 20000);
        budget.observe(12000, 0);
        assert_eq!(budget.limit(10000), 20000);
        assert!(budget.shrink(ContextStats {
            used: 18000,
            required: 13000,
            ..Default::default()
        }));
        assert_eq!(budget.limit(10000), 13000);
    }

    #[test]
    fn compact_search_prioritizes_relevant_locations() -> Result<()> {
        let hits: Vec<_> = (0..12)
            .map(|index| {
                json!({
                    "path":format!("src/{index}.rs"),"start":index,"end":index+10,
                    "symbol":if index==11 {"parseInput"} else {"other"},
                    "snippet":"代码".repeat(300), "queryIndex":index%2
                })
            })
            .collect();
        let raw = json!({"semantic":true,"results":hits}).to_string();
        let compact = tool_excerpt(&raw, &["parseInput"]);
        assert!(compact.len() < raw.len() / 4);
        let data: Value = serde_json::from_str(&compact)?;
        let first = &data["results"][0];
        assert_eq!(first["path"], "src/11.rs");
        assert_eq!(first["start"], 11);
        assert_eq!(first["end"], 21);
        assert_eq!(first["queryIndex"], 1);
        assert_eq!(data["total"], 12);
        Ok(())
    }

    #[test]
    fn keeps_relevant_lines_and_pagination_in_old_results() -> Result<()> {
        let source = format!(
            "{}\nfn parseInput() {{}}\n{}",
            "中文🌱".repeat(100),
            "尾部".repeat(120)
        );
        let listing = json!({"files":[source],"next_offset":1});
        let compact: Value = serde_json::from_str(&tool_excerpt(&listing.to_string(), &[]))?;
        assert_eq!(compact["next_offset"], 1);
        let page =
            json!({"text":source,"offset":3,"requested_offset":4,"next_offset":source.len()+3});
        let compact: Value =
            serde_json::from_str(&tool_excerpt(&page.to_string(), &["parseInput"]))?;
        assert_eq!(compact["offset"], 3);
        assert_eq!(compact["requested_offset"], 4);
        assert_eq!(compact["next_offset"], source.len() + 3);
        assert_eq!(compact["compacted"], true);
        assert!(
            compact["text"]
                .as_str()
                .unwrap()
                .contains("fn parseInput()")
        );
        assert!(compact.to_string().len() < page.to_string().len());
        Ok(())
    }

    #[test]
    fn evicts_whole_batches_before_the_latest_parallel_calls() -> Result<()> {
        let rows = vec![
            json!({"role":"user","content":"当前问题"}),
            json!({"type":"function_call","call_id":"old","arguments":"a".repeat(2000)}),
            json!({"type":"function_call_output","call_id":"old","output":"old"}),
            json!({"type":"function_call","call_id":"one"}),
            json!({"type":"function_call","call_id":"two"}),
            json!({"type":"function_call_output","call_id":"one","output":"好".repeat(300)}),
            json!({"type":"function_call_output","call_id":"two","output":"last"}),
        ];
        let body = Map::from_iter([("input".into(), json!(rows))]);
        let layout = Layout {
            users: vec![0],
            batches: vec![1..3, 3..7],
        };
        let (payload, stats) = layout.pack(body, "input", 1500)?;
        assert!(stats.compacted && stats.used == payload.len() && stats.used <= stats.limit);
        let data: Value = serde_json::from_slice(&payload)?;
        let kept = data["input"].as_array().unwrap();
        assert_eq!(kept[0], rows[0]);
        assert_eq!(kept[1..], rows[3..]);
        Ok(())
    }

    #[test]
    fn keeps_current_prompt_and_references_when_old_turns_no_longer_fit() -> Result<()> {
        for key in ["input", "messages", "contents"] {
            let message = |role: &str, text: &str| {
                if key == "contents" {
                    json!({"role":role,"parts":[{"text":text}]})
                } else {
                    json!({"role":role,"content":text})
                }
            };
            let rows = vec![
                message("user", "旧问题"),
                message("assistant", &"旧回复".repeat(1200)),
                message("user", "项目参考"),
                message("user", "当前问题"),
            ];
            let body =
                Map::from_iter([(key.into(), json!(rows)), ("system".into(), json!("rules"))]);
            let layout = Layout {
                users: vec![0, 2],
                batches: vec![],
            };
            let (payload, stats) = layout.pack(body, key, 220)?;
            let data: Value = serde_json::from_slice(&payload)?;
            assert!(stats.compacted);
            assert_eq!(data["system"], "rules");
            assert_eq!(data[key], json!(rows[2..]));
        }
        Ok(())
    }
}
