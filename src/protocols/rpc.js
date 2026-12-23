import { randomUUID } from "node:crypto";
import readline from "node:readline";
import { CLI_VERSION } from "../config/defaults.js";

/**
 * Bidirectional NDJSON RPC mode (`dimo-code --mode rpc`) over stdin/stdout.
 * Requests:  {"id":"1","cmd":"prompt","prompt":"..."}
 *            {"id":"2","cmd":"cancel"}
 *            {"id":"3","cmd":"set_model","model":"openai:gpt-5.3-codex"}
 *            {"id":"4","cmd":"set_thinking","thinking":"high"}
 *            {"id":"5","cmd":"set_auto","auto":true}
 *            {"id":"6","cmd":"compact"}
 *            {"id":"7","cmd":"enhance","prompt":"..."}
 *            {"id":"8","cmd":"session_info"}
 *            {"cmd":"approval_response","approvalId":"...","decision":"allow"|"allow_tool"|"allow_all"|"deny","reason":"..."}
 */
export async function runRpcMode(runtime, { input = process.stdin, output = process.stdout } = {}) {
  const send = (obj) => {
    output.write(`${JSON.stringify({ ts: new Date().toISOString(), ...obj })}\n`);
  };

  let activeAbort = null;
  const pendingApprovals = new Map();

  runtime.permissionGate.promptApproval = async ({ toolName, args, preview }) => {
    const approvalId = randomUUID().slice(0, 10);
    send({ type: "approval_request", approvalId, toolName, args, preview });
    return await new Promise((resolve) => {
      pendingApprovals.set(approvalId, resolve);
    });
  };

  send({
    type: "ready",
    version: CLI_VERSION,
    sessionId: runtime.session.id,
    cwd: runtime.cwd,
    model: runtime.model,
    provider: runtime.provider?.id || "",
    autoApprove: runtime.permissionGate.autoApprove,
    sandbox: runtime.sandbox ? runtime.sandbox.mode : "danger-full-access"
  });

  const rl = readline.createInterface({ input, crlfDelay: Infinity });

  const handleCommand = async (msg) => {
    const id = msg.id ?? null;
    const cmd = String(msg.cmd || msg.method || "").trim();

    if (cmd === "approval_response") {
      const resolver = pendingApprovals.get(msg.approvalId);
      if (resolver) {
        pendingApprovals.delete(msg.approvalId);
        if (msg.decision === "deny") resolver({ approved: false, reason: msg.reason || "Denied via RPC" });
        else resolver(msg.decision || "allow");
      }
      return;
    }

    if (cmd === "cancel") {
      activeAbort?.abort();
      send({ type: "response", id, ok: true, canceled: Boolean(activeAbort) });
      return;
    }

    if (cmd === "session_info") {
      send({
        type: "response",
        id,
        ok: true,
        result: {
          sessionId: runtime.session.id,
          cwd: runtime.cwd,
          model: runtime.model,
          provider: runtime.provider?.id || "",
          thinking: runtime.thinking,
          autoApprove: runtime.permissionGate.autoApprove,
          messageCount: runtime.session.messages.length,
          tools: runtime.toolRegistry.list().map((t) => t.name)
        }
      });
      return;
    }

    if (cmd === "set_model") {
      try {
        const res = runtime.setModel(msg.model, msg.providerId);
        send({ type: "response", id, ok: true, result: { provider: res.provider.id, model: res.model } });
      } catch (err) {
        send({ type: "response", id, ok: false, error: err.message });
      }
      return;
    }

    if (cmd === "set_thinking") {
      runtime.setThinking(String(msg.thinking || "medium"));
      send({ type: "response", id, ok: true, result: { thinking: runtime.thinking } });
      return;
    }

    if (cmd === "set_auto") {
      runtime.setAutoApprove(Boolean(msg.auto));
      send({ type: "response", id, ok: true, result: { autoApprove: runtime.permissionGate.autoApprove } });
      return;
    }

    if (cmd === "set_sandbox") {
      try {
        if (runtime.sandbox) {
          if (msg.mode) runtime.sandbox.setMode(String(msg.mode));
          if (msg.allowNetwork !== undefined) runtime.sandbox.setAllowNetwork(Boolean(msg.allowNetwork));
          runtime.rebuildSystemPrompt();
        }
        send({ type: "response", id, ok: true, result: { sandbox: runtime.sandbox?.mode || "danger-full-access" } });
      } catch (err) {
        send({ type: "response", id, ok: false, error: err.message });
      }
      return;
    }

    if (cmd === "compact") {
      try {
        const res = await runtime.compactNow();
        send({ type: "response", id, ok: true, result: { compacted: res.compacted, droppedCount: res.droppedCount } });
      } catch (err) {
        send({ type: "response", id, ok: false, error: err.message });
      }
      return;
    }

    if (cmd === "enhance") {
      try {
        const enhanced = await runtime.enhance(msg.prompt);
        send({ type: "response", id, ok: true, result: { prompt: enhanced } });
      } catch (err) {
        send({ type: "response", id, ok: false, error: err.message });
      }
      return;
    }

    if (cmd === "prompt") {
      if (activeAbort) {
        send({ type: "response", id, ok: false, error: "Another prompt is already running." });
        return;
      }
      activeAbort = new AbortController();
      try {
        const res = await runtime.runTurn(msg.prompt, {
          signal: activeAbort.signal,
          maxTurns: msg.maxTurns,
          onEvent(ev) {
            send({ type: "event", requestId: id, event: ev });
          }
        });
        send({ type: "response", id, ok: true, result: res });
      } catch (err) {
        send({ type: "response", id, ok: false, error: err?.message || String(err) });
      } finally {
        activeAbort = null;
      }
      return;
    }

    if (cmd === "shutdown") {
      send({ type: "response", id, ok: true });
      rl.close();
      return;
    }

    send({ type: "response", id, ok: false, error: `Unknown RPC command: ${cmd}` });
  };

  await new Promise((resolve) => {
    rl.on("line", (line) => {
      const trimmed = line.trim();
      if (!trimmed) return;
      let msg;
      try {
        msg = JSON.parse(trimmed);
      } catch {
        send({ type: "error", error: "Invalid JSON line" });
        return;
      }
      // Run non-blocking so `cancel` and `approval_response` can arrive while `prompt` is in flight
      void handleCommand(msg);
    });
    rl.on("close", () => {
      activeAbort?.abort();
      for (const res of pendingApprovals.values()) res({ approved: false, reason: "RPC closed" });
      pendingApprovals.clear();
      resolve();
    });
  });
}
