import { randomUUID } from "node:crypto";
import { hydrateAttachmentBase64 } from "../context/attachments.js";
import { buildBearerHeaderValue, fetchWithRetry, hasHeaderCaseInsensitive, joinBaseUrl, normalizeHeaders } from "./http.js";
import { parseSseStream, safeJsonParse } from "./sse.js";

function buildChatMessages(system, messages) {
  const out = [];
  if (system) out.push({ role: "system", content: String(system) });
  for (const msg of messages || []) {
    if (!msg) continue;
    if (msg.role === "user") {
      const mediaAtts = (msg.attachments || []).filter((a) => a.kind === "image" || a.kind === "pdf");
      if (mediaAtts.length > 0) {
        const parts = [{ type: "text", text: String(msg.content || "") }];
        for (const att of mediaAtts) {
          const b64 = hydrateAttachmentBase64(att);
          if (!b64) continue;
          if (att.kind === "image") {
            parts.push({
              type: "image_url",
              image_url: { url: `data:${att.mimeType || "image/png"};base64,${b64}` }
            });
          } else if (att.kind === "pdf") {
            parts.push({
              type: "file",
              file: { filename: att.name || "document.pdf", file_data: `data:application/pdf;base64,${b64}` }
            });
          }
        }
        out.push({ role: "user", content: parts });
      } else {
        out.push({ role: "user", content: String(msg.content || "") });
      }
    } else if (msg.role === "assistant") {
      const entry = { role: "assistant", content: msg.content ? String(msg.content) : null };
      if (Array.isArray(msg.toolCalls) && msg.toolCalls.length) {
        entry.tool_calls = msg.toolCalls.map((tc) => ({
          id: tc.id,
          type: "function",
          function: {
            name: tc.name,
            arguments: typeof tc.arguments === "string" ? tc.arguments : JSON.stringify(tc.arguments || {})
          }
        }));
      }
      out.push(entry);
    } else if (msg.role === "tool") {
      out.push({
        role: "tool",
        tool_call_id: msg.toolCallId,
        content: String(msg.content ?? "")
      });
    }
  }
  return out;
}

export async function streamOpenAiCompatible({
  provider,
  model,
  system,
  messages,
  tools,
  maxTokens,
  timeoutMs,
  signal,
  onEvent
}) {
  const url = joinBaseUrl(provider.baseUrl, "chat/completions");
  const headers = normalizeHeaders(provider.headers);
  headers["content-type"] = "application/json";
  headers["accept"] = "text/event-stream";
  if (provider.apiKey && !hasHeaderCaseInsensitive(headers, "authorization")) {
    headers["authorization"] = buildBearerHeaderValue(provider.apiKey);
  }

  const defaults = provider.requestDefaults && typeof provider.requestDefaults === "object" ? { ...provider.requestDefaults } : {};
  const payload = {
    ...defaults,
    model,
    messages: buildChatMessages(system, messages),
    stream: true,
    stream_options: { include_usage: true }
  };

  if (tools && tools.length) {
    payload.tools = tools.map((t) => ({
      type: "function",
      function: {
        name: t.name,
        description: t.description || "",
        parameters: t.parameters || { type: "object", properties: {} }
      }
    }));
    payload.tool_choice = "auto";
  }
  if (maxTokens && !payload.max_tokens && !payload.max_completion_tokens) {
    payload.max_tokens = maxTokens;
  }

  let res;
  try {
    res = await fetchWithRetry(url, { method: "POST", headers, body: JSON.stringify(payload) }, { timeoutMs, signal });
  } catch (err) {
    // Some OpenAI-compatible gateways reject stream_options
    if (err?.status === 400 || err?.status === 422) {
      delete payload.stream_options;
      res = await fetchWithRetry(url, { method: "POST", headers, body: JSON.stringify(payload) }, { timeoutMs, signal });
    } else {
      throw err;
    }
  }

  let text = "";
  let thinkingText = "";
  let stopReason = "end_turn";
  let usage = null;
  const callsByIdx = new Map();

  const contentType = String(res.headers.get("content-type") || "").toLowerCase();
  if (contentType.includes("application/json")) {
    const json = await res.json();
    const choice = json?.choices?.[0];
    const msg = choice?.message || {};
    if (typeof msg.content === "string" && msg.content) {
      text = msg.content;
      onEvent?.({ type: "text_delta", text });
    }
    const tcs = (msg.tool_calls || []).map((tc) => ({
      id: tc.id || `call_${randomUUID().slice(0, 8)}`,
      name: tc.function?.name || "",
      arguments: safeJsonParse(tc.function?.arguments || "{}") ?? {}
    })).filter((c) => c.name);
    if (json?.usage) {
      usage = {
        inputTokens: Number(json.usage.prompt_tokens) || 0,
        cachedTokens: Number(json.usage.prompt_tokens_details?.cached_tokens) || 0,
        outputTokens: Number(json.usage.completion_tokens) || 0
      };
    }
    return {
      text,
      thinking: thinkingText,
      toolCalls: tcs,
      usage,
      stopReason: tcs.length ? "tool_use" : "end_turn"
    };
  }

  for await (const sse of parseSseStream(res.body, { signal })) {
    if (!sse.data || sse.data === "[DONE]") continue;
    const obj = safeJsonParse(sse.data);
    if (!obj) continue;

    if (obj.error) {
      throw new Error(`OpenAI stream error: ${obj.error.message || JSON.stringify(obj.error)}`);
    }

    if (obj.usage) {
      usage = {
        inputTokens: Number(obj.usage.prompt_tokens) || 0,
        cachedTokens: Number(obj.usage.prompt_tokens_details?.cached_tokens ?? obj.usage.prompt_cache_hit_tokens) || 0,
        outputTokens: Number(obj.usage.completion_tokens) || 0
      };
    }

    const choice = obj.choices?.[0];
    if (!choice) continue;
    const delta = choice.delta || {};

    if (typeof delta.content === "string" && delta.content) {
      text += delta.content;
      onEvent?.({ type: "text_delta", text: delta.content });
    }
    const rDelta = delta.reasoning_content ?? delta.reasoning ?? delta.thinking;
    if (typeof rDelta === "string" && rDelta) {
      thinkingText += rDelta;
      onEvent?.({ type: "thinking_delta", text: rDelta });
    }
    if (Array.isArray(delta.tool_calls)) {
      for (const tc of delta.tool_calls) {
        const idx = Number.isInteger(tc.index) ? tc.index : 0;
        let rec = callsByIdx.get(idx);
        if (!rec) {
          rec = { id: tc.id || `call_${randomUUID().slice(0, 8)}`, name: "", rawArgs: "" };
          callsByIdx.set(idx, rec);
        }
        if (tc.id) rec.id = tc.id;
        if (tc.function?.name) rec.name += tc.function.name;
        if (typeof tc.function?.arguments === "string") rec.rawArgs += tc.function.arguments;
      }
    }
    if (choice.finish_reason === "length") stopReason = "max_tokens";
    else if (choice.finish_reason === "tool_calls") stopReason = "tool_use";
  }

  const toolCalls = Array.from(callsByIdx.entries())
    .sort((a, b) => a[0] - b[0])
    .map(([, rec]) => ({
      id: rec.id,
      name: rec.name,
      arguments: safeJsonParse(rec.rawArgs || "{}") ?? { _raw: rec.rawArgs }
    }))
    .filter((c) => c.name);

  return {
    text,
    thinking: thinkingText,
    toolCalls,
    usage,
    stopReason: toolCalls.length ? "tool_use" : stopReason
  };
}
