use super::{ContextStats, Usage};
use serde::Serialize;
use std::{cell::RefCell, fmt, sync::Arc, time::Instant};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestError {
    pub stage: &'static str,
    pub code: &'static str,
    pub safe_detail: String,
    pub causes: Vec<String>,
    pub request_bytes: usize,
    pub elapsed_ms: u64,
    pub status: Option<u16>,
    pub request_id: Option<String>,
    pub step: u32,
    pub attempt: u32,
    pub retryable: bool,
    pub partial: bool,
}

impl fmt::Display for RequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} [{}:{} · 第 {} 轮/尝试 {} · {} B · {} ms",
            self.safe_detail,
            self.stage,
            self.code,
            self.step,
            self.attempt,
            self.request_bytes,
            self.elapsed_ms
        )?;
        if let Some(status) = self.status {
            write!(formatter, " · HTTP {status}")?;
        }
        if let Some(id) = &self.request_id {
            write!(formatter, " · requestId={id}")?;
        }
        formatter.write_str("]")
    }
}
impl std::error::Error for RequestError {}

#[derive(Clone)]
pub struct FailedDraft {
    pub question: String,
    pub partial_text: String,
    pub transaction_state: &'static str,
    display: String,
}
impl fmt::Display for FailedDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.display)
    }
}
impl fmt::Debug for FailedDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FailedDraft(<private>)")
    }
}
impl FailedDraft {
    pub(super) fn attach(
        error: anyhow::Error,
        question: &str,
        partial_text: String,
        proposed: bool,
    ) -> anyhow::Error {
        let draft = Self {
            question: question.to_owned(),
            partial_text,
            transaction_state: if proposed {
                "pendingReview"
            } else {
                "notApplied"
            },
            display: error.to_string(),
        };
        error.context(draft)
    }
}

#[derive(Clone, Serialize)]
#[serde(
    tag = "type",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Detail {
    UsageLogUnavailable,
    TurnFailed {
        save_state: &'static str,
        transaction_state: &'static str,
        has_partial_text: bool,
    },
    Error(RequestError),
    Retry {
        reason: &'static str,
        delay_ms: u64,
    },
    ToolState {
        call_id: String,
        state: &'static str,
        duration_ms: u64,
        truncated: bool,
        next_offset: Option<u64>,
        local_cache_hit: bool,
    },
    Context {
        request_bytes: usize,
        original_bytes: usize,
        limit_bytes: usize,
        stale: usize,
        duplicates: usize,
        compacted: bool,
        memory_rows: usize,
        semantic: bool,
        input_tokens_limit: usize,
    },
    Usage {
        usage: Usage,
    },
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub version: u8,
    pub step: u32,
    pub attempt: u32,
    pub summary: bool,
    #[serde(flatten)]
    pub detail: Detail,
}
pub type Observer = Arc<dyn Fn(Diagnostic) + Send + Sync>;

#[derive(Default)]
pub(super) struct Trace {
    pub signatures: serde_json::Value,
    pub observer: Option<Observer>,
    pub step: u32,
    pub attempt: u32,
    pub summary: bool,
}
tokio::task_local! {pub(super) static TRACE: RefCell<Trace>;}

pub(super) fn update(operation: impl FnOnce(&mut Trace)) {
    let _ = TRACE.try_with(|trace| operation(&mut trace.borrow_mut()));
}
pub(crate) fn report(detail: Detail) {
    let _ = TRACE.try_with(|trace| {
        let trace = trace.borrow();
        if let Some(observer) = &trace.observer {
            observer(Diagnostic {
                version: 1,
                step: trace.step,
                attempt: trace.attempt,
                summary: trace.summary,
                detail,
            });
        }
    });
}
pub(super) fn context(stats: ContextStats) {
    report(Detail::Context {
        request_bytes: stats.used,
        original_bytes: stats.original,
        limit_bytes: stats.limit,
        stale: stats.stale,
        duplicates: stats.duplicates,
        compacted: stats.compacted,
        memory_rows: stats.memory_rows,
        semantic: stats.semantic,
        input_tokens_limit: stats.input_tokens_limit,
    });
}

pub(super) struct Attempt {
    pub started: Instant,
    pub bytes: usize,
    pub status: Option<u16>,
    pub id: Option<String>,
    pub partial: bool,
}
impl Attempt {
    pub fn new(bytes: usize) -> Self {
        Self {
            started: Instant::now(),
            bytes,
            status: None,
            id: None,
            partial: false,
        }
    }
    pub fn failure(
        &self,
        stage: &'static str,
        code: &'static str,
        detail: impl Into<String>,
        retryable: bool,
    ) -> RequestError {
        self.failure_with_causes(stage, code, detail, retryable, Vec::new())
    }
    pub fn failure_with_causes(
        &self,
        stage: &'static str,
        code: &'static str,
        detail: impl Into<String>,
        retryable: bool,
        causes: Vec<String>,
    ) -> RequestError {
        let (step, attempt) = TRACE
            .try_with(|trace| {
                let trace = trace.borrow();
                (trace.step, trace.attempt)
            })
            .unwrap_or((1, 1));
        let error = RequestError {
            stage,
            code,
            safe_detail: detail.into(),
            causes,
            request_bytes: self.bytes,
            elapsed_ms: self.started.elapsed().as_millis() as u64,
            status: self.status,
            request_id: self.id.clone(),
            step,
            attempt: attempt.max(1),
            retryable,
            partial: self.partial,
        };
        report(Detail::Error(error.clone()));
        error
    }
}
