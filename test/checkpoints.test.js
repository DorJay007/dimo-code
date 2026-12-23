import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { review, changeHistory, historyCommand } from '../src/agent/checkpoints.js';
import { Session } from '../src/agent/session.js';
import { createWriteTool, createDeleteFileTool } from '../src/tools/write.js';
import { PermissionGate } from '../src/tools/permissions.js';

function setup(t) {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'dimo-review-'));
  t.after(() => fs.rmSync(cwd, { recursive: true, force: true }));
  const session = Session.create({ cwd, inMemory: true });
  const runtime = { cwd, session, permissionGate: new PermissionGate({ autoApprove: true }) };
  const turn = { messages: [], count: 0 };
  const write = (file, content) => review(runtime, createWriteTool(cwd), { path: file, content }, undefined, turn);
  return { runtime, turn, write, a: path.join(cwd, 'a'), b: path.join(cwd, 'b') };
}

function diskFixture(t) {
  const fixture = setup(t);
  const { runtime } = fixture;
  for (const [key, value] of Object.entries({ DIMO_CODE_HOME: path.join(runtime.cwd, '.home'), DIMO_CODE_CHECKPOINTS: '1' })) {
    const previous = process.env[key];
    t.after(() => { if (previous === undefined) delete process.env[key]; else process.env[key] = previous; });
    process.env[key] = value;
  }
  runtime.session = Session.create({ cwd: runtime.cwd });
  return { ...fixture, reload() { runtime.session = Session.loadFromFile(runtime.session.filePath); } };
}

test('disk history restores redo, grouped rewind and pre-turn messages after reload', async t => {
  const { runtime, turn, write, reload, a, b } = diskFixture(t);
  const first = { role: 'user', content: 'keep' };
  runtime.session.appendMessage(first);
  turn.anchor = runtime.session.lastEntryId;
  turn.messages = [first];
  runtime.session.appendMessage({ role: 'user', content: 'remove' });
  await write('a', '1'); await write('a', '2'); await write('b', '3');
  reload();
  historyCommand(runtime, '/undo');
  assert.ok(!fs.existsSync(b));
  reload();
  historyCommand(runtime, '/redo');
  reload();
  assert.throws(() => historyCommand(runtime, '/rewind'), /rewind yes/);
  assert.equal(fs.readFileSync(b, 'utf8'), '3');
  historyCommand(runtime, '/rewind', 'yes');
  reload();
  assert.deepEqual(runtime.session.messages, [first]);
  assert.ok(!fs.existsSync(a) && !fs.existsSync(b));
  assert.throws(() => changeHistory(runtime, '/undo'), /暂无/);
});

test('clear requires confirmation and discards both stacks without changing files', async t => {
  const { runtime, write, reload, a } = diskFixture(t);
  await write('a', 'keep'); await write('b', 'undo');
  historyCommand(runtime, '/undo');
  assert.throws(() => historyCommand(runtime, '/clear'), /clear yes/);
  assert.throws(() => historyCommand(runtime, '/clear', 'yes', 'plan'), /agent/);
  assert.throws(() => historyCommand(runtime, '/redo', '', 'ask'), /agent/);
  assert.match(historyCommand(runtime, '/checkpoints', '', 'ask'), /a$/);
  historyCommand(runtime, '/clear', 'yes');
  assert.throws(() => changeHistory(runtime, '/undo'), /暂无/);
  reload();
  assert.throws(() => changeHistory(runtime, '/redo'), /暂无/);
  assert.equal(fs.readFileSync(a, 'utf8'), 'keep');
});

test('restore rechecks sandbox and preserves binary data', async t => {
  const { runtime, turn, reload, a } = diskFixture(t);
  const bytes = Buffer.from([0, 255, 128, 10]);
  fs.writeFileSync(a, bytes);
  await review(runtime, createDeleteFileTool(runtime.cwd), { paths: ['a'] }, undefined, turn);
  reload();
  runtime.sandbox = { assertWritablePath() { throw new Error('read-only'); } };
  assert.throws(() => changeHistory(runtime, '/undo'), /read-only/);
  assert.ok(!fs.existsSync(a));
  runtime.sandbox = null;
  changeHistory(runtime, '/undo');
  assert.deepEqual(fs.readFileSync(a), bytes);
});

test('cancellation during approval leaves no file or snapshot', async t => {
  const { runtime, turn, a } = setup(t);
  const controller = new AbortController();
  runtime.permissionGate.check = async () => { controller.abort(); return { approved: true }; };
  const result = await review(runtime, createWriteTool(runtime.cwd), { path: 'a', content: 'new' }, controller.signal, turn);
  assert.ok(result.isError && !fs.existsSync(a));
  assert.throws(() => changeHistory(runtime, '/undo'), /暂无/);
});

test('evicted entries prevent partial turn rewind', async t => {
  const { runtime, write, a } = setup(t);
  for (let i = 0; i < 31; i++) await write('a', String(i));
  assert.throws(() => changeHistory(runtime, '/rewind'), /不完整/);
  assert.equal(fs.readFileSync(a, 'utf8'), '30');
});

test('undo, redo and rewind preflight across multiple files', async t => {
  const { runtime, write, a, b } = setup(t);
  runtime.session.appendMessage({ role: 'user', content: 'change' });
  await write('a', 'one'); await write('a', 'two'); await write('b', 'three');
  changeHistory(runtime, '/undo');
  assert.ok(!fs.existsSync(b));
  changeHistory(runtime, '/redo');
  fs.writeFileSync(a, 'external');
  assert.throws(() => changeHistory(runtime, '/rewind'), /外部修改/);
  assert.equal(fs.readFileSync(b, 'utf8'), 'three');
  fs.writeFileSync(a, 'two');
  changeHistory(runtime, '/rewind');
  assert.ok(!fs.existsSync(a) && !fs.existsSync(b));
  assert.deepEqual(runtime.session.messages, []);
});

test('per-file delete approval and stale preview protection', async t => {
  const { runtime, turn, write, a, b } = setup(t);
  await write('a', 'one'); await write('b', 'two');
  runtime.permissionGate = new PermissionGate({ autoApprove: false, promptApproval: async ({ args, diff }) => {
    if (args.paths) return args.paths[0] === 'a' ? 'allow' : 'deny';
    if (diff.includes('+new')) fs.writeFileSync(b, 'external');
    return 'allow';
  } });
  const res = await review(runtime, createDeleteFileTool(runtime.cwd), { paths: ['a', 'b'] }, undefined, turn);
  assert.ok(res.isError && !fs.existsSync(a) && fs.existsSync(b));
  assert.ok((await write('b', 'new')).isError);
  assert.equal(fs.readFileSync(b, 'utf8'), 'external');
});