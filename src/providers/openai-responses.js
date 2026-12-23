import { randomUUID } from "node:crypto";
import { hydrateAttachmentBase64 } from "../context/attachments.js";
import { buildBearerHeaderValue, fetchWithRetry, hasHeaderCaseInsensitive, joinBaseUrl, normalizeHeaders } from "./http.js";
import { parseSseStream, safeJsonParse } from "./sse.js";

function normalizeStrictSchema(schema) {
  if (!schema || typeof schema !== "object") return { type: "object", properties: {}, required: [], additionalProperties: false };
  const copy = Array.isArray(schema) ? schema.map(normalizeStrictSchema) : { ...schema };
  if (Array.isArray(copy)) return copy;
  if (copy.type === "object" || copy.properties) {
    copy.type = "object";
    const props = copy.properties && typeof copy.properties === "object" ? copy.properties : {};
    const normProps = {};
    for (const [k, v] of Object.entries(props)) {
      normProps[k] = normalizeStrictSchema(v);
    }
    copy.properties = normProps;
    if (copy.additionalProperties === undefined) copy.additionalProperties = false;
  }
  if (copy.items) copy.items = normalizeStrictSchema(copy.items);
  return copy;
}

function buildResponsesInput(messages) {
  const input = [];
  for (const msg of messages || []) {
    if (!msg) continue;
    if (msg.role === "user") {
      const parts = [{ type: "input_text", text: String(msg.content || "") }];
      for (const att of msg.attachments || []) {
        const b64 = hydrateAttachmentBase64(att);
        if (!b64) continue;
        if (att.kind === "image") {
          parts.push({
            type: "input_image",
            image_url: `data:${att.mimeType || "image/png"};base64,${b64}`
          });
        } else if (att.kind === "pdf") {
          parts.push({
            type: "input_file",
            filename: att.name || "document.pdf",
            file_data: `data:application/pdf;base64,${b64}`
          });
        }
      }
      input.push({
        type: "message",
        role: "user",
        content: parts
      });
    } else if (msg.role === "assistant") {
      const text = String(msg.content || "");
      if (text) {
        input.push({
          type: "message",
          role: "assistant",
          content: [{ type: "output_text", text }]
        });
      }
      for (const tc of msg.toolCalls || []) {
        input.push({
          type: "function_call",
          call_id: tc.id,
          name: tc.name,
          arguments: typeof tc.arguments === "string" ? tc.arguments : JSON.stringify(tc.arguments || {})
        });
      }
    } else if (msg.role === "tool") {
      input.push({
        type: "function_call_output",
        call_id: msg.toolCallId,
        output: String(msg.content ?? "")
      });
    }
  }
  return input;
}

function buildResponsesTools(tools) {
  return (tools || []).map((t) => ({
    type: "function",
    name: t.name,
    description: t.description || "",
    parameters: normalizeStrictSchema(t.parameters),
    strict: false
  }));
}

function mapReasoningEffort(thinking) {
  if (!thinking || thinking === "off") return null;
  if (thinking === "xhigh") return "xhigh";
  if (thinking === "high") return "high";
  if (thinking === "low") return "low";
  return "medium";
}

