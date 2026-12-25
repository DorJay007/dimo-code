use super::{
    Provider, Turn, context_error,
    diagnostics::{self, Attempt, Detail, RequestError, report},
};
use anyhow::Result;
use reqwest::{Client, RequestBuilder, Response};
use serde_json::Value;
use std::{
    error::Error,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Default TCP/TLS connection timeout (15s).
pub const DEFAULT_CONNECT_TIMEOUT_MS: u64 = 15_000;
/// Default response-header / first-byte timeout (45s): tolerates long model
/// reasoning while preventing half-open TCP/TLS sockets from stalling for 120s+.
pub const DEFAULT_FIRST_RESPONSE_MS: u64 = 45_000;
/// Default stream inter-chunk idle timeout (90s).
pub const DEFAULT_STREAM_IDLE_MS: u64 = 90_000;
/// Default bounded retry limit for pre-header transient transport/gateway failures.
pub const DEFAULT_MAX_TRANSPORT_RETRIES: u32 = 2;
/// Hard ceiling for user-configured retry counts.
const MAX_ALLOWED_RETRIES: u32 = 5;

fn backoff_delay_ms(retry_index: u32, base_ms: u64, cap_ms: u64) -> u64 {
    let exp = base_ms.saturating_mul(1u64 << retry_index.min(4)).min(cap_ms);
    let jitter_span = (exp / 4).clamp(10, 150);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let jitter = nanos.wrapping_add((retry_index as u64).wrapping_mul(37)) % (jitter_span + 1);
    exp.saturating_add(jitter).min(cap_ms.saturating_add(150))
}

pub(super) fn causes(error: &reqwest::Error) -> Vec<String> {
    let mut result = Vec::new();
    let mut source = error.source();
    while let Some(cause) = source {
        if result.len() == 8 {
            break;
        }
        let message = cause.to_string().to_ascii_lowercase();
        let kind = if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            format!("io:{:?}", io.kind())
        } else if message.contains("certificate") {
            "certificate".into()
        } else if message.contains("dns") {
            "dns".into()
        } else if message.contains("before message completed") {
            "incompleteMessage".into()
        } else if message.contains("timeout") || message.contains("timed out") {
            "timeout".into()
        } else {
            "transport".into()
        };
        result.push(kind);
        source = cause.source();
    }
    result
}

fn transport_error(attempt: &Attempt, error: reqwest::Error) -> RequestError {
    if error.is_builder() {
        return attempt.failure("build", "invalidRequest", "请求头或参数格式无效", false);
    }
    if error.is_timeout() {
        return if error.is_connect() {
            attempt.failure("connect", "connectTimeout", "连接超时", true)
        } else {
            attempt.failure("send", "totalTimeout", "请求总时限已到", false)
        };
    }
    let mut source = error.source();
    let mut code = if error.is_connect() {
        "connectFailed"
    } else {
        "sendFailed"
    };
    let mut detail = if error.is_connect() {
        "无法连接供应商"
    } else {
        "发送失败，未收到响应头；服务端是否已处理未知"
    };
    while let Some(cause) = source {
        let message = cause.to_string().to_ascii_lowercase();
        if message.contains("certificate") {
            code = "certificate";
            detail = "TLS 证书校验失败";
            break;
        }
        if message.contains("tls") || message.contains("ssl") || message.contains("unexpected eof") {
            code = "tls";
            detail = "TLS 握手或传输中断";
            break;
        }
        if message.contains("dns") || message.contains("lookup address") {
            code = "dns";
            detail = "域名解析失败";
            break;
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            use std::io::ErrorKind::*;
            match io.kind() {
                ConnectionRefused => {
                    code = "refused";
                    detail = "连接被拒绝";
                }
                ConnectionReset | ConnectionAborted | BrokenPipe => {
                    code = "reset";
                    detail = "连接被重置或中止";
                }
                UnexpectedEof => {
                    code = "earlyEof";
                    detail = "响应头前连接关闭";
                }
                _ => {}
            }
        }
        if message.contains("before message completed") {
            code = "earlyEof";
            detail = "响应头前连接关闭";
        }
        source = cause.source();
    }
    let retryable = matches!(code, "earlyEof" | "reset" | "tls")
        || (error.is_connect() && matches!(code, "refused" | "dns" | "connectFailed"));
    attempt.failure_with_causes(
        if error.is_connect() {
            "connect"
        } else {
            "send"
        },
        code,
        detail,
        retryable,
        causes(&error),
    )
}

