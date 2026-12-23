import { randomUUID } from "node:crypto";
import { hydrateAttachmentBase64 } from "../context/attachments.js";
import { fetchWithRetry, hasHeaderCaseInsensitive, normalizeHeaders } from "./http.js";
import { parseSseStream, safeJsonParse } from "./sse.js";

function buildGeminiUrl(baseUrl, model, apiKey, headers) {
  const base = String(baseUrl || "").trim().replace(/\/+$/, "");
  const modelName = String(model || "").trim().replace(/^models\//, "");
  const pathPrefix = /\/v1(beta)?$/i.test(base) ? base : `${base}/v1beta`;
  let url = `${pathPrefix}/models/${encodeURIComponent(modelName)}:streamGenerateContent?alt=sse`;
  if (apiKey && !hasHeaderCaseInsensitive(headers, "x-goog-api-key") && !hasHeaderCaseInsensitive(headers, "authorization")) {
    url += `&key=${encodeURIComponent(apiKey)}`;
  }
  return url;
}

function cleanGeminiSchema(schema) {
  if (!schema || typeof schema !== "object") return { type: "OBJECT", properties: {} };
  const out = {};
  if (schema.type) out.type = String(schema.type).toUpperCase();
  if (schema.description) out.description = String(schema.description);
  if (Array.isArray(schema.enum)) out.enum = schema.enum.map(String);
  if (schema.properties && typeof schema.properties === "object") {
    out.properties = {};
    for (const [k, v] of Object.entries(schema.properties)) {
      out.properties[k] = cleanGeminiSchema(v);
    }
  }
  if (Array.isArray(schema.required) && schema.required.length) out.required = schema.required;
  if (schema.items) out.items = cleanGeminiSchema(schema.items);
  return out;
}

function buildGeminiContents(messages) {
  const contents = [];
  const toolNameById = new Map();
  for (const msg of messages || []) {
    if (!msg) continue;
    if (msg.role === "user") {
      const parts = [];
      for (const att of msg.attachments || []) {
        const b64 = hydrateAttachmentBase64(att);
        if (!b64) continue;
        if (att.kind === "image" || att.kind === "pdf") {
          parts.push({
            inlineData: {
              mimeType: att.mimeType || (att.kind === "pdf" ? "application/pdf" : "image/png"),
              data: b64
            }
          });
        }
      }
      parts.push({ text: String(msg.content || "") });
      contents.push({ role: "user", parts });
    } else if (msg.role === "assistant") {
      const parts = [];
      if (msg.content) parts.push({ text: String(msg.content) });
      for (const tc of msg.toolCalls || []) {
        toolNameById.set(tc.id, tc.name);
        parts.push({
          functionCall: {
            id: tc.id,
            name: tc.name,
            args: tc.arguments && typeof tc.arguments === "object" ? tc.arguments : {}
          }
        });
      }
      if (parts.length) contents.push({ role: "model", parts });
    } else if (msg.role === "tool") {
      const fnName = msg.toolName || toolNameById.get(msg.toolCallId) || "tool";
      const part = {
        functionResponse: {
          id: msg.toolCallId,
          name: fnName,
          response: { output: String(msg.content ?? "") }
        }
      };
      const prev = contents[contents.length - 1];
      if (prev && prev.role === "user" && prev.parts.every((p) => p.functionResponse)) {
        prev.parts.push(part);
      } else {
        contents.push({ role: "user", parts: [part] });
      }
    }
  }
  return contents;
}

export async function streamGemini({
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
  const headers = normalizeHeaders(provider.headers);
  headers["content-type"] = "application/json";
  const url = buildGeminiUrl(provider.baseUrl, model, provider.apiKey, headers);

  const defaults = provider.requestDefaults && typeof provider.requestDefaults === "object" ? { ...provider.requestDefaults } : {};
  const payload = {
    ...defaults,
    contents: buildGeminiContents(messages)
  };
  if (system) {
    payload.systemInstruction = { parts: [{ text: String(system) }] };
  }
  if (tools && tools.length) {
    payload.tools = [{
      functionDeclarations: tools.map((t) => ({
        name: t.name,
        description: t.description || "",
        parameters: cleanGeminiSchema(t.parameters)
      }))
    }];
  }
  if (maxTokens) {
    payload.generationConfig = { ...(payload.generationConfig || {}), maxOutputTokens: maxTokens };
  }

  const res = await fetchWithRetry(url, { method: "POST", headers, body: JSON.stringify(payload) }, { timeoutMs, signal });

  let text = "";
  let thinkingText = "";
  let stopReason = "end_turn";
  let usage = null;
  const toolCalls = [];
  const seenCallIds = new Set();

  for await (const sse of parseSseStream(res.body, { signal })) {
    if (!sse.data) continue;
    const obj = safeJsonParse(sse.data);
    if (!obj) continue;

    if (obj.usageMetadata) {
      usage = {
        inputTokens: Number(obj.usageMetadata.promptTokenCount) || 0,
        cachedTokens: Number(obj.usageMetadata.cachedContentTokenCount) || 0,
        outputTokens: Number(obj.usageMetadata.candidatesTokenCount) || 0
      };
    }

    const cand = obj.candidates?.[0];
    if (!cand) continue;
    for (const part of cand.content?.parts || []) {
      if (part.thought && typeof part.text === "string") {
        thinkingText += part.text;
        onEvent?.({ type: "thinking_delta", text: part.text });
      } else if (typeof part.text === "string" && part.text) {
        text += part.text;
        onEvent?.({ type: "text_delta", text: part.text });
      } else if (part.functionCall) {
        const fc = part.functionCall;
        const id = fc.id || `gcall_${randomUUID().slice(0, 8)}`;
        if (!seenCallIds.has(id)) {
          seenCallIds.add(id);
          toolCalls.push({ id, name: fc.name, arguments: fc.args || {} });
        }
      }
    }
    if (cand.finishReason === "MAX_TOKENS") stopReason = "max_tokens";
  }

  return {
    text,
    thinking: thinkingText,
    toolCalls,
    usage,
    stopReason: toolCalls.length ? "tool_use" : stopReason
  };
}
