import fs from 'node:fs';
import path from 'node:path';
import { randomUUID } from 'node:crypto';
import { resolveSafePath } from '../tools/fs-utils.js';
import { loadHistory, removeHistory, saveHistory } from './checkpoint-store.js';

const sessions = new WeakMap();
const limit = 8 * 1024 * 1024;
function history(session) {
  if (!sessions.has(session)) sessions.set(session, loadHistory(session));
  return sessions.get(session);
}

export function clearHistory(session) {
  removeHistory(session);
  sessions.delete(session);
}

function commit(session, state) {
  saveHistory(session, state);
  sessions.set(session, state);
}

function snapshot(file, sandbox) {
  sandbox?.assertWritablePath(file);
  const stat = fs.lstatSync(file, { throwIfNoEntry: false });
  if (!stat) return null;
  if (!stat.isFile() || stat.nlink !== 1 || stat.size > limit) throw new Error('快照仅支持不超过 8 MiB 的独立普通文件: ' + file);
  return { bytes: fs.readFileSync(file), mode: stat.mode & 0o777 };
}

function verify(file, expected, actual) {
  if (actual?.mode !== expected?.mode || (actual && !actual.bytes.equals(expected.bytes))) {
    throw new Error('文件已被外部修改，停止操作: ' + file);
  }
}

function apply(file, from, to, sandbox) {
  verify(file, from, snapshot(file, sandbox));
  if (!to) return fs.unlinkSync(file);
  const dir = path.dirname(file);
  fs.mkdirSync(dir, { recursive: true });
  const tmp = path.join(dir, '.dimo-' + randomUUID());
  const fd = fs.openSync(tmp, 'wx', 0o600);
  try {
    try {
      fs.writeFileSync(fd, to.bytes);
      fs.fchmodSync(fd, to.mode);
    } finally { fs.closeSync(fd); }
    verify(file, from, snapshot(file, sandbox));
    if (from) fs.renameSync(tmp, file);
    else fs.linkSync(tmp, file);
  } finally { fs.rmSync(tmp, { force: true }); }
}

export async function review(runtime, tool, args, signal, turn) {
  const { session, cwd, sandbox, permissionGate } = runtime;
  const deleting = tool.name === 'delete_file';
  const requests = deleting && Array.isArray(args?.paths) ? args.paths.map(p => ({ paths: [p] })) : [args];
  if (!requests.length) throw new Error('paths must not be empty');
  const results = [];
  for (const request of requests) {
    try {
      signal?.throwIfAborted();
      const file = resolveSafePath(deleting ? request.paths[0] : request.path, cwd);
      const before = snapshot(file, sandbox);
      const result = await tool.execute(request, { previewOnly: true });
      if (result.isError) { results.push(result); continue; }
      const after = deleting ? null : { bytes: Buffer.from(result.nextText), mode: before?.mode ?? (0o666 & ~process.umask()) };
      delete result.nextText;
      if (after && after.bytes.length > limit) throw new Error('文件超过 8 MiB');
      signal?.throwIfAborted();
      const gate = await permissionGate.check(tool, request, result.diff);
      if (!gate.approved) throw new Error('Permission denied: ' + gate.reason);
      signal?.throwIfAborted();
      if (runtime.session !== session) throw new Error('会话已切换');
      if (!before || !after || !before.bytes.equals(after.bytes)) {
        const state = history(session);
        const past = state.past.slice();
        turn.anchor ??= session.lastEntryId;
        const size = (before?.bytes.length || 0) + (after?.bytes.length || 0);
        apply(file, before, after, sandbox);
        past.push({ file, before, after, turn, size, index: turn.count++ });
        while (past.length > 30 || past.reduce((sum, e) => sum + e.size, 0) > 8 * limit) past.shift();
        try { commit(session, { ...state, past, future: [] }); }
        catch (error) {
          turn.count--;
          apply(file, after, before, sandbox);
          throw error;
        }
      } else verify(file, before, snapshot(file, sandbox));
      results.push(result);
    } catch (error) {
      results.push({ isError: true, content: String(request?.path ?? request?.paths?.[0]) + ': ' + error.message });
      if (signal?.aborted) break;
    }
  }
  if (results.length === 1) return results[0];
  return { content: results.map(r => r.content).join('\n'), diff: results.map(r => r.diff).filter(Boolean).join('\n'), isError: results.some(r => r.isError) };
}

export function historyCommand(runtime, command, arg = '', mode = 'agent') {
  if (mode !== 'agent' && command !== '/checkpoints') throw new Error('请先切换到 /agent 模式');
  if (command === '/clear') {
    if (arg !== 'yes') throw new Error('将清空当前上下文和全部快照，不改动文件。输入 /clear yes 确认');
    runtime.session.resetMessages();
    runtime.permissionGate.allowedTools.clear();
    return '已清空当前上下文与快照';
  }
  if (command === '/rewind' && arg !== 'yes') {
    const { past, future } = history(runtime.session);
    const turn = past.at(-1)?.turn;
    if (!turn) throw new Error('暂无可用快照');
    const group = past.filter(e => e.turn === turn);
    if (future.length || group.length !== turn.count) throw new Error('快照不完整，请使用 /undo 或 /redo');
    const files = [...new Set(group.map(e => e.file))];
    throw new Error(`将回退以下文件和该轮起的对话，无法重做。输入 /rewind yes 确认\n${files.join('\n')}`);
  }
  return changeHistory(runtime, command);
}

export function changeHistory({ session, sandbox }, command) {
  const state = history(session);
  const past = state.past.slice(), future = state.future.slice();
  if (command === '/checkpoints') return past.map(e => e.file).join('\n') || '暂无快照';
  if (!['/undo', '/redo', '/rewind'].includes(command)) throw new Error('未知操作');
  const redo = command === '/redo';
  const source = redo ? future : past;
  const item = source.at(-1);
  if (!item) throw new Error('暂无可用快照');
  if (command !== '/rewind') {
    apply(item.file, redo ? item.before : item.after, redo ? item.after : item.before, sandbox);
    (redo ? past : future).push(source.pop());
    try { commit(session, { ...state, past, future }); }
    catch (error) {
      apply(item.file, redo ? item.after : item.before, redo ? item.before : item.after, sandbox);
      throw error;
    }
    return (redo ? '已重做 ' : '已撤销 ') + item.file;
  }
  const group = past.filter(e => e.turn === item.turn).reverse();
  if (future.length || group.length !== item.turn.count) throw new Error('快照不完整，请使用 /undo 或 /redo');
  // Simulate the entire reverse sequence before touching any file.
  const expected = new Map();
  for (const e of group) {
    verify(e.file, e.after, expected.has(e.file) ? expected.get(e.file) : snapshot(e.file, sandbox));
    expected.set(e.file, e.before);
  }
  const done = [];
  const original = session.messages;
  try {
    for (const e of group) {
      apply(e.file, e.after, e.before, sandbox);
      done.push(e);
    }
    past.splice(-group.length);
    commit(session, { ...state, past, future });
    session.recordCompaction(item.turn.messages, { summary: 'Rewind', droppedCount: Math.max(0, original.length - item.turn.messages.length) });
  } catch (error) {
    session.messages = original;
    for (const e of done.reverse()) apply(e.file, e.before, e.after, sandbox);
    if (history(session) !== state) commit(session, state);
    throw error;
  }
  return '已回退到最近修改轮次之前，恢复文件数: ' + expected.size;
}