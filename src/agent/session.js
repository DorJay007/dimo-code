import { createHash, randomUUID } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { getSessionsRoot } from "../config/defaults.js";
import { clearHistory } from './checkpoints.js';
import { stripAttachmentBlobsForStorage } from "../context/attachments.js";

function workspaceHash(cwd) {
  return createHash("sha1").update(path.resolve(cwd)).digest("hex").slice(0, 14);
}

export function getWorkspaceSessionsDir(cwd, root = getSessionsRoot()) {
  return path.join(root, workspaceHash(cwd));
}

export class Session {
  constructor({ id, cwd, filePath = null, inMemory = false, title = "", parentSessionId = null } = {}) {
    this.id = id || randomUUID().slice(0, 12);
    this.cwd = path.resolve(cwd || process.cwd());
    this.inMemory = Boolean(inMemory);
    this.filePath = inMemory ? null : (filePath || path.join(getWorkspaceSessionsDir(this.cwd), `${this.id}.jsonl`));
    this.title = title;
    this.parentSessionId = parentSessionId;
    this.entries = [];
    this.messages = [];
    this.lastEntryId = null;
    this.usageTotals = { calls: 0, inputTokens: 0, cachedTokens: 0, outputTokens: 0 };
  }

  _persistEntry(entry) {
    if (!this.inMemory && this.filePath) {
      fs.mkdirSync(path.dirname(this.filePath), { recursive: true });
      fs.appendFileSync(this.filePath, `${JSON.stringify(entry)}\n`, { mode: 0o600 });
    }
    this.entries.push(entry);
    this.lastEntryId = entry.id;
  }

  initMeta(extra = {}) {
    if (this.entries.length > 0) return;
    this._persistEntry({
      id: randomUUID().slice(0, 10),
      parentId: null,
      type: "meta",
      ts: new Date().toISOString(),
      data: {
        sessionId: this.id,
        cwd: this.cwd,
        parentSessionId: this.parentSessionId,
        ...extra
      }
    });
  }

  appendMessage(message) {
    if (!this.title && message.role === "user" && message.content) {
      this.title = String(message.content).replace(/\s+/g, " ").trim().slice(0, 72);
    }
    this.messages.push(message);
    const stored = Array.isArray(message?.attachments) && message.attachments.length
      ? { ...message, attachments: stripAttachmentBlobsForStorage(message.attachments) }
      : message;
    this._persistEntry({
      id: randomUUID().slice(0, 10),
      parentId: this.lastEntryId,
      type: "message",
      ts: new Date().toISOString(),
      data: stored
    });
  }

  recordCompaction(newMessages, { summary, droppedCount }) {
    this.messages = [...newMessages];
    const storedMsgs = newMessages.map((m) =>
      Array.isArray(m?.attachments) && m.attachments.length
        ? { ...m, attachments: stripAttachmentBlobsForStorage(m.attachments) }
        : m
    );
    this._persistEntry({
      id: randomUUID().slice(0, 10),
      parentId: this.lastEntryId,
      type: "compaction",
      ts: new Date().toISOString(),
      data: { summary, droppedCount, messages: storedMsgs }
    });
  }

  recordUsage(usage) {
    if (!usage) return;
    this.usageTotals.calls += 1;
    this.usageTotals.inputTokens += Number(usage.inputTokens) || 0;
    this.usageTotals.cachedTokens += Number(usage.cachedTokens) || 0;
    this.usageTotals.outputTokens += Number(usage.outputTokens) || 0;
  }

  resetMessages() {
    clearHistory(this);
    this._persistEntry({
      id: randomUUID().slice(0, 10),
      parentId: this.lastEntryId,
      type: "compaction",
      ts: new Date().toISOString(),
      data: { summary: "Session cleared by user", droppedCount: 0, messages: [] }
    });
    this.messages = [];
  }

  static create({ cwd, inMemory = false, root = getSessionsRoot(), extraMeta = {} } = {}) {
    const id = randomUUID().slice(0, 12);
    const filePath = inMemory ? null : path.join(getWorkspaceSessionsDir(cwd, root), `${id}.jsonl`);
    const s = new Session({ id, cwd, filePath, inMemory });
    s.initMeta(extraMeta);
    return s;
  }

