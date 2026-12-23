import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { getHomeDataDir } from "../config/defaults.js";

/**
 * Minimal YAML-like frontmatter parser (`--- ... ---`).
 */
export function parseFrontmatter(rawText) {
  const text = String(rawText || "");
  if (!text.startsWith("---")) return { meta: {}, body: text.trim() };
  const endIdx = text.indexOf("\n---", 3);
  if (endIdx === -1) return { meta: {}, body: text.trim() };

  const header = text.slice(3, endIdx).trim();
  const body = text.slice(endIdx + 4).trim();
  const meta = {};
  for (const line of header.split(/\r?\n/)) {
    const m = line.match(/^([A-Za-z0-9_-]+)\s*:\s*(.*)$/);
    if (!m) continue;
    let val = m[2].trim();
    if ((val.startsWith("\"") && val.endsWith("\"")) || (val.startsWith("'") && val.endsWith("'"))) {
      val = val.slice(1, -1);
    } else if (val === "true") val = true;
    else if (val === "false") val = false;
    meta[m[1]] = val;
  }
  return { meta, body };
}

function readMdFilesInDir(dirPath) {
  if (!fs.existsSync(dirPath)) return [];
  try {
    return fs.readdirSync(dirPath, { withFileTypes: true })
      .filter((e) => e.isFile() && /\.(md|mdc|txt)$/i.test(e.name))
      .sort((a, b) => a.name.localeCompare(b.name))
      .map((e) => path.join(dirPath, e.name));
  } catch {
    return [];
  }
}

export function loadRules(cwd) {
  const rules = [];
  const seen = new Set();
  const addRuleFile = (filePath, scope) => {
    const abs = path.resolve(filePath);
    if (seen.has(abs) || !fs.existsSync(abs)) return;
    seen.add(abs);
    try {
      const raw = fs.readFileSync(abs, "utf8");
      const { meta, body } = parseFrontmatter(raw);
      if (!body) return;
      rules.push({
        name: String(meta.name || path.basename(abs, path.extname(abs))),
        description: String(meta.description || ""),
        alwaysApply: meta.alwaysApply !== false,
        globs: meta.globs ? String(meta.globs) : "",
        scope,
        path: abs,
        content: body
      });
    } catch {}
  };

  // Standard workspace instruction files
  for (const name of ["AGENTS.md", "CLAUDE.md", "DIMO.md"]) {
    addRuleFile(path.join(cwd, name), "project");
  }
  // Structured rules directories
  for (const dir of [
    path.join(cwd, ".dimo-code", "rules"),
    path.join(cwd, ".cursor", "rules"),
    path.join(getHomeDataDir(), "rules")
  ]) {
    const scope = dir.startsWith(path.resolve(cwd)) ? "project" : "user";
    for (const f of readMdFilesInDir(dir)) addRuleFile(f, scope);
  }
  return rules;
}

export function loadSkills(cwd) {
  const skills = [];
  const seenNames = new Set();
  const roots = [
    { dir: path.join(cwd, ".dimo-code", "skills"), scope: "project" },
    { dir: path.join(cwd, ".agents", "skills"), scope: "project" },
    { dir: path.join(getHomeDataDir(), "skills"), scope: "user" },
    { dir: path.join(os.homedir(), ".agents", "skills"), scope: "global" }
  ];

  for (const { dir, scope } of roots) {
    if (!fs.existsSync(dir)) continue;
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries.sort((a, b) => a.name.localeCompare(b.name))) {
      if (!entry.isDirectory()) continue;
      const skillFile = path.join(dir, entry.name, "SKILL.md");
      if (!fs.existsSync(skillFile)) continue;
      try {
        const raw = fs.readFileSync(skillFile, "utf8");
        const { meta, body } = parseFrontmatter(raw);
        const name = String(meta.name || entry.name).trim();
        if (seenNames.has(name)) continue;
        seenNames.add(name);
        skills.push({
          name,
          description: String(meta.description || "").trim(),
          scope,
          path: skillFile,
          body
        });
      } catch {}
    }
  }
  return skills;
}

export function formatRulesForPrompt(rules, maxChars = 12000) {
  const active = (rules || []).filter((r) => r.alwaysApply);
  if (!active.length) return "";
  let out = "# Workspace Rules\n";
  for (const r of active) {
    const block = `\n## ${r.name} (${r.scope})\n${r.content}\n`;
    if (out.length + block.length > maxChars) {
      out += `\n... (additional rules truncated at ${maxChars} chars)\n`;
      break;
    }
    out += block;
  }
  return out.trim();
}

export function formatSkillsCatalogForPrompt(skills) {
  // Only auto-inject project and ~/.dimo-code/skills into every prompt;
  // global ~/.agents/skills remain available on demand via `/skills` and `/skill <name>`.
  const autoSkills = (skills || []).filter((s) => s.scope === "project" || s.scope === "user");
  if (!autoSkills.length) return "";
  const lines = autoSkills.map((s) => {
    const rawDesc = String(s.description || "Read SKILL.md when relevant.").replace(/\s+/g, " ").trim();
    const desc = rawDesc.length > 160 ? `${rawDesc.slice(0, 157)}...` : rawDesc;
    return `- **${s.name}** (${s.path}): ${desc}`;
  });
  return `# Available Skills\nWhen a task matches a skill below, read its SKILL.md with the \`read\` tool before acting.\n${lines.join("\n")}`;
}
