import fs from 'node:fs';
import path from 'node:path';
import { createHash, randomUUID } from 'node:crypto';
import { getHomeDataDir } from '../config/defaults.js';

// Never load a sidecar supplied alongside an imported session file.
function location(session) {
  if (!session.filePath || session.inMemory) return null;
  const key = JSON.stringify([session.cwd, path.resolve(session.filePath), session.id, session.entries[0]?.id]);
  return path.join(getHomeDataDir(), 'checkpoints', createHash('sha256').update(key).digest('hex') + '.json');
}

const maxBytes = 64 * 1024 * 1024;
function check(ok) {
  if (!ok) throw new Error('快照损坏或与会话不匹配，已停止恢复');
}

function decode(image) {
  if (image === null) return null;
  check(Number.isInteger(image.mode) && image.mode >= 0 && image.mode <= 0o777);
  check(typeof image.data === 'string');
  const bytes = Buffer.from(image.data, 'base64');
  check(bytes.length <= maxBytes / 8 && bytes.toString('base64') === image.data);
  return { bytes, mode: image.mode };
}

export function loadHistory(session) {
  const file = location(session);
  const enabled = file && process.env.DIMO_CODE_CHECKPOINTS === '1';
  const state = { past: [], future: [], file: enabled ? file : null };
  if (!enabled) return state;
  const stat = fs.lstatSync(file, { throwIfNoEntry: false });
  if (!stat) return state;
  check(stat.isFile() && stat.nlink === 1 && stat.size < 96 * 1024 * 1024);
  const data = JSON.parse(fs.readFileSync(file, 'utf8'));
  check(data.version === 1 && data.cwd === session.cwd && data.id === session.id);
  check(Array.isArray(data.past) && Array.isArray(data.future) && data.past.length + data.future.length <= 30);
  const turns = new Map();
  let total = 0;
  function restore(entry) {
    const { file, anchor, count, index } = entry;
    check(path.isAbsolute(file) && path.normalize(file) === file);
    check(Number.isSafeInteger(count) && Number.isInteger(index) && index >= 0 && index < count);
    if (!turns.has(anchor)) {
      const end = session.entries.findIndex(e => e.id === anchor);
      check(end >= 0);
      let messages = [];
      for (let i = 0; i <= end; i++) {
        const e = session.entries[i];
        if (e.type === 'message') messages.push(e.data);
        if (e.type === 'compaction') messages = [...e.data.messages];
      }
      turns.set(anchor, { messages, anchor, count });
    }
    const turn = turns.get(anchor);
    check(turn.count === count);
    const before = decode(entry.before), after = decode(entry.after);
    check(before || after);
    const size = (before?.bytes.length || 0) + (after?.bytes.length || 0);
    total += size;
    check(total <= maxBytes);
    return { file, turn, index, before, after, size };
  }
  state.past = data.past.map(restore);
  state.future = data.future.map(restore);
  return state;
}

export function removeHistory(session) {
  const file = location(session);
  if (file) fs.rmSync(file, { force: true });
}

export function saveHistory(session, state) {
  const { file, past, future } = state;
  // A new memory-only edit invalidates any older saved branch.
  if (!file || !(past.length + future.length)) return removeHistory(session);
  const encode = image => image && { mode: image.mode, data: image.bytes.toString('base64') };
  const pack = e => ({ file: e.file, index: e.index, anchor: e.turn.anchor, count: e.turn.count,
    before: encode(e.before), after: encode(e.after) });
  const data = { version: 1, id: session.id, cwd: session.cwd, past: past.map(pack), future: future.map(pack) };
  fs.mkdirSync(path.dirname(file), { recursive: true, mode: 0o700 });
  const tmp = file + '.' + randomUUID();
  try {
    fs.writeFileSync(tmp, JSON.stringify(data), { flag: 'wx', mode: 0o600 });
    fs.renameSync(tmp, file);
  } finally { fs.rmSync(tmp, { force: true }); }
}