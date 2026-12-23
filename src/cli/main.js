import path from "node:path";
import { CLI_VERSION } from "../config/defaults.js";
import { formatHelpText, parseCliArgs } from "./args.js";

function readPipedStdin({ hasCliPrompt = false } = {}) {
  if (process.stdin.isTTY || process.stdin.readableEnded) return Promise.resolve("");
  return new Promise((resolve) => {
    let data = "";
    let settled = false;
    let idleTimer = null;

    const finish = (val) => {
      if (settled) return;
      settled = true;
      if (idleTimer) clearTimeout(idleTimer);
      process.stdin.removeListener("data", onData);
      process.stdin.removeListener("end", onEnd);
      process.stdin.pause();
      resolve(val);
    };
    const onData = (chunk) => {
      if (idleTimer) {
        clearTimeout(idleTimer);
        idleTimer = null;
      }
      data += chunk;
    };
    const onEnd = () => finish(data.trim());

    process.stdin.setEncoding("utf8");
    process.stdin.on("data", onData);
    process.stdin.on("end", onEnd);
    process.stdin.resume();

    // If a CLI prompt argument is already provided and stdin is an idle open pipe, don't hang forever
    if (hasCliPrompt) {
      idleTimer = setTimeout(() => {
        if (!data) finish("");
      }, 60);
      idleTimer.unref();
    }
  });
}

export function resolveAppMode(opts, isTTY) {
  if (opts.mode) {
    if (!["interactive", "print", "json", "rpc", "acp"].includes(opts.mode)) {
      throw new Error(`Invalid --mode "${opts.mode}". Expected interactive, print, json, rpc, or acp.`);
    }
    return opts.mode;
  }
  if (opts.print || !isTTY) return "print";
  return "interactive";
}

export async function runCli(argv = process.argv.slice(2)) {
  const opts = parseCliArgs(argv);

  if (opts.version) {
    console.log(CLI_VERSION);
    return;
  }
  if (opts.help) {
    console.log(formatHelpText());
    return;
  }

  const cwd = opts.cwd ? path.resolve(opts.cwd) : process.cwd();

  if (opts.subcommand) {
    const { runSubcommand } = await import("./subcommands.js");
    await runSubcommand(opts.subcommand, opts.subargs, cwd);
    return;
  }

  const appMode = resolveAppMode(opts, Boolean(process.stdin.isTTY && process.stdout.isTTY));
  const { createRuntime } = await import("../app/create-runtime.js");
  const { runtime, indexStats } = await createRuntime(cwd, { ...opts, backgroundMcp: appMode === "interactive" });

  const cleanup = () => runtime.dispose();
  process.once("exit", cleanup);

  try {
    if (appMode === "acp") {
      const { runAcpMode } = await import("../protocols/acp.js");
      await runAcpMode(runtime);
      return;
    }
    if (appMode === "rpc") {
      const { runRpcMode } = await import("../protocols/rpc.js");
      await runRpcMode(runtime);
      return;
    }

    const cliPrompt = opts.positionals.join(" ").trim();
    const { loadAttachmentFromPath } = await import("../context/attachments.js");
    const initialAttachments = (opts.images || []).map((p) =>
      loadAttachmentFromPath(p, cwd, { allowTextFile: true })
    );
    if (appMode === "interactive") {
      const { runInteractiveTui } = opts.tui === "ink"
        ? await import("../ui/ink.js") : await import("../ui/tui.js");
      await runInteractiveTui(runtime, { indexStats, initialPrompt: cliPrompt, initialAttachments,
        maxTurns: opts.maxTurns || undefined, enhance: opts.enhance });
      return;
    }

    const { runJsonMode, runPrintMode } = await import("../ui/print.js");
    const piped = await readPipedStdin({ hasCliPrompt: Boolean(cliPrompt) });
    const combinedPrompt = [piped, cliPrompt].filter(Boolean).join("\n\n").trim();
    if (appMode === "json") {
      await runJsonMode(runtime, combinedPrompt, { attachments: initialAttachments, enhance: opts.enhance, maxTurns: opts.maxTurns || undefined });
    } else {
      await runPrintMode(runtime, combinedPrompt, { attachments: initialAttachments, enhance: opts.enhance, maxTurns: opts.maxTurns || undefined });
    }
  } finally {
    process.removeListener("exit", cleanup);
    cleanup();
  }
}
