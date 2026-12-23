import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { budgetToolResult, resolveSafePath } from "./fs-utils.js";

const MAX_BG_BUFFER = 64 * 1024;

export class ProcessManager {
  constructor() {
    this.processes = new Map();
  }

  startBackground(command, cwd, sandbox = null) {
    const id = `bg_${randomUUID().slice(0, 6)}`;
    const spec = sandbox ? sandbox.wrapSpawn(command, cwd, process.env) : { file: command, args: [], options: { cwd, shell: true, env: { ...process.env } } };
    const child = spawn(spec.file, spec.args, {
      ...spec.options,
      stdio: ["ignore", "pipe", "pipe"]
    });
    const rec = {
      id,
      command,
      cwd,
      pid: child.pid,
      startedAt: Date.now(),
      endedAt: null,
      exitCode: null,
      running: true,
      output: "",
      child
    };
    const append = (chunk) => {
      rec.output += chunk.toString("utf8");
      if (rec.output.length > MAX_BG_BUFFER) {
        rec.output = rec.output.slice(-MAX_BG_BUFFER);
      }
    };
    child.stdout?.on("data", append);
    child.stderr?.on("data", append);
    child.on("close", (code) => {
      rec.running = false;
      rec.exitCode = code;
      rec.endedAt = Date.now();
    });
    child.on("error", (err) => {
      rec.running = false;
      rec.output += `\n[spawn error] ${err.message}\n`;
      rec.endedAt = Date.now();
    });
    this.processes.set(id, rec);
    return rec;
  }

  list() {
    return Array.from(this.processes.values()).map((r) => ({
      id: r.id,
      pid: r.pid,
      running: r.running,
      exitCode: r.exitCode,
      command: r.command,
      elapsedMs: (r.endedAt || Date.now()) - r.startedAt
    }));
  }

  readOutput(id) {
    const rec = this.processes.get(id);
    if (!rec) return null;
    return { ...rec, child: undefined };
  }

  kill(id) {
    const rec = this.processes.get(id);
    if (!rec) return false;
    if (rec.running) {
      try {
        rec.child.kill("SIGTERM");
        setTimeout(() => {
          if (rec.running) try { rec.child.kill("SIGKILL"); } catch {}
        }, 1500).unref();
      } catch {}
    }
    return true;
  }

  killAll() {
    for (const id of this.processes.keys()) this.kill(id);
  }
}

