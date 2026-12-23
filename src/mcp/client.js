import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { parseSseStream, safeJsonParse } from "../providers/sse.js";
import { budgetToolResult } from "../tools/fs-utils.js";

const MCP_PROTOCOL_VERSION = "2024-11-05";

class StdioMcpConnection {
  constructor(name, spec, cwd) {
    this.name = name;
    this.spec = spec;
    this.cwd = spec.cwd ? path.resolve(cwd, spec.cwd) : cwd;
    this.child = null;
    this.nextId = 1;
    this.pending = new Map();
    this.buffer = Buffer.alloc(0);
    this.tools = [];
    this.connected = false;
    this.error = null;
  }

  async connect({ timeoutMs = 15000 } = {}) {
    const command = String(this.spec.command || "").trim();
    if (!command) throw new Error(`MCP server "${this.name}" missing command`);
    const args = Array.isArray(this.spec.args) ? this.spec.args.map(String) : [];
    const env = { ...process.env, ...(this.spec.env || {}) };

    this.child = spawn(command, args, {
      cwd: this.cwd,
      env,
      stdio: ["pipe", "pipe", "pipe"]
    });

    this.child.stdout.on("data", (chunk) => this._onData(chunk));
    this.child.on("error", (err) => this._failAll(err));
    this.child.on("close", (code) => {
      this.connected = false;
      this._failAll(new Error(`MCP server "${this.name}" exited (code=${code})`));
    });

    await this.request("initialize", {
      protocolVersion: MCP_PROTOCOL_VERSION,
      capabilities: {},
      clientInfo: { name: "dimo-code", version: "1.2.0" }
    }, timeoutMs);
    this.notify("notifications/initialized", {});

    const listRes = await this.request("tools/list", {}, timeoutMs);
    this.tools = Array.isArray(listRes?.tools) ? listRes.tools : [];
    this.connected = true;
    return this.tools;
  }

  _onData(chunk) {
    this.buffer = Buffer.concat([this.buffer, chunk]);
    while (this.buffer.length > 0) {
      // Support both Content-Length framed JSON-RPC and newline-delimited JSON-RPC
      const headStr = this.buffer.subarray(0, Math.min(64, this.buffer.length)).toString("utf8");
      if (/^content-length:/i.test(headStr)) {
        const sepIdx = this.buffer.indexOf("\r\n\r\n");
        if (sepIdx === -1) return;
        const headers = this.buffer.subarray(0, sepIdx).toString("utf8");
        const m = headers.match(/content-length:\s*(\d+)/i);
        if (!m) {
          this.buffer = this.buffer.subarray(sepIdx + 4);
          continue;
        }
        const len = Number(m[1]);
        const total = sepIdx + 4 + len;
        if (this.buffer.length < total) return;
        const body = this.buffer.subarray(sepIdx + 4, total).toString("utf8");
        this.buffer = this.buffer.subarray(total);
        this._handleMessage(safeJsonParse(body));
      } else {
        const nlIdx = this.buffer.indexOf("\n");
        if (nlIdx === -1) return;
        const line = this.buffer.subarray(0, nlIdx).toString("utf8").trim();
        this.buffer = this.buffer.subarray(nlIdx + 1);
        if (!line) continue;
        this._handleMessage(safeJsonParse(line));
      }
    }
  }

  _handleMessage(msg) {
    if (!msg || typeof msg !== "object") return;
    if (msg.id !== undefined && this.pending.has(msg.id)) {
      const { resolve, reject, timer } = this.pending.get(msg.id);
      this.pending.delete(msg.id);
      clearTimeout(timer);
      if (msg.error) reject(new Error(msg.error.message || JSON.stringify(msg.error)));
      else resolve(msg.result);
    }
  }

  _failAll(err) {
    for (const { reject, timer } of this.pending.values()) {
      clearTimeout(timer);
      reject(err);
    }
    this.pending.clear();
  }

