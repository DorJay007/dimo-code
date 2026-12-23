import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { PassThrough } from "node:stream";
import { parseCliArgs } from "../src/cli/args.js";
import { runRpcMode } from "../src/protocols/rpc.js";
import { runAcpMode } from "../src/protocols/acp.js";
import { AgentRuntime } from "../src/agent/loop.js";
import { Session } from "../src/agent/session.js";
import { createDefaultToolRegistry } from "../src/tools/registry.js";
import { PermissionGate } from "../src/tools/permissions.js";
import { defaultCliConfig } from "../src/config/defaults.js";

function startSimpleSseServer(replyText) {
  return new Promise((resolve) => {
    const server = http.createServer((req, res) => {
      req.resume();
      req.on("end", () => {
        res.writeHead(200, { "content-type": "text/event-stream" });
        res.write(`data: ${JSON.stringify({ type: "response.output_text.delta", delta: replyText })}\n\n`);
        res.write(`data: ${JSON.stringify({ type: "response.completed", response: { usage: { input_tokens: 10, output_tokens: 5 } } })}\n\n`);
        res.end();
      });
    });
    server.listen(0, "127.0.0.1", () => {
      resolve({
        baseUrl: `http://127.0.0.1:${server.address().port}/v1`,
        close: () => new Promise((r) => server.close(r))
      });
    });
  });
}

function makeTestRuntime(baseUrl) {
  const provider = { id: "mock", type: "openai_responses", baseUrl, apiKey: "sk-test", models: ["gpt-5.3-codex"], defaultModel: "gpt-5.3-codex" };
  const config = defaultCliConfig();
  config.providers = [provider];
  const session = Session.create({ cwd: process.cwd(), inMemory: true });
  const { registry } = createDefaultToolRegistry({ cwd: process.cwd(), config });
  return new AgentRuntime({
    cwd: process.cwd(),
    config,
    provider,
    model: "gpt-5.3-codex",
    session,
    toolRegistry: registry,
    permissionGate: new PermissionGate({ autoApprove: true })
  });
}

test("cli args: parses flags, subcommands, and modes accurately", () => {
  const a1 = parseCliArgs(["-y", "-p", "-m", "openai:gpt-5.3-codex", "--thinking", "high", "fix", "bug"]);
  assert.equal(a1.auto, true);
  assert.equal(a1.print, true);
  assert.equal(a1.model, "openai:gpt-5.3-codex");
  assert.equal(a1.thinking, "high");
  assert.deepEqual(a1.positionals, ["fix", "bug"]);

  const a2 = parseCliArgs(["config", "import", "my.json"]);
  assert.equal(a2.subcommand, "config");
  assert.deepEqual(a2.subargs, ["import", "my.json"]);

  const a3 = parseCliArgs(["--mode", "acp"]);
  assert.equal(a3.mode, "acp");
});

test("rpc mode: handles ready, session_info, prompt streaming, and shutdown", async () => {
  const prevUsage = process.env.DIMO_CODE_USAGE_FILE;
  process.env.DIMO_CODE_USAGE_FILE = "off";
  const mock = await startSimpleSseServer("rpc-hello");
  const runtime = makeTestRuntime(mock.baseUrl);
  const input = new PassThrough();
  const output = new PassThrough();
  const lines = [];
  output.on("data", (c) => {
    for (const l of c.toString("utf8").split("\n").filter(Boolean)) lines.push(JSON.parse(l));
  });

  try {
    const done = runRpcMode(runtime, { input, output });
    input.write(`${JSON.stringify({ id: "1", cmd: "session_info" })}\n`);
    input.write(`${JSON.stringify({ id: "2", cmd: "prompt", prompt: "hello" })}\n`);
    await new Promise((r) => setTimeout(r, 250));
    input.write(`${JSON.stringify({ id: "3", cmd: "shutdown" })}\n`);
    input.end();
    await done;

    assert.equal(lines[0].type, "ready");
    assert.ok(lines.some((m) => m.id === "1" && m.ok === true && m.result.model === "gpt-5.3-codex"));
    assert.ok(lines.some((m) => m.type === "event" && m.event.type === "text_delta" && m.event.text === "rpc-hello"));
    assert.ok(lines.some((m) => m.id === "2" && m.ok === true && m.result.text === "rpc-hello"));
  } finally {
    await mock.close();
    if (prevUsage === undefined) delete process.env.DIMO_CODE_USAGE_FILE;
    else process.env.DIMO_CODE_USAGE_FILE = prevUsage;
  }
});

test("acp mode: handles initialize, session/new, session/set_mode, and session/prompt updates", async () => {
  const prevUsage = process.env.DIMO_CODE_USAGE_FILE;
  process.env.DIMO_CODE_USAGE_FILE = "off";
  const mock = await startSimpleSseServer("acp-hello");
  const runtime = makeTestRuntime(mock.baseUrl);
  const input = new PassThrough();
  const output = new PassThrough();
  const msgs = [];
  output.on("data", (c) => {
    for (const l of c.toString("utf8").split("\n").filter(Boolean)) msgs.push(JSON.parse(l));
  });

  try {
    const done = runAcpMode(runtime, { input, output });
    input.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: 1 } })}\n`);
    input.write(`${JSON.stringify({ jsonrpc: "2.0", id: 2, method: "session/new", params: { cwd: process.cwd() } })}\n`);
    input.write(`${JSON.stringify({ jsonrpc: "2.0", id: 3, method: "session/set_mode", params: { modeId: "auto" } })}\n`);
    input.write(`${JSON.stringify({ jsonrpc: "2.0", id: 4, method: "session/prompt", params: { prompt: [{ type: "text", text: "ping" }] } })}\n`);
    await new Promise((r) => setTimeout(r, 250));
    input.end();
    await done;

    const initResp = msgs.find((m) => m.id === 1);
    assert.equal(initResp.result.agentInfo.name, "dimo-code");
    assert.ok(msgs.find((m) => m.id === 2)?.result?.sessionId);
    assert.equal(msgs.find((m) => m.id === 3)?.result?.currentModeId, "auto");
    assert.ok(msgs.some((m) => m.method === "session/update" && m.params.update.sessionUpdate === "agent_message_chunk" && m.params.update.content.text === "acp-hello"));
    assert.equal(msgs.find((m) => m.id === 4)?.result?.stopReason, "end_turn");
  } finally {
    await mock.close();
    if (prevUsage === undefined) delete process.env.DIMO_CODE_USAGE_FILE;
    else process.env.DIMO_CODE_USAGE_FILE = prevUsage;
  }
});
