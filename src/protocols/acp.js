import { AUTHOR_NAME, CLI_VERSION } from "../config/defaults.js";
import { Session, listSessions, resolveSessionFile } from "../agent/session.js";

/**
 * Agent Client Protocol (ACP) JSON-RPC 2.0 server over stdio (`dimo-code --mode acp`).
 * Compatible with BaoCode, Zed, and ACP-compliant IDE clients.
 * Supports newline-delimited JSON-RPC (standard ACP stdio) and Content-Length framing.
 */
export async function runAcpMode(runtime, { input = process.stdin, output = process.stdout } = {}) {
  let nextOutgoingId = 1;
  const pendingClientRequests = new Map();
  const sessionsById = new Map([[runtime.session.id, runtime.session]]);
  const activeAborts = new Map();

  const writeMessage = (payload) => {
    output.write(`${JSON.stringify(payload)}\n`);
  };

  const sendResult = (id, result) => writeMessage({ jsonrpc: "2.0", id, result });
  const sendError = (id, code, message) => writeMessage({ jsonrpc: "2.0", id, error: { code, message } });
  const sendNotification = (method, params) => writeMessage({ jsonrpc: "2.0", method, params });

  const requestClient = (method, params, timeoutMs = 120000) => {
    const id = `dimo-code-req-${nextOutgoingId++}`;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        pendingClientRequests.delete(id);
        reject(new Error(`ACP client request "${method}" timed out`));
      }, timeoutMs);
      pendingClientRequests.set(id, { resolve, reject, timer });
      writeMessage({ jsonrpc: "2.0", id, method, params });
    });
  };

  const extractPromptText = (promptParam) => {
    if (typeof promptParam === "string") return promptParam;
    if (Array.isArray(promptParam)) {
      return promptParam
        .map((blk) => {
          if (typeof blk === "string") return blk;
          if (blk?.type === "text" && typeof blk.text === "string") return blk.text;
          if (blk?.type === "resource" && blk.resource?.text) return blk.resource.text;
          return "";
        })
        .filter(Boolean)
        .join("\n");
    }
    return "";
  };

  const handleRequest = async (msg) => {
    const { id, method, params = {} } = msg;

    if (method === "initialize") {
      sendResult(id, {
        protocolVersion: Number(params.protocolVersion) || 1,
        agentInfo: {
          name: "dimo-code",
          title: `Dimo Code (by ${AUTHOR_NAME})`,
          version: CLI_VERSION
        },
        agentCapabilities: {
          loadSession: true,
          promptCapabilities: { image: false, audio: false, embeddedContext: true },
          mcpCapabilities: { http: true, sse: true }
        },
        authMethods: []
      });
      return;
    }

    if (method === "session/new") {
      const targetCwd = params.cwd || runtime.cwd;
      const s = Session.create({ cwd: targetCwd, inMemory: runtime.session.inMemory });
      sessionsById.set(s.id, s);
      runtime.session = s;
      sendResult(id, {
        sessionId: s.id,
        modes: {
          currentModeId: runtime.permissionGate.autoApprove ? "auto" : "ask",
          availableModes: [
            { id: "ask", name: "Confirm Mutations", description: "Ask before editing files or running shell commands." },
            { id: "auto", name: "Auto Execute", description: "Execute tools automatically without prompting." }
          ]
        }
      });
      return;
    }

    if (method === "session/list") {
      const list = listSessions(params.cwd || runtime.cwd, { limit: 30 });
      sendResult(id, {
        sessions: list.map((s) => ({
          sessionId: s.id,
          cwd: params.cwd || runtime.cwd,
          title: s.title,
          updatedAt: s.updatedAt
        }))
      });
      return;
    }

    if (method === "session/load" || method === "session/resume") {
      const sid = String(params.sessionId || "").trim();
      let s = sessionsById.get(sid);
      if (!s) {
        const file = resolveSessionFile(sid, params.cwd || runtime.cwd);
        if (!file) {
          sendError(id, -32004, `Session not found: ${sid}`);
          return;
        }
        s = Session.loadFromFile(file, { cwd: params.cwd || runtime.cwd });
        sessionsById.set(s.id, s);
      }
      runtime.session = s;
      sendResult(id, { sessionId: s.id });
      return;
    }

    if (method === "session/fork") {
      const base = sessionsById.get(params.sessionId) || runtime.session;
      const forked = Session.forkFrom(base, { cwd: runtime.cwd });
      sessionsById.set(forked.id, forked);
      runtime.session = forked;
      sendResult(id, { sessionId: forked.id });
      return;
    }

    if (method === "session/set_mode") {
      const modeId = String(params.modeId || "").toLowerCase();
      runtime.setAutoApprove(modeId === "auto" || modeId === "yolo" || modeId === "bypass");
      sendResult(id, { currentModeId: runtime.permissionGate.autoApprove ? "auto" : "ask" });
      return;
    }

    if (method === "session/set_config_option") {
      const key = String(params.configId || params.key || "");
      const val = String(params.value || "");
      try {
        if (key === "model") runtime.setModel(val);
        else if (key === "thinking") runtime.setThinking(val);
        else if (key === "sandbox" && runtime.sandbox) {
          runtime.sandbox.setMode(val);
          runtime.rebuildSystemPrompt();
        }
        sendResult(id, { ok: true });
      } catch (err) {
        sendError(id, -32602, err.message);
      }
      return;
    }

    if (method === "session/cancel") {
      const sid = String(params.sessionId || runtime.session.id);
      activeAborts.get(sid)?.abort();
      if (id !== undefined) sendResult(id, { canceled: true });
      return;
    }

    if (method === "session/prompt") {
      const sid = String(params.sessionId || runtime.session.id);
      const targetSession = sessionsById.get(sid) || runtime.session;
      runtime.session = targetSession;
      const promptText = extractPromptText(params.prompt);
      if (!promptText.trim()) {
        sendError(id, -32602, "Prompt is empty");
        return;
      }

      const abort = new AbortController();
      activeAborts.set(sid, abort);

      // Wire ACP permission callback into PermissionGate for this prompt
      runtime.permissionGate.promptApproval = async ({ toolName, args, preview }) => {
        try {
          const resp = await requestClient("session/request_permission", {
            sessionId: sid,
            toolCall: {
              toolCallId: `perm_${Date.now()}`,
              title: preview,
              kind: toolName === "bash" ? "execute" : "edit",
              rawInput: args
            },
            options: [
              { optionId: "allow_once", name: "Allow once", kind: "allow_once" },
              { optionId: "allow_always", name: "Allow always", kind: "allow_always" },
              { optionId: "reject_once", name: "Reject", kind: "reject_once" }
            ]
          });
          const opt = resp?.outcome?.optionId || resp?.optionId || "";
          if (opt === "allow_always") return "allow_all";
          if (opt === "allow_once") return "allow";
          return { approved: false, reason: "Rejected via ACP client" };
        } catch {
          return { approved: false, reason: "ACP client did not approve permission request" };
        }
      };

      try {
        const res = await runtime.runTurn(promptText, {
          signal: abort.signal,
          onEvent(ev) {
            if (ev.type === "text_delta") {
              sendNotification("session/update", {
                sessionId: sid,
                update: {
                  sessionUpdate: "agent_message_chunk",
                  content: { type: "text", text: ev.text }
                }
              });
            } else if (ev.type === "thinking_delta") {
              sendNotification("session/update", {
                sessionId: sid,
                update: {
                  sessionUpdate: "agent_thought_chunk",
                  content: { type: "text", text: ev.text }
                }
              });
            } else if (ev.type === "tool_start") {
              sendNotification("session/update", {
                sessionId: sid,
                update: {
                  sessionUpdate: "tool_call",
                  toolCallId: ev.id,
                  title: ev.preview,
                  kind: ev.name === "bash" ? "execute" : ev.mutating ? "edit" : "read",
                  status: "in_progress",
                  rawInput: ev.arguments
                }
              });
            } else if (ev.type === "tool_end") {
              sendNotification("session/update", {
                sessionId: sid,
                update: {
                  sessionUpdate: "tool_call_update",
                  toolCallId: ev.id,
                  status: ev.isError ? "failed" : "completed",
                  content: [{ type: "content", content: { type: "text", text: ev.content } }]
                }
              });
            }
          }
        });
        sendResult(id, {
          stopReason: abort.signal.aborted ? "cancelled" : "end_turn",
          usage: res.usage || undefined
        });
      } catch (err) {
        sendError(id, -32000, err?.message || String(err));
      } finally {
        activeAborts.delete(sid);
      }
      return;
    }

    if (id !== undefined) {
      sendError(id, -32601, `Method not found: ${method}`);
    }
  };

  let buffer = Buffer.alloc(0);
  const dispatchRaw = (rawJson) => {
    let msg;
    try {
      msg = JSON.parse(rawJson);
    } catch {
      return;
    }
    if (!msg || typeof msg !== "object") return;
    // Response to an outgoing request (e.g. session/request_permission)
    if (msg.id !== undefined && !msg.method && pendingClientRequests.has(msg.id)) {
      const pending = pendingClientRequests.get(msg.id);
      pendingClientRequests.delete(msg.id);
      clearTimeout(pending.timer);
      if (msg.error) pending.reject(new Error(msg.error.message || JSON.stringify(msg.error)));
      else pending.resolve(msg.result);
      return;
    }
    if (msg.method) {
      void handleRequest(msg);
    }
  };

  await new Promise((resolve) => {
    input.on("data", (chunk) => {
      buffer = Buffer.concat([buffer, Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk)]);
      while (buffer.length > 0) {
        const prefix = buffer.subarray(0, Math.min(64, buffer.length)).toString("utf8");
        if (/^content-length:/i.test(prefix)) {
          const sep = buffer.indexOf("\r\n\r\n");
          if (sep === -1) return;
          const m = buffer.subarray(0, sep).toString("utf8").match(/content-length:\s*(\d+)/i);
          if (!m) {
            buffer = buffer.subarray(sep + 4);
            continue;
          }
          const len = Number(m[1]);
          if (buffer.length < sep + 4 + len) return;
          const body = buffer.subarray(sep + 4, sep + 4 + len).toString("utf8");
          buffer = buffer.subarray(sep + 4 + len);
          dispatchRaw(body);
        } else {
          const nl = buffer.indexOf("\n");
          if (nl === -1) return;
          const line = buffer.subarray(0, nl).toString("utf8").trim();
          buffer = buffer.subarray(nl + 1);
          if (line) dispatchRaw(line);
        }
      }
    });
    input.on("end", () => {
      for (const ab of activeAborts.values()) ab.abort();
      for (const p of pendingClientRequests.values()) {
        clearTimeout(p.timer);
        p.reject(new Error("ACP stream closed"));
      }
      pendingClientRequests.clear();
      resolve();
    });
  });
}
