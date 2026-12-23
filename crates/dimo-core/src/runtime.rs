use crate::config::{Protocol::*, Provider};
use anyhow::{Result, anyhow, bail, ensure};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::time::Duration;

pub enum Event<'a> {
    Text(&'a str),
    Thinking(&'a str),
    Usage(Usage),
}

#[derive(Default, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: u64,
    pub cached_tokens: u64,
    pub output_tokens: u64,
}

impl Usage {
    fn update(&mut self, protocol: crate::config::Protocol, frame: &Value) -> bool {
        let u = match protocol {
            OpenaiResponses => &frame["response"]["usage"],
            GeminiAiStudio => &frame["usageMetadata"],
            Anthropic if frame["message"]["usage"].is_object() => &frame["message"]["usage"],
            _ => &frame["usage"],
        };
        if !u.is_object() {
            return false;
        }
        let (input, cached, output) = match protocol {
            OpenaiResponses => (
                "input_tokens",
                "/input_tokens_details/cached_tokens",
                "output_tokens",
            ),
            OpenaiCompatible => (
                "prompt_tokens",
                "/prompt_tokens_details/cached_tokens",
                "completion_tokens",
            ),
            GeminiAiStudio => (
                "promptTokenCount",
                "/cachedContentTokenCount",
                "candidatesTokenCount",
            ),
            Anthropic => ("input_tokens", "/cache_read_input_tokens", "output_tokens"),
        };
        if let Some(n) = u
            .pointer(cached)
            .and_then(Value::as_u64)
            .or_else(|| u["prompt_cache_hit_tokens"].as_u64())
        {
            self.cached_tokens = n;
        }
        if let Some(n) = u[input].as_u64() {
            self.input_tokens = if protocol == Anthropic {
                n.saturating_add(self.cached_tokens).saturating_add(
                    u["cache_creation_input_tokens"]
                        .as_u64()
                        .unwrap_or_default(),
                )
            } else {
                n
            };
        }
        if let Some(n) = u[output].as_u64() {
            self.output_tokens = n;
        }
        true
    }
}
pub struct Turn<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub thinking: &'a str,
    pub messages: &'a [Value],
    pub timeout: Duration,
}

