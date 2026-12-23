import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { getMemoriesRoot } from "../config/defaults.js";

function workspaceMemoryPath(cwd) {
  const hash = createHash("sha1").update(path.resolve(cwd)).digest("hex").slice(0, 12);
  return path.join(getMemoriesRoot(), `${hash}.md`);
}

export function loadWorkspaceMemories(cwd) {
  const parts = [];
  const repoMem = path.join(cwd, ".dimo-code", "memories.md");
  const userMem = workspaceMemoryPath(cwd);
  for (const file of [repoMem, userMem]) {
    if (fs.existsSync(file)) {
      try {
        const txt = fs.readFileSync(file, "utf8").trim();
        if (txt) parts.push(txt);
      } catch {}
    }
  }
  return parts.join("\n\n");
}

export function createRememberTool(cwd) {
  return {
    name: "remember",
    mutating: true,
    description:
      "Persist a concise long-term memory (user preference, build command, architectural fact) for this workspace across sessions.",
    parameters: {
      type: "object",
      properties: {
        memory: { type: "string", description: "Concise fact or preference to remember." },
        scope: { type: "string", enum: ["user", "project"], description: "user (~/.dimo-code/memories) or project (.dimo-code/memories.md). Default: user." }
      },
      required: ["memory"]
    },
    preview(args) {
      return `[${args?.scope || "user"}] ${String(args?.memory || "").slice(0, 72)}`;
    },
    async execute(args) {
      const text = String(args?.memory || "").trim();
      if (!text) return { content: "Error: memory text is required.", isError: true };
      const target = args?.scope === "project" ? path.join(cwd, ".dimo-code", "memories.md") : workspaceMemoryPath(cwd);
      fs.mkdirSync(path.dirname(target), { recursive: true });
      const existing = fs.existsSync(target) ? fs.readFileSync(target, "utf8") : "# Workspace Memories\n";
      const line = `- [${new Date().toISOString().slice(0, 10)}] ${text}\n`;
      fs.writeFileSync(target, existing.endsWith("\n") ? existing + line : `${existing}\n${line}`, "utf8");
      return { content: `Saved memory to ${target}`, isError: false };
    }
  };
}
