import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { McpManager } from "../src/mcp/client.js";

test("mcp-client: connects to stdio MCP server, lists tools, and executes tool call", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-code-mcp-"));
  const serverScript = path.join(dir, "mock-mcp.mjs");
  fs.writeFileSync(
    serverScript,
    `import readline from "node:readline";
const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "initialize") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name: "mock-mcp", version: "1.0" } } }) + "\\n");
  } else if (msg.method === "tools/list") {
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { tools: [{ name: "echo_upper", description: "Uppercases text", annotations: { readOnlyHint: true }, inputSchema: { type: "object", properties: { text: { type: "string" } }, required: ["text"] } }] } }) + "\\n");
  } else if (msg.method === "tools/call") {
    const t = String(msg.params?.arguments?.text || "").toUpperCase();
    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { content: [{ type: "text", text: "ECHO:" + t }] } }) + "\\n");
  }
});
`,
    "utf8"
  );

  const mgr = new McpManager(dir, {
    demo: { command: process.execPath, args: [serverScript] }
  });

  try {
    const statuses = await mgr.connectAll({ timeoutMs: 8000 });
    assert.equal(statuses.length, 1);
    assert.equal(statuses[0].ok, true);
    assert.equal(statuses[0].tools, 1);

    const adapters = mgr.getToolAdapters();
    assert.equal(adapters.length, 1);
    assert.equal(adapters[0].name, "mcp__demo__echo_upper");
    assert.equal(adapters[0].mutating, false); // readOnlyHint respected

    const res = await adapters[0].execute({ text: "hello world" });
    assert.equal(res.isError, false);
    assert.equal(res.content, "ECHO:HELLO WORLD");
  } finally {
    mgr.closeAll();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
