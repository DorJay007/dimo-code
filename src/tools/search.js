import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { computeLineHash } from "./hashline.js";
import { compileGlobMatcher, inspectFileKind, resolveSafePath, toRelativeDisplay, walkWorkspaceFiles } from "./fs-utils.js";

let rgAvailable = null;
function hasRipgrep() {
  if (rgAvailable !== null) return rgAvailable;
  const probe = spawnSync("rg", ["--version"], { encoding: "utf8" });
  rgAvailable = probe.status === 0;
  return rgAvailable;
}

export function createGrepTool(cwd) {
  return {
    name: "grep",
    mutating: false,
    description:
      "Search file contents using regex or literal text. Returns matches with Hashline anchors (`path:line#hash: content`). " +
      "Automatically uses ripgrep (`rg`) when installed, otherwise falls back to a fast built-in Node searcher.",
    parameters: {
      type: "object",
      properties: {
        pattern: { type: "string", description: "Regex pattern (or literal text when fixed_strings=true)." },
        path: { type: "string", description: "Optional file or directory to restrict search (default: workspace root)." },
        glob: { type: "string", description: "Optional filename glob filter, e.g. '*.ts' or 'src/**/*.js'." },
        case_sensitive: { type: "boolean", description: "Case-sensitive match (default: false)." },
        fixed_strings: { type: "boolean", description: "Treat pattern as literal string instead of regex (default: false)." },
        max_results: { type: "integer", description: "Maximum number of matching lines to return (default: 80)." }
      },
      required: ["pattern"]
    },
    preview(args) {
      const pat = String(args?.pattern || "");
      const short = pat.length > 42 ? `${pat.slice(0, 42)}…` : pat;
      return `"${short}"${args?.path ? ` in ${args.path}` : ""}${args?.glob ? ` (${args.glob})` : ""}`;
    },
    async execute(args) {
      const pattern = String(args?.pattern || "");
      if (!pattern) return { content: "Error: pattern is required.", isError: true };
      const targetAbs = args?.path ? resolveSafePath(args.path, cwd) : cwd;
      if (!fs.existsSync(targetAbs)) return { content: `Error: Path not found: ${args.path}`, isError: true };
      const caseSensitive = Boolean(args?.case_sensitive);
      const fixed = Boolean(args?.fixed_strings);
      const maxResults = Math.min(300, Math.max(1, Number(args?.max_results) || 80));
      const globFilter = args?.glob ? String(args.glob).trim() : "";

      if (hasRipgrep()) {
        const rgArgs = ["--line-number", "--no-heading", "--color", "never", "--max-count", String(maxResults)];
        if (!caseSensitive) rgArgs.push("-i");
        if (fixed) rgArgs.push("-F");
        if (globFilter) rgArgs.push("-g", globFilter);
        rgArgs.push("--", pattern, targetAbs);
        const res = spawnSync("rg", rgArgs, { encoding: "utf8", maxBuffer: 4 * 1024 * 1024 });
        if (res.status === 0 || res.status === 1) {
          const rawLines = (res.stdout || "").split(/\r?\n/).filter(Boolean).slice(0, maxResults);
          if (!rawLines.length) return { content: `No matches found for "${pattern}".`, isError: false };
          const formatted = rawLines.map((line) => {
            const m = line.match(/^(.+?):(\d+):(.*)$/);
            if (!m) return line;
            const rel = toRelativeDisplay(path.isAbsolute(m[1]) ? m[1] : path.resolve(targetAbs, m[1]), cwd);
            return `${rel}:${m[2]}#${computeLineHash(m[3])}: ${m[3]}`;
          });
          return { content: formatted.join("\n"), isError: false };
        }
      }

      // Pure Node fallback (respects .gitignore & skips binaries)
      let regex;
      try {
        const src = fixed ? pattern.replace(/[.*+?^${}()|[\]\\]/g, "\\$&") : pattern;
        regex = new RegExp(src, caseSensitive ? "" : "i");
      } catch (err) {
        return { content: `Error: Invalid regex "${pattern}": ${err.message}`, isError: true };
      }

      const files = fs.statSync(targetAbs).isFile()
        ? [{ absPath: targetAbs, relPath: toRelativeDisplay(targetAbs, cwd) }]
        : walkWorkspaceFiles(targetAbs);
      const globMatcher = globFilter ? compileGlobMatcher(globFilter) : null;

      const matches = [];
      for (const f of files) {
        if (matches.length >= maxResults) break;
        const displayRel = toRelativeDisplay(f.absPath, cwd);
        if (globMatcher && !globMatcher(displayRel)) continue;
        let info;
        try {
          info = inspectFileKind(f.absPath);
        } catch {
          continue;
        }
        if (info.kind !== "text" || info.size > 1024 * 1024) continue;
        let text;
        try {
          text = fs.readFileSync(f.absPath, "utf8");
        } catch {
          continue;
        }
        const lines = text.split(/\r?\n/);
        for (let i = 0; i < lines.length; i++) {
          if (regex.test(lines[i])) {
            const preview = lines[i].length > 260 ? `${lines[i].slice(0, 260)}...` : lines[i];
            matches.push(`${displayRel}:${i + 1}#${computeLineHash(lines[i])}: ${preview}`);
            if (matches.length >= maxResults) break;
          }
        }
      }

      if (!matches.length) return { content: `No matches found for "${pattern}".`, isError: false };
      const suffix = matches.length >= maxResults ? `\n... (capped at ${maxResults} matches)` : "";
      return { content: `${matches.join("\n")}${suffix}`, isError: false };
    }
  };
}

