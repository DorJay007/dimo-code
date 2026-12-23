import fs from "node:fs";
import { applyHashlineEdits, generateUnifiedDiff } from "./hashline.js";
import { inspectFileKind, resolveSafePath, toRelativeDisplay } from "./fs-utils.js";

export function createEditTool(cwd, { sandbox = null } = {}) {
  return {
    name: "edit",
    mutating: true,
    description:
      "Edit a UTF-8 file. Preferred mode: Hashline edits using anchors from `read` " +
      "(`edits: [{ op: 'replace'|'insert_after'|'insert_before'|'delete', start_anchor: '42#k9', end_anchor?: '45#m2', content?: '...' }]`). " +
      "Alternative mode: exact string replacement (`old_str`, `new_str`, optional `replace_all`).",
    parameters: {
      type: "object",
      properties: {
        path: { type: "string", description: "File path to edit." },
        edits: {
          type: "array",
          description: "Hashline edit operations (preferred).",
          items: {
            type: "object",
            properties: {
              op: { type: "string", enum: ["replace", "insert_after", "insert_before", "delete"] },
              start_anchor: { type: "string", description: "Anchor `<line>#<hash>` from read output." },
              end_anchor: { type: "string", description: "Optional inclusive end anchor `<line>#<hash>`." },
              content: { type: "string", description: "Replacement or inserted lines (without `<line>#<hash>| ` prefix)." }
            },
            required: ["op", "start_anchor"]
          }
        },
        old_str: { type: "string", description: "Exact string to find (fallback mode when `edits` is omitted)." },
        new_str: { type: "string", description: "Replacement string for `old_str`." },
        replace_all: { type: "boolean", description: "Replace all occurrences of `old_str` (default: false)." }
      },
      required: ["path"]
    },
    preview(args) {
      const rel = String(args?.path || "");
      if (Array.isArray(args?.edits) && args.edits.length) {
        return `${rel} (${args.edits.length} hashline op${args.edits.length > 1 ? "s" : ""})`;
      }
      return `${rel} (replace)`;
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
      if (!fs.existsSync(absPath)) {
        return { content: `Error: File not found: ${rel}. Use \`write\` to create new files.`, isError: true };
      }
      const info = inspectFileKind(absPath);
      if (info.kind !== "text") {
        return { content: `Error: Cannot edit ${info.kind} path: ${rel}`, isError: true };
      }

      const oldText = fs.readFileSync(absPath, "utf8");
      let nextText = oldText;
      let summary = "";

      if (Array.isArray(args?.edits) && args.edits.length > 0) {
        const res = applyHashlineEdits(oldText, args.edits);
        nextText = res.nextText;
        summary = `Applied ${res.editsApplied} hashline edit(s) to ${rel} (${res.linesBefore} -> ${res.linesAfter} lines).`;
      } else if (typeof args?.old_str === "string" && typeof args?.new_str === "string") {
        if (!args.old_str) return { content: "Error: old_str cannot be empty.", isError: true };
        const count = oldText.split(args.old_str).length - 1;
        if (count === 0) {
          return { content: `Error: old_str not found in ${rel}. Use \`read\` and prefer Hashline \`edits\`.`, isError: true };
        }
        if (count > 1 && !args.replace_all) {
          return {
            content: `Error: old_str matched ${count} times in ${rel}. Pass replace_all=true or use Hashline \`edits\` with exact anchors.`,
            isError: true
          };
        }
        nextText = args.replace_all ? oldText.split(args.old_str).join(args.new_str) : oldText.replace(args.old_str, args.new_str);
        summary = `Replaced ${args.replace_all ? count : 1} occurrence(s) in ${rel}.`;
      } else {
        return { content: "Error: Provide either `edits[]` (Hashline mode) or `old_str` + `new_str`.", isError: true };
      }

      if (!previewOnly) fs.writeFileSync(absPath, nextText, "utf8");
      const diff = generateUnifiedDiff(rel, oldText, nextText, { maxOutputLines: 400 });
      const diffLines = diff.split("\n");
      const added = diffLines.filter((l) => l.startsWith("+") && !l.startsWith("+++")).length;
      const removed = diffLines.filter((l) => l.startsWith("-") && !l.startsWith("---")).length;
      // Keep full diff on `diff` for TUI display; keep LLM tool_result compact when diff is large
      const content = diffLines.length <= 28
        ? `${summary}\n\n${diff}`
        : `${summary} (+${added}/-${removed} lines)`;
      return {
        ...(previewOnly ? { nextText } : {}),
        content,
        diff,
        diffStats: { path: rel, action: "modified", added, removed },
        isError: false
      };
    }
  };
}
