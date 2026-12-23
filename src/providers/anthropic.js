import { randomUUID } from "node:crypto";
import { hydrateAttachmentBase64 } from "../context/attachments.js";
import { fetchWithRetry, hasHeaderCaseInsensitive, joinBaseUrl, normalizeHeaders } from "./http.js";
import { parseSseStream, safeJsonParse } from "./sse.js";

function buildAnthropicMessages(messages) {
  const out = [];
  const pushOrMerge = (role, blocks) => {
    const prev = out[out.length - 1];
    if (prev && prev.role === role && Array.isArray(prev.content)) {
      prev.content.push(...blocks);
    } else {
      out.push({ role, content: blocks });
    }
  };

  for (const msg of messages || []) {
    if (!msg) continue;
    if (msg.role === "user") {
      const blocks = [];
      for (const att of msg.attachments || []) {
        const b64 = hydrateAttachmentBase64(att);
        if (!b64) continue;
        if (att.kind === "image") {
          blocks.push({
            type: "image",
            source: { type: "base64", media_type: att.mimeType || "image/png", data: b64 }
          });
        } else if (att.kind === "pdf") {
          blocks.push({
            type: "document",
            source: { type: "base64", media_type: "application/pdf", data: b64 }
          });
        }
      }
      blocks.push({ type: "text", text: String(msg.content || "") });
      pushOrMerge("user", blocks);
    } else if (msg.role === "assistant") {
      const blocks = [];
      if (msg.content) blocks.push({ type: "text", text: String(msg.content) });
      for (const tc of msg.toolCalls || []) {
        blocks.push({
          type: "tool_use",
          id: tc.id,
          name: tc.name,
          input: tc.arguments && typeof tc.arguments === "object" ? tc.arguments : {}
        });
      }
      if (blocks.length) pushOrMerge("assistant", blocks);
    } else if (msg.role === "tool") {
      pushOrMerge("user", [{
        type: "tool_result",
        tool_use_id: msg.toolCallId,
        content: String(msg.content ?? ""),
        ...(msg.isError ? { is_error: true } : {})
      }]);
    }
  }

  // Add ephemeral cache breakpoint near end of history for multi-turn prompt caching
  if (out.length >= 2) {
    const target = out[out.length - 2];
    if (Array.isArray(target.content) && target.content.length) {
      const lastBlock = target.content[target.content.length - 1];
      if (lastBlock && typeof lastBlock === "object") {
        lastBlock.cache_control = { type: "ephemeral" };
      }
    }
  }
  return out;
}

function mapThinkingBudget(thinking) {
  const map = { low: 2048, medium: 6144, high: 12288, xhigh: 24576 };
  return map[thinking] || 0;
}

