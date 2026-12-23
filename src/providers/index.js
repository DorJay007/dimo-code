import { randomUUID } from "node:crypto";
import { appendUsageRecord } from "../telemetry/usage.js";
import { buildBearerHeaderValue, fetchWithRetry, hasHeaderCaseInsensitive, joinBaseUrl, normalizeHeaders } from "./http.js";
import { streamOpenAiResponses } from "./openai-responses.js";
import { streamOpenAiCompatible } from "./openai-compatible.js";
import { streamAnthropic } from "./anthropic.js";
import { streamGemini } from "./gemini.js";

const STREAMERS = Object.freeze({
  openai_responses: streamOpenAiResponses,
  openai_compatible: streamOpenAiCompatible,
  anthropic: streamAnthropic,
  gemini_ai_studio: streamGemini
});

export async function streamModelTurn({
  provider,
  model,
  system = "",
  messages = [],
  tools = [],
  thinking = "medium",
  sessionId = "",
  endpointTag = "cli-chat",
  maxTokens,
  timeoutMs = 180000,
  signal,
  onEvent
}) {
  if (!provider) throw new Error("No BYOK provider configured. Run `dimo-code config init` or set DIMO_CODE_API_KEY / OPENAI_API_KEY.");
  const fn = STREAMERS[provider.type];
  if (!fn) throw new Error(`Unsupported provider type: ${provider.type}`);
  if (!model) throw new Error(`No model selected for provider "${provider.id}".`);

  const startedAt = Date.now();
  const rid = randomUUID().slice(0, 12);
  const result = await fn({
    provider,
    model,
    system,
    messages,
    tools,
    thinking,
    sessionId,
    maxTokens,
    timeoutMs,
    signal,
    onEvent
  });
  const elapsedMs = Date.now() - startedAt;

  appendUsageRecord({
    rid,
    ep: endpointTag,
    conv: sessionId,
    model,
    type: provider.type,
    tools: tools.length,
    usage: result.usage,
    toolCalls: result.toolCalls.length,
    ms: elapsedMs
  });

  return { ...result, elapsedMs, rid };
}

export async function completeText({
  provider,
  model,
  system = "",
  prompt = "",
  messages,
  thinking = "off",
  sessionId = "",
  endpointTag = "cli-aux",
  maxTokens = 2048,
  timeoutMs = 90000,
  signal
}) {
  const msgs = Array.isArray(messages) ? messages : [{ role: "user", content: String(prompt || "") }];
  const res = await streamModelTurn({
    provider,
    model,
    system,
    messages: msgs,
    tools: [],
    thinking,
    sessionId,
    endpointTag,
    maxTokens,
    timeoutMs,
    signal
  });
  return res.text.trim();
}

export async function fetchProviderModels(provider, { timeoutMs = 20000 } = {}) {
  if (!provider?.baseUrl) throw new Error("Provider baseUrl is missing");
  const headers = normalizeHeaders(provider.headers);

  if (provider.type === "gemini_ai_studio") {
    const base = provider.baseUrl.replace(/\/+$/, "");
    const prefix = /\/v1(beta)?$/i.test(base) ? base : `${base}/v1beta`;
    const url = provider.apiKey && !hasHeaderCaseInsensitive(headers, "x-goog-api-key")
      ? `${prefix}/models?key=${encodeURIComponent(provider.apiKey)}`
      : `${prefix}/models`;
    const res = await fetchWithRetry(url, { method: "GET", headers }, { timeoutMs, maxRetries: 0 });
    const json = await res.json();
    return (json?.models || []).map((m) => String(m.name || "").replace(/^models\//, "")).filter(Boolean).sort();
  }

  const url = joinBaseUrl(provider.baseUrl, "models");
  if (provider.type === "anthropic") {
    if (!hasHeaderCaseInsensitive(headers, "anthropic-version")) headers["anthropic-version"] = "2023-06-01";
    if (provider.apiKey && !hasHeaderCaseInsensitive(headers, "x-api-key")) headers["x-api-key"] = provider.apiKey;
  } else if (provider.apiKey && !hasHeaderCaseInsensitive(headers, "authorization")) {
    headers["authorization"] = buildBearerHeaderValue(provider.apiKey);
  }
  const res = await fetchWithRetry(url, { method: "GET", headers }, { timeoutMs, maxRetries: 0 });
  const json = await res.json();
  const list = Array.isArray(json?.data) ? json.data : Array.isArray(json?.models) ? json.models : [];
  return list.map((m) => (typeof m === "string" ? m : String(m?.id || m?.name || ""))).filter(Boolean).sort();
}