export function createFindTool(cwd) {
  return {
    name: "find",
    mutating: false,
    description: "Find files by glob pattern in the workspace (respects .gitignore).",
    parameters: {
      type: "object",
      properties: {
        pattern: { type: "string", description: "Glob pattern, e.g. '**/*.js' or '*.json' (default: '*')." },
        path: { type: "string", description: "Optional base directory (default: workspace root)." },
        max_results: { type: "integer", description: "Max files to return (default: 150)." }
      }
    },
    preview(args) {
      return `${args?.pattern || "*"}${args?.path ? ` in ${args.path}` : ""}`;
    },
    async execute(args) {
      const baseAbs = args?.path ? resolveSafePath(args.path, cwd) : cwd;
      if (!fs.existsSync(baseAbs)) return { content: `Error: Path not found: ${args.path}`, isError: true };
      const matcher = compileGlobMatcher(args?.pattern || "*");
      const maxResults = Math.min(500, Math.max(1, Number(args?.max_results) || 150));

      const files = walkWorkspaceFiles(baseAbs);
      const hits = [];
      for (const f of files) {
        const rel = toRelativeDisplay(f.absPath, cwd);
        if (matcher(rel) || matcher(f.relPath)) {
          hits.push(rel);
          if (hits.length >= maxResults) break;
        }
      }
      if (!hits.length) return { content: `No files matched "${args?.pattern || "*"}".`, isError: false };
      const suffix = hits.length >= maxResults ? `\n... (capped at ${maxResults} files)` : "";
      return { content: `${hits.join("\n")}${suffix}`, isError: false };
    }
  };
}

export function createLsTool(cwd) {
  return {
    name: "ls",
    mutating: false,
    description: "List files and subdirectories in a directory with sizes.",
    parameters: {
      type: "object",
      properties: {
        path: { type: "string", description: "Directory path (default: workspace root)." },
        show_hidden: { type: "boolean", description: "Include dotfiles (default: false)." }
      }
    },
    preview(args) {
      return `${args?.path || "."}${args?.show_hidden ? " (hidden)" : ""}`;
    },
    async execute(args) {
      const dirAbs = args?.path ? resolveSafePath(args.path, cwd) : cwd;
      const rel = toRelativeDisplay(dirAbs, cwd) || ".";
      if (!fs.existsSync(dirAbs)) return { content: `Error: Directory not found: ${rel}`, isError: true };
      if (!fs.statSync(dirAbs).isDirectory()) return { content: `Error: Not a directory: ${rel}`, isError: true };

      const showHidden = Boolean(args?.show_hidden);
      const entries = fs.readdirSync(dirAbs, { withFileTypes: true })
        .filter((e) => showHidden || !e.name.startsWith("."))
        .sort((a, b) => Number(b.isDirectory()) - Number(a.isDirectory()) || a.name.localeCompare(b.name));

      if (!entries.length) return { content: `${rel}: (empty directory)`, isError: false };
      const lines = entries.map((e) => {
        if (e.isDirectory()) return `[dir]  ${e.name}/`;
        let size = "";
        try {
          const bytes = fs.statSync(path.join(dirAbs, e.name)).size;
          size = bytes >= 1024 * 1024 ? `${(bytes / 1048576).toFixed(1)}MB` : bytes >= 1024 ? `${(bytes / 1024).toFixed(1)}KB` : `${bytes}B`;
        } catch {}
        return `[file] ${e.name}${size ? ` (${size})` : ""}`;
      });
      return { content: `${rel} (${entries.length} entries)\n${lines.join("\n")}`, isError: false };
    }
  };
}