export async function streamAnthropic({
  provider,
  model,
  system,
  messages,
  tools,
  thinking,
  maxTokens = 8192,
  timeoutMs,
  signal,
  onEvent
}) {
  const url = joinBaseUrl(provider.baseUrl, "messages");
  const headers = normalizeHeaders(provider.headers);
  headers["content-type"] = "application/json";
  headers["accept"] = "text/event-stream";
  if (!hasHeaderCaseInsensitive(headers, "anthropic-version")) {
    headers["anthropic-version"] = "2023-06-01";
  }
  if (provider.apiKey && !hasHeaderCaseInsensitive(headers, "x-api-key") && !hasHeaderCaseInsensitive(headers, "authorization")) {
    headers["x-api-key"] = provider.apiKey;
  }

  const defaults = provider.requestDefaults && typeof provider.requestDefaults === "object" ? { ...provider.requestDefaults } : {};
  const thinkingBudget = mapThinkingBudget(thinking);
  const resolvedMaxTokens = Math.max(
    Number(defaults.max_tokens) || maxTokens,
    thinkingBudget ? thinkingBudget + 4096 : 0
  );

  const payload = {
    ...defaults,
    model,
    max_tokens: resolvedMaxTokens,
    messages: buildAnthropicMessages(messages),
    stream: true
  };

  if (system) {
    payload.system = [{ type: "text", text: String(system), cache_control: { type: "ephemeral" } }];
  }
  if (tools && tools.length) {
    payload.tools = tools.map((t, idx) => ({
      name: t.name,
      description: t.description || "",
      input_schema: t.parameters || { type: "object", properties: {} },
      ...(idx === tools.length - 1 ? { cache_control: { type: "ephemeral" } } : {})
    }));
  }
  if (thinkingBudget > 0 && !payload.thinking) {
    payload.thinking = { type: "enabled", budget_tokens: thinkingBudget };
    delete payload.temperature;
  }

  let res;
  try {
    res = await fetchWithRetry(url, { method: "POST", headers, body: JSON.stringify(payload) }, { timeoutMs, signal });
  } catch (err) {
    // Fallback for proxies rejecting thinking or cache_control
    if (err?.status === 400 || err?.status === 422) {
      delete payload.thinking;
      if (Array.isArray(payload.system)) {
        payload.system = payload.system.map(({ cache_control, ...rest }) => rest);
      }
      if (Array.isArray(payload.tools)) {
        payload.tools = payload.tools.map(({ cache_control, ...rest }) => rest);
      }
      res = await fetchWithRetry(url, { method: "POST", headers, body: JSON.stringify(payload) }, { timeoutMs, signal });
    } else {
      throw err;
    }
  }

  let text = "";
  let thinkingText = "";
  let stopReason = "end_turn";
  const usage = { inputTokens: 0, cachedTokens: 0, outputTokens: 0 };
  let sawUsage = false;
  const blocks = new Map();
  const toolCalls = [];

  for await (const sse of parseSseStream(res.body, { signal })) {
    if (!sse.data) continue;
    const obj = safeJsonParse(sse.data);
    if (!obj) continue;
    const ev = obj.type || sse.event;

    if (ev === "error") {
      throw new Error(`Anthropic stream error: ${obj.error?.message || JSON.stringify(obj.error || obj)}`);
    }

    if (ev === "message_start" && obj.message?.usage) {
      const u = obj.message.usage;
      sawUsage = true;
      const cacheRead = Number(u.cache_read_input_tokens) || 0;
      const cacheCreate = Number(u.cache_creation_input_tokens) || 0;
      usage.inputTokens = (Number(u.input_tokens) || 0) + cacheRead + cacheCreate;
      usage.cachedTokens = cacheRead;
      usage.outputTokens = Number(u.output_tokens) || 0;
    } else if (ev === "content_block_start") {
      const idx = obj.index ?? blocks.size;
      const blk = obj.content_block || {};
      if (blk.type === "tool_use") {
        const rec = { id: blk.id || `toolu_${randomUUID().slice(0, 8)}`, name: blk.name || "", rawJson: "" };
        blocks.set(idx, { type: "tool_use", rec });
      } else {
        blocks.set(idx, { type: blk.type || "text" });
      }
    } else if (ev === "content_block_delta") {
      const idx = obj.index ?? 0;
      const d = obj.delta || {};
      if (d.type === "text_delta" && typeof d.text === "string") {
        text += d.text;
        onEvent?.({ type: "text_delta", text: d.text });
      } else if (d.type === "thinking_delta" && typeof d.thinking === "string") {
        thinkingText += d.thinking;
        onEvent?.({ type: "thinking_delta", text: d.thinking });
      } else if (d.type === "input_json_delta" && typeof d.partial_json === "string") {
        const entry = blocks.get(idx);
        if (entry?.rec) entry.rec.rawJson += d.partial_json;
      }
    } else if (ev === "content_block_stop") {
      const entry = blocks.get(obj.index);
      if (entry?.type === "tool_use" && entry.rec) {
        toolCalls.push({
          id: entry.rec.id,
          name: entry.rec.name,
          arguments: safeJsonParse(entry.rec.rawJson || "{}") ?? { _raw: entry.rec.rawJson }
        });
      }
    } else if (ev === "message_delta") {
      if (obj.delta?.stop_reason === "max_tokens") stopReason = "max_tokens";
      else if (obj.delta?.stop_reason === "tool_use") stopReason = "tool_use";
      if (obj.usage?.output_tokens !== undefined) {
        sawUsage = true;
        usage.outputTokens = Number(obj.usage.output_tokens) || usage.outputTokens;
      }
    }
  }

  return {
    text,
    thinking: thinkingText,
    toolCalls,
    usage: sawUsage ? usage : null,
    stopReason: toolCalls.length ? "tool_use" : stopReason
  };
}
