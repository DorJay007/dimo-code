import { inferContextWindow } from "../config/defaults.js";
import { completeText } from "../providers/index.js";

export function estimateTextTokens(text) {
  const s = String(text || "");
  if (!s) return 0;
  // Blend UTF-8 byte length (~3.6 chars/token for code+CJK mix)
  return Math.ceil(Buffer.byteLength(s, "utf8") / 3.6);
}

export function estimateMessagesTokens(system, messages) {
  let total = estimateTextTokens(system);
  for (const m of messages || []) {
    total += 8;
    total += estimateTextTokens(m?.content);
    if (Array.isArray(m?.attachments)) {
      for (const att of m.attachments) {
        if (att?.kind === "image") total += 1000;
        else if (att?.kind === "pdf") total += 2500;
      }
    }
    if (Array.isArray(m?.toolCalls)) {
      for (const tc of m.toolCalls) {
        total += estimateTextTokens(tc?.name) + estimateTextTokens(JSON.stringify(tc?.arguments || {}));
      }
    }
  }
  return total;
}

export function shouldCompact({ system, messages, model, compactionConfig }) {
  if (!compactionConfig?.enabled) return false;
  if (!Array.isArray(messages) || messages.length <= (compactionConfig.keepRecentMessages || 8) + 2) return false;
  const ctxWindow = inferContextWindow(model);
  const est = estimateMessagesTokens(system, messages);
  const threshold = Math.floor(ctxWindow * (compactionConfig.triggerRatio || 0.72));
  return est >= threshold;
}

function findSafeSplitIndex(messages, keepRecent) {
  const minSplit = Math.max(2, messages.length - keepRecent);
  // Walk backward/forward to land on a user message so assistant toolCalls and tool results stay paired
  for (let i = minSplit; i < messages.length; i++) {
    if (messages[i]?.role === "user") return i;
  }
  for (let i = minSplit - 1; i >= 1; i--) {
    if (messages[i]?.role === "user") return i;
  }
  return -1;
}

function serializeForSummary(messages, maxChars = 60000) {
  const lines = [];
  for (const m of messages) {
    if (m.role === "user") {
      const attNote = Array.isArray(m.attachments) && m.attachments.length
        ? `\n[Attachments: ${m.attachments.map((a) => a.name).join(", ")}]`
        : "";
      lines.push(`[USER]\n${String(m.content || "").slice(0, 3000)}${attNote}`);
    } else if (m.role === "assistant") {
      const calls = (m.toolCalls || []).map((tc) => `${tc.name}(${JSON.stringify(tc.arguments || {}).slice(0, 180)})`).join("; ");
      lines.push(`[ASSISTANT]\n${String(m.content || "").slice(0, 2000)}${calls ? `\nTools: ${calls}` : ""}`);
    } else if (m.role === "tool") {
      lines.push(`[TOOL:${m.toolName || m.toolCallId}] ${String(m.content || "").slice(0, 800)}`);
    }
  }
  const joined = lines.join("\n\n");
  return joined.length <= maxChars ? joined : `${joined.slice(0, Math.floor(maxChars * 0.4))}\n...\n${joined.slice(-Math.floor(maxChars * 0.55))}`;
}

export async function compactMessages({
  messages,
  provider,
  model,
  auxiliaryProvider = null,
  auxiliaryModel = "",
  keepRecentMessages = 8,
  maxSummaryTokens = 1536,
  sessionId = "",
  signal
}) {
  const splitIdx = findSafeSplitIndex(messages, keepRecentMessages);
  if (splitIdx <= 0) {
    return { compacted: false, messages, summary: "", droppedCount: 0 };
  }

  const head = messages.slice(0, splitIdx);
  const tail = messages.slice(splitIdx);
  const transcript = serializeForSummary(head);

  const summarySystem =
    "You are creating a lossless coding-session compaction checkpoint for another agent continuing this task.\n" +
    "Summarize concisely using bullet sections:\n" +
    "1. Goal & Constraints\n" +
    "2. Completed Changes (exact file paths, symbols, commands run)\n" +
    "3. Key Findings & Decisions\n" +
    "4. Remaining Next Steps\n" +
    "Keep exact filenames, error messages, and identifiers.";

  let summary = "";
  const useProvider = auxiliaryProvider || provider;
  const useModel = auxiliaryModel || model;
  try {
    summary = await completeText({
      provider: useProvider,
      model: useModel,
      system: summarySystem,
      prompt: `Compact the following earlier conversation turns:\n\n${transcript}`,
      thinking: "off",
      sessionId,
      endpointTag: "cli-compact",
      maxTokens: maxSummaryTokens,
      signal
    });
  } catch {
    // Deterministic fallback so compaction never crashes an active session
    summary = `Fallback compaction of ${head.length} earlier messages:\n${transcript.slice(-4000)}`;
  }

  const checkpointMsg = {
    role: "user",
    content: `<compaction_checkpoint dropped_messages="${head.length}">\n${summary}\n</compaction_checkpoint>\n\nContinue from this checkpoint.`
  };

  return {
    compacted: true,
    messages: [checkpointMsg, ...tail],
    summary,
    droppedCount: head.length
  };
}