pub trait TextProvider {
    fn stream(
        &self,
        turn: Turn<'_>,
        emit: impl FnMut(Event<'_>) -> Result<()>,
    ) -> impl Future<Output = Result<()>>;
}

/// Keep incomplete turns out of the session, including cancellation by dropping this future.
pub async fn run(
    provider: &impl TextProvider,
    turn: Turn<'_>,
    mut emit: impl FnMut(Event<'_>) -> Result<()>,
) -> Result<String> {
    ensure!(!turn.model.is_empty(), "请指定模型");
    let mut text = String::new();
    provider
        .stream(turn, |event| {
            if let Event::Text(s) = event {
                ensure!(text.len() + s.len() <= 16 * 1024 * 1024, "回答超出限制");
                text.push_str(s);
            }
            emit(event)
        })
        .await?;
    ensure!(!text.is_empty(), "未收到文本回答");
    Ok(text)
}

impl Provider {
    fn request(&self, t: &Turn<'_>) -> Result<reqwest::RequestBuilder> {
        ensure!(self.ready(), "请设置 DIMO_CODE_API_KEY 或配置供应商");
        let base = self.base_url.trim_end_matches('/');
        let url = reqwest::Url::parse(base).map_err(|_| anyhow!("无效的 Base URL"))?;
        ensure!(
            url.scheme() == "https"
                || (url.scheme() == "http"
                    && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
            "非本机连接必须使用 HTTPS"
        );
        ensure!(
            url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none(),
            "Base URL 不允许携带参数或凭据"
        );
        let mut messages = Vec::new();
        for m in t.messages {
            ensure!(
                matches!(m["role"].as_str(), Some("user" | "assistant"))
                    && m["content"].is_string()
                    && ["attachments", "toolCalls", "tool_calls"]
                        .iter()
                        .all(|k| m[*k].is_null() || m[*k] == json!([])),
                "目前仅支持纯文本会话"
            );
            messages.push(json!({"role":m["role"],"content":m["content"]}));
        }
        let mut body = self.request_defaults.clone();
        ensure!(
            ![
                "tools",
                "functions",
                "tool_choice",
                "previous_response_id",
                "conversation"
            ]
            .iter()
            .any(|k| body.contains_key(*k)),
            "暂不支持工具或远程会话配置"
        );
        body.insert("model".into(), json!(t.model));
        body.insert("stream".into(), json!(true));
        let (endpoint, auth) = match self.protocol {
            OpenaiResponses => {
                body.insert("instructions".into(), json!(t.system));
                body.insert("input".into(), Value::Array(messages));
                if t.thinking != "off" {
                    body.entry("reasoning")
                        .or_insert_with(|| json!({"effort":t.thinking,"summary":"auto"}));
                }
                (format!("{base}/responses"), "authorization")
            }
            OpenaiCompatible => {
                body.entry("stream_options")
                    .or_insert_with(|| json!({"include_usage":true}));
                messages.insert(0, json!({"role":"system","content":t.system}));
                body.insert("messages".into(), Value::Array(messages));
                (format!("{base}/chat/completions"), "authorization")
            }
            Anthropic => {
                let budget = match t.thinking {
                    "low" => 2048,
                    "medium" => 6144,
                    "high" => 12288,
                    "xhigh" => 24576,
                    _ => 0,
                };
                if budget > 0 {
                    body.entry("thinking")
                        .or_insert_with(|| json!({"type":"enabled","budget_tokens":budget}));
                    body.remove("temperature");
                }
                let max = body
                    .get("max_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(8192)
                    .max(budget + 4096);
                body.insert("max_tokens".into(), json!(max));
                body.insert("system".into(), json!(t.system));
                body.insert("messages".into(), Value::Array(messages));
                (format!("{base}/messages"), "x-api-key")
            }
            GeminiAiStudio => {
                body.remove("model");
                body.remove("stream");
                let contents = messages
                    .iter()
                    .map(|m| {
                        let role = if m["role"] == "user" { "user" } else { "model" };
                        json!({"role":role,"parts":[{"text":m["content"]}]})
                    })
                    .collect();
                body.insert("contents".into(), Value::Array(contents));
                body.insert(
                    "systemInstruction".into(),
                    json!({"parts":[{"text":t.system}]}),
                );
                let model = t.model.trim_start_matches("models/");
                ensure!(
                    !model.is_empty()
                        && model
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)),
                    "模型名无效"
                );
                let version = if base.ends_with("/v1") || base.ends_with("/v1beta") {
                    ""
                } else {
                    "/v1beta"
                };
                (
                    format!("{base}{version}/models/{model}:streamGenerateContent?alt=sse"),
                    "x-goog-api-key",
                )
            }
        };
        let client = reqwest::Client::builder()
            .timeout(t.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| anyhow!("HTTP 初始化失败"))?;
        let mut req = client
            .post(endpoint)
            .header("accept", "text/event-stream")
            .json(&body);
        for (key, val) in &self.headers {
            req = req.header(key, val);
        }
        let has = |name: &str| self.headers.keys().any(|k| k.eq_ignore_ascii_case(name));
        if self.protocol == Anthropic && !has("anthropic-version") {
            req = req.header("anthropic-version", "2023-06-01");
        }
        if !has(auth) && !has("authorization") && !self.api_key.is_empty() {
            req = if auth == "authorization" {
                req.bearer_auth(&self.api_key)
            } else {
                req.header(auth, &self.api_key)
            };
        }
        Ok(req)
    }
}

impl TextProvider for Provider {
    async fn stream(
        &self,
        t: Turn<'_>,
        mut emit: impl FnMut(Event<'_>) -> Result<()>,
    ) -> Result<()> {
        let res = self.request(&t)?.send().await.map_err(|e| {
            if e.is_timeout() {
                anyhow!("请求超时")
            } else {
                anyhow!("请求失败，请检查网络及配置")
            }
        })?;
        ensure!(
            res.status().is_success(),
            "供应商 HTTP {}",
            res.status().as_u16()
        );
        let mut stream = res.bytes_stream().eventsource();
        let mut usage = Usage::default();
        let mut stopped = false;
        let mut saw_text = false;
        while let Some(frame) = stream.next().await {
            let frame = frame.map_err(|_| anyhow!("SSE 读取失败"))?;
            if self.protocol == OpenaiCompatible && frame.data.trim() == "[DONE]" {
                return Ok(());
            }
            let v: Value =
                serde_json::from_str(&frame.data).map_err(|_| anyhow!("无效的流式 JSON"))?;
            let kind = v["type"].as_str().unwrap_or(&frame.event);
            ensure!(
                v["error"].is_null()
                    && !matches!(kind, "error" | "response.failed" | "response.incomplete"),
                "供应商返回错误或回答不完整"
            );
            if usage.update(self.protocol, &v) {
                emit(Event::Usage(usage))?;
            }
            match self.protocol {
                OpenaiResponses => match kind {
                    "response.output_text.delta" => {
                        saw_text |= v["delta"].as_str().is_some_and(|s| !s.is_empty());
                        emit(Event::Text(v["delta"].as_str().unwrap_or_default()))?
                    }
                    "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                        emit(Event::Thinking(v["delta"].as_str().unwrap_or_default()))?
                    }
                    "response.completed" => {
                        let response = &v["response"];
                        ensure!(
                            response["status"].is_null() || response["status"] == "completed",
                            "回答不完整"
                        );
                        for item in response["output"].as_array().into_iter().flatten() {
                            ensure!(item["type"] != "function_call", "尚未开放工具");
                            if !saw_text && item["type"] == "message" {
                                for part in item["content"].as_array().into_iter().flatten() {
                                    if part["type"] == "output_text"
                                        && let Some(text) = part["text"].as_str()
                                    {
                                        emit(Event::Text(text))?;
                                    }
                                }
                            }
                        }
                        return Ok(());
                    }
                    _ => ensure!(
                        !kind.contains("function_call") && v["item"]["type"] != "function_call",
                        "尚未开放工具"
                    ),
                },
                OpenaiCompatible => {
                    let c = &v["choices"][0];
                    let d = &c["delta"];
                    ensure!(
                        d["tool_calls"].is_null() && d["function_call"].is_null(),
                        "尚未开放工具"
                    );
                    if let Some(s) = d["reasoning_content"].as_str() {
                        emit(Event::Thinking(s))?;
                    }
                    if let Some(s) = d["content"].as_str() {
                        emit(Event::Text(s))?;
                    }
                    if !c["finish_reason"].is_null() {
                        ensure!(c["finish_reason"] == "stop", "回答不完整");
                        // The usage-only frame normally follows finish_reason.
                        stopped = true;
                    }
                }
                Anthropic => {
                    if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                        ensure!(matches!(reason, "end_turn" | "stop_sequence"), "回答不完整");
                    }
                    ensure!(v["content_block"]["type"] != "tool_use", "尚未开放工具");
                    if let Some(s) = v["delta"]["thinking"].as_str() {
                        emit(Event::Thinking(s))?;
                    }
                    if let Some(s) = v["delta"]["text"].as_str() {
                        emit(Event::Text(s))?;
                    }
                    if kind == "message_stop" {
                        return Ok(());
                    }
                }
                GeminiAiStudio => {
                    let c = &v["candidates"][0];
                    if let Some(parts) = c["content"]["parts"].as_array() {
                        for p in parts {
                            ensure!(p["functionCall"].is_null(), "尚未开放工具");
                            if let Some(s) = p["text"].as_str() {
                                emit(if p["thought"] == true {
                                    Event::Thinking(s)
                                } else {
                                    Event::Text(s)
                                })?;
                            }
                        }
                    }
                    if !c["finishReason"].is_null() {
                        ensure!(c["finishReason"] == "STOP", "回答不完整");
                        return Ok(());
                    }
                }
            }
        }
        if stopped {
            Ok(())
        } else {
            bail!("响应提前结束")
        }
    }
}
