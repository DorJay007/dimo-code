import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { getIndexesRoot } from "../config/defaults.js";
import { computeLineHash, formatHashline } from "../tools/hashline.js";
import { inspectFileKind, walkWorkspaceFiles } from "../tools/fs-utils.js";

const MAX_INDEX_FILE_BYTES = 512 * 1024;
const INDEX_SCHEMA_VERSION = 1;

const STOP_WORDS = new Set([
  "the", "and", "for", "with", "this", "that", "from", "into", "return", "const", "let", "var",
  "function", "import", "export", "default", "true", "false", "null", "undefined", "async", "await",
  "class", "public", "private", "static", "void", "string", "number", "boolean", "object", "new"
]);

const SYMBOL_PATTERNS = [
  /^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s+([A-Za-z_$][\w$]*)/,
  /^\s*(?:export\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)/,
  /^\s*(?:export\s+)?(?:interface|type|enum)\s+([A-Za-z_$][\w$]*)/,
  /^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>/,
  /^\s*(?:async\s+)?def\s+([A-Za-z_][\w]*)\s*\(/,
  /^\s*func\s+(?:\([^)]+\)\s*)?([A-Za-z_][\w]*)\s*\(/,
  /^\s*(?:pub\s+)?(?:async\s+)?(?:fn|struct|enum|trait|impl)\s+([A-Za-z_][\w]*)/,
  /^\s*(?:public|private|protected|internal|override|static|\s)*\s+(?:func|class|struct|enum|protocol)\s+([A-Za-z_][\w]*)/
];

/**
 * Tokenize identifiers with camelCase & snake_case splitting for high-recall code search.
 */
export function tokenizeCode(text) {
  const tokens = [];
  const rawMatches = String(text || "").match(/[A-Za-z_][A-Za-z0-9_]{1,60}|[\u4e00-\u9fff]{2,}/g) || [];
  for (const raw of rawMatches) {
    const lower = raw.toLowerCase();
    if (lower.length >= 2 && !STOP_WORDS.has(lower)) tokens.push(lower);
    // Split camelCase and snake_case parts
    const parts = raw
      .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
      .replace(/_/g, " ")
      .toLowerCase()
      .split(/\s+/);
    if (parts.length > 1) {
      for (const p of parts) {
        if (p.length >= 2 && p !== lower && !STOP_WORDS.has(p)) tokens.push(p);
      }
    }
  }
  return tokens;
}

export function extractSymbols(lines) {
  const symbols = [];
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (line.length > 260) continue;
    for (const re of SYMBOL_PATTERNS) {
      const m = line.match(re);
      if (m && m[1]) {
        symbols.push({ name: m[1], line: i + 1 });
        break;
      }
    }
  }
  return symbols;
}

export class LocalCodebaseIndex {
  constructor(cwd, { cacheDir = getIndexesRoot() } = {}) {
    this.cwd = path.resolve(cwd);
    this.cacheDir = cacheDir;
    const hash = createHash("sha1").update(this.cwd).digest("hex").slice(0, 14);
    this.cacheFile = path.join(cacheDir, `${hash}.json`);
    this.docs = new Map(); // relPath -> { mtimeMs, size, lineCount, symbols, tf: { tok: count }, totalTerms }
    this.df = new Map();
    this.avgDocLen = 1;
    this.lastIndexedAt = 0;
  }

  loadCache() {
    if (!fs.existsSync(this.cacheFile)) return false;
    try {
      const data = JSON.parse(fs.readFileSync(this.cacheFile, "utf8"));
      if (data?.version !== INDEX_SCHEMA_VERSION || data?.cwd !== this.cwd) return false;
      this.docs.clear();
      for (const [rel, doc] of Object.entries(data.docs || {})) {
        this.docs.set(rel, doc);
      }
      this.rebuildDf();
      return true;
    } catch {
      return false;
    }
  }

  saveCache() {
    try {
      fs.mkdirSync(this.cacheDir, { recursive: true });
      const payload = {
        version: INDEX_SCHEMA_VERSION,
        cwd: this.cwd,
        updatedAt: new Date().toISOString(),
        docs: Object.fromEntries(this.docs.entries())
      };
      const tmp = `${this.cacheFile}.tmp`;
      fs.writeFileSync(tmp, JSON.stringify(payload), "utf8");
      fs.renameSync(tmp, this.cacheFile);
    } catch {}
  }

  rebuildDf() {
    this.df.clear();
    let totalLen = 0;
    for (const doc of this.docs.values()) {
      totalLen += doc.totalTerms || 0;
      for (const term of Object.keys(doc.tf || {})) {
        this.df.set(term, (this.df.get(term) || 0) + 1);
      }
    }
    this.avgDocLen = this.docs.size > 0 ? Math.max(1, totalLen / this.docs.size) : 1;
  }

  build({ force = false } = {}) {
    const t0 = Date.now();
    if (!force && this.docs.size === 0) this.loadCache();

    const files = walkWorkspaceFiles(this.cwd, { maxFiles: 12000 });
    const seen = new Set();
    let indexed = 0;
    let reused = 0;
    let skipped = 0;

    for (const f of files) {
      seen.add(f.relPath);
      let st;
      try {
        st = fs.statSync(f.absPath);
      } catch {
        skipped++;
        continue;
      }
      if (st.size === 0 || st.size > MAX_INDEX_FILE_BYTES) {
        skipped++;
        this.docs.delete(f.relPath);
        continue;
      }
      const prev = !force ? this.docs.get(f.relPath) : null;
      if (prev && prev.mtimeMs === st.mtimeMs && prev.size === st.size) {
        reused++;
        continue;
      }

      let kind;
      try {
        kind = inspectFileKind(f.absPath).kind;
      } catch {
        skipped++;
        continue;
      }
      if (kind !== "text") {
        skipped++;
        this.docs.delete(f.relPath);
        continue;
      }

      let text;
      try {
        text = fs.readFileSync(f.absPath, "utf8");
      } catch {
        skipped++;
        continue;
      }
      const lines = text.split(/\r?\n/);
      const symbols = extractSymbols(lines);
      const tf = Object.create(null);
      const allTokens = [
        ...tokenizeCode(f.relPath),
        ...tokenizeCode(f.relPath), // path token boost
        ...tokenizeCode(text)
      ];
      for (const sym of symbols) {
        for (const stTok of tokenizeCode(sym.name)) {
          tf[stTok] = (tf[stTok] || 0) + 4; // symbol boost
        }
      }
      for (const tok of allTokens) {
        tf[tok] = (tf[tok] || 0) + 1;
      }

      this.docs.set(f.relPath, {
        mtimeMs: st.mtimeMs,
        size: st.size,
        lineCount: lines.length,
        symbols: symbols.slice(0, 120),
        tf,
        totalTerms: allTokens.length
      });
      indexed++;
    }

    // Remove deleted files
    for (const rel of Array.from(this.docs.keys())) {
      if (!seen.has(rel)) this.docs.delete(rel);
    }

    this.rebuildDf();
    this.lastIndexedAt = Date.now();
    if (indexed > 0 || force || !fs.existsSync(this.cacheFile)) {
      this.saveCache();
    }

    return {
      totalFiles: this.docs.size,
      indexed,
      reused,
      skipped,
      elapsedMs: Date.now() - t0
    };
  }

  ensureFresh() {
    if (this.docs.size === 0 || Date.now() - this.lastIndexedAt > 30000) {
      return this.build();
    }
    return { totalFiles: this.docs.size, indexed: 0, reused: this.docs.size, skipped: 0, elapsedMs: 0 };
  }

  search(query, { topK = 6, pathPrefix = "" } = {}) {
    this.ensureFresh();
    const qTokens = Array.from(new Set(tokenizeCode(query)));
    if (!qTokens.length) return [];

    const N = Math.max(1, this.docs.size);
    const k1 = 1.5;
    const b = 0.75;
    const prefixNorm = String(pathPrefix || "").trim().replace(/\\/g, "/").replace(/^\.\//, "");

    const scored = [];
    for (const [relPath, doc] of this.docs.entries()) {
      if (prefixNorm && !relPath.startsWith(prefixNorm)) continue;
      let score = 0;
      const dl = Math.max(1, doc.totalTerms || 1);

      for (const term of qTokens) {
        const tf = doc.tf?.[term] || 0;
        if (!tf) continue;
        const df = this.df.get(term) || 1;
        const idf = Math.log(1 + (N - df + 0.5) / (df + 0.5));
        score += idf * ((tf * (k1 + 1)) / (tf + k1 * (1 - b + b * (dl / this.avgDocLen))));
      }

      // Bonus for direct symbol name hit (rank exact / multi-token matches first)
      const qLower = query.toLowerCase();
      const matchedSymbols = [];
      for (const sym of doc.symbols || []) {
        const sl = sym.name.toLowerCase();
        const exact = sl === qLower || qTokens.includes(sl);
        const tokenHits = qTokens.filter((t) => sl.includes(t)).length;
        if (exact || tokenHits > 0) {
          const symScore = (exact ? 8 : 0) + tokenHits * 2.2;
          score += symScore;
          matchedSymbols.push({ ...sym, _score: symScore });
        }
      }
      matchedSymbols.sort((a, b) => b._score - a._score);

      if (score > 0) {
        scored.push({ relPath, score, doc, matchedSymbols });
      }
    }

    scored.sort((a, b) => b.score - a.score);
    const top = scored.slice(0, Math.min(15, Math.max(1, topK)));

    return top.map((item) => {
      const abs = path.join(this.cwd, item.relPath);
      let snippet = "";
      let startLine = 1;
      try {
        const lines = fs.readFileSync(abs, "utf8").split(/\r?\n/);
        // Pick best matching line window
        let bestLine = item.matchedSymbols[0]?.line || 1;
        if (!item.matchedSymbols.length) {
          let bestHits = -1;
          for (let i = 0; i < lines.length; i++) {
            const lower = lines[i].toLowerCase();
            let hits = 0;
            for (const t of qTokens) if (lower.includes(t)) hits++;
            if (hits > bestHits) {
              bestHits = hits;
              bestLine = i + 1;
            }
          }
        }
        startLine = Math.max(1, bestLine - 4);
        const endLine = Math.min(lines.length, bestLine + 14);
        const buf = [];
        for (let ln = startLine; ln <= endLine; ln++) {
          buf.push(formatHashline(ln, lines[ln - 1]));
        }
        snippet = buf.join("\n");
      } catch {}

      return {
        path: item.relPath,
        score: Number(item.score.toFixed(2)),
        symbols: item.matchedSymbols.slice(0, 6).map((s) => `${s.name}:${s.line}`),
        startLine,
        snippet
      };
    });
  }
}

export function createCodebaseSearchTool(index) {
  return {
    name: "codebase_search",
    mutating: false,
    description:
      "Search the local offline codebase index (BM25 + symbol extraction + camelCase/snake_case matching) to locate relevant files, functions, and code snippets with Hashline anchors.",
    parameters: {
      type: "object",
      properties: {
        query: { type: "string", description: "Natural-language concept, symbol name, or keywords to search for." },
        top_k: { type: "integer", description: "Number of top matching code blocks to return (default: 6, max: 12)." },
        path_prefix: { type: "string", description: "Optional directory prefix to restrict search." }
      },
      required: ["query"]
    },
    preview(args) {
      const q = String(args?.query || "");
      return `"${q.length > 48 ? `${q.slice(0, 48)}…` : q}"${args?.path_prefix ? ` in ${args.path_prefix}` : ""}`;
    },
    async execute(args, { signal } = {}) {
      const query = String(args?.query || "").trim();
      if (!query) return { content: "Error: query is required.", isError: true };
      const results = await index.search(query, {
        topK: Number(args?.top_k) || 6,
        pathPrefix: args?.path_prefix || ""
      }, signal);
      if (!results.length) {
        return { content: `No relevant codebase matches found for "${query}".`, isError: false };
      }
      const blocks = results.map((r, i) => {
        const syms = r.symbols.length ? ` | symbols: ${r.symbols.join(", ")}` : "";
        return `### ${i + 1}. ${r.path} (score=${r.score}${syms})\n${r.snippet}`;
      });
      return { content: blocks.join("\n\n"), isError: false };
    }
  };
}

export { computeLineHash };