export async function streamOpenAiResponses({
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
}) {
  const url = joinBaseUrl(provider.baseUrl, "responses");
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
    instructions: String(system || ""),
    input: buildResponsesInput(messages),
    stream: true
  };

  if (tools && tools.length) {
    payload.tools = buildResponsesTools(tools);
    payload.parallel_tool_calls = true;
  }
  if (maxTokens && !payload.max_output_tokens) {
    payload.max_output_tokens = maxTokens;
  }
  const effort = mapReasoningEffort(thinking);
  if (effort && !payload.reasoning) {
    payload.reasoning = { effort, summary: "auto" };
  }
  if (sessionId && !payload.prompt_cache_key) {
    payload.prompt_cache_key = `dimo-code:${sessionId}`;
  }

  const res = await fetchWithRetry(url, {
    method: "POST",
    headers,
    body: JSON.stringify(payload)
  }, { timeoutMs, signal });

  let text = "";
  let thinkingText = "";
  let stopReason = "end_turn";
  let usage = null;
  const callByItemId = new Map();
  const orderedCalls = [];

  const contentType = String(res.headers.get("content-type") || "").toLowerCase();
  if (contentType.includes("application/json")) {
    const json = await res.json();
    const out = Array.isArray(json?.output) ? json.output : [];
    for (const item of out) {
      if (item?.type === "message") {
        for (const part of item.content || []) {
          if (part?.type === "output_text" && part.text) {
            text += part.text;
            onEvent?.({ type: "text_delta", text: part.text });
          }
        }
      } else if (item?.type === "function_call") {
        orderedCalls.push({
          id: item.call_id || item.id || `call_${randomUUID().slice(0, 8)}`,
          name: item.name,
          arguments: safeJsonParse(item.arguments || "{}") ?? {}
        });
      }
    }
    if (!text && typeof json?.output_text === "string") {
      text = json.output_text;
      onEvent?.({ type: "text_delta", text });
    }
    if (json?.usage) {
      usage = {
        inputTokens: Number(json.usage.input_tokens) || 0,
        cachedTokens: Number(json.usage.input_tokens_details?.cached_tokens) || 0,
        outputTokens: Number(json.usage.output_tokens) || 0
      };
    }
    return {
      text,
      thinking: thinkingText,
      toolCalls: orderedCalls,
      usage,
      stopReason: orderedCalls.length ? "tool_use" : "end_turn"
    };
  }

  for await (const sse of parseSseStream(res.body, { signal })) {
    if (!sse.data || sse.data === "[DONE]") continue;
    const obj = safeJsonParse(sse.data);
    if (!obj) continue;
    const evType = obj.type || sse.event;

    if (evType === "error" || evType === "response.failed") {
      const msg = obj.error?.message || obj.response?.error?.message || JSON.stringify(obj.error || obj);
      throw new Error(`OpenAI Responses stream error: ${msg}`);
    }

    if (evType === "response.output_text.delta" && typeof obj.delta === "string") {
      text += obj.delta;
      onEvent?.({ type: "text_delta", text: obj.delta });
    } else if (
      (evType === "response.reasoning_summary_text.delta" || evType === "response.reasoning_text.delta") &&
      typeof obj.delta === "string"
    ) {
      thinkingText += obj.delta;
      onEvent?.({ type: "thinking_delta", text: obj.delta });
    } else if (evType === "response.output_item.added" && obj.item?.type === "function_call") {
      const rec = {
        itemId: obj.item.id || obj.item.call_id || `item_${orderedCalls.length}`,
        id: obj.item.call_id || obj.item.id || `call_${randomUUID().slice(0, 8)}`,
        name: obj.item.name || "",
        rawArgs: typeof obj.item.arguments === "string" ? obj.item.arguments : ""
      };
      callByItemId.set(rec.itemId, rec);
      orderedCalls.push(rec);
    } else if (evType === "response.function_call_arguments.delta") {
      const rec = callByItemId.get(obj.item_id) || orderedCalls[orderedCalls.length - 1];
      if (rec && typeof obj.delta === "string") rec.rawArgs += obj.delta;
    } else if (evType === "response.function_call_arguments.done") {
      const rec = callByItemId.get(obj.item_id) || orderedCalls[orderedCalls.length - 1];
      if (rec && typeof obj.arguments === "string") rec.rawArgs = obj.arguments;
    } else if (evType === "response.output_item.done" && obj.item?.type === "function_call") {
      const key = obj.item.id || obj.item.call_id;
      let rec = callByItemId.get(key);
      if (!rec) {
        rec = {
          itemId: key || `item_${orderedCalls.length}`,
          id: obj.item.call_id || obj.item.id || `call_${randomUUID().slice(0, 8)}`,
          name: obj.item.name || "",
          rawArgs: ""
        };
        callByItemId.set(rec.itemId, rec);
        orderedCalls.push(rec);
      }
      if (obj.item.name) rec.name = obj.item.name;
      if (typeof obj.item.arguments === "string" && obj.item.arguments) rec.rawArgs = obj.item.arguments;
    } else if (evType === "response.completed" || evType === "response.incomplete") {
      const resp = obj.response || obj;
      if (resp?.usage) {
        usage = {
          inputTokens: Number(resp.usage.input_tokens) || 0,
          cachedTokens: Number(resp.usage.input_tokens_details?.cached_tokens) || 0,
          outputTokens: Number(resp.usage.output_tokens) || 0
        };
      }
      if (evType === "response.incomplete") {
        stopReason = resp?.incomplete_details?.reason === "max_output_tokens" ? "max_tokens" : "incomplete";
      }
      // Backfill text/calls if gateway only emitted them on completed
      if (!text && Array.isArray(resp?.output)) {
        for (const item of resp.output) {
          if (item?.type === "message") {
            for (const part of item.content || []) {
              if (part?.type === "output_text" && part.text) {
                text += part.text;
                onEvent?.({ type: "text_delta", text: part.text });
              }
            }
          }
        }
      }
      if (!orderedCalls.length && Array.isArray(resp?.output)) {
        for (const item of resp.output) {
          if (item?.type === "function_call") {
            orderedCalls.push({
              id: item.call_id || item.id || `call_${randomUUID().slice(0, 8)}`,
              name: item.name || "",
              rawArgs: typeof item.arguments === "string" ? item.arguments : JSON.stringify(item.arguments || {})
            });
          }
        }
      }
    }
  }

  const toolCalls = orderedCalls
    .filter((c) => c.name)
    .map((c) => ({
      id: c.id,
      name: c.name,
      arguments: safeJsonParse(c.rawArgs || "{}") ?? { _raw: c.rawArgs }
    }));

  return {
    text,
    thinking: thinkingText,
    toolCalls,
    usage,
    stopReason: toolCalls.length ? "tool_use" : stopReason
  };
}
