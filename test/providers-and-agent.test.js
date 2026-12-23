import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { streamModelTurn } from "../src/providers/index.js";
import { AgentRuntime } from "../src/agent/loop.js";
import { Session } from "../src/agent/session.js";
import { createDefaultToolRegistry } from "../src/tools/registry.js";
import { PermissionGate } from "../src/tools/permissions.js";
import { defaultCliConfig } from "../src/config/defaults.js";
import { computeLineHash } from "../src/tools/hashline.js";

function startMockServer(handler) {
  return new Promise((resolve) => {
    const server = http.createServer(handler);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({
        baseUrl: `http://127.0.0.1:${addr.port}/v1`,
        close: () => new Promise((r) => server.close(r))
      });
    });
  });
}

function readReqBody(req) {
  return new Promise((resolve) => {
    let data = "";
    req.on("data", (c) => { data += c; });
    req.on("end", () => resolve(JSON.parse(data || "{}")));
  });
}

test("providers: all 4 protocols stream text, tool calls, and cached usage", async () => {
  const prevUsage = process.env.DIMO_CODE_USAGE_FILE;
  process.env.DIMO_CODE_USAGE_FILE = "off";

  const mock = await startMockServer(async (req, res) => {
    await readReqBody(req);
    res.writeHead(200, { "content-type": "text/event-stream" });

    if (req.url.endsWith("/responses")) {
      res.write(`data: ${JSON.stringify({ type: "response.output_text.delta", delta: "hi-resp" })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.completed", response: { usage: { input_tokens: 100, input_tokens_details: { cached_tokens: 80 }, output_tokens: 12 } } })}\n\n`);
    } else if (req.url.endsWith("/chat/completions")) {
      res.write(`data: ${JSON.stringify({ choices: [{ delta: { content: "hi-compat" } }] })}\n\n`);
      res.write(`data: ${JSON.stringify({ choices: [{ delta: {}, finish_reason: "stop" }], usage: { prompt_tokens: 50, prompt_tokens_details: { cached_tokens: 20 }, completion_tokens: 6 } })}\n\n`);
      res.write("data: [DONE]\n\n");
    } else if (req.url.endsWith("/messages")) {
      res.write(`event: message_start\ndata: ${JSON.stringify({ type: "message_start", message: { usage: { input_tokens: 20, cache_read_input_tokens: 40, output_tokens: 1 } } })}\n\n`);
      res.write(`event: content_block_delta\ndata: ${JSON.stringify({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "hi-claude" } })}\n\n`);
      res.write(`event: message_delta\ndata: ${JSON.stringify({ type: "message_delta", delta: { stop_reason: "end_turn" }, usage: { output_tokens: 9 } })}\n\n`);
    } else if (req.url.includes(":streamGenerateContent")) {
      res.write(`data: ${JSON.stringify({ candidates: [{ content: { parts: [{ text: "hi-gemini" }] }, finishReason: "STOP" }], usageMetadata: { promptTokenCount: 30, cachedContentTokenCount: 10, candidatesTokenCount: 5 } })}\n\n`);
    }
    res.end();
  });

  try {
    const r1 = await streamModelTurn({
      provider: { id: "p1", type: "openai_responses", baseUrl: mock.baseUrl, apiKey: "sk-test" },
      model: "gpt-5.3-codex",
      messages: [{ role: "user", content: "hi" }]
    });
    assert.equal(r1.text, "hi-resp");
    assert.equal(r1.usage.cachedTokens, 80);

    const r2 = await streamModelTurn({
      provider: { id: "p2", type: "openai_compatible", baseUrl: mock.baseUrl, apiKey: "sk-test" },
      model: "gpt-5.2",
      messages: [{ role: "user", content: "hi" }]
    });
    assert.equal(r2.text, "hi-compat");
    assert.equal(r2.usage.cachedTokens, 20);

    const r3 = await streamModelTurn({
      provider: { id: "p3", type: "anthropic", baseUrl: mock.baseUrl, apiKey: "sk-test" },
      model: "claude-sonnet-4-5",
      messages: [{ role: "user", content: "hi" }]
    });
    assert.equal(r3.text, "hi-claude");
    assert.equal(r3.usage.inputTokens, 60);
    assert.equal(r3.usage.cachedTokens, 40);

    const r4 = await streamModelTurn({
      provider: { id: "p4", type: "gemini_ai_studio", baseUrl: mock.baseUrl, apiKey: "sk-test" },
      model: "gemini-2.5-pro",
      messages: [{ role: "user", content: "hi" }]
    });
    assert.equal(r4.text, "hi-gemini");
    assert.equal(r4.usage.cachedTokens, 10);
  } finally {
    await mock.close();
    if (prevUsage === undefined) delete process.env.DIMO_CODE_USAGE_FILE;
    else process.env.DIMO_CODE_USAGE_FILE = prevUsage;
  }
});

