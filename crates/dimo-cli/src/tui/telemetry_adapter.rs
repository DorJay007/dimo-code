use super::{
    clean,
    details::Detail,
    markdown::Rich,
    theme::Theme,
    view::{Feed, format_compact},
};
use dimo_core::{
    config::{Config, Provider},
    runtime::{ContextStats, Usage},
};
use ratatui::style::Modifier;
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;

/// Auxiliary / secondary small model descriptor (adapter for future Codex `Config` dual-model fields).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AuxModelInfo {
    pub provider: Option<String>,
    pub model: String,
    pub role: &'static str,
}

impl AuxModelInfo {
    /// Resolves auxiliary model directly from `dimo-core` typed `Provider`/`Config` fields
    /// (Provider takes precedence over Config root), falling back to environment variables.
    pub fn from_config(cfg: &Config, provider: &Provider) -> Option<Self> {
        if let Some(spec) = provider
            .aux_model
            .as_deref()
            .or(cfg.aux_model.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(Self::parse(spec, "摘要/轻量"));
        }
        Self::detect_from_env()
    }

    /// Reads auxiliary model configuration from environment variables.
    pub fn detect_from_env() -> Option<Self> {
        for (env_key, role) in [
            ("DIMO_CODE_AUX_MODEL", "摘要/轻量"),
            ("DIMO_CODE_SUMMARY_MODEL", "历史摘要"),
            ("DIMO_CODE_FAST_MODEL", "快速辅助"),
        ] {
            if let Ok(raw) = std::env::var(env_key) {
                let trimmed = raw.trim();
                if !trimmed.is_empty() {
                    return Some(Self::parse(trimmed, role));
                }
            }
        }
        None
    }

    pub fn parse(spec: &str, role: &'static str) -> Self {
        let stripped = spec.trim().trim_start_matches("byok:");
        if let Some((prov, model)) = stripped.split_once(':')
            && !prov.is_empty()
            && !model.is_empty()
        {
            return Self {
                provider: Some(prov.to_owned()),
                model: model.to_owned(),
                role,
            };
        }
        if let Some((prov, model)) = stripped.split_once('/')
            && !prov.is_empty()
            && !model.is_empty()
        {
            return Self {
                provider: Some(prov.to_owned()),
                model: model.to_owned(),
                role,
            };
        }
        Self {
            provider: None,
            model: stripped.to_owned(),
            role,
        }
    }

    pub fn compact_label(&self) -> String {
        clean(&self.model)
    }