  notify(method, params) {
    if (!this.child?.stdin?.writable) return;
    this.child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method, params })}\n`);
  }

  request(method, params, timeoutMs = 30000) {
    if (!this.child?.stdin?.writable) return Promise.reject(new Error(`MCP server "${this.name}" is not running`));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`MCP "${this.name}" request "${method}" timed out after ${timeoutMs}ms`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      this.child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    });
  }

  async callTool(toolName, args, timeoutMs = 60000) {
    return await this.request("tools/call", { name: toolName, arguments: args || {} }, timeoutMs);
  }

  close() {
    this.connected = false;
    this._failAll(new Error("Closed"));
    if (this.child) {
      try { this.child.kill("SIGTERM"); } catch {}
      this.child = null;
    }
  }
}

class HttpMcpConnection {
  constructor(name, spec) {
    this.name = name;
    this.spec = spec;
    this.url = String(spec.url || "").trim();
    this.requests = new Set();
    this.closed = false;
    this.headers = { ...(spec.headers || {}) };
    this.sessionId = "";
    this.nextId = 1;
    this.tools = [];
    this.connected = false;
    this.error = null;
  }

  async connect({ timeoutMs = 15000 } = {}) {
    if (!this.url) throw new Error(`HTTP MCP server "${this.name}" missing url`);
    await this.request("initialize", {
      protocolVersion: MCP_PROTOCOL_VERSION,
      capabilities: {},
      clientInfo: { name: "dimo-code", version: "1.2.0" }
    }, timeoutMs);
    const listRes = await this.request("tools/list", {}, timeoutMs);
    this.tools = Array.isArray(listRes?.tools) ? listRes.tools : [];
    this.connected = true;
    return this.tools;
  }

  async request(method, params, timeoutMs = 30000) {
    const id = this.nextId++;
    const headers = {
      "content-type": "application/json",
      "accept": "application/json, text/event-stream",
      ...this.headers
    };
    if (this.sessionId) headers["mcp-session-id"] = this.sessionId;
    if (this.closed) throw new Error("Closed");
    const controller = new AbortController();
    this.requests.add(controller);
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    try {
      const res = await fetch(this.url, {
        method: "POST",
        headers,
        body: JSON.stringify({ jsonrpc: "2.0", id, method, params }),
        signal: controller.signal
      });
      const sid = res.headers.get("mcp-session-id");
      if (sid) this.sessionId = sid;
      if (!res.ok) throw new Error(`HTTP ${res.status}: ${await res.text().catch(() => "")}`);
      const ct = String(res.headers.get("content-type") || "").toLowerCase();
      if (ct.includes("text/event-stream")) {
        for await (const evt of parseSseStream(res.body, { signal: controller.signal })) {
          const obj = safeJsonParse(evt.data);
          if (obj && obj.id === id) {
            if (obj.error) throw new Error(obj.error.message || JSON.stringify(obj.error));
            return obj.result;
          }
        }
        throw new Error(`HTTP MCP "${this.name}" stream ended without response`);
      }
      const json = await res.json();
      if (json?.error) throw new Error(json.error.message || JSON.stringify(json.error));
      return json?.result;
    } finally {
      this.requests.delete(controller);
      clearTimeout(timer);
    }
  }

  async callTool(toolName, args, timeoutMs = 60000) {
    return await this.request("tools/call", { name: toolName, arguments: args || {} }, timeoutMs);
  }

  close() {
    this.connected = false;
    this.closed = true;
    for (const request of this.requests) request.abort();
  }
}

export function discoverMcpConfigs(cwd, userConfigMcp = {}) {
  const merged = { ...(userConfigMcp || {}) };
  for (const rel of [".mcp.json", path.join(".dimo-code", "mcp.json")]) {
    const full = path.join(cwd, rel);
    if (!fs.existsSync(full)) continue;
    try {
      const parsed = JSON.parse(fs.readFileSync(full, "utf8"));
      const servers = parsed?.mcpServers || parsed?.servers || parsed;
      if (servers && typeof servers === "object" && !Array.isArray(servers)) {
        for (const [k, v] of Object.entries(servers)) {
          if (v && typeof v === "object" && !v.disabled) merged[k] = v;
        }
      }
    } catch {}
  }
  return merged;
}

function formatMcpToolResult(res, maxChars = 24000) {
  if (!res) return { content: "(empty MCP response)", isError: false };
  const isError = Boolean(res.isError);
  if (Array.isArray(res.content)) {
    const parts = res.content.map((item) => {
      if (item?.type === "text") return String(item.text || "");
      if (item?.type === "resource") return `[resource: ${item.resource?.uri || ""}] ${item.resource?.text || ""}`;
      return JSON.stringify(item);
    });
    return { content: budgetToolResult(parts.join("\n"), maxChars), isError };
  }
  return { content: budgetToolResult(typeof res === "string" ? res : JSON.stringify(res, null, 2), maxChars), isError };
}

export class McpManager {
  constructor(cwd, serverConfigs = {}) {
    this.cwd = cwd;
    this.serverConfigs = serverConfigs;
    this.connections = new Map();
  }

  async connectAll({ timeoutMs = 12000 } = {}) {
    const entries = Object.entries(this.serverConfigs || {}).filter(([, spec]) => spec && !spec.disabled);
    const statuses = [];
    await Promise.all(
      entries.map(async ([name, spec]) => {
        const conn = spec.url ? new HttpMcpConnection(name, spec) : new StdioMcpConnection(name, spec, this.cwd);
        // Own the transport before the first await so startup can be cancelled.
        this.connections.set(name, conn);
        try {
          await conn.connect({ timeoutMs });
          if (this.connections.get(name) !== conn) return conn.close();
          statuses.push({ name, ok: true, tools: conn.tools.length });
        } catch (err) {
          conn.error = err.message;
          conn.close();
          statuses.push({ name, ok: false, error: err.message, tools: 0 });
        }
      })
    );
    return statuses;
  }

  listStatuses() {
    return Array.from(this.connections.values()).map((c) => ({
      name: c.name,
      connected: c.connected,
      tools: c.tools.length,
      error: c.error
    }));
  }

  getToolAdapters({ maxChars = 24000 } = {}) {
    const adapters = [];
    for (const conn of this.connections.values()) {
      if (!conn.connected) continue;
      const safeServer = conn.name.replace(/[^a-zA-Z0-9_-]/g, "_");
      for (const tool of conn.tools) {
        const safeTool = String(tool.name || "tool").replace(/[^a-zA-Z0-9_-]/g, "_");
        const fullName = `mcp__${safeServer}__${safeTool}`;
        const readOnly = Boolean(tool.annotations?.readOnlyHint);
        adapters.push({
          name: fullName,
          mutating: !readOnly,
          description: `[MCP:${conn.name}] ${tool.description || tool.name}`,
          parameters: tool.inputSchema || { type: "object", properties: {} },
          preview(args) {
            return `${fullName}(${JSON.stringify(args || {}).slice(0, 100)})`;
          },
          async execute(args) {
            try {
              const res = await conn.callTool(tool.name, args);
              return formatMcpToolResult(res, maxChars);
            } catch (err) {
              return { content: `MCP tool error (${fullName}): ${err.message}`, isError: true };
            }
          }
        });
      }
    }
    return adapters;
  }

  closeAll() {
    for (const conn of this.connections.values()) {
      try { conn.close(); } catch {}
    }
    this.connections.clear();
  }
}
