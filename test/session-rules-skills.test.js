import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { Session, listSessions, resolveSessionFile } from "../src/agent/session.js";
import { loadRules, loadSkills, parseFrontmatter } from "../src/context/rules-skills.js";
import { extractEnhancedPrompt } from "../src/context/enhancer.js";

test("session: persists JSONL, reloads, lists, and forks cleanly", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-code-sess-"));
  const root = path.join(dir, "sessions");
  try {
    const s = Session.create({ cwd: dir, root });
    s.appendMessage({ role: "user", content: "Refactor parser" });
    s.appendMessage({ role: "assistant", content: "Done." });

    const listed = listSessions(dir, { root });
    assert.equal(listed.length, 1);
    assert.equal(listed[0].id, s.id);
    assert.equal(listed[0].title, "Refactor parser");

    const resolved = resolveSessionFile(s.id.slice(0, 6), dir, { root });
    assert.equal(resolved, s.filePath);

    const loaded = Session.loadFromFile(resolved, { cwd: dir });
    assert.equal(loaded.messages.length, 2);

    const forked = Session.forkFrom(loaded, { cwd: dir, root });
    assert.notEqual(forked.id, loaded.id);
    assert.equal(forked.parentSessionId, loaded.id);
    assert.equal(forked.messages.length, 2);
    forked.appendMessage({ role: "user", content: "Branch change" });
    assert.equal(Session.loadFromFile(s.filePath).messages.length, 2);
    assert.equal(Session.loadFromFile(forked.filePath).messages.length, 3);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("rules-skills: parses frontmatter and loads project rules & skills", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-code-rules-"));
  try {
    fs.writeFileSync(path.join(dir, "AGENTS.md"), "Always run npm test before finishing.", "utf8");
    fs.mkdirSync(path.join(dir, ".dimo-code/rules"), { recursive: true });
    fs.writeFileSync(
      path.join(dir, ".dimo-code/rules/style.md"),
      "---\nname: code-style\nalwaysApply: true\n---\nUse ESM modules.",
      "utf8"
    );
    fs.mkdirSync(path.join(dir, ".agents/skills/demo-skill"), { recursive: true });
    fs.writeFileSync(
      path.join(dir, ".agents/skills/demo-skill/SKILL.md"),
      "---\nname: demo-skill\ndescription: Demo workflow\n---\nStep 1: check status.",
      "utf8"
    );

    const fm = parseFrontmatter("---\nname: x\nalwaysApply: false\n---\nBody");
    assert.equal(fm.meta.alwaysApply, false);
    assert.equal(fm.body, "Body");

    const rules = loadRules(dir);
    assert.ok(rules.some((r) => r.name === "AGENTS"));
    assert.ok(rules.some((r) => r.name === "code-style" && r.content.includes("ESM")));

    const skills = loadSkills(dir);
    const demo = skills.find((s) => s.name === "demo-skill");
    assert.ok(demo);
    assert.equal(demo.description, "Demo workflow");
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("enhancer: extracts <dimo-code-enhanced-prompt> payload", () => {
  const out = extractEnhancedPrompt("Here:\n<dimo-code-enhanced-prompt>Add unit tests for parser.js</dimo-code-enhanced-prompt>");
  assert.equal(out, "Add unit tests for parser.js");
});