test("agent loop: executes read -> hashline edit -> final response and logs shared usage.jsonl", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-code-agent-"));
  const usageFile = path.join(dir, "usage.jsonl");
  const prevUsage = process.env.DIMO_CODE_USAGE_FILE;
  process.env.DIMO_CODE_USAGE_FILE = usageFile;

  const targetFile = path.join(dir, "app.js");
  fs.writeFileSync(targetFile, "export const val = 1;\n", "utf8");
  const anchor1 = `1#${computeLineHash("export const val = 1;")}`;

  let step = 0;
  const mock = await startMockServer(async (req, res) => {
    await readReqBody(req);
    step++;
    res.writeHead(200, { "content-type": "text/event-stream" });
    if (step === 1) {
      res.write(`data: ${JSON.stringify({ type: "response.output_item.added", item: { id: "fc1", call_id: "c1", type: "function_call", name: "read", arguments: "" } })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.function_call_arguments.done", item_id: "fc1", arguments: JSON.stringify({ path: "app.js" }) })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.completed", response: { usage: { input_tokens: 120, input_tokens_details: { cached_tokens: 0 }, output_tokens: 20 } } })}\n\n`);
    } else if (step === 2) {
      const editArgs = { path: "app.js", edits: [{ op: "replace", start_anchor: anchor1, content: "export const val = 42;" }] };
      res.write(`data: ${JSON.stringify({ type: "response.output_item.added", item: { id: "fc2", call_id: "c2", type: "function_call", name: "edit", arguments: "" } })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.function_call_arguments.done", item_id: "fc2", arguments: JSON.stringify(editArgs) })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.completed", response: { usage: { input_tokens: 200, input_tokens_details: { cached_tokens: 120 }, output_tokens: 30 } } })}\n\n`);
    } else {
      res.write(`data: ${JSON.stringify({ type: "response.output_text.delta", delta: "Updated app.js val to 42." })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.completed", response: { usage: { input_tokens: 260, input_tokens_details: { cached_tokens: 200 }, output_tokens: 10 } } })}\n\n`);
    }
    res.end();
  });

  try {
    const provider = { id: "mock", type: "openai_responses", baseUrl: mock.baseUrl, apiKey: "sk-mock", models: ["gpt-5.3-codex"], defaultModel: "gpt-5.3-codex" };
    const config = defaultCliConfig();
    config.providers = [provider];
    const session = Session.create({ cwd: dir, inMemory: true });
    const { registry, taskStore, processManager } = createDefaultToolRegistry({ cwd: dir, config });
    let approvedEdit = false;
    const gate = new PermissionGate({
      autoApprove: false,
      promptApproval: async ({ toolName }) => {
        if (toolName === "edit") approvedEdit = true;
        return "allow";
      }
    });

    const runtime = new AgentRuntime({
      cwd: dir,
      config,
      provider,
      model: "gpt-5.3-codex",
      session,
      toolRegistry: registry,
      permissionGate: gate,
      taskStore,
      processManager
    });

    const published = [], legacy = [];
    const unsubscribe = runtime.events.subscribe(event => published.push(event.type));
    const out = await runtime.runTurn("Change val to 42 in app.js", { onEvent: event => legacy.push(event.type) });
    unsubscribe();
    assert.deepEqual(published, legacy);
    assert.ok(published.includes("tool_start"));
    assert.equal(published.at(-1), "turn_end");
    assert.equal(out.turns, 3);
    assert.equal(out.text, "Updated app.js val to 42.");
    assert.equal(approvedEdit, true);
    assert.equal(fs.readFileSync(targetFile, "utf8"), "export const val = 42;\n");

    const usageLines = fs.readFileSync(usageFile, "utf8").trim().split("\n").map((l) => JSON.parse(l));
    assert.equal(usageLines.length, 3);
    assert.equal(usageLines[2].cached, 200);
    assert.equal(usageLines[2].ep, "cli-chat");
    runtime.dispose();
  } finally {
    await mock.close();
    fs.rmSync(dir, { recursive: true, force: true });
    if (prevUsage === undefined) delete process.env.DIMO_CODE_USAGE_FILE;
    else process.env.DIMO_CODE_USAGE_FILE = prevUsage;
  }
});

