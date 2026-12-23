import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { defaultCliConfig } from '../src/config/defaults.js';
import { createRuntime } from '../src/app/create-runtime.js';
import { McpManager } from '../src/mcp/client.js';
import { turnPolicy, waitForTools } from '../src/agent/modes.js';
import { createInkServices } from '../src/ui/ink-services.js';
import { Conversation } from '../dist/ui/ink/store.js';
import { matches } from '../dist/ui/ink/panels.js';

async function fixture(t, options = {}, config = defaultCliConfig()) {
  const cwd = mkdtempSync(join(tmpdir(), 'dimo-modes-'));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const { runtime } = await createRuntime(cwd, { noSession: true, noIndex: true, noMcp: true, ...options }, config);
  t.after(() => runtime.dispose());
  return runtime;
}

test('ask and plan enforce the inspection allowlist at both schema and dispatch boundaries', async t => {
  const runtime = await fixture(t, { auto: true });
  const registry = runtime.toolRegistry;
  registry.register({ name: 'mcp__sample__lookup', mutating: false });
  for (const mode of ['ask', 'plan']) {
    const policy = turnPolicy(mode, registry, 'original');
    assert.deepEqual(policy.schemas.map(item => item.name), ['find', 'grep', 'ls', 'read']);
    assert.equal(policy.get('read'), registry.get('read'));
    for (const forbidden of ['edit', 'bash', 'write', 'delete_file', 'remember', 'mcp__sample__lookup']) {
      assert.equal(policy.get(forbidden), null);
    }
    if (mode === 'plan') assert.match(policy.system, /Do not implement/);
  }
  assert.equal(turnPolicy('agent', registry, 'original').get('edit'), registry.get('edit'));
  assert.throws(() => turnPolicy('other', registry, ''), /Unknown/);
});

test('background MCP exposes the UI before discovery; pending turns can cancel and filters still apply', async t => {
  let finish;
  const ready = new Promise(resolve => { finish = resolve; });
  t.mock.method(McpManager.prototype, 'connectAll', () => ready);
  t.mock.method(McpManager.prototype, 'getToolAdapters', () => [{ name: 'approved' }, { name: 'excluded' }]);
  const config = defaultCliConfig();
  config.mcpServers = { demo: { command: 'mock' } };
  const runtime = await fixture(t, { noMcp: false, backgroundMcp: true, tools: ['approved', 'read'] }, config);
  assert.equal(runtime.toolRegistry.get('approved'), null);
  const controller = new AbortController();
  const waiting = waitForTools(runtime.mcpReady, controller.signal);
  controller.abort();
  await assert.rejects(waiting, { name: 'AbortError' });
  finish();
  await runtime.mcpReady;
  assert.deepEqual(runtime.toolRegistry.list().map(item => item.name), ['approved', 'read']);
});

test('closing MCP during initialization aborts HTTP requests without resurrecting connections', async t => {
  t.mock.method(globalThis, 'fetch', (_, { signal }) => new Promise((_, reject) => {
    signal.addEventListener('abort', () => reject(signal.reason), { once: true });
  }));
  const manager = new McpManager(process.cwd(), { demo: { url: 'http://localhost/' } });
  const ready = manager.connectAll();
  manager.closeAll();
  await ready;
  assert.deepEqual(manager.listStatuses(), []);
});

test('Ink choices, context, model, thinking and memory-only session lifecycle', async t => {
  const runtime = await fixture(t);
  const services = createInkServices(runtime);
  const items = services.choices('/model');
  assert.ok(matches({ items, query: items[0].label.toUpperCase() }).length);
  services.select('/model', items[0].value);
  services.select('/thinking', 'high');
  assert.equal(runtime.thinking, 'high');
  assert.match(services.context(), /%/);
  assert.throws(() => services.choices('/sessions'), /no-session/);
  runtime.session.appendMessage({ role: 'user', content: 'hello' });
  runtime.permissionGate.allowToolForSession('edit');
  const source = runtime.session;
  services.select('/fork', '');
  assert.equal(runtime.session.parentSessionId, source.id);
  assert.equal(runtime.permissionGate.allowedTools.size, 0);
  services.select('/new', '');
  assert.equal(runtime.session.inMemory, true);
  assert.deepEqual(runtime.session.messages, []);
});

test('tool groups keep the supplied diff and clear detail history on session switch', () => {
  const store = new Conversation();
  const diff = '+line\n'.repeat(300);
  for (const name of ['read', 'edit']) {
    store.receive({ type: 'tool_start', name, id: name, preview: 'sample.js' });
    store.receive({ type: 'tool_end', name, id: name, content: 'OK', diff: name === 'edit' ? diff : '' });
  }
  store.receive({ type: 'llm_start' });
  assert.equal(store.snapshot().history.length, 1);
  assert.equal(store.details[1].diff, diff);
  assert.match(store.details[1].content, /sample.js/);
  store.restore([{ role: 'assistant', content: 'restored' }]);
  assert.equal(store.details.length, 0);
  assert.equal(store.snapshot().history[0].text, 'restored');
});