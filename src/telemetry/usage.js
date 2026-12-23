import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const MAX_FILE_BYTES = 20 * 1024 * 1024;
const TAIL_READ_BYTES = 512 * 1024;

// Approximate USD per 1M tokens for live session cost estimation
const MODEL_PRICING = [
  { match: "opus", input: 15, cached: 1.5, output: 75 },
  { match: "sonnet", input: 3, cached: 0.3, output: 15 },
  { match: "haiku", input: 0.8, cached: 0.08, output: 4 },
  { match: "gpt-6", input: 2.5, cached: 0.25, output: 10 },
  { match: "gpt-5", input: 1.25, cached: 0.125, output: 10 },
  { match: "gpt-4.1", input: 2, cached: 0.5, output: 8 },
  { match: "gpt-4o-mini", input: 0.15, cached: 0.075, output: 0.6 },
  { match: "gpt-4o", input: 2.5, cached: 1.25, output: 10 },
  { match: "o3", input: 2, cached: 0.5, output: 8 },
  { match: "o4-mini", input: 1.1, cached: 0.275, output: 4.4 },
  { match: "gemini-2.5-flash", input: 0.15, cached: 0.0375, output: 0.6 },
  { match: "gemini-3-flash", input: 0.15, cached: 0.0375, output: 0.6 },
  { match: "gemini", input: 1.25, cached: 0.31, output: 10 },
  { match: "deepseek", input: 0.27, cached: 0.07, output: 1.1 }
];

export function resolveUsageFilePath() {
  const env = String(process.env.DIMO_CODE_USAGE_FILE || "").trim();
  if (env.toLowerCase() === "off") return "";
  if (env) return env;
  return path.join(os.homedir(), ".dimo-code", "usage.jsonl");
}

function toInt(v) {
  const n = Number(v);
  return Number.isFinite(n) && n >= 0 ? Math.floor(n) : null;
}

export function estimateCostUsd({ model, input = 0, cached = 0, output = 0 } = {}) {
  const m = String(model || "").toLowerCase();
  const rate = MODEL_PRICING.find((r) => m.includes(r.match)) || { input: 2, cached: 0.2, output: 8 };
  const inTok = Math.max(0, Number(input) || 0);
  const cacheTok = Math.min(inTok, Math.max(0, Number(cached) || 0));
  const uncachedTok = Math.max(0, inTok - cacheTok);
  const outTok = Math.max(0, Number(output) || 0);
  return (uncachedTok * rate.input + cacheTok * rate.cached + outTok * rate.output) / 1_000_000;
}

export function buildUsageRecord({ rid = "", ep = "cli-chat", conv = "", model = "", type = "", tools = 0, usage = null, toolCalls = 0, ms = 0 } = {}) {
  const u = usage && typeof usage === "object" ? usage : null;
  return {
    ts: new Date().toISOString(),
    rid: String(rid || ""),
    ep: String(ep || "cli-chat"),
    conv: String(conv || ""),
    model: String(model || ""),
    type: String(type || ""),
    tools: toInt(tools) ?? 0,
    input: u ? toInt(u.inputTokens ?? u.input_tokens) : null,
    cached: u ? toInt(u.cachedTokens ?? u.cache_read_input_tokens) : null,
    output: u ? toInt(u.outputTokens ?? u.output_tokens) : null,
    toolCalls: toInt(toolCalls) ?? 0,
    ms: toInt(ms) ?? 0
  };
}

export function appendUsageRecord(args) {
  try {
    const file = resolveUsageFilePath();
    if (!file) return false;
    fs.mkdirSync(path.dirname(file), { recursive: true });
    try {
      if (fs.statSync(file).size > MAX_FILE_BYTES) fs.renameSync(file, `${file}.1`);
    } catch {}
    fs.appendFileSync(file, `${JSON.stringify(buildUsageRecord(args))}\n`, "utf8");
    return true;
  } catch {
    return false;
  }
}

export function readRecentUsageRecords({ maxRecords = 500 } = {}) {
  try {
    const file = resolveUsageFilePath();
    if (!file || !fs.existsSync(file)) return [];
    const stat = fs.statSync(file);
    let text = "";
    if (stat.size <= TAIL_READ_BYTES) {
      text = fs.readFileSync(file, "utf8");
    } else {
      const fd = fs.openSync(file, "r");
      try {
        const start = Math.max(0, stat.size - TAIL_READ_BYTES);
        const buf = Buffer.alloc(stat.size - start);
        fs.readSync(fd, buf, 0, buf.length, start);
        text = buf.toString("utf8");
        const nl = text.indexOf("\n");
        if (nl >= 0) text = text.slice(nl + 1);
      } finally {
        fs.closeSync(fd);
      }
    }
    const lines = text.split("\n");
    const out = [];
    for (let i = lines.length - 1; i >= 0 && out.length < maxRecords; i--) {
      const line = lines[i].trim();
      if (!line || line[0] !== "{") continue;
      try {
        const rec = JSON.parse(line);
        if (rec && typeof rec === "object" && typeof rec.ts === "string") out.push(rec);
      } catch {}
    }
    return out;
  } catch {
    return [];
  }
}

export function summarizeUsage(records) {
  let calls = 0;
  let totalInput = 0;
  let totalCached = 0;
  let totalOutput = 0;
  let totalCost = 0;
  const byModel = new Map();
  for (const r of records || []) {
    calls += 1;
    const inp = Number(r.input) || 0;
    const cac = Number(r.cached) || 0;
    const out = Number(r.output) || 0;
    const cost = estimateCostUsd({ model: r.model, input: inp, cached: cac, output: out });
    totalInput += inp;
    totalCached += cac;
    totalOutput += out;
    totalCost += cost;
    const m = r.model || "unknown";
    const prev = byModel.get(m) || { calls: 0, input: 0, cached: 0, output: 0, cost: 0 };
    prev.calls += 1;
    prev.input += inp;
    prev.cached += cac;
    prev.output += out;
    prev.cost += cost;
    byModel.set(m, prev);
  }
  const cacheHitRate = totalInput > 0 ? totalCached / totalInput : 0;
  return { calls, totalInput, totalCached, totalOutput, totalCost, cacheHitRate, byModel };
}