export function createBashTools(cwd, processManager = new ProcessManager(), { maxOutputChars = 24000, sandbox = null } = {}) {
  const bashTool = {
    name: "bash",
    mutating: true,
    description:
      "Execute a shell command in the workspace. Returns stdout, stderr, and exit code. " +
      "Set `background: true` for long-running servers/watchers, then inspect or stop them with `process_manage`.",
    parameters: {
      type: "object",
      properties: {
        command: { type: "string", description: "Shell command to run." },
        cwd: { type: "string", description: "Optional working directory (default: workspace root)." },
        timeout_ms: { type: "integer", description: "Timeout in milliseconds (default: 60000, max: 300000)." },
        background: { type: "boolean", description: "Run command in background and return process_id." }
      },
      required: ["command"]
    },
    preview(args) {
      const cmd = String(args?.command || "").replace(/\s+/g, " ").trim();
      const short = cmd.length > 76 ? `${cmd.slice(0, 76)}…` : cmd;
      return `${short}${args?.background ? " (bg)" : ""}`;
    },
    async execute(args, ctx = {}) {
      const command = String(args?.command || "").trim();
      if (!command) return { content: "Error: command is required.", isError: true };
      const targetCwd = args?.cwd ? resolveSafePath(args.cwd, cwd) : cwd;

      if (args?.background) {
        const rec = processManager.startBackground(command, targetCwd, sandbox);
        return {
          content: `Started background process ${rec.id} (pid=${rec.pid ?? "unknown"}): ${command}`,
          isError: false
        };
      }

      const timeoutMs = Math.min(300000, Math.max(1000, Number(args?.timeout_ms) || 60000));
      const spec = sandbox
        ? sandbox.wrapSpawn(command, targetCwd, process.env)
        : { file: command, args: [], options: { cwd: targetCwd, shell: true, env: { ...process.env } } };
      return await new Promise((resolvePromise) => {
        const child = spawn(spec.file, spec.args, {
          ...spec.options,
          stdio: ["ignore", "pipe", "pipe"]
        });

        let out = "";
        let timedOut = false;
        let aborted = false;

        const onData = (chunk) => {
          const text = chunk.toString("utf8");
          if (out.length < maxOutputChars * 3) out += text;
          ctx.onOutput?.(text);
        };
        child.stdout?.on("data", onData);
        child.stderr?.on("data", onData);

        const timer = setTimeout(() => {
          timedOut = true;
          try { child.kill("SIGTERM"); } catch {}
          setTimeout(() => { try { child.kill("SIGKILL"); } catch {} }, 1500).unref();
        }, timeoutMs);

        const onAbort = () => {
          aborted = true;
          try { child.kill("SIGTERM"); } catch {}
        };
        if (ctx.signal) {
          if (ctx.signal.aborted) onAbort();
          else ctx.signal.addEventListener("abort", onAbort, { once: true });
        }

        const finish = (code, errMsg = "") => {
          clearTimeout(timer);
          if (ctx.signal) ctx.signal.removeEventListener("abort", onAbort);
          const statusLine = errMsg
            ? `Command failed to launch: ${errMsg}`
            : aborted
              ? "Command aborted by user."
              : timedOut
                ? `Command timed out after ${timeoutMs}ms (exit=${code ?? "null"}).`
                : `Exit code: ${code ?? 0}`;
          const body = out.trim() ? `${statusLine}\n\n${budgetToolResult(out.trim(), maxOutputChars)}` : statusLine;
          resolvePromise({ content: body, isError: Boolean(errMsg || aborted || timedOut || (code !== 0 && code !== null)) });
        };

        child.on("error", (err) => finish(1, err.message));
        child.on("close", (code) => finish(code));
      });
    }
  };

  const processManageTool = {
    name: "process_manage",
    mutating: false,
    description: "Inspect or kill background processes started via `bash` with `background: true`.",
    parameters: {
      type: "object",
      properties: {
        action: { type: "string", enum: ["list", "output", "kill"] },
        process_id: { type: "string", description: "Process ID (required for output/kill)." }
      },
      required: ["action"]
    },
    preview(args) {
      return `${args?.action || "list"}${args?.process_id ? ` ${args.process_id}` : ""}`;
    },
    async execute(args) {
      const action = String(args?.action || "list");
      if (action === "list") {
        const list = processManager.list();
        if (!list.length) return { content: "No background processes.", isError: false };
        return {
          content: list.map((p) => `${p.id} [${p.running ? "running" : `exit=${p.exitCode}`}] pid=${p.pid} (${Math.round(p.elapsedMs / 1000)}s) ${p.command}`).join("\n"),
          isError: false
        };
      }
      const id = String(args?.process_id || "").trim();
      if (!id) return { content: "Error: process_id is required.", isError: true };
      if (action === "output") {
        const rec = processManager.readOutput(id);
        if (!rec) return { content: `Error: Unknown process_id "${id}".`, isError: true };
        return {
          content: `${rec.id} (${rec.running ? "running" : `exit=${rec.exitCode}`})\n\n${budgetToolResult(rec.output || "(no output yet)", maxOutputChars)}`,
          isError: false
        };
      }
      if (action === "kill") {
        const ok = processManager.kill(id);
        return ok
          ? { content: `Sent terminate signal to ${id}.`, isError: false }
          : { content: `Error: Unknown process_id "${id}".`, isError: true };
      }
      return { content: `Error: Unsupported action "${action}".`, isError: true };
    }
  };

  return { bashTool, processManageTool, processManager };
}
