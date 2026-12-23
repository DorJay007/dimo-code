import fs from "node:fs";
import { formatHashlineBlock, splitLinesPreserve } from "./hashline.js";
import { inspectFileKind, resolveSafePath, toRelativeDisplay } from "./fs-utils.js";

export function createReadTool(cwd) {
  return {
    name: "read",
    mutating: false,
    description:
      "Read a UTF-8 file with Hashline anchors (`<line>#<hash>| <content>`). " +
      "Use returned `<line>#<hash>` anchors with `edit` for exact edits. Default limit is 600 lines.",
    parameters: {
      type: "object",
      properties: {
        path: { type: "string", description: "File path (relative to workspace or absolute)." },
        offset: { type: "integer", description: "1-based starting line number (default: 1)." },
        limit: { type: "integer", description: "Maximum number of lines to return (default: 600, max: 2000)." }
      },
      required: ["path"]
    },
    preview(args) {
      const p = String(args?.path || "");
      const off = Number(args?.offset) || 1;
      const lim = Number(args?.limit) || 0;
      if (off > 1 && lim) return `${p} (${off}–${off + lim - 1})`;
      if (lim) return `${p} (1–${lim})`;
      return p;
    },
    async execute(args) {
      const absPath = resolveSafePath(args?.path, cwd);
      const rel = toRelativeDisplay(absPath, cwd);
      if (!fs.existsSync(absPath)) {
        return { content: `Error: File not found: ${rel}`, isError: true };
      }
      const info = inspectFileKind(absPath);
      if (info.kind === "directory") {
        return { content: `Error: Path is a directory: ${rel}. Use \`ls\` to inspect directories.`, isError: true };
      }
      if (info.kind === "image") {
        return { content: `File ${rel} is an image (${info.ext}, ${info.size} bytes).`, isError: false };
      }
      if (info.kind === "binary") {
        return { content: `Error: File ${rel} is binary (${info.description}, ${info.size} bytes).`, isError: true };
      }

      const raw = fs.readFileSync(absPath, "utf8");
      const { lines } = splitLinesPreserve(raw);
      const total = lines.length;
      if (total === 0) {
        return { content: `${rel} (empty file, 0 lines)`, isError: false };
      }

      const offset = Math.max(1, Number(args?.offset) || 1);
      const limit = Math.min(2000, Math.max(1, Number(args?.limit) || 600));
      if (offset > total) {
        return { content: `${rel}: offset ${offset} exceeds total lines (${total}).`, isError: true };
      }

      const slice = lines.slice(offset - 1, offset - 1 + limit);
      const endLine = offset + slice.length - 1;
      const header = `File: ${rel} (lines ${offset}-${endLine} of ${total})`;
      const body = formatHashlineBlock(slice, offset);
      const footer = endLine < total ? `\n... (${total - endLine} more lines; call read with offset=${endLine + 1})` : "";
      return { content: `${header}\n${body}${footer}`, isError: false };
    }
  };
}