  static loadFromFile(filePath, { cwd } = {}) {
    if (!fs.existsSync(filePath)) throw new Error(`Session file not found: ${filePath}`);
    const lines = fs.readFileSync(filePath, "utf8").split(/\r?\n/).filter(Boolean);
    const entries = [];
    for (const line of lines) {
      try {
        entries.push(JSON.parse(line));
      } catch {}
    }
    const meta = entries.find((e) => e.type === "meta")?.data || {};
    const id = meta.sessionId || path.basename(filePath, ".jsonl");
    const session = new Session({
      id,
      cwd: cwd || meta.cwd || process.cwd(),
      filePath,
      inMemory: false,
      parentSessionId: meta.parentSessionId || null
    });
    session.entries = entries;
    session.lastEntryId = entries[entries.length - 1]?.id || null;

    let messages = [];
    for (const e of entries) {
      if (e.type === "message" && e.data) {
        messages.push(e.data);
        if (!session.title && e.data.role === "user" && e.data.content) {
          session.title = String(e.data.content).replace(/\s+/g, " ").trim().slice(0, 72);
        }
      } else if (e.type === "compaction" && Array.isArray(e.data?.messages)) {
        messages = [...e.data.messages];
      }
    }
    session.messages = messages;
    return session;
  }

  static forkFrom(sourceSession, { cwd, root = getSessionsRoot() } = {}) {
    const targetCwd = cwd || sourceSession.cwd;
    const forked = Session.create({
      cwd: targetCwd,
      inMemory: sourceSession.inMemory,
      root,
      extraMeta: { forkedFrom: sourceSession.id }
    });
    forked.parentSessionId = sourceSession.id;
    forked.title = sourceSession.title ? `[fork] ${sourceSession.title}` : "";
    for (const msg of sourceSession.messages) {
      forked.appendMessage(JSON.parse(JSON.stringify(msg)));
    }
    return forked;
  }
}

export function listSessions(cwd, { root = getSessionsRoot(), limit = 30 } = {}) {
  const dir = getWorkspaceSessionsDir(cwd, root);
  if (!fs.existsSync(dir)) return [];
  const files = fs.readdirSync(dir)
    .filter((f) => f.endsWith(".jsonl"))
    .map((f) => {
      const full = path.join(dir, f);
      const st = fs.statSync(full);
      return { full, id: path.basename(f, ".jsonl"), mtimeMs: st.mtimeMs, size: st.size };
    })
    .sort((a, b) => b.mtimeMs - a.mtimeMs)
    .slice(0, limit);

  return files.map((f) => {
    let title = "(empty)";
    let messageCount = 0;
    try {
      const lines = fs.readFileSync(f.full, "utf8").split(/\r?\n/).filter(Boolean);
      for (const l of lines) {
        const e = JSON.parse(l);
        if (e.type === "message" && e.data) {
          messageCount++;
          if (title === "(empty)" && e.data.role === "user" && e.data.content) {
            title = String(e.data.content).replace(/\s+/g, " ").trim().slice(0, 72);
          }
        }
      }
    } catch {}
    return {
      id: f.id,
      path: f.full,
      title,
      messageCount,
      updatedAt: new Date(f.mtimeMs).toISOString()
    };
  });
}

export function resolveSessionFile(idOrPath, cwd, { root = getSessionsRoot() } = {}) {
  const raw = String(idOrPath || "").trim();
  if (!raw) return null;
  if (raw.includes("/") || raw.includes("\\") || raw.endsWith(".jsonl")) {
    const abs = path.resolve(raw);
    return fs.existsSync(abs) ? abs : null;
  }
  const local = listSessions(cwd, { root, limit: 200 });
  const hit = local.find((s) => s.id === raw || s.id.startsWith(raw));
  if (hit) return hit.path;

  // Search across all workspaces
  if (fs.existsSync(root)) {
    for (const sub of fs.readdirSync(root)) {
      const candidate = path.join(root, sub);
      if (!fs.statSync(candidate).isDirectory()) continue;
      for (const fn of fs.readdirSync(candidate)) {
        if (fn.endsWith(".jsonl") && fn.startsWith(raw)) {
          return path.join(candidate, fn);
        }
      }
    }
  }
  return null;
}
