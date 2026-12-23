import { loadConfig, resolveActiveProviderAndModel } from "../config/store.js";
import { SandboxController } from "../sandbox/engine.js";
import { BackgroundIndex } from "../index/background.js";
import { McpManager, discoverMcpConfigs } from "../mcp/client.js";
import { loadRules, loadSkills } from "../context/rules-skills.js";
import { PermissionGate } from "../tools/permissions.js";
import { createDefaultToolRegistry } from "../tools/registry.js";
import { Session, listSessions, resolveSessionFile } from "../agent/session.js";
import { AgentRuntime } from "../agent/loop.js";

function resolveSessionForLaunch(opts, cwd) {
  if (opts.noSession) return Session.create({ cwd, inMemory: true });
  const target = opts.fork || opts.resume || opts.session;
  if (target) {
    const file = resolveSessionFile(target, cwd);
    if (!file && opts.fork) throw new Error(`Cannot fork: session "${target}" not found.`);
    if (!file) throw new Error(`Session "${target}" not found.`);
    const session = Session.loadFromFile(file, { cwd });
    return opts.fork ? Session.forkFrom(session, { cwd }) : session;
  }
  if (opts.continueSession) {
    const [recent] = listSessions(cwd, { limit: 1 });
    if (recent) return Session.loadFromFile(recent.path, { cwd });
  }
  return Session.create({ cwd, inMemory: false });
}

// No terminal or protocol dependencies. The caller owns runtime.dispose().
export async function createRuntime(cwd, opts = {}, config = loadConfig()) {
  const { provider, model } = resolveActiveProviderAndModel(config, {
    providerId: opts.provider, model: opts.model
  });
  const session = resolveSessionForLaunch(opts, cwd);
  const rules = loadRules(cwd);
  const skills = loadSkills(cwd);
  const codebaseIndex = opts.noIndex ? null : new BackgroundIndex(cwd);
  let mcpManager = null;
  let sandbox;
  try {
    if (!opts.noMcp) {
      const servers = discoverMcpConfigs(cwd, config.mcpServers);
      if (Object.keys(servers).length) {
        mcpManager = new McpManager(cwd, servers);
      }
    }
    sandbox = new SandboxController({
      mode: opts.sandbox || config.sandbox || "workspace-write",
      cwd, extraWritableDirs: opts.addDirs ?? [],
      allowNetwork: Boolean(opts.sandboxNetwork || config.sandboxNetwork)
    });
    const { registry, taskStore, processManager } = createDefaultToolRegistry({
      cwd, config, sandbox, codebaseIndex,
      enabledToolsFilter: opts.tools?.length ? opts.tools : null
    });
    const runtime = new AgentRuntime({
      cwd, config, provider, model, session, rules, skills, sandbox, codebaseIndex,
      mcpManager, taskStore, processManager, toolRegistry: registry,
      permissionGate: new PermissionGate({ autoApprove: opts.auto }),
      thinking: opts.thinking || config.thinking, extraSystem: opts.system
    });
    if (mcpManager) {
      const enabled = opts.tools?.length ? new Set(opts.tools) : null;
      runtime.mcpReady = mcpManager.connectAll().then(() => {
        for (const tool of mcpManager.getToolAdapters()) {
          if (!enabled || enabled.has(tool.name)) registry.register(tool);
        }
      }).catch(error => { runtime.mcpError = error; });
      if (!opts.backgroundMcp) {
        await runtime.mcpReady;
        if (runtime.mcpError) throw runtime.mcpError;
      }
    }
    return { runtime, indexStats: null };
  } catch (error) {
    try { mcpManager?.closeAll(); } finally { sandbox?.cleanup(); }
    throw error;
  }
}