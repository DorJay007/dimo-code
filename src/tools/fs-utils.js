import fs from "node:fs";
import path from "node:path";

export const DEFAULT_IGNORE_DIRS = new Set([
  ".git",
  "node_modules",
  ".next",
  ".nuxt",
  "dist",
  "build",
  "target",
  ".cache",
  "__pycache__",
  ".venv",
  "venv",
  ".idea",
  ".vscode-test",
  "coverage"
]);

const IMAGE_EXTS = new Set([".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".ico", ".avif", ".tiff"]);

export function resolveSafePath(targetPath, cwd) {
  const raw = String(targetPath || "").trim();
  if (!raw) throw new Error("Path is required");
  return path.isAbsolute(raw) ? path.resolve(raw) : path.resolve(cwd, raw);
}

export function toRelativeDisplay(absPath, cwd) {
  const rel = path.relative(cwd, absPath);
  return rel && !rel.startsWith("..") ? rel : absPath;
}

export function inspectFileKind(absPath) {
  const st = fs.statSync(absPath);
  if (st.isDirectory()) return { kind: "directory", size: st.size };
  const ext = path.extname(absPath).toLowerCase();
  if (IMAGE_EXTS.has(ext)) return { kind: "image", size: st.size, ext };

  const sampleSize = Math.min(8192, st.size);
  if (sampleSize > 0) {
    const fd = fs.openSync(absPath, "r");
    try {
      const buf = Buffer.alloc(sampleSize);
      fs.readSync(fd, buf, 0, sampleSize, 0);
      let nonText = 0;
      for (let i = 0; i < buf.length; i++) {
        const b = buf[i];
        if (b === 0) return { kind: "binary", size: st.size, description: "contains NUL byte" };
        if (b < 9 || (b > 13 && b < 32)) nonText++;
      }
      if (nonText / buf.length > 0.25) {
        return { kind: "binary", size: st.size, description: "high non-printable byte ratio" };
      }
    } finally {
      fs.closeSync(fd);
    }
  }
  return { kind: "text", size: st.size };
}

/**
 * Deterministic head+tail truncation keeping error/reference tails intact.
 */
export function budgetToolResult(text, maxChars = 24000) {
  const s = String(text ?? "");
  const limit = Math.max(2000, Number(maxChars) || 24000);
  if (s.length <= limit) return s;
  const headChars = Math.floor(limit * 0.65);
  const tailChars = Math.floor(limit * 0.3);
  const dropped = s.length - headChars - tailChars;
  return `${s.slice(0, headChars)}\n\n... [truncated ${dropped} chars; use narrower offset/limit or grep] ...\n\n${s.slice(-tailChars)}`;
}

function globSegmentToRegex(pattern) {
  let out = "";
  let i = 0;
  while (i < pattern.length) {
    const ch = pattern[i];
    if (ch === "*") {
      if (pattern[i + 1] === "*") {
        if (pattern[i + 2] === "/") {
          out += "(?:.*/)?";
          i += 3;
        } else {
          out += ".*";
          i += 2;
        }
      } else {
        out += "[^/]*";
        i += 1;
      }
    } else if (ch === "?") {
      out += "[^/]";
      i += 1;
    } else if ("\\^$+?.()|[]{}".includes(ch)) {
      out += `\\${ch}`;
      i += 1;
    } else {
      out += ch;
      i += 1;
    }
  }
  return out;
}

export function compileGlobMatcher(pattern) {
  const p = String(pattern || "*").trim().replace(/\\/g, "/");
  const normalized = p.startsWith("./") ? p.slice(2) : p;
  const body = globSegmentToRegex(normalized);
  const re = new RegExp(`^(?:.*/)?${body}$`, "i");
  const anchored = new RegExp(`^${body}$`, "i");
  const hasSlash = normalized.includes("/");
  return (relPath) => {
    const norm = String(relPath || "").replace(/\\/g, "/");
    return hasSlash ? anchored.test(norm) || re.test(norm) : re.test(norm);
  };
}

export function loadGitignoreMatchers(rootDir) {
  const gitignorePath = path.join(rootDir, ".gitignore");
  const matchers = [];
  if (!fs.existsSync(gitignorePath)) return matchers;
  try {
    const lines = fs.readFileSync(gitignorePath, "utf8").split(/\r?\n/);
    for (const raw of lines) {
      const line = raw.trim();
      if (!line || line.startsWith("#") || line.startsWith("!")) continue;
      const dirOnly = line.endsWith("/");
      const clean = dirOnly ? line.slice(0, -1) : line;
      const fn = compileGlobMatcher(clean.startsWith("/") ? clean.slice(1) : clean);
      matchers.push({ dirOnly, match: fn });
    }
  } catch {}
  return matchers;
}

export function walkWorkspaceFiles(rootDir, { maxFiles = 15000, includeHidden = false } = {}) {
  const root = path.resolve(rootDir);
  const ignoreMatchers = loadGitignoreMatchers(root);
  const results = [];

  const isIgnored = (relPosix, isDir) => {
    for (const m of ignoreMatchers) {
      if (m.dirOnly && !isDir) continue;
      if (m.match(relPosix)) return true;
    }
    return false;
  };

  const stack = [root];
  while (stack.length && results.length < maxFiles) {
    const dir = stack.pop();
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    entries.sort((a, b) => a.name.localeCompare(b.name));
    for (let i = entries.length - 1; i >= 0; i--) {
      const entry = entries[i];
      const name = entry.name;
      if (!includeHidden && name.startsWith(".") && name !== ".dimo-code" && name !== ".agents") continue;
      const full = path.join(dir, name);
      const relPosix = path.relative(root, full).split(path.sep).join("/");
      if (entry.isDirectory()) {
        if (DEFAULT_IGNORE_DIRS.has(name)) continue;
        if (isIgnored(relPosix, true)) continue;
        stack.push(full);
      } else if (entry.isFile()) {
        if (isIgnored(relPosix, false)) continue;
        results.push({ absPath: full, relPath: relPosix });
        if (results.length >= maxFiles) break;
      }
    }
  }

  return results;
}
