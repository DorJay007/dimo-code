import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import {
  AUTHOR_NAME,
  AUTHOR_URL,
  CLI_VERSION,
  DEFAULT_BASE_URLS,
  PROVIDER_TYPES,
  getConfigPath
} from "../config/defaults.js";
import {
  importFromByokExport,
  isProviderExecutable,
  loadConfig,
  normalizeProvider,
  redactConfigForDisplay,
  resolveActiveProviderAndModel,
  saveConfig
} from "../config/store.js";
import { fetchProviderModels } from "../providers/index.js";
import { LocalCodebaseIndex } from "../index/codebase-index.js";
import { McpManager, discoverMcpConfigs } from "../mcp/client.js";
import { Session, listSessions, resolveSessionFile } from "../agent/session.js";
import { readRecentUsageRecords, resolveUsageFilePath, summarizeUsage } from "../telemetry/usage.js";
import { SandboxController, detectSandboxBackend } from "../sandbox/engine.js";
import { c, formatTokens } from "../ui/ansi.js";

function promptWizard(questions) {
  return new Promise(async (resolve) => {
    const rl = readline.createInterface({ input: process.stdin, output: process.stdout });
    const ask = (q) => new Promise((r) => rl.question(q, r));
    const answers = {};
    try {
      for (const item of questions) {
        const defHint = item.default ? ` [${item.default}]` : "";
        const raw = (await ask(`${item.label}${defHint}: `)).trim();
        answers[item.key] = raw || item.default || "";
      }
    } finally {
      rl.close();
    }
    resolve(answers);
  });
}

async function handleConfigSubcommand(subargs) {
  const action = subargs[0] || "show";
  const cfgPath = getConfigPath();
  const cfg = loadConfig(cfgPath);

  if (action === "path") {
    console.log(cfgPath);
    return;
  }

  if (action === "show") {
    console.log(`${c.bold("配置文件:")} ${c.cyan(cfgPath)}`);
    console.log(JSON.stringify(redactConfigForDisplay(cfg), null, 2));
    return;
  }

  if (action === "init" || action === "add-provider") {
    console.log(`\n${c.bold(c.cyan("◆ Dimo Code 配置向导"))} ${c.dim(`(${cfgPath})`)}\n`);
    console.log(`支持的协议类型: ${PROVIDER_TYPES.join(" | ")}\n`);
    const ans = await promptWizard([
      { key: "id", label: "供应商标识 (ID)", default: "openai" },
      { key: "type", label: "协议类型", default: "openai_responses" },
      { key: "baseUrl", label: "接口地址 (Base URL)", default: DEFAULT_BASE_URLS.openai_responses },
      { key: "apiKey", label: "API Key", default: "" },
      { key: "model", label: "默认模型 ID", default: "gpt-5.3-codex" }
    ]);
    const type = PROVIDER_TYPES.includes(ans.type) ? ans.type : "openai_compatible";
    const prov = normalizeProvider({
      id: ans.id,
      type,
      baseUrl: ans.baseUrl || DEFAULT_BASE_URLS[type],
      apiKey: ans.apiKey,
      models: ans.model ? [ans.model] : [],
      defaultModel: ans.model
    });
    const idx = cfg.providers.findIndex((p) => p.id === prov.id);
    if (idx >= 0) cfg.providers[idx] = prov;
    else cfg.providers.unshift(prov);
    cfg.defaultProviderId = prov.id;
    cfg.defaultModel = prov.defaultModel;
    saveConfig(cfg, cfgPath);
    console.log(c.green(`\n✦ 已保存配置到 ${cfgPath}，默认模型: ${prov.id}:${prov.defaultModel}\n`));
    return;
  }

  if (action === "set-default") {
    const spec = String(subargs[1] || "").trim();
    if (!spec) throw new Error("用法: dimo-code config set-default <provider:model>");
    const { provider, model } = resolveActiveProviderAndModel(cfg, { model: spec });
    if (!provider) throw new Error(`未找到匹配的供应商: ${spec}`);
    cfg.defaultProviderId = provider.id;
    cfg.defaultModel = model || provider.defaultModel;
    saveConfig(cfg, cfgPath);
    console.log(c.green(`✦ 已更新默认模型为 ${cfg.defaultProviderId}:${cfg.defaultModel}`));
    return;
  }

  if (action === "import") {
    const file = String(subargs[1] || "").trim();
    if (!file) throw new Error("用法: dimo-code config import <dimo-code-config.json>");
    const abs = path.resolve(file);
    if (!fs.existsSync(abs)) throw new Error(`文件不存在: ${abs}`);
    const parsed = JSON.parse(fs.readFileSync(abs, "utf8"));
    const merged = importFromByokExport(parsed, cfg);
    saveConfig(merged, cfgPath);
    console.log(c.green(`✦ 已导入 ${merged.providers.length} 个供应商到 ${cfgPath}`));
    return;
  }

  throw new Error(`未知 config 子操作: ${action}（支持 show | init | add-provider | set-default | import | path）`);
}

async function handleModelsSubcommand(subargs) {
  const cfg = loadConfig();
  const shouldFetch = subargs.includes("--fetch");
  const pIdx = subargs.indexOf("--provider");
  const filterPid = pIdx >= 0 ? subargs[pIdx + 1] : "";

  const targets = filterPid ? cfg.providers.filter((p) => p.id === filterPid) : cfg.providers;
  if (!targets.length) throw new Error(`未找到供应商: ${filterPid}`);

  for (const p of targets) {
    const ready = isProviderExecutable(p);
    console.log(`${c.bold(p.id)} ${c.gray(`(${p.type})`)} — ${ready ? c.green("ready") : c.yellow("no key")} — ${c.dim(p.baseUrl)}`);
    if (shouldFetch && ready) {
      try {
        const fetched = await fetchProviderModels(p);
        console.log(`  远程拉取 (${fetched.length}): ${fetched.slice(0, 30).join(", ")}${fetched.length > 30 ? " ..." : ""}`);
      } catch (err) {
        console.log(c.red(`  拉取失败: ${err.message}`));
      }
    } else {
      console.log(`  已配置模型: ${p.models.join(", ") || "(无)"}`);
    }
  }
}

async function handleSessionsSubcommand(subargs, cwd) {
  const action = subargs[0] || "list";
  if (action === "list") {
    const list = listSessions(cwd, { limit: 30 });
    if (!list.length) {
      console.log("当前工作区暂无会话记录。");
      return;
    }
    for (const s of list) {
      console.log(`${c.cyan(s.id)}  ${c.gray(s.updatedAt.slice(0, 19).replace("T", " "))}  ${c.dim(`${s.messageCount} msgs`)}  ${s.title}`);
    }
    return;
  }
  if (action === "show") {
    const id = subargs[1];
    const file = resolveSessionFile(id, cwd);
    if (!file) throw new Error(`未找到会话: ${id}`);
    const s = Session.loadFromFile(file, { cwd });
    console.log(`${c.bold(`Session ${s.id}`)} (${s.messages.length} messages) — ${s.filePath}\n`);
    for (const m of s.messages) {
      console.log(`${c.cyan(`[${m.role}]`)} ${String(m.content || "").slice(0, 400)}`);
    }
    return;
  }
  throw new Error(`未知 sessions 子操作: ${action}`);
}

async function handleIndexSubcommand(subargs, cwd) {
  const action = subargs[0] || "status";
  const index = new LocalCodebaseIndex(cwd);
  if (action === "rebuild" || action === "build" || action === "status") {
    const stats = index.build({ force: action === "rebuild" });
    console.log(
      `${c.green("✦ 本地代码索引就绪")}: ${stats.totalFiles} 文件（更新 ${stats.indexed}，缓存复用 ${stats.reused}，跳过 ${stats.skipped}，耗时 ${stats.elapsedMs}ms）`
    );
    console.log(c.dim(`  缓存文件: ${index.cacheFile}`));
    return;
  }
  if (action === "search") {
    const query = subargs.slice(1).join(" ").trim();
    if (!query) throw new Error("用法: dimo-code index search <关键词>");
    const hits = index.search(query, { topK: 6 });
    if (!hits.length) {
      console.log(`未找到与 "${query}" 匹配的代码。`);
      return;
    }
    for (const [i, h] of hits.entries()) {
      console.log(`\n${c.bold(`${i + 1}. ${h.path}`)} ${c.gray(`(score=${h.score}${h.symbols.length ? `, symbols=${h.symbols.join(",")}` : ""})`)}`);
      console.log(h.snippet);
    }
    return;
  }
  throw new Error(`未知 index 子操作: ${action}（支持 status | rebuild | search <query>）`);
}

