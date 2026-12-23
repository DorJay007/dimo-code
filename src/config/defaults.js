import os from "node:os";
import path from "node:path";

export const CLI_NAME = "dimo-code";
export const PRODUCT_NAME = "Dimo Code";
export const CLI_VERSION = "1.2.0";
export const AUTHOR_NAME = "DorJay007";
export const AUTHOR_URL = "https://github.com/DorJay007";

export const PROVIDER_TYPES = Object.freeze([
  "openai_responses",
  "openai_compatible",
  "anthropic",
  "gemini_ai_studio"
]);

export const DEFAULT_BASE_URLS = Object.freeze({
  openai_responses: "https://api.openai.com/v1",
  openai_compatible: "https://api.openai.com/v1",
  anthropic: "https://api.anthropic.com/v1",
  gemini_ai_studio: "https://generativelanguage.googleapis.com/v1beta"
});

export const THINKING_LEVELS = Object.freeze(["off", "low", "medium", "high", "xhigh"]);

export const CONTEXT_WINDOW_OVERRIDES = Object.freeze({
  "gpt-6": 400000,
  "gpt-5.3-codex": 400000,
  "gpt-5.3": 400000,
  "gpt-5.2": 400000,
  "gpt-5": 400000,
  "gpt-4.1": 1000000,
  "gpt-4o": 128000,
  "o3": 200000,
  "o4-mini": 200000,
  "claude-4.6-opus": 1000000,
  "claude-4.6-sonnet": 200000,
  "claude-4.5-opus": 1000000,
  "claude-4.5-sonnet": 200000,
  "claude-sonnet-4": 200000,
  "claude-opus-4": 200000,
  "claude-3-7": 200000,
  "claude-3-5": 200000,
  "gemini-3": 1000000,
  "gemini-2.5": 1000000,
  "deepseek": 128000,
  "kimi-k2": 128000,
  "qwen": 128000
});

export function getHomeDataDir() {
  const override = String(process.env.DIMO_CODE_HOME || "").trim();
  if (override) return path.resolve(override);
  return path.join(os.homedir(), ".dimo-code");
}

export function getConfigPath() {
  const override = String(process.env.DIMO_CODE_CONFIG || "").trim();
  if (override) return path.resolve(override);
  return path.join(getHomeDataDir(), "cli-config.json");
}

export function getSessionsRoot() {
  return path.join(getHomeDataDir(), "sessions");
}

export function getIndexesRoot() {
  return path.join(getHomeDataDir(), "indexes");
}

export function getMemoriesRoot() {
  return path.join(getHomeDataDir(), "memories");
}

export function getAttachmentsRoot() {
  return path.join(getHomeDataDir(), "attachments");
}

export function defaultCliConfig() {
  return {
    version: 1,
    defaultProviderId: "",
    defaultModel: "",
    thinking: "medium",
    sandbox: "workspace-write",
    sandboxNetwork: false,
    maxTurns: 40,
    maxParallelReads: 4,
    timeoutMs: 180000,
    toolResultMaxChars: 24000,
    enhancer: {
      providerId: "",
      model: ""
    },
    auxiliary: {
      providerId: "",
      model: ""
    },
    compaction: {
      enabled: true,
      triggerRatio: 0.72,
      targetRatio: 0.5,
      keepRecentMessages: 8,
      maxSummaryTokens: 1536
    },
    providers: [
      {
        id: "openai",
        type: "openai_responses",
        baseUrl: DEFAULT_BASE_URLS.openai_responses,
        apiKey: "",
        models: ["gpt-5.3-codex", "gpt-5.2"],
        defaultModel: "gpt-5.3-codex",
        headers: {},
        requestDefaults: {}
      },
      {
        id: "anthropic",
        type: "anthropic",
        baseUrl: DEFAULT_BASE_URLS.anthropic,
        apiKey: "",
        models: ["claude-sonnet-4-5", "claude-opus-4-5"],
        defaultModel: "claude-sonnet-4-5",
        headers: {},
        requestDefaults: {}
      },
      {
        id: "gemini",
        type: "gemini_ai_studio",
        baseUrl: DEFAULT_BASE_URLS.gemini_ai_studio,
        apiKey: "",
        models: ["gemini-2.5-pro", "gemini-2.5-flash"],
        defaultModel: "gemini-2.5-pro",
        headers: {},
        requestDefaults: {}
      }
    ],
    mcpServers: {},
    search: {
      endpoint: "",
      apiKey: ""
    }
  };
}

export function inferContextWindow(model) {
  const m = String(model || "").toLowerCase();
  let bestLen = 0;
  let bestVal = 128000;
  for (const [key, val] of Object.entries(CONTEXT_WINDOW_OVERRIDES)) {
    if (m.includes(key) && key.length > bestLen) {
      bestLen = key.length;
      bestVal = val;
    }
  }
  return bestVal;
}