fn request_id(response: &Response) -> Option<String> {
    ["x-request-id", "request-id", "x-amzn-requestid", "cf-ray"]
        .iter()
        .find_map(|key| {
            let value = response.headers().get(*key)?.to_str().ok()?;
            ((1..=96).contains(&value.len())
                && !value.starts_with("sk-")
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:".contains(&byte)))
            .then(|| value.to_owned())
        })
}

pub(super) fn provider_code(frame: &Value) -> Option<&'static str> {
    let value = frame
        .pointer("/response/incomplete_details/reason")
        .or_else(|| frame.pointer("/response/error/code"))
        .or_else(|| frame.pointer("/error/code"))
        .or_else(|| frame.pointer("/error/type"))?
        .as_str()?;
    [
        "invalid_api_key",
        "invalid_request_error",
        "insufficient_quota",
        "rate_limit_exceeded",
        "unsupported_parameter",
        "invalid_function_parameters",
        "max_output_tokens",
        "content_filter",
        "server_error",
        "overloaded_error",
    ]
    .into_iter()
    .find(|key| *key == value)
}

impl Provider {
    pub(super) fn http_client(&self) -> Result<&Client> {
        if let Some(client) = self.client.get() {
            return Ok(client);
        }
        let connect_ms = self
            .connect_timeout_ms
            .unwrap_or(DEFAULT_CONNECT_TIMEOUT_MS)
            .max(100);
        let client = Client::builder()
            .connect_timeout(Duration::from_millis(connect_ms))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| anyhow::anyhow!("HTTP 初始化失败"))?;
        let _ = self.client.set(client);
        self.client
            .get()
            .ok_or_else(|| anyhow::anyhow!("HTTP 初始化失败"))
    }

    pub(super) fn effective_stream_idle(&self, timeout: Duration) -> Duration {
        Duration::from_millis(self.stream_idle_ms.unwrap_or(DEFAULT_STREAM_IDLE_MS).max(1))
            .min(timeout)
    }

    pub(super) async fn headers(
        &self,
        builder: RequestBuilder,
        turn: &Turn<'_>,
        attempt: &mut Attempt,
        kind: super::RequestKind,
    ) -> Result<Response> {
        let (client, request) = builder.build_split();
        let request = request.map_err(|error| transport_error(attempt, error))?;
        let max_retries = self
            .max_retries
            .unwrap_or(DEFAULT_MAX_TRANSPORT_RETRIES)
            .min(MAX_ALLOWED_RETRIES);
        let deadline = Instant::now() + turn.timeout;
        let first_base = Duration::from_millis(
            self.first_response_ms
                .unwrap_or(DEFAULT_FIRST_RESPONSE_MS)
                .max(1),
        );
        let mut retries = 0u32;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(attempt
                    .failure("send", "totalTimeout", "请求总时限已到", false)
                    .into());
            }
            let outgoing = request
                .try_clone()
                .ok_or_else(|| attempt.failure("build", "notBuffered", "请求体不可复制", false))?;
            let first = first_base.min(remaining);
            let (failure, delay, cap_for_failure) =
                match tokio::time::timeout(first, client.execute(outgoing)).await {
                    Err(_) => (
                        attempt.failure(
                            "send",
                            "firstResponseTimeout",
                            "等待响应头超时（半开连接或上游无响应）",
                            true,
                        ),
                        Some(backoff_delay_ms(retries, 200, 2_000)),
                        max_retries,
                    ),
                    Ok(Err(error)) => (
                        transport_error(attempt, error),
                        Some(backoff_delay_ms(retries, 200, 2_000)),
                        max_retries,
                    ),
                    Ok(Ok(mut response)) => {
                        let status = response.status().as_u16();
                        attempt.status = Some(status);
                        attempt.id = request_id(&response).filter(|id| {
                            (self.api_key.is_empty() || !id.contains(&self.api_key))
                                && !self
                                    .headers
                                    .values()
                                    .any(|value| !value.is_empty() && id.contains(value))
                        });
                        if response.status().is_success() {
                            return Ok(response);
                        }
                        let retry_after_ms = response
                            .headers()
                            .get("retry-after")
                            .and_then(|header| header.to_str().ok())
                            .and_then(|value| value.parse::<u64>().ok())
                            .filter(|seconds| *seconds <= 5)
                            .map(|seconds| seconds * 1000);
                        let mut body = Vec::new();
                        let read = async {
                            while let Ok(Some(chunk)) = response.chunk().await {
                                if body.len() + chunk.len() > 32768 {
                                    break;
                                }
                                body.extend_from_slice(&chunk);
                            }
                        };
                        let _ = tokio::time::timeout(
                            Duration::from_secs(2).min(remaining),
                            read,
                        )
                        .await;
                        let frame = serde_json::from_slice(&body).unwrap_or(Value::Null);
                        if status == 400 {
                            let raw_lower = String::from_utf8_lossy(&body).to_ascii_lowercase();
                            if raw_lower.contains("prompt_cache_retention") {
                                return Err(attempt
                                    .failure(
                                        "http",
                                        "cacheRetentionUnsupported",
                                        "模型或中转不支持 prompt_cache_retention，将自动降级重试",
                                        false,
                                    )
                                    .into());
                            }
                        }
                        if status == 413
                            || (matches!(status, 400 | 422) && context_error(&frame))
                        {
                            return Err(attempt
                                .failure(
                                    "http",
                                    "contextRejected",
                                    super::ContextRejected.to_string(),
                                    false,
                                )
                                .into());
                        }
                        let code = provider_code(&frame).unwrap_or("httpStatus");
                        let transient_gateway =
                            matches!(status, 502 | 503 | 504) && code != "insufficient_quota";
                        let rate_limited = status == 429
                            && code != "insufficient_quota"
                            && (response.headers().get("retry-after").is_none()
                                || retry_after_ms.is_some_and(|ms| ms <= 2_000));
                        let retryable = transient_gateway || rate_limited;
                        let detail = match status {
                            401 | 403 => "供应商拒绝授权",
                            429 => "供应商限流或配额不足",
                            502 | 503 | 504 if transient_gateway => {
                                "上游网关临时异常，响应头前已安全重试"
                            }
                            500..=599 => "供应商或中转服务异常，未自动重放请求",
                            _ => "供应商拒绝请求",
                        };
                        let delay = if transient_gateway {
                            Some(
                                retry_after_ms
                                    .unwrap_or_else(|| backoff_delay_ms(retries, 250, 2_000)),
                            )
                        } else if rate_limited {
                            Some(retry_after_ms.unwrap_or(300))
                        } else {
                            None
                        };
                        let cap = if rate_limited {
                            max_retries.min(1)
                        } else {
                            max_retries
                        };
                        (attempt.failure("http", code, detail, retryable), delay, cap)
                    }
                };
            let delay_ms = delay.unwrap_or_default();
            let remaining_after = deadline.saturating_duration_since(Instant::now());
            if retries >= cap_for_failure
                || kind == super::RequestKind::Summary
                || !failure.retryable
                || turn.budget.retrying
                || Duration::from_millis(delay_ms) >= remaining_after
            {
                return Err(failure.into());
            }
            report(Detail::Retry {
                reason: failure.code,
                delay_ms,
            });
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let recheck_left = deadline.saturating_duration_since(Instant::now());
            tokio::time::timeout(recheck_left, turn.policy.check_egress(turn.messages))
                .await
                .map_err(|_| {
                    attempt.failure(
                        "authorization",
                        "recheckTimeout",
                        "重试前授权复核超时",
                        false,
                    )
                })??;
            retries += 1;
            diagnostics::update(|trace| trace.attempt += 1);
            *attempt = Attempt::new(attempt.bytes);
        }
    }
}