async function handleMcpSubcommand(subargs, cwd) {
  const cfg = loadConfig();
  const servers = discoverMcpConfigs(cwd, cfg.mcpServers);
  const names = Object.keys(servers);
  if (!names.length) {
    console.log("未发现 MCP 服务器配置（可在 ~/.dimo-code/cli-config.json 或项目 .mcp.json 中添加）。");
    return;
  }
  if (subargs[0] === "test") {
    const mgr = new McpManager(cwd, servers);
    const statuses = await mgr.connectAll();
    for (const s of statuses) {
      console.log(`• ${c.bold(s.name)}: ${s.ok ? c.green(`OK (${s.tools} tools)`) : c.red(`FAIL: ${s.error}`)}`);
    }
    mgr.closeAll();
    return;
  }
  for (const [name, spec] of Object.entries(servers)) {
    const transport = spec.url ? `http (${spec.url})` : `stdio (${spec.command} ${(spec.args || []).join(" ")})`;
    console.log(`• ${c.bold(name)}: ${c.dim(transport)}`);
  }
}

async function handleUsageSubcommand(subargs) {
  const lIdx = subargs.indexOf("--limit");
  const limit = lIdx >= 0 ? Math.max(1, Number(subargs[lIdx + 1]) || 500) : 500;
  const recs = readRecentUsageRecords({ maxRecords: limit });
  const sum = summarizeUsage(recs);
  console.log(`${c.bold("Dimo Code 共享用量统计")} ${c.dim(`(${resolveUsageFilePath()})`)}`);
  console.log(`  总调用: ${c.cyan(sum.calls)}   缓存命中率: ${c.green(`${(sum.cacheHitRate * 100).toFixed(1)}%`)}   估算费用: ${c.yellow(`$${sum.totalCost.toFixed(4)}`)}`);
  console.log(`  总输入: ${formatTokens(sum.totalInput)} (缓存 ${formatTokens(sum.totalCached)})   总输出: ${formatTokens(sum.totalOutput)}`);
  if (sum.byModel.size) {
    console.log(`\n${c.bold("按模型分布:")}`);
    for (const [model, m] of sum.byModel.entries()) {
      const hit = m.input > 0 ? `${Math.round((m.cached / m.input) * 100)}%` : "0%";
      console.log(`  • ${model.padEnd(26)} calls=${String(m.calls).padEnd(4)} in=${formatTokens(m.input).padEnd(7)} cache=${hit.padEnd(5)} out=${formatTokens(m.output).padEnd(7)} ~$${m.cost.toFixed(4)}`);
    }
  }
}

async function handleDoctorSubcommand(cwd) {
  const cfgPath = getConfigPath();
  const cfg = loadConfig(cfgPath);
  const { provider, model } = resolveActiveProviderAndModel(cfg);
  const ready = isProviderExecutable(provider);
  const mcpCount = Object.keys(discoverMcpConfigs(cwd, cfg.mcpServers)).length;
  const usagePath = resolveUsageFilePath();
  const usageExists = Boolean(usagePath && fs.existsSync(usagePath));

  const sb = new SandboxController({ mode: cfg.sandbox, cwd, allowNetwork: cfg.sandboxNetwork });
  const backend = detectSandboxBackend();
  console.log(`\n${c.bold(c.cyan(`Dimo Code Doctor`))} v${CLI_VERSION} · by ${AUTHOR_NAME} (${AUTHOR_URL})\n`);
  console.log(`  ${c.green("✔")} Node.js:        ${process.version} (${process.platform}/${process.arch})`);
  console.log(`  ${fs.existsSync(cfgPath) ? c.green("✔") : c.yellow("!")} 配置文件:       ${cfgPath} ${fs.existsSync(cfgPath) ? "" : "(未创建，可用 dimo-code config init 初始化)"}`);
  console.log(`  ${ready ? c.green("✔") : c.yellow("!")} 活动模型:       ${provider ? `${provider.id}:${model} (${provider.type})` : "未配置"} ${ready ? "" : "(缺少 API Key)"}`);
  console.log(`  ${backend !== "path-guard" ? c.green("✔") : c.yellow("!")} OS 内核沙箱:    ${sb.describe()}`);
  console.log(`  ${c.green("✔")} MCP 服务器:     ${mcpCount} 个已发现`);
  console.log(`  ${usageExists ? c.green("✔") : c.dim("•")} 共享用量文件:   ${usagePath || "已关闭"}`);
  console.log("");
}

export async function runSubcommand(subcommand, subargs, cwd) {
  if (subcommand === "config") return await handleConfigSubcommand(subargs);
  if (subcommand === "models") return await handleModelsSubcommand(subargs);
  if (subcommand === "sessions") return await handleSessionsSubcommand(subargs, cwd);
  if (subcommand === "index") return await handleIndexSubcommand(subargs, cwd);
  if (subcommand === "mcp") return await handleMcpSubcommand(subargs, cwd);
  if (subcommand === "usage") return await handleUsageSubcommand(subargs);
  if (subcommand === "doctor") return await handleDoctorSubcommand(cwd);
  throw new Error(`Unknown subcommand: ${subcommand}`);
}
