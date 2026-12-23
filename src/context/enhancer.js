import { completeText } from "../providers/index.js";

const ENHANCER_SYSTEM = `NO TOOLS ALLOWED.
You rewrite and enhance a developer's draft instruction so an AI coding agent can execute it with maximum clarity and accuracy.
Rules:
- Preserve the user's exact intent, scope, and language (if the user writes in Chinese, reply in Chinese).
- Make requirements specific, structured, and unambiguous using conversation context when relevant.
- Preserve any code blocks or exact identifiers verbatim.
- Output ONLY inside <dimo-code-enhanced-prompt>...</dimo-code-enhanced-prompt> tags, with no extra chatter.`;

export function extractEnhancedPrompt(rawOutput) {
  const text = String(rawOutput || "").trim();
  const m = text.match(/<dimo-code-enhanced-prompt>([\s\S]*?)<\/dimo-code-enhanced-prompt>/i);
  if (m && m[1].trim()) return m[1].trim();
  return text;
}

export async function enhancePrompt({
  draftPrompt,
  recentMessages = [],
  provider,
  model,
  sessionId = "",
  signal
}) {
  const draft = String(draftPrompt || "").trim();
  if (!draft) throw new Error("Draft prompt is empty");

  const recentContext = (recentMessages || [])
    .slice(-6)
    .map((m) => `[${m.role}] ${String(m.content || "").slice(0, 600)}`)
    .join("\n");

  const userMsg = recentContext
    ? `Recent conversation context:\n${recentContext}\n\nDraft prompt to enhance:\n${draft}`
    : `Draft prompt to enhance:\n${draft}`;

  const raw = await completeText({
    provider,
    model,
    system: ENHANCER_SYSTEM,
    prompt: userMsg,
    thinking: "off",
    sessionId,
    endpointTag: "cli-enhance",
    maxTokens: 1500,
    signal
  });

  return extractEnhancedPrompt(raw);
}
