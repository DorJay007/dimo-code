import fs from "node:fs";
import path from "node:path";
import { generateUnifiedDiff, splitLinesPreserve } from "./hashline.js";
import { resolveSafePath, toRelativeDisplay } from "./fs-utils.js";

export function createWriteTool(cwd, { sandbox = null } = {}) {
  return {
    name: "write",
    mutating: true,
    description: "Create a new file or completely overwrite an existing UTF-8 file (creates parent directories automatically).",
    parameters: {
      type: "object",
      properties: {
        path: { type: "string", description: "Target file path." },
        content: { type: "string", description: "Full UTF-8 file content to write." }
      },
      required: ["path", "content"]
    },
    preview(args) {
      const lines = splitLinesPreserve(String(args?.content ?? "")).lines.length;
      return `${args?.path || ""} (${lines} lines)`;
    },
    checkpoint: true,
    async execute(args, { previewOnly = false } = {}) {
      const absPath = resolveSafePath(args?.path, cwd);
      const rel = toRelativeDisplay(absPath, cwd);
      if (sandbox) {
        try { sandbox.assertWritablePath(absPath); } catch (err) {
          return { content: `Error: ${err.message}`, isError: true };
        }
      }
      const content = String(args?.content ?? "");
      const existed = fs.existsSync(absPath);
      const oldText = existed && fs.statSync(absPath).isFile() ? fs.readFileSync(absPath, "utf8") : "";

      if (!previewOnly) {
        fs.mkdirSync(path.dirname(absPath), { recursive: true });
        fs.writeFileSync(absPath, content, "utf8");
      }
      const newLines = splitLinesPreserve(content).lines;
      const lineCount = newLines.length;
      let diff = "";
      let added = 0;
      let removed = 0;
      if (existed) {
        diff = generateUnifiedDiff(rel, oldText, content, { maxOutputLines: 400 });
        const dl = diff.split("\n");
        added = dl.filter((l) => l.startsWith("+") && !l.startsWith("+++")).length;
        removed = dl.filter((l) => l.startsWith("-") && !l.startsWith("---")).length;
      } else {
        added = lineCount;
        removed = 0;
        const previewLines = newLines.slice(0, 200).map((l) => `+${l}`);
        if (newLines.length > 200) previewLines.push(`... (diff truncated at 200 of ${newLines.length} lines)`);
        diff = [`--- /dev/null`, `+++ b/${rel}`, `@@ -0,0 +1,${lineCount} @@`, ...previewLines].join("\n");
      }
      const head = existed
        ? `Overwrote ${rel} (${lineCount} lines, +${added}/-${removed}).`
        : `Created ${rel} (${lineCount} lines, +${added}).`;
      return {
        ...(previewOnly ? { nextText: content } : {}),
        content: head,
        diff,
        diffStats: { path: rel, action: existed ? "modified" : "created", added, removed },
        isError: false
      };
    }
  };
}

export function createDeleteFileTool(cwd, { sandbox = null } = {}) {
  return {
    name: "delete_file",
    mutating: true,
    description: "Delete one or more files from the workspace.",
    parameters: {
      type: "object",
      properties: {
        paths: {
          type: "array",
          items: { type: "string" },
          description: "File paths to remove."
        }
      },
      required: ["paths"]
    },
    preview(args) {
      return Array.isArray(args?.paths) ? args.paths.join(", ") : "";
    },
    checkpoint: true,
    async execute(args, { previewOnly = false } = {}) {
      const paths = Array.isArray(args?.paths) ? args.paths : [];
      if (!paths.length) return { content: "Error: paths must be a non-empty array.", isError: true };
      const removed = [];
      const errors = [];
      const diffParts = [];
      let totalRemovedLines = 0;
      for (const p of paths) {
        try {
          const abs = resolveSafePath(p, cwd);
          const rel = toRelativeDisplay(abs, cwd);
          if (sandbox) sandbox.assertWritablePath(abs);
          if (!fs.existsSync(abs)) {
            errors.push(`${rel}: not found`);
            continue;
          }
          if (fs.statSync(abs).isDirectory()) {
            errors.push(`${rel}: is a directory (refusing delete_file)`);
            continue;
          }
          let oldLines = [];
          try {
            oldLines = splitLinesPreserve(fs.readFileSync(abs, "utf8")).lines;
          } catch {}
          totalRemovedLines += oldLines.length;
          if (oldLines.length > 0) {
            const shown = oldLines.slice(0, 60).map((l) => `-${l}`);
            if (oldLines.length > 60) shown.push(`... (${oldLines.length - 60} more deleted lines)`);
            diffParts.push([`--- a/${rel}`, `+++ /dev/null`, `@@ -1,${oldLines.length} +0,0 @@`, ...shown].join("\n"));
          }
          if (!previewOnly) fs.unlinkSync(abs);
          removed.push(rel);
        } catch (err) {
          errors.push(`${p}: ${err.message}`);
        }
      }
      const parts = [];
      if (removed.length) parts.push(`Deleted: ${removed.join(", ")} (-${totalRemovedLines} lines)`);
      if (errors.length) parts.push(`Errors:\n- ${errors.join("\n- ")}`);
      return {
        content: parts.join("\n") || "No files deleted.",
        diff: diffParts.join("\n\n"),
        diffStats: removed.length
          ? { path: removed.join(", "), action: "deleted", added: 0, removed: totalRemovedLines }
          : null,
        isError: removed.length === 0 && errors.length > 0
      };
    }
  };
}