test("agent loop: skips same-turn bash when preceding edit fails", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-code-skip-"));
  const prevUsage = process.env.DIMO_CODE_USAGE_FILE;
  process.env.DIMO_CODE_USAGE_FILE = "off";
  fs.writeFileSync(path.join(dir, "a.js"), "const x = 1;\n", "utf8");

  let step = 0;
  const mock = await startMockServer(async (req, res) => {
    await readReqBody(req);
    step++;
    res.writeHead(200, { "content-type": "text/event-stream" });
    if (step === 1) {
      // Bad anchor edit + bash touch marker in same turn -> bash MUST be skipped!
      res.write(`data: ${JSON.stringify({ type: "response.output_item.added", item: { id: "fc1", call_id: "c1", type: "function_call", name: "edit", arguments: "" } })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.function_call_arguments.done", item_id: "fc1", arguments: JSON.stringify({ path: "a.js", edits: [{ op: "replace", start_anchor: "1#zz", content: "const x = 2;" }] }) })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.output_item.added", item: { id: "fc2", call_id: "c2", type: "function_call", name: "bash", arguments: "" } })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.function_call_arguments.done", item_id: "fc2", arguments: JSON.stringify({ command: "echo ran > should-not-exist.txt" }) })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.completed", response: { usage: { input_tokens: 50, output_tokens: 10 } } })}\n\n`);
    } else {
      res.write(`data: ${JSON.stringify({ type: "response.output_text.delta", delta: "stopped" })}\n\n`);
      res.write(`data: ${JSON.stringify({ type: "response.completed", response: { usage: { input_tokens: 80, output_tokens: 5 } } })}\n\n`);
    }
    res.end();
  });

  try {
    const provider = { id: "mock", type: "openai_responses", baseUrl: mock.baseUrl, apiKey: "sk-mock", models: ["gpt-5.3-codex"], defaultModel: "gpt-5.3-codex" };
    const config = defaultCliConfig();
    config.providers = [provider];
    const session = Session.create({ cwd: dir, inMemory: true });
    const { registry, taskStore, processManager } = createDefaultToolRegistry({ cwd: dir, config });
    const runtime = new AgentRuntime({
      cwd: dir,
      config,
      provider,
      model: "gpt-5.3-codex",
      session,
      toolRegistry: registry,
      permissionGate: new PermissionGate({ autoApprove: true }),
      taskStore,
      processManager
    });
    const events = [];
    await runtime.runTurn("edit and run", { onEvent: (e) => events.push(e) });
    assert.equal(fs.existsSync(path.join(dir, "should-not-exist.txt")), false);
    assert.ok(events.some((e) => e.type === "tool_end" && e.name === "bash" && e.isError && /Skipped bash/.test(e.content)));
    runtime.dispose();
  } finally {
    await mock.close();
    fs.rmSync(dir, { recursive: true, force: true });
    if (prevUsage === undefined) delete process.env.DIMO_CODE_USAGE_FILE;
    else process.env.DIMO_CODE_USAGE_FILE = prevUsage;
  }
});