    pub fn full_label(&self) -> String {
        match &self.provider {
            Some(p) => format!("{}/{} ({})", clean(p), clean(&self.model), self.role),
            None => format!("{} ({})", clean(&self.model), self.role),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CliffSeverity {
    /// Hit rate dropped to 0% or fell by >= 50 percentage points.
    Red,
    /// Hit rate dropped from >40% to <10%.
    Amber,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CacheCliff {
    pub prev_pct: u64,
    pub curr_pct: u64,
    pub severity: CliffSeverity,
    pub ttl_expired: bool,
}

#[derive(Clone)]
pub(super) struct TurnUsageRecord {
    pub index: usize,
    pub step: u32,
    pub is_summary: bool,
    pub model: String,
    pub usage: Usage,
    pub cache_hit_pct: Option<u64>,
    pub cliff: Option<CacheCliff>,
    pub compaction_rebuild: bool,
}

/// Adapter slot for Codex Wave 1 RTK Shell output noise-reduction stats.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ShellCompressionStats {
    pub commands_filtered: usize,
    pub raw_bytes: u64,
    pub filtered_bytes: u64,
    pub saved_tokens_est: u64,
}

impl ShellCompressionStats {
    pub fn saved_bytes(&self) -> u64 {
        self.raw_bytes.saturating_sub(self.filtered_bytes)
    }

    pub fn reduction_pct(&self) -> u64 {
        if self.raw_bytes == 0 {
            0
        } else {
            self.saved_bytes()
                .saturating_mul(100)
                .checked_div(self.raw_bytes)
                .unwrap_or(0)
                .min(100)
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct ContextSavingsStats {
    pub dedup_hits: usize,
    pub dedup_saved_bytes: u64,
    pub ingress_distilled_count: usize,
    pub ingress_saved_bytes: u64,
    pub compacted_events: usize,
    pub peak_memory_rows: usize,
    pub compaction_saved_bytes: u64,
    last_compacted_rows: usize,
    last_duplicates: usize,
    last_request_bytes: usize,
    last_original_bytes: usize,
}

#[derive(Clone, Default)]
pub(super) struct TelemetryAdapter {
    pub turns: Vec<TurnUsageRecord>,
    pub shell: ShellCompressionStats,
    pub context_savings: ContextSavingsStats,
    seen_shell_handles: HashSet<String>,
    last_main_cache_pct: Option<u64>,
    pending_compaction_rebuild: bool,
}

impl TelemetryAdapter {
    pub fn record_usage(
        &mut self,
        step: u32,
        is_summary: bool,
        model: &str,
        usage: Usage,
    ) {
        if usage.input_tokens == 0 && usage.output_tokens == 0 && usage.cached_tokens == 0 {
            return;
        }
        // Avoid recording an identical duplicate when both DiagDetail::Usage and Event::Checkpoint
        // or Event::Usage report the exact same step observation.
        if let Some(last) = self.turns.last()
            && last.step == step
            && last.is_summary == is_summary
            && last.model == model
            && last.usage.cache_reported == usage.cache_reported
            && last.usage.input_tokens == usage.input_tokens
            && last.usage.output_tokens == usage.output_tokens
            && last.usage.cached_tokens == usage.cached_tokens
            && last.usage.cache_write_tokens == usage.cache_write_tokens
        {
            return;
        }

        let cache_hit_pct = if usage.cache_reported && usage.input_tokens > 0 {
            Some((usage.cached_tokens.saturating_mul(100) / usage.input_tokens).min(100))
        } else {
            None
        };

        let mut cliff = None;
        let mut compaction_rebuild = false;
        if !is_summary {
            compaction_rebuild = std::mem::take(&mut self.pending_compaction_rebuild);
            if let Some(curr) = cache_hit_pct {
                if !compaction_rebuild
                    && let Some(prev) = self.last_main_cache_pct
                    && prev > 40
                    && curr < 10
                {
                    let severity = if curr == 0 || prev.saturating_sub(curr) >= 50 {
                        CliffSeverity::Red
                    } else {
                        CliffSeverity::Amber
                    };
                    cliff = Some(CacheCliff {
                        prev_pct: prev,
                        curr_pct: curr,
                        severity,
                        ttl_expired: false,
                    });
                }
                self.last_main_cache_pct = Some(curr);
            }
        }

        let index = self.turns.len() + 1;
        self.turns.push(TurnUsageRecord {
            index,
            step,
            is_summary,
            model: model.to_owned(),
            usage,
            cache_hit_pct,
            cliff,
            compaction_rebuild,
        });
    }

    pub fn mark_compaction_rebuild(&mut self) {
        self.pending_compaction_rebuild = true;
    }

    pub fn record_ingress_distillation(&mut self, raw_bytes: u64, distilled_bytes: u64) {
        let saved = raw_bytes.saturating_sub(distilled_bytes);
        if saved == 0 {
            return;
        }
        self.context_savings.ingress_distilled_count += 1;
        self.context_savings.ingress_saved_bytes = self
            .context_savings
            .ingress_saved_bytes
            .saturating_add(saved);
    }

    pub fn record_context_diag(
        &mut self,
        request_bytes: usize,
        original_bytes: usize,
        duplicates: usize,
        compacted: bool,
        memory_rows: usize,
    ) {
        let reduced = original_bytes.saturating_sub(request_bytes) as u64;
        let is_duplicate_report = request_bytes == self.context_savings.last_request_bytes
            && original_bytes == self.context_savings.last_original_bytes
            && duplicates == self.context_savings.last_duplicates;
        self.context_savings.last_request_bytes = request_bytes;
        self.context_savings.last_original_bytes = original_bytes;
        self.context_savings.last_duplicates = duplicates;

        if duplicates > 0 && !is_duplicate_report {
            let delta = duplicates.saturating_sub(self.context_savings.dedup_hits);
            self.context_savings.dedup_hits = self.context_savings.dedup_hits.max(duplicates);
            if !compacted && reduced > 0 {
                self.context_savings.dedup_saved_bytes =
                    self.context_savings.dedup_saved_bytes.saturating_add(reduced);
            } else if delta > 0 {
                // Conservative fallback estimate when dimo-core deduped before original_bytes delta.
                self.context_savings.dedup_saved_bytes = self
                    .context_savings
                    .dedup_saved_bytes
                    .saturating_add((delta as u64).saturating_mul(1200));
            }
        }

        if compacted || memory_rows > 0 {
            self.context_savings.peak_memory_rows =
                self.context_savings.peak_memory_rows.max(memory_rows);
            // Count a compaction event ONLY when a genuinely new checkpoint cut occurs
            // (never re-count when subsequent turns reuse the same checkpoint boundary!).
            let is_new_cut = compacted
                && !is_duplicate_report
                && (memory_rows > self.context_savings.last_compacted_rows
                    || self.context_savings.compacted_events == 0);
            if is_new_cut {
                self.context_savings.compacted_events += 1;
                self.context_savings.last_compacted_rows = memory_rows;
                self.pending_compaction_rebuild = true;
                if reduced > 0 {
                    self.context_savings.compaction_saved_bytes = self
                        .context_savings
                        .compaction_saved_bytes
                        .saturating_add(reduced);
                }
            }
        }
    }

    pub fn record_loop_guard_interception(&mut self, estimated_tokens_saved: u64) {
        self.context_savings.dedup_hits = self.context_savings.dedup_hits.saturating_add(1);
        self.context_savings.dedup_saved_bytes = self
            .context_savings
            .dedup_saved_bytes
            .saturating_add(estimated_tokens_saved.saturating_mul(4));
    }

    pub fn record_context_stats(&mut self, stats: ContextStats) {
        if stats.duplicates > self.context_savings.dedup_hits {
            let delta = stats.duplicates - self.context_savings.dedup_hits;
            self.context_savings.dedup_hits = stats.duplicates;
            if self.context_savings.dedup_saved_bytes == 0 {
                self.context_savings.dedup_saved_bytes = (delta as u64).saturating_mul(1200);
            }
        }
        if stats.memory_rows > self.context_savings.peak_memory_rows {
            self.context_savings.peak_memory_rows = stats.memory_rows;
        }
        if stats.compacted && self.context_savings.compacted_events == 0 {
            self.context_savings.compacted_events = 1;
        }
    }

    /// Integrates `dimo_core::runtime::ExtendedDiagnostic::Cache` into the `/usage` audit trail,
    /// propagating authoritative `cache_cliff` and `ttl_expired` flags onto the matching turn.
    pub fn record_cache_diagnostic(
        &mut self,
        step: u32,
        hit_rate: Option<f64>,
        previous_rate: Option<f64>,
        cache_cliff: bool,
        ttl_expired: bool,
    ) {
        let curr_pct = hit_rate.map(|r| (r.clamp(0.0, 1.0) * 100.0).round() as u64);
        let prev_pct = previous_rate.map(|r| (r.clamp(0.0, 1.0) * 100.0).round() as u64);
        let idx = self
            .turns
            .iter()
            .rposition(|r| !r.is_summary && r.step == step)
            .or_else(|| self.turns.iter().rposition(|r| !r.is_summary));
        if let Some(idx) = idx {
            let rec = &mut self.turns[idx];
            if rec.cache_hit_pct.is_none() {
                rec.cache_hit_pct = curr_pct;
            }
            if (cache_cliff || ttl_expired) && (!rec.compaction_rebuild || ttl_expired) {
                let curr = curr_pct.or(rec.cache_hit_pct).unwrap_or(0);
                let prev = prev_pct.unwrap_or(100);
                let severity = if curr == 0 || prev.saturating_sub(curr) >= 50 || ttl_expired {
                    CliffSeverity::Red
                } else {
                    CliffSeverity::Amber
                };
                rec.cliff = Some(CacheCliff {
                    prev_pct: prev,
                    curr_pct: curr,
                    severity,
                    ttl_expired,
                });
            }
        }
    }

    /// Adapter hook for Codex Shell RTK compression metrics (`ExtendedDiagnostic::ShellGain`
    /// or tool result header fallback), deduplicated by `handle` per `docs/CORE_EVENTS.md`.
    pub fn record_shell_reduction(
        &mut self,
        handle: Option<&str>,
        raw_bytes: u64,
        filtered_bytes: u64,
        explicit_saved_tokens: Option<u64>,
    ) {
        if let Some(h) = handle.filter(|h| !h.is_empty())
            && !self.seen_shell_handles.insert(h.to_owned())
        {
            return;
        }
        let saved_bytes = raw_bytes.saturating_sub(filtered_bytes);
        let saved_tokens = explicit_saved_tokens.unwrap_or_else(|| bytes_to_tokens(saved_bytes));
        if saved_bytes == 0 && saved_tokens == 0 {
            return;
        }
        self.shell.commands_filtered += 1;
        self.shell.raw_bytes = self.shell.raw_bytes.saturating_add(raw_bytes);
        self.shell.filtered_bytes = self.shell.filtered_bytes.saturating_add(filtered_bytes);
        self.shell.saved_tokens_est = self.shell.saved_tokens_est.saturating_add(saved_tokens);
    }

    pub fn main_totals(&self) -> (usize, Usage) {
        let mut count = 0usize;
        let mut total = Usage::default();
        for r in &self.turns {
            if !r.is_summary {
                count += 1;
                accumulate(&mut total, r.usage);
            }
        }
        (count, total)
    }

    pub fn summary_totals(&self) -> (usize, Usage) {
        let mut count = 0usize;
        let mut total = Usage::default();
        for r in &self.turns {
            if r.is_summary {
                count += 1;
                accumulate(&mut total, r.usage);
            }
        }
        (count, total)
    }

    pub fn cliff_count(&self) -> usize {
        self.turns.iter().filter(|r| r.cliff.is_some()).count()
    }

    pub fn gain_summary(&self, fallback_session_usage: Usage) -> GainSummary {
        let (_, main_u) = self.main_totals();
        let (_, sum_u) = self.summary_totals();
        let mut total_input = main_u.input_tokens.saturating_add(sum_u.input_tokens);
        let mut cached_tokens = main_u.cached_tokens.saturating_add(sum_u.cached_tokens);
        if total_input == 0 && fallback_session_usage.input_tokens > 0 {
            total_input = fallback_session_usage.input_tokens;
            cached_tokens = fallback_session_usage.cached_tokens;
        }

        let dedup_tokens = bytes_to_tokens(self.context_savings.dedup_saved_bytes);
        let compaction_tokens = bytes_to_tokens(
            self.context_savings
                .compaction_saved_bytes
                .saturating_add(self.context_savings.ingress_saved_bytes),
        );
        let shell_tokens = self.shell.saved_tokens_est;

        let total_saved = cached_tokens
            .saturating_add(dedup_tokens)
            .saturating_add(compaction_tokens)
            .saturating_add(shell_tokens);
        let baseline = total_input
            .saturating_add(dedup_tokens)
            .saturating_add(compaction_tokens)
            .saturating_add(shell_tokens);
        let total_pct = if baseline == 0 {
            0.0
        } else {
            ((total_saved as f64) * 100.0 / (baseline as f64)).min(100.0)
        };

        GainSummary {
            total_input,
            baseline_tokens: baseline,
            total_saved_tokens: total_saved,
            total_saved_pct: total_pct,
            prompt_cache_saved: cached_tokens,
            dedup_saved: dedup_tokens,
            compaction_saved: compaction_tokens,
            shell_saved: shell_tokens,
        }
    }

    pub fn render_gain_card(
        &self,
        feed: &mut Feed,
        fallback_session_usage: Usage,
        theme: &Theme,
    ) {
        feed.finish_stream(theme);
        if !feed.is_empty() {
            feed.push(theme.muted, "");
        }
        let g = self.gain_summary(fallback_session_usage);
        let border = theme.fg(theme.accent_dim);
        let title_style = theme.fg(theme.accent).add_modifier(Modifier::BOLD);
        let text = theme.fg(theme.text);
        let muted = theme.fg(theme.muted);
        let good = theme.fg(theme.success).add_modifier(Modifier::BOLD);

        let bar_w = 56usize;
        let head = " 省 Token 战报 (/gain) ";
        let dashes = bar_w.saturating_sub(head.width() + 4).max(4);
        let mut top = Rich::new(false);
        top.add("  ╭─", border);
        top.add(head, title_style);
        top.add(&"─".repeat(dashes), border);
        feed.push_rich(top);

        let pct_int = g.total_saved_pct.round() as usize;
        let bar = progress_bar(pct_int, 16);
        let mut overall = Rich::new(false);
        overall.add("  │ ", border);
        overall.add("总节省比例  ", text.add_modifier(Modifier::BOLD));
        overall.add(&bar, if pct_int > 0 { good } else { muted });
        overall.add(
            &format!(
                "  {:.1}%  (累计节省约 {} / 基线 {} tokens)",
                g.total_saved_pct,
                format_compact(g.total_saved_tokens),
                format_compact(g.baseline_tokens)
            ),
            if pct_int > 0 { text } else { muted },
        );
        feed.push_rich(overall);

        let mut sep = Rich::new(false);
        sep.add("  ├─", border);
        sep.add(&"─".repeat(bar_w.saturating_sub(2)), border);
        feed.push_rich(sep);

        let rows_data: [(&str, u64, String); 4] = [
            (
                "Prompt Cache 命中",
                g.prompt_cache_saved,
                if let Some(hit) = g
                    .prompt_cache_saved
                    .saturating_mul(100)
                    .checked_div(g.total_input)
                {
                    let hit = hit.min(100);
                    format!(
                        "命中 {} / {} tokens ({hit}%)",
                        format_compact(g.prompt_cache_saved),
                        format_compact(g.total_input)
                    )
                } else {
                    "尚无模型调用".to_owned()
                },
            ),
            (
                "工具结果去重    ",
                g.dedup_saved,
                if self.context_savings.dedup_hits > 0 {
                    format!(
                        "去重 {} 次 · 约省 {} tokens ({})",
                        self.context_savings.dedup_hits,
                        format_compact(g.dedup_saved),
                        format_bytes(self.context_savings.dedup_saved_bytes)
                    )
                } else {
                    "0 次去重".to_owned()
                },
            ),
            (
                "历史摘要与蒸馏  ",
                g.compaction_saved,
                if self.context_savings.compacted_events > 0
                    || self.context_savings.peak_memory_rows > 0
                    || self.context_savings.ingress_distilled_count > 0
                {
                    let mut parts = Vec::new();
                    if self.context_savings.compacted_events > 0
                        || self.context_savings.peak_memory_rows > 0
                    {
                        parts.push(format!(
                            "压缩 {} 次 · 摘要 {} 条",
                            self.context_savings.compacted_events,
                            self.context_savings.peak_memory_rows
                        ));
                    }
                    if self.context_savings.ingress_distilled_count > 0 {
                        parts.push(format!(
                            "入口蒸馏 {} 次",
                            self.context_savings.ingress_distilled_count
                        ));
                    }
                    parts.push(format!("约省 {} tokens", format_compact(g.compaction_saved)));
                    parts.join(" · ")
                } else {
                    "尚未触发上下文压缩或入口蒸馏".to_owned()
                },
            ),
            (
                "Shell 输出降噪  ",
                g.shell_saved,
                if self.shell.commands_filtered > 0 {
                    format!(
                        "降噪 {} 次 · ↓{}% · {} → {} (约省 {} tokens)",
                        self.shell.commands_filtered,
                        self.shell.reduction_pct(),
                        format_bytes(self.shell.raw_bytes),
                        format_bytes(self.shell.filtered_bytes),
                        format_compact(g.shell_saved)
                    )
                } else {
                    "0 次（已就绪，待 Shell RTK 降噪事件写入）".to_owned()
                },
            ),
        ];

        let mut detail_lines = vec![format!(
            "总节省比例: {:.1}%  (累计节省约 {} tokens / 基线 {} tokens)",
            g.total_saved_pct, g.total_saved_tokens, g.baseline_tokens
        )];

        for (label, saved, desc) in rows_data {
            let share = saved
                .saturating_mul(100)
                .checked_div(g.baseline_tokens)
                .unwrap_or(0)
                .min(100) as usize;
            let mini = progress_bar(share, 8);
            let mut line = Rich::new(true);
            line.add("  │ ", border);
            line.add(label, text);
            line.add("  ", muted);
            line.add(&mini, if saved > 0 { good } else { muted });
            line.add(&format!("  {desc}"), if saved > 0 { text } else { muted });
            line.set_hanging("  │   ", border);
            feed.push_rich(line);
            detail_lines.push(format!("- {}: {}", label.trim(), desc));
        }

        let mut foot = Rich::new(false);
        foot.add("  ╰", border);
        foot.add(&"─".repeat(bar_w.saturating_sub(1)), border);
        feed.push_rich(foot);

        feed.card_styled(
            "省 Token 战报明细（点击或 Ctrl+O 查看）",
            theme.muted,
            Detail::activity("省 Token 战报 (/gain)", &detail_lines.join("\n")),
        );
    }

    fn cache_coverage(&self) -> (usize, u64, u64) {
        self.turns
            .iter()
            .filter(|rec| !rec.is_summary && rec.usage.cache_reported)
            .fold((0, 0, 0), |(count, total, largest), rec| {
                let input = rec.usage.input_tokens;
                (count + 1, total.saturating_add(input), largest.max(input))
            })
    }

    pub fn render_usage_card(
        &self,
        feed: &mut Feed,
        main_model: &str,
        aux_model: Option<&AuxModelInfo>,
        theme: &Theme,
    ) {
        feed.finish_stream(theme);
        if !feed.is_empty() {
            feed.push(theme.muted, "");
        }
        let border = theme.fg(theme.accent_dim);
        let title_style = theme.fg(theme.accent).add_modifier(Modifier::BOLD);
        let text = theme.fg(theme.text);
        let muted = theme.fg(theme.muted);
        let good = theme.fg(theme.success);
        let warn = theme.fg(theme.warn).add_modifier(Modifier::BOLD);
        let err = theme.fg(theme.error).add_modifier(Modifier::BOLD);

        let bar_w = 64usize;
        let head = " 逐轮用量与缓存悬崖审计 (/usage) ";
        let dashes = bar_w.saturating_sub(head.width() + 4).max(4);
        let mut top = Rich::new(false);
        top.add("  ╭─", border);
        top.add(head, title_style);
        top.add(&"─".repeat(dashes), border);
        feed.push_rich(top);

        let mut model_row = Rich::new(true);
        model_row.add("  │ ", border);
        model_row.add("主模型: ", muted);
        model_row.add(&clean(main_model), text.add_modifier(Modifier::BOLD));
        if let Some(aux) = aux_model {
            model_row.add("   辅助模型: ", muted);
            model_row.add(&aux.full_label(), theme.fg(theme.accent));
        } else {
            model_row.add("   辅助模型: ", muted);
            model_row.add("未配置（摘要复用主模型）", muted);
        }
        model_row.set_hanging("  │ ", border);
        feed.push_rich(model_row);

        let mut detail_lines = vec![format!(
            "主模型: {main_model} | 辅助模型: {}",
            aux_model
                .map(AuxModelInfo::full_label)
                .unwrap_or_else(|| "未配置".to_owned())
        )];

        if self.turns.is_empty() {
            let mut empty = Rich::new(false);
            empty.add("  │ ", border);
            empty.add("尚无逐轮用量记录。发送提问后可运行 /usage 查看缓存命中与悬崖审计。", muted);
            feed.push_rich(empty);
        } else {
            let mut hdr = Rich::new(false);
            hdr.add("  │ ", border);
            hdr.add(
                "轮次  类别    输入     输出     缓存读   缓存写   命中率",
                muted.add_modifier(Modifier::BOLD),
            );
            feed.push_rich(hdr);

            for rec in &self.turns {
                let role = if rec.is_summary { "摘要  " } else { "主推理" };
                let inp = format_compact(rec.usage.input_tokens);
                let out = format_compact(rec.usage.output_tokens);
                let cread = if rec.usage.cache_reported {
                    format_compact(rec.usage.cached_tokens)
                } else {
                    "-".to_owned()
                };
                let cwrite = rec
                    .usage
                    .cache_write_tokens
                    .filter(|&w| w > 0)
                    .map(format_compact)
                    .unwrap_or_else(|| "-".to_owned());

                let mut line = Rich::new(false);
                line.add("  │ ", border);
                line.add(&format!("#{:<4} ", rec.index), muted);
                line.add(
                    &format!("{role}  "),
                    if rec.is_summary {
                        theme.fg(theme.user_accent)
                    } else {
                        text
                    },
                );
                line.add(&format!("{inp:<8} {out:<8} {cread:<8} {cwrite:<8} "), text);

                if let Some(pct) = rec.cache_hit_pct {
                    let bar = progress_bar(pct as usize, 8);
                    let bar_style = if let Some(cliff) = rec.cliff {
                        match cliff.severity {
                            CliffSeverity::Red => err,
                            CliffSeverity::Amber => warn,
                        }
                    } else if pct >= 40 {
                        good
                    } else {
                        muted
                    };
                    line.add(&format!("{bar} {pct:>3}%"), bar_style);
                } else {
                    line.add("未上报", muted);
                }

                if let Some(cliff) = rec.cliff {
                    let style = match cliff.severity {
                        CliffSeverity::Red => err,
                        CliffSeverity::Amber => warn,
                    };
                    let ttl_tag = if cliff.ttl_expired { " (TTL 过期)" } else { "" };
                    line.add(
                        &format!(
                            "  ▲ 缓存悬崖 {}%→{}%{ttl_tag}",
                            cliff.prev_pct, cliff.curr_pct
                        ),
                        style,
                    );
                } else if rec.compaction_rebuild {
                    line.add("  ↻ 压缩后重建", muted);
                }
                feed.push_rich(line);

                detail_lines.push(format!(
                    "#{} [{}] model={} in={} out={} cache_read={} cache_write={} hit={}{}",
                    rec.index,
                    role.trim(),
                    rec.model,
                    rec.usage.input_tokens,
                    rec.usage.output_tokens,
                    if rec.usage.cache_reported {
                        rec.usage.cached_tokens.to_string()
                    } else {
                        "n/a".to_owned()
                    },
                    rec.usage
                        .cache_write_tokens
                        .filter(|&w| w > 0)
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "-".to_owned()),
                    rec.cache_hit_pct
                        .map(|p| format!("{p}%"))
                        .unwrap_or_else(|| "n/a".to_owned()),
                    if let Some(c) = rec.cliff {
                        format!(
                            " [CACHE CLIFF {}%->{}%{}]",
                            c.prev_pct,
                            c.curr_pct,
                            if c.ttl_expired { " TTL_EXPIRED" } else { "" }
                        )
                    } else if rec.compaction_rebuild {
                        " [COMPACTION_REBUILD]".to_owned()
                    } else {
                        String::new()
                    }
                ));
            }

            let mut sep = Rich::new(false);
            sep.add("  ├─", border);
            sep.add(&"─".repeat(bar_w.saturating_sub(2)), border);
            feed.push_rich(sep);

            let (main_n, main_u) = self.main_totals();
            let (sum_n, sum_u) = self.summary_totals();
            let (reported, reported_input, largest) = self.cache_coverage();
            let main_hit = if reported_input > 0 {
                format!(
                    "{:.2}%",
                    (100.0 * main_u.cached_tokens as f64 / reported_input as f64).min(100.0)
                )
            } else {
                "-".to_owned()
            };

            let mut main_sum = Rich::new(true);
            main_sum.add("  │ ", border);
            main_sum.add("主推理汇总  ", text.add_modifier(Modifier::BOLD));
            main_sum.add(
                &format!(
                    "{main_n} 轮 · 输入 {} · 输出 {} · 缓存读 {} · 缓存写 {} · 均命中 {main_hit}",
                    format_compact(main_u.input_tokens),
                    format_compact(main_u.output_tokens),
                    if reported == 0 {
                        "-".to_owned()
                    } else {
                        format_compact(main_u.cached_tokens)
                    },
                    main_u
                        .cache_write_tokens
                        .filter(|&w| w > 0)
                        .map(format_compact)
                        .unwrap_or_else(|| "-".to_owned()),
                ),
                text,
            );
            main_sum.set_hanging("  │   ", border);
            feed.push_rich(main_sum);
            if main_n > 0 {
                let mut note =
                    format!("缓存读取已上报 {reported}/{main_n} 轮，命中率只计已上报输入。");
                if reported_input > 0 && main_u.cached_tokens == 0 {
                    note.push_str(&format!("已上报的单轮输入最多 {largest} tokens；请核对相同前缀长度及供应商路由，零命中不代表缓存关闭。"));
                }
                let mut coverage = Rich::new(true);
                coverage.add("  │ ", border);
                coverage.add(&note, muted);
                coverage.set_hanging("  │   ", border);
                feed.push_rich(coverage);
                detail_lines.push(note);
            }

            let total_all_in = main_u.input_tokens.saturating_add(sum_u.input_tokens);
            let sum_share = if total_all_in > 0 && sum_u.input_tokens > 0 {
                format!(
                    " · 占总输入 {:.1}%",
                    (sum_u.input_tokens as f64) * 100.0 / (total_all_in as f64)
                )
            } else {
                String::new()
            };
            let mut sum_row = Rich::new(true);
            sum_row.add("  │ ", border);
            sum_row.add("摘要费用项  ", theme.fg(theme.user_accent).add_modifier(Modifier::BOLD));
            sum_row.add(
                &if sum_n == 0 {
                    "0 轮（尚未触发历史摘要计费）".to_owned()
                } else {
                    format!(
                        "{sum_n} 轮 · 输入 {} · 输出 {} · 缓存读 {}{sum_share}",
                        format_compact(sum_u.input_tokens),
                        format_compact(sum_u.output_tokens),
                        format_compact(sum_u.cached_tokens),
                    )
                },
                if sum_n == 0 { muted } else { text },
            );
            sum_row.set_hanging("  │   ", border);
            feed.push_rich(sum_row);

            let cliffs = self.cliff_count();
            if cliffs > 0 {
                let mut alert = Rich::new(true);
                alert.add("  │ ", border);
                alert.add(
                    &format!(
                        "▲ 检测到 {cliffs} 次缓存悬崖：常见原因为系统提示/工具列表变化、摘要边界移动或超过缓存 TTL"
                    ),
                    warn,
                );
                alert.set_hanging("  │   ", border);
                feed.push_rich(alert);
            }
        }

        let mut foot = Rich::new(false);
        foot.add("  ╰", border);
        foot.add(&"─".repeat(bar_w.saturating_sub(1)), border);
        feed.push_rich(foot);

        feed.card_styled(
            "用量审计完整记录（点击或 Ctrl+O 查看）",
            theme.muted,
            Detail::activity("用量与缓存悬崖审计 (/usage)", &detail_lines.join("\n")),
        );
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GainSummary {
    pub total_input: u64,
    pub baseline_tokens: u64,
    pub total_saved_tokens: u64,
    pub total_saved_pct: f64,
    pub prompt_cache_saved: u64,
    pub dedup_saved: u64,
    pub compaction_saved: u64,
    pub shell_saved: u64,
}

fn accumulate(dst: &mut Usage, src: Usage) {
    dst.input_tokens = dst.input_tokens.saturating_add(src.input_tokens);
    dst.output_tokens = dst.output_tokens.saturating_add(src.output_tokens);
    dst.cached_tokens = dst.cached_tokens.saturating_add(src.cached_tokens);
    dst.cache_reported |= src.cache_reported;
    if let Some(w) = src.cache_write_tokens {
        dst.cache_write_tokens = Some(dst.cache_write_tokens.unwrap_or(0).saturating_add(w));
    }
}

pub(super) fn bytes_to_tokens(bytes: u64) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes.div_ceil(4)
    }
}

pub(super) fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

pub(super) fn progress_bar(percent: usize, slots: usize) -> String {
    let clamped = percent.min(100);
    let filled = (clamped * slots + 50) / 100;
    let empty = slots.saturating_sub(filled);
    format!("{}{}", "▓".repeat(filled), "░".repeat(empty))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_coverage_excludes_unknown_and_summary_inputs() {
        let mut tel = TelemetryAdapter::default();
        let usage = Usage {
            input_tokens: 534,
            ..Usage::default()
        };
        tel.record_usage(1, false, "demo", usage);
        assert_eq!(tel.cache_coverage(), (0, 0, 0));
        let reported = Usage {
            cache_reported: true,
            ..usage
        };
        tel.record_usage(2, false, "demo", reported);
        tel.record_usage(3, true, "demo", reported);
        tel.record_usage(
            4,
            false,
            "demo",
            Usage {
                input_tokens: 837,
                ..reported
            },
        );
        assert_eq!(tel.cache_coverage(), (2, 1371, 837));
    }

    #[test]
    fn detects_cache_cliff_and_separates_main_vs_summary_usage() {
        let mut tel = TelemetryAdapter::default();
        // Turn 1: cold cache (0%)
        tel.record_usage(
            1,
            false,
            "claude-sonnet",
            Usage {
                input_tokens: 10_000,
                cached_tokens: 0,
                cache_reported: true,
                cache_write_tokens: Some(8_000),
                output_tokens: 400,
                ..Default::default()
            },
        );
        assert!(tel.turns[0].cliff.is_none());

        // Turn 2: warm cache (80%)
        tel.record_usage(
            2,
            false,
            "claude-sonnet",
            Usage {
                input_tokens: 12_000,
                cached_tokens: 9_600,
                cache_reported: true,
                cache_write_tokens: None,
                output_tokens: 300,
                ..Default::default()
            },
        );
        assert!(tel.turns[1].cliff.is_none());

        // Summary call (should NOT interfere with main turn cliff tracking)
        tel.record_usage(
            2,
            true,
            "claude-haiku",
            Usage {
                input_tokens: 5_000,
                cached_tokens: 0,
                cache_reported: true,
                cache_write_tokens: None,
                output_tokens: 200,
                ..Default::default()
            },
        );
        assert!(tel.turns[2].cliff.is_none());

        // Turn 3: cache cliff! 80% -> 5% (Red because drop >= 50%)
        tel.record_usage(
            3,
            false,
            "claude-sonnet",
            Usage {
                input_tokens: 14_000,
                cached_tokens: 700,
                cache_reported: true,
                cache_write_tokens: Some(10_000),
                output_tokens: 350,
                ..Default::default()
            },
        );
        let cliff = tel.turns[3].cliff.expect("expected cache cliff");
        assert_eq!(cliff.prev_pct, 80);
        assert_eq!(cliff.curr_pct, 5);
        assert_eq!(cliff.severity, CliffSeverity::Red);

        let (main_n, main_u) = tel.main_totals();
        let (sum_n, sum_u) = tel.summary_totals();
        assert_eq!(main_n, 3);
        assert_eq!(main_u.input_tokens, 36_000);
        assert_eq!(sum_n, 1);
        assert_eq!(sum_u.input_tokens, 5_000);
    }

    #[test]
    fn gain_summary_combines_cache_dedup_compaction_and_shell_rtk() {
        let mut tel = TelemetryAdapter::default();
        tel.record_usage(
            1,
            false,
            "gpt-5",
            Usage {
                input_tokens: 10_000,
                cached_tokens: 6_000,
                cache_reported: true,
                cache_write_tokens: None,
                output_tokens: 500,
                ..Default::default()
            },
        );
        tel.record_context_diag(12_000, 20_000, 2, false, 0);
        tel.record_context_diag(8_000, 16_000, 0, true, 6);
        tel.record_shell_reduction(Some("h1"), 10_000, 2_000, None);
        // Duplicate handle must be deduplicated cleanly
        tel.record_shell_reduction(Some("h1"), 10_000, 2_000, None);

        let summary = tel.gain_summary(Usage::default());
        assert_eq!(summary.prompt_cache_saved, 6_000);
        assert_eq!(summary.dedup_saved, 2_000);
        assert_eq!(summary.compaction_saved, 2_000);
        assert_eq!(summary.shell_saved, 2_000);
        assert_eq!(tel.shell.commands_filtered, 1);
        assert_eq!(summary.total_saved_tokens, 12_000);
        assert!(summary.total_saved_pct > 70.0);
        assert_eq!(tel.shell.reduction_pct(), 80);

        // Authoritative ExtendedDiagnostic::Cache with ttl_expired propagates to turn record
        tel.record_cache_diagnostic(1, Some(0.05), Some(0.82), true, true);
        let cliff = tel.turns[0].cliff.expect("expected ttl cliff");
        assert!(cliff.ttl_expired);
        assert_eq!(cliff.prev_pct, 82);
        assert_eq!(cliff.curr_pct, 5);
    }

    #[test]
    fn aux_model_parses_provider_and_typed_config() {
        let parsed = AuxModelInfo::parse("byok:anthropic:claude-haiku-4-5", "摘要/轻量");
        assert_eq!(parsed.provider.as_deref(), Some("anthropic"));
        assert_eq!(parsed.model, "claude-haiku-4-5");

        let cfg: Config = serde_json::from_value(serde_json::json!({
            "auxModel": "openai/gpt-4o-mini",
            "providers": [{"id": "mock", "type": "openai_responses"}]
        }))
        .unwrap();
        let from_cfg = AuxModelInfo::from_config(&cfg, &cfg.providers[0]).unwrap();
        assert_eq!(from_cfg.provider.as_deref(), Some("openai"));
        assert_eq!(from_cfg.model, "gpt-4o-mini");
    }

    #[test]
    fn post_compaction_rebuild_is_not_flagged_as_cache_cliff_and_checkpoint_reuse_not_recounted() {
        let mut tel = TelemetryAdapter::default();

        // Turn 15: warm cache (89%)
        tel.record_usage(
            15,
            false,
            "gpt-6.3-astra",
            Usage {
                input_tokens: 41_700,
                cached_tokens: 37_300,
                cache_reported: true,
                output_tokens: 300,
                ..Default::default()
            },
        );
        // Active compaction cuts 36 rows, shrinking 208 KB -> 80 KB (128 KB saved = 32k tokens)
        tel.record_usage(
            16,
            true,
            "gpt-6.3-astra",
            Usage {
                input_tokens: 1_700,
                cached_tokens: 0,
                cache_reported: true,
                output_tokens: 400,
                ..Default::default()
            },
        );
        tel.record_context_diag(80_000, 208_000, 0, true, 36);

        // Turn 18: immediately after compaction -> 0% cache is expected rebuild, NOT red cliff!
        tel.record_usage(
            17,
            false,
            "gpt-6.3-astra",
            Usage {
                input_tokens: 24_000,
                cached_tokens: 0,
                cache_reported: true,
                output_tokens: 200,
                ..Default::default()
            },
        );
        // Core diagnostic must not turn expected compaction rebuild into a red cliff either
        tel.record_cache_diagnostic(17, Some(0.0), Some(0.89), false, false);
        assert!(tel.turns[2].compaction_rebuild);
        assert!(tel.turns[2].cliff.is_none());
        assert_eq!(tel.cliff_count(), 0);

        // Next 6 turns reuse the exact same checkpoint (memory_rows == 36) -> must NOT recount!
        for step in 18..24 {
            tel.record_context_diag(80_000 + step * 1000, 208_000 + step * 1000, 0, true, 36);
            tel.record_usage(
                step as u32,
                false,
                "gpt-6.3-astra",
                Usage {
                    input_tokens: 25_000 + (step as u64) * 500,
                    cached_tokens: 22_000 + (step as u64) * 400,
                    cache_reported: true,
                    output_tokens: 200,
                    ..Default::default()
                },
            );
        }
        assert_eq!(tel.context_savings.compacted_events, 1);
        assert_eq!(tel.context_savings.peak_memory_rows, 36);
        assert_eq!(tel.context_savings.compaction_saved_bytes, 128_000);

        // Ingress distillation adds to savings cleanly
        tel.record_ingress_distillation(92_000, 4_000);
        let gain = tel.gain_summary(Usage::default());
        assert_eq!(gain.compaction_saved, (128_000 + 88_000) / 4);

        // Genuine unexpected cache drop on a normal turn (without compaction) MUST still trigger red cliff!
        tel.record_usage(
            25,
            false,
            "gpt-6.3-astra",
            Usage {
                input_tokens: 40_000,
                cached_tokens: 0,
                cache_reported: true,
                output_tokens: 150,
                ..Default::default()
            },
        );
        let real_cliff = tel.turns.last().unwrap().cliff.expect("real unexpected drop must alert");
        assert_eq!(real_cliff.severity, CliffSeverity::Red);
        assert_eq!(tel.cliff_count(), 1);
    }

    #[test]
    fn usage_card_renders_dash_for_none_or_zero_cache_write_tokens() {
        let mut tel = TelemetryAdapter::default();
        tel.record_usage(
            1,
            false,
            "gpt-6.3-astra",
            Usage {
                input_tokens: 10_000,
                cached_tokens: 8_500,
                cache_reported: true,
                cache_write_tokens: None,
                output_tokens: 120,
                ..Default::default()
            },
        );
        tel.record_usage(
            2,
            false,
            "gpt-6.3-astra",
            Usage {
                input_tokens: 12_000,
                cached_tokens: 9_600,
                cache_reported: true,
                cache_write_tokens: Some(0),
                output_tokens: 150,
                ..Default::default()
            },
        );
        let mut feed = Feed::default();
        let theme = Theme::from_mode(super::super::theme::ThemeMode::Dark, false);
        tel.render_usage_card(&mut feed, "gpt-6.3-astra", None, &theme);
        let detail = feed.details.items.values().next().expect("usage detail");
        assert!(detail.text.contains("cache_write=-"), "{}", detail.text);
        assert!(!detail.text.contains("cache_write=0"), "{}", detail.text);
    }
}
