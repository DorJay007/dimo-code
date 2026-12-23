import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { parseCliArgs } from '../src/cli/args.js';
import { AgentEvents } from '../src/agent/events.js';
import { BackgroundIndex } from '../src/index/background.js';
import { createCodebaseSearchTool } from '../src/index/codebase-index.js';
import { Conversation } from '../dist/ui/ink/store.js';
import { edit } from '../dist/ui/ink/app.js';

test('Ink is opt-in and rejects unknown renderers', () => {
  assert.equal(parseCliArgs([]).tui, 'native');
  assert.equal(parseCliArgs(['--tui=ink']).tui, 'ink');
  assert.throws(() => parseCliArgs(['--tui', 'web']), /--tui/);
});

test('Ink editor handles combined emoji, CJK, multiline paste and completion', () => {
  const empty = { text: '', cursor: 0 };
  let state = edit(empty, { type: 'paste', text: '中文\r\n👩‍💻' });
  state = edit(state, { type: 'backspace' });
  assert.deepEqual(state, { text: '中文\n', cursor: 3 });
  assert.equal(edit({ text: '/he', cursor: 3 }, { type: 'tab' }).text, '/help');
});

test('stream bursts flush at tool boundaries, preserve order and detach cleanly', () => {
  const store = new Conversation();
  const events = new AgentEvents();
  const off = events.subscribe(store.receive);
  const before = store.snapshot();
  for (let i = 0; i < 500; i++) events.publish({ type: 'text_delta', text: '字' });
  assert.equal(store.snapshot(), before);
  events.publish({ type: 'tool_start', name: 'read', id: '1', preview: 'file' });
  assert.equal(store.snapshot().tools.size, 1);
  events.publish({ type: 'tool_end', name: 'read', id: '1', isError: false });
  events.publish({ type: 'text_delta', text: '完成' });
  events.publish({ type: 'turn_end', text: '完成', usage: null });
  store.finish();
  off();
  events.publish({ type: 'thinking_delta', text: 'x' });
  assert.equal(store.snapshot().phase, '');
  assert.deepEqual(store.snapshot().history.map(m => m.text), ['字'.repeat(500), '✓ read', '完成']);
});

test('lazy index supports simultaneous queries, abort, explicit rebuild and shutdown', async () => {
  const cwd = mkdtempSync(join(tmpdir(), 'dimo-worker-'));
  const cacheDir = join(cwd, '.cache');
  const index = new BackgroundIndex(cwd, { cacheDir });
  try {
    writeFileSync(join(cwd, 'sample.js'), 'export function parseWidget() { return 42; }');
    const tool = createCodebaseSearchTool(index);
    assert.equal(existsSync(cacheDir), false);
    const ctrl = new AbortController();
    const abandoned = index.search('widget', {}, ctrl.signal);
    ctrl.abort();
    await assert.rejects(abandoned, { name: 'AbortError' });
    const [result, empty] = await Promise.all([tool.execute({ query: 'parseWidget' }), index.search('notfoundxyz')]);
    assert.match(result.content, /sample\.js/);
    assert.deepEqual(empty, []);
    assert.ok((await index.build({ force: true })).totalFiles >= 1);
  } finally {
    await index.dispose();
    rmSync(cwd, { recursive: true, force: true });
  }
  await assert.rejects(index.search('test'), /closed/);
});