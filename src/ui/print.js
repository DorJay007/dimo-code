import { c, formatDuration, formatTokens } from "./ansi.js";

export async function runPrintMode(runtime, prompt, { attachments = [], enhance = false, maxTurns, signal } = {}) {
  let finalPrompt = String(prompt || "").trim();
  if (!finalPrompt && !attachments.length) throw new Error("No prompt provided. Pass a prompt argument or pipe stdin.");

  if (enhance && finalPrompt) {
    process.stderr.write(c.dim("[enhance] optimizing prompt...\n"));
    finalPrompt = await runtime.enhance(finalPrompt, { signal });
  }

  let wroteAny = false;
  const res = await runtime.runTurn(finalPrompt, {
    attachments,
    maxTurns,
    signal,
    onEvent(ev) {
      if (ev.type === "text_delta") {
        process.stdout.write(ev.text);
        wroteAny = true;
      } else if (ev.type === "tool_start") {
        process.stderr.write(c.dim(`[tool] ${ev.name}: ${ev.preview}\n`));
      } else if (ev.type === "tool_end" && ev.isError) {
        process.stderr.write(c.red(`[tool-err] ${ev.name}: ${String(ev.content).split("\n")[0]}\n`));
      }
    }
  });

  if (wroteAny && !res.text.endsWith("\n")) process.stdout.write("\n");
  if (res.usage) {
    process.stderr.write(
      c.dim(
        `[done] ${runtime.model} · in=${formatTokens(res.usage.inputTokens)} cached=${formatTokens(res.usage.cachedTokens)} out=${formatTokens(res.usage.outputTokens)} · ${formatDuration(res.elapsedMs)}\n`
      )
    );
  }
  return res;
}

export async function runJsonMode(runtime, prompt, { attachments = [], enhance = false, maxTurns, signal } = {}) {
  const emit = (obj) => process.stdout.write(`${JSON.stringify({ ts: new Date().toISOString(), ...obj })}\n`);
  let finalPrompt = String(prompt || "").trim();
  if (!finalPrompt && !attachments.length) {
    emit({ type: "error", message: "No prompt provided." });
    process.exitCode = 1;
    return;
  }

  emit({
    type: "session_start",
    sessionId: runtime.session.id,
    model: runtime.model,
    provider: runtime.provider?.id || "",
    cwd: runtime.cwd
  });

  if (enhance && finalPrompt) {
    finalPrompt = await runtime.enhance(finalPrompt, { signal });
    emit({ type: "prompt_enhanced", prompt: finalPrompt });
  }

  try {
    await runtime.runTurn(finalPrompt, {
      attachments,
      maxTurns,
      signal,
      onEvent(ev) {
        emit(ev);
      }
    });
  } catch (err) {
    emit({ type: "error", message: err?.message || String(err) });
    process.exitCode = 1;
  }
}
