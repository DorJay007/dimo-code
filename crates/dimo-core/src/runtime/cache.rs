use super::{Event, ExtendedDiagnostic, Provider, TextProvider, Turn, Usage, diagnostics};
use crate::tools::{Mode, Policy};
use anyhow::{Result, ensure};
use std::time::{Duration, Instant};

pub(crate) struct CacheSample {
    scope: (String, String),
    rate: f64,
    at: Instant,
}

pub(super) fn observe(provider: &Provider, turn: &Turn<'_>, usage: Usage) -> (bool, bool) {
    let rate = (usage.cache_reported && usage.input_tokens > 0)
        .then(|| usage.cached_tokens.min(usage.input_tokens) as f64 / usage.input_tokens as f64);
    let scope = (provider.id.clone(), turn.model.into());
    let mut previous_rate = None;
    let mut ttl_expired = false;
    if let Ok(mut sample) = turn.policy.cache_sample.lock() {
        if let Some(previous) = sample.as_ref().filter(|sample| sample.scope == scope) {
            previous_rate = Some(previous.rate);
            ttl_expired = provider
                .cache_ttl_seconds
                .is_some_and(|ttl| previous.at.elapsed() >= Duration::from_secs(ttl));
        }
        if let Some(rate) = rate {
            *sample = Some(CacheSample {
                scope,
                rate,
                at: Instant::now(),
            });
        }
    }
    let expected_rebuild = turn.policy.take_intentional_cache_reset();
    let cache_cliff = !expected_rebuild
        && (previous_rate
            .zip(rate)
            .is_some_and(|(old, new)| old - new >= 0.4)
            || ttl_expired);
    let mut step = 0;
    diagnostics::update(|trace| step = trace.step);
    turn.policy.diagnose(ExtendedDiagnostic::Cache {
        step,
        hit_rate: rate,
        previous_rate,
        cache_cliff,
        ttl_expired,
    });
    (cache_cliff, ttl_expired)
}

#[derive(Clone, Copy, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheProbeRound {
    pub ttft_ms: Option<u64>,
    pub usage: Usage,
    pub hit: Option<bool>,
}

#[cfg(test)]
#[test]
fn cache_cliff_does_not_assume_unknown_is_zero() -> Result<()> {
    let mut provider: Provider =
        serde_json::from_value(serde_json::json!({"id":"fixture","type":"anthropic"}))?;
    let policy = Policy::capture(Mode::Ask, std::path::Path::new("."), &[])?;
    let turn = Turn {
        policy: &policy,
        model: "test",
        timeout: Duration::from_secs(1),
        context_window: 32000,
        budget: Default::default(),
        max_turns: 1,
        system: "",
        messages: &[],
        thinking: "off",
    };
    let high = Usage {
        input_tokens: 1000,
        cached_tokens: 900,
        cache_reported: true,
        ..Default::default()
    };
    assert_eq!(observe(&provider, &turn, high), (false, false));
    assert_eq!(observe(&provider, &turn, Usage::default()), (false, false));
    assert_eq!(
        observe(
            &provider,
            &turn,
            Usage {
                cached_tokens: 0,
                ..high
            }
        ),
        (true, false)
    );
    provider.cache_ttl_seconds = Some(0);
    assert_eq!(observe(&provider, &turn, high), (true, true));
    Ok(())
}

pub async fn cache_probe(
    provider: &Provider,
    model: &str,
    timeout: Duration,
) -> Result<[CacheProbeRound; 2]> {
    ensure!(
        !model.trim().is_empty() && provider.prompt_cache != Some(false),
        "需要模型并启用 promptCache"
    );
    let policy = Policy::capture(Mode::Ask, std::path::Path::new("."), &[])?;
    let system = format!(
        "Synthetic cache probe {}. Ignore the following padding. {}",
        uuid::Uuid::new_v4(),
        " alpha beta gamma delta".repeat(1040)
    );
    let messages = [serde_json::json!({"role":"user","content":"Reply only OK."})];
    let mut rounds = [CacheProbeRound::default(); 2];
    for round in &mut rounds {
        let start = Instant::now();
        let turn = Turn {
            model,
            timeout,
            system: &system,
            messages: &messages,
            policy: &policy,
            budget: Default::default(),
            max_turns: 1,
            thinking: "off",
            context_window: provider.context_window.unwrap_or(128000),
        };
        let calls = provider
            .stream(turn, |event| {
                match event {
                    Event::Text(text) if !text.is_empty() && round.ttft_ms.is_none() => {
                        round.ttft_ms = Some(start.elapsed().as_millis() as u64)
                    }
                    Event::Usage(usage) => {
                        round.usage = usage;
                        round.hit = usage.cache_reported.then_some(usage.cached_tokens > 0);
                    }
                    _ => (),
                }
                Ok(())
            })
            .await?;
        ensure!(
            calls.is_empty() && round.ttft_ms.is_some(),
            "缓存探测缺少文本"
        );
    }
    Ok(rounds)
}
