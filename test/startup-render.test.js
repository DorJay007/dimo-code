import test from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { resolveAppMode } from "../src/cli/main.js";
import { createRuntime } from "../src/app/create-runtime.js";
import { defaultCliConfig } from "../src/config/defaults.js";
import { FullScreenFrame } from "../src/ui/screen.js";
import { buildViewportLines } from "../src/ui/transcript.js";

test("explicit CLI modes override TTY detection and print flag", () => {
  assert.equal(resolveAppMode({}, true), "interactive");
  assert.equal(resolveAppMode({}, false), "print");
  assert.equal(resolveAppMode({ print: true }, true), "print");
  for (const mode of ["rpc", "acp", "json", "print", "interactive"]) {
    assert.equal(resolveAppMode({ mode, print: true }, false), mode);
  }
  assert.throws(() => resolveAppMode({ mode: "bad" }, true), /Invalid --mode/);
});

test("runtime works without terminal, persistence, MCP or index", async t => {
  const cwd = mkdtempSync(join(tmpdir(), "dimo-runtime-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  const { runtime, indexStats } = await createRuntime(cwd, {
    noSession: true, noMcp: true, noIndex: true, sandbox: "read-only"
  }, defaultCliConfig());
  try {
    assert.equal(runtime.session.filePath, null);
    assert.equal(runtime.mcpManager, null);
    assert.equal(indexStats, null);
    assert.equal(runtime.sandbox.mode, "read-only");
    assert.equal(runtime.permissionGate.autoApprove, false);
  } finally { runtime.dispose(); }
});

test("frame skips unchanged rows, handles cursor-only changes and full repaint", () => {
  const writes = [];
  const frame = new FullScreenFrame({ write: data => writes.push(data) });
  const rows = ["标题", "输出"];
  frame.paint(rows);
  frame.paint(rows);
  assert.equal(writes.length, 1);
  rows[1] = "新";
  frame.paint(rows);
  assert.ok(writes[1].includes("\x1b[2;1H新\x1b[K"));
  assert.ok(!writes[1].includes("标题"));
  frame.paint(rows, { row: 0, col: 2 });
  assert.ok(writes[2].includes("\x1b[1;3H\x1b[?25h"));
  frame.paint(rows);
  assert.ok(writes[3].includes("\x1b[?25l"));
  frame.invalidate();
  frame.paint(rows);
  assert.ok(writes[4].includes("标题"));
  frame.paint(["标题"]);
  assert.ok(writes[5].includes("\x1b[2J"));
});

test("cached Markdown matches fresh layout after streaming, resize and footer change", () => {
  const message = { kind: "assistant", markdown: "**中文** 🍎" };
  buildViewportLines([message]);
  message.markdown += "很长的内容".repeat(30);
  for (const width of [100, 48, 100]) {
    const fresh = buildViewportLines([{ ...message }], { width });
    assert.deepEqual(buildViewportLines([message], { width }), fresh);
    message.footer = `width ${width}`;
    assert.deepEqual(buildViewportLines([message], { width }), buildViewportLines([{ ...message }], { width }));
  }
});