import fs from "node:fs";
import path from "node:path";
import {
  DEFAULT_BASE_URLS,
  PROVIDER_TYPES,
  THINKING_LEVELS,
  defaultCliConfig,
  getConfigPath
} from "./defaults.js";
import { SANDBOX_MODES } from "../sandbox/engine.js";

const UNSAFE_KEYS = new Set(["__proto__", "prototype", "constructor"]);

function sanitizeObject(obj) {
  if (!obj || typeof obj !== "object" || Array.isArray(obj)) return {};
  const out = {};
  for (const [k, v] of Object.entries(obj)) {
    if (UNSAFE_KEYS.has(k)) continue;
    out[k] = v;
  }
  return out;
}

export function normalizeProvider(raw, index = 0) {
  const p = sanitizeObject(raw);
  const type = PROVIDER_TYPES.includes(p.type) ? p.type : "openai_compatible";
  const id = String(p.id || `${type}-${index + 1}`).trim() || `provider-${index + 1}`;
  const baseUrl = String(p.baseUrl || DEFAULT_BASE_URLS[type] || "").trim().replace(/\/+$/, "");
  const apiKey = String(p.apiKey || "").trim();
  const models = Array.isArray(p.models)
    ? Array.from(new Set(p.models.map((m) => String(m || "").trim()).filter(Boolean)))
    : [];
  const defaultModel = String(p.defaultModel || models[0] || "").trim();
  if (defaultModel && !models.includes(defaultModel)) models.unshift(defaultModel);
  return {
    id,
    type,
    baseUrl,
    apiKey,
    models,
    defaultModel,
    headers: sanitizeObject(p.headers),
    requestDefaults: sanitizeObject(p.requestDefaults)
  };
}

export function normalizeConfig(raw) {
  const base = defaultCliConfig();
  const src = sanitizeObject(raw);
  const providers = Array.isArray(src.providers) && src.providers.length
    ? src.providers.map((p, i) => normalizeProvider(p, i))
    : base.providers.map((p, i) => normalizeProvider(p, i));

  const thinking = THINKING_LEVELS.includes(src.thinking) ? src.thinking : base.thinking;
  const sandbox = SANDBOX_MODES.includes(src.sandbox) ? src.sandbox : base.sandbox;
  const sandboxNetwork = Boolean(src.sandboxNetwork);
  const maxTurns = Number.isInteger(Number(src.maxTurns)) && Number(src.maxTurns) > 0
    ? Number(src.maxTurns)
    : base.maxTurns;
  const timeoutMs = Number(src.timeoutMs) >= 5000 ? Number(src.timeoutMs) : base.timeoutMs;
  const toolResultMaxChars = Number(src.toolResultMaxChars) >= 2000
    ? Number(src.toolResultMaxChars)
    : base.toolResultMaxChars;

  const comp = sanitizeObject(src.compaction);
  const enh = sanitizeObject(src.enhancer);
  const aux = sanitizeObject(src.auxiliary);
  const srch = sanitizeObject(src.search);

  return {
    version: 1,
    defaultProviderId: String(src.defaultProviderId || "").trim(),
    defaultModel: String(src.defaultModel || "").trim(),
    thinking,
    sandbox,
    sandboxNetwork,
    maxTurns,
    maxParallelReads: Number.isInteger(src.maxParallelReads) && src.maxParallelReads > 0 && src.maxParallelReads <= 32
      ? src.maxParallelReads : base.maxParallelReads,
    timeoutMs,
    toolResultMaxChars,
    enhancer: {
      providerId: String(enh.providerId || "").trim(),
      model: String(enh.model || "").trim()
    },
    auxiliary: {
      providerId: String(aux.providerId || "").trim(),
      model: String(aux.model || "").trim()
    },
    compaction: {
      enabled: comp.enabled !== false,
      triggerRatio: Math.min(0.9, Math.max(0.4, Number(comp.triggerRatio) || base.compaction.triggerRatio)),
      targetRatio: Math.min(0.8, Math.max(0.25, Number(comp.targetRatio) || base.compaction.targetRatio)),
      keepRecentMessages: Math.max(2, Number(comp.keepRecentMessages) || base.compaction.keepRecentMessages),
      maxSummaryTokens: Math.max(256, Number(comp.maxSummaryTokens) || base.compaction.maxSummaryTokens)
    },
    providers,
    mcpServers: sanitizeObject(src.mcpServers),
    search: {
      endpoint: String(srch.endpoint || "").trim(),
      apiKey: String(srch.apiKey || "").trim()
    }
  };
}

export function loadConfig(configPath = getConfigPath()) {
  let raw = {};
  if (fs.existsSync(configPath)) {
    try {
      raw = JSON.parse(fs.readFileSync(configPath, "utf8"));
    } catch {
      raw = {};
    }
  }
  const cfg = normalizeConfig(raw);
  applyEnvFallbacks(cfg);
  return cfg;
}

export function applyEnvFallbacks(cfg) {
  const envKey = String(process.env.DIMO_CODE_API_KEY || "").trim();
  const envUrl = String(process.env.DIMO_CODE_BASE_URL || "").trim();
  const envModel = String(process.env.DIMO_CODE_MODEL || "").trim();
  const envType = String(process.env.DIMO_CODE_PROVIDER_TYPE || "").trim();

  if (envKey) {
    const type = PROVIDER_TYPES.includes(envType) ? envType : "openai_responses";
    const existing = cfg.providers.find((p) => p.id === "env");
    const envProv = normalizeProvider({
      id: "env",
      type,
      baseUrl: envUrl || DEFAULT_BASE_URLS[type],
      apiKey: envKey,
      models: envModel ? [envModel] : ["gpt-5.3-codex"],
      defaultModel: envModel || "gpt-5.3-codex"
    });
    if (existing) Object.assign(existing, envProv);
    else cfg.providers.unshift(envProv);
    if (!cfg.defaultProviderId) cfg.defaultProviderId = "env";
    if (envModel && !cfg.defaultModel) cfg.defaultModel = envModel;
  }

  const bindings = [
    { envKey: "OPENAI_API_KEY", envUrl: "OPENAI_BASE_URL", matchTypes: ["openai_responses", "openai_compatible"] },
    { envKey: "ANTHROPIC_API_KEY", envUrl: "ANTHROPIC_BASE_URL", matchTypes: ["anthropic"] },
    { envKey: "GEMINI_API_KEY", envUrl: "GEMINI_BASE_URL", matchTypes: ["gemini_ai_studio"] }
  ];
  for (const b of bindings) {
    const key = String(process.env[b.envKey] || "").trim();
    const url = String(process.env[b.envUrl] || "").trim();
    if (!key) continue;
    const target = cfg.providers.find((p) => b.matchTypes.includes(p.type) && !p.apiKey);
    if (target) {
      target.apiKey = key;
      if (url) target.baseUrl = url.replace(/\/+$/, "");
    }
  }
}

export function saveConfig(cfg, configPath = getConfigPath()) {
  const normalized = normalizeConfig(cfg);
  fs.mkdirSync(path.dirname(configPath), { recursive: true });
  const tmp = `${configPath}.tmp`;
  fs.writeFileSync(tmp, `${JSON.stringify(normalized, null, 2)}\n`, { encoding: "utf8", mode: 0o600 });
  fs.renameSync(tmp, configPath);
  return normalized;
}

export function isProviderExecutable(provider) {
  if (!provider || typeof provider !== "object") return false;
  if (!PROVIDER_TYPES.includes(provider.type)) return false;
  if (!String(provider.baseUrl || "").trim()) return false;
  const hasKey = Boolean(String(provider.apiKey || "").trim());
  const headers = provider.headers && typeof provider.headers === "object" ? provider.headers : {};
  const hasAuthHeader = Object.keys(headers).some((k) => {
    const lk = k.toLowerCase();
    return (lk === "authorization" || lk === "x-api-key" || lk === "x-goog-api-key") && String(headers[k] || "").trim();
  });
  return hasKey || hasAuthHeader;
}

export function resolveActiveProviderAndModel(cfg, { providerId, model } = {}) {
  const reqProviderId = String(providerId || "").trim();
  const reqModelRaw = String(model || "").trim();

  // Support `providerId:modelId` or `byok:providerId:modelId` shorthand
  let parsedProviderId = reqProviderId;
  let parsedModel = reqModelRaw;
  if (!parsedProviderId && reqModelRaw.startsWith("byok:")) {
    const parts = reqModelRaw.split(":");
    if (parts.length >= 3) {
      parsedProviderId = parts[1];
      parsedModel = parts.slice(2).join(":");
    }
  } else if (!parsedProviderId && reqModelRaw.includes(":")) {
    const idx = reqModelRaw.indexOf(":");
    const maybePid = reqModelRaw.slice(0, idx);
    if (cfg.providers.some((p) => p.id === maybePid)) {
      parsedProviderId = maybePid;
      parsedModel = reqModelRaw.slice(idx + 1);
    }
  }

  let provider = null;
  if (parsedProviderId) {
    provider = cfg.providers.find((p) => p.id === parsedProviderId) || null;
  }
  if (!provider && parsedModel) {
    provider = cfg.providers.find((p) => isProviderExecutable(p) && p.models.includes(parsedModel)) || null;
  }
  if (!provider && cfg.defaultProviderId) {
    provider = cfg.providers.find((p) => p.id === cfg.defaultProviderId && isProviderExecutable(p)) || null;
  }
  if (!provider) {
    provider = cfg.providers.find((p) => isProviderExecutable(p)) || cfg.providers[0] || null;
  }

  const finalModel =
    parsedModel ||
    (provider && cfg.defaultProviderId === provider.id ? cfg.defaultModel : "") ||
    provider?.defaultModel ||
    provider?.models?.[0] ||
    "";

  return { provider, model: finalModel };
}

export function importFromByokExport(rawJson, existingCfg) {
  const src = sanitizeObject(rawJson);
  const merged = normalizeConfig(existingCfg || defaultCliConfig());
  if (Array.isArray(src.providers) && src.providers.length) {
    const imported = src.providers.map((p, i) => normalizeProvider(p, i));
    // Preserve existing apiKeys if imported key is empty or <redacted>
    for (const p of imported) {
      if (!p.apiKey || p.apiKey === "<redacted>") {
        const prev = merged.providers.find((x) => x.id === p.id);
        if (prev?.apiKey) p.apiKey = prev.apiKey;
        else p.apiKey = "";
      }
    }
    merged.providers = imported;
    const firstReady = imported.find((p) => isProviderExecutable(p)) || imported[0];
    if (firstReady) {
      merged.defaultProviderId = firstReady.id;
      merged.defaultModel = firstReady.defaultModel || firstReady.models[0] || "";
    }
  }
  if (src.efficiency && typeof src.efficiency === "object") {
    if (src.efficiency.auxiliaryProviderId) merged.auxiliary.providerId = String(src.efficiency.auxiliaryProviderId);
    if (src.efficiency.auxiliaryModel) merged.auxiliary.model = String(src.efficiency.auxiliaryModel);
  }
  if (src.routing?.rules?.["/prompt-enhancer"]) {
    const rule = src.routing.rules["/prompt-enhancer"];
    if (rule.providerId) merged.enhancer.providerId = String(rule.providerId);
    if (rule.model) merged.enhancer.model = String(rule.model);
  }
  return merged;
}

export function redactConfigForDisplay(cfg) {
  const clone = JSON.parse(JSON.stringify(cfg));
  for (const p of clone.providers || []) {
    if (p.apiKey) {
      p.apiKey = p.apiKey.length > 10 ? `${p.apiKey.slice(0, 6)}...${p.apiKey.slice(-4)}` : "***";
    }
  }
  if (clone.search?.apiKey) clone.search.apiKey = "***";
  return clone;
}
