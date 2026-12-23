import test from "node:test";
import assert from "node:assert/strict";
import { PassThrough } from "node:stream";
import { padEndVisual, stripAnsi, truncateVisual, visibleWidth, wrapLineWithMap, wrapStyledLine } from "../src/ui/width.js";
import { parseRawKeys } from "../src/ui/screen.js";
import { readComposerInput, selectOptionMenu } from "../src/ui/widgets.js";
import { startSpinner, stopActiveSpinner, updateOrStartSpinner } from "../src/ui/ansi.js";
import { StreamingMarkdownWriter, renderMarkdownForTerminal } from "../src/ui/markdown.js";
import { formatToolRow, summarizeToolResult } from "../src/ui/tui.js";
import { buildViewportLines, formatToolGroupSummary } from "../src/ui/transcript.js";
import { renderShortcutsModal, renderThinkingModal, renderToolDetailModal } from "../src/ui/modals.js";

test("ui/width: handles ANSI, CJK double-width, truncation, padding, and wrapping", () => {
  assert.equal(visibleWidth("abc"), 3);
  assert.equal(visibleWidth("中文"), 4);
  assert.equal(visibleWidth("\x1b[36m中文a\x1b[39m"), 5);
  assert.equal(stripAnsi("\x1b[1mhi\x1b[22m"), "hi");
  assert.equal(visibleWidth(truncateVisual("中文测试字符串", 7)), 7);
  assert.equal(visibleWidth(padEndVisual("中文", 8)), 8);

  const wrapped = wrapLineWithMap("你好世界hello", 6);
  assert.equal(wrapped.length, 3);
  assert.equal(wrapped[0].text, "你好世");
  assert.equal(wrapped[1].text, "界hell");
  assert.equal(wrapped[2].text, "o");
});

test("ui/screen: parseRawKeys handles CJK, Shift+Enter, arrows, and bracketed paste", () => {
  const state = { inPaste: false, pasteBuf: "" };
  const ev1 = parseRawKeys("中\x1b[13;2u文\x1b[A\r", state);
  assert.deepEqual(ev1, [
    { type: "char", text: "中" },
    { type: "newline" },
    { type: "char", text: "文" },
    { type: "up" },
    { type: "enter" }
  ]);

  // Bracketed paste spanning two chunks
  const p1 = parseRawKeys("\x1b[200~line1\n", state);
  assert.equal(p1.length, 0);
  const p2 = parseRawKeys("line2\x1b[201~", state);
  assert.deepEqual(p2, [{ type: "paste", text: "line1\nline2" }]);
});

test("ui/widgets: selectOptionMenu navigates, filters, and confirms with Enter", async () => {
  const input = new PassThrough();
  const output = new PassThrough();

  const p = selectOptionMenu({
    title: "Pick sandbox",
    options: [
      { value: "workspace-write", label: "workspace-write" },
      { value: "read-only", label: "read-only" },
      { value: "danger-full-access", label: "danger-full-access" }
    ],
    input,
    output
  });

  // Type filter "read" then press Enter
  input.write("read\r");
  const chosen = await p;
  assert.equal(chosen, "read-only");
});

test("ui/widgets: readComposerInput supports multi-line CJK paste and slash autocomplete", async () => {
  const input = new PassThrough();
  const output = new PassThrough();

  // Multi-line CJK via bracketed paste + Ctrl+J newline + Enter submit
  const p1 = readComposerInput({
    slashCommands: [{ cmd: "/sandbox", desc: "Switch sandbox", takesArg: false }],
    input,
    output
  });
  input.write("\x1b[200~第一行\n第二行\x1b[201~\n第三行\r");
  const r1 = await p1;
  assert.equal(r1.action, "submit");
  assert.equal(r1.text, "第一行\n第二行\n第三行");

  // Slash command autocomplete: type "/sa" + Tab + Enter
  const p2 = readComposerInput({
    slashCommands: [
      { cmd: "/sandbox", desc: "Switch sandbox", takesArg: false },
      { cmd: "/sessions", desc: "Sessions", takesArg: false }
    ],
    input,
    output
  });
  input.write("/sa\t\r");
  const r2 = await p2;
  assert.equal(r2.action, "submit");
  assert.equal(r2.text, "/sandbox");
});

test("ui/ansi: singleton spinner stops previous instance and leaks zero timers", async () => {
  const chunks = [];
  const fakeTty = {
    isTTY: true,
    columns: 80,
    write(s) {
      chunks.push(String(s));
    }
  };

  const s1 = startSpinner("first task", fakeTty);
  assert.equal(s1.isActive(), true);

  // Starting a second spinner must stop the first automatically
  const s2 = startSpinner("second task", fakeTty);
  assert.equal(s1.isActive(), false);
  assert.equal(s2.isActive(), true);

  // updateOrStartSpinner reuses active singleton instead of spawning another
  const s3 = updateOrStartSpinner("updated task", fakeTty);
  assert.equal(s3, s2);
  assert.equal(s2.isActive(), true);

  stopActiveSpinner();
  assert.equal(s2.isActive(), false);

  const countAfterStop = chunks.length;
  await new Promise((r) => setTimeout(r, 140));
  assert.equal(chunks.length, countAfterStop, "stopped spinner must never write again");
});

test("ui/markdown: StreamingMarkdownWriter renders headings, CJK tables, and code blocks across split chunks", () => {
  const raw = [
    "# Dimo Remote 分析",
    "",
    "## 核心指标",
    "",
    "| 项目 | 行数 | 状态 |",
    "|---|---:|---|",
    "| Rust 核心 | 3100 | ✅ 通过 |",
    "| iOS 端 | 4200 | ⚠️ 受限 |",
    "",
    "```rust",
    "const FRAME_QUEUE_CAPACITY: usize = 2;",
    "```",
    "",
    "- 支持 `inline **code**` 保护与 **加粗**"
  ].join("\n");

  let streamed = "";
  const writer = new StreamingMarkdownWriter((s) => { streamed += s; }, { maxWidth: 80 });
  // Feed in tiny 7-character chunks to test cross-chunk line & table buffering
  for (let i = 0; i < raw.length; i += 7) {
    writer.write(raw.slice(i, i + 7));
  }
  writer.flush();

  const plain = stripAnsi(streamed);
  assert.match(plain, /Dimo Remote 分析/);
  assert.match(plain, /━+/);
  assert.match(plain, /▌ 核心指标/);
  assert.match(plain, /┌─+┬─+┬─+┐/);
  assert.match(plain, /├─+┼─+┼─+┤/);
  assert.match(plain, /└─+┴─+┴─+┘/);
  assert.match(plain, /┌─ rust ─+/);
  assert.match(plain, /│ const FRAME_QUEUE_CAPACITY/);
  assert.match(plain, /• 支持 inline \*\*code\*\* 保护与 加粗/);

  // Every rendered table border & row must have identical visual width
  const tableLines = plain.split("\n").filter((l) => /^[┌├└│]/.test(l) && /[┐┤┘│]$/.test(l));
  assert.ok(tableLines.length >= 5);
  const expectedW = visibleWidth(tableLines[0]);
  for (const tl of tableLines) {
    assert.equal(visibleWidth(tl), expectedW, `misaligned table row: ${tl}`);
  }

  assert.equal(stripAnsi(renderMarkdownForTerminal(raw, { maxWidth: 80 })), plain.replace(/\n$/, ""));
});

test("ui/tui: summarizeToolResult extracts high-signal errors and formatToolRow stays single-line aligned", () => {
  const errSummary = summarizeToolResult(
    "bash",
    "Exit code: 65\n\nCommand line invocation:\n    /usr/bin/xcodebuild\n\nxcodebuild: error: Scheme DimoRemote not found",
    { isError: true }
  );
  assert.equal(errSummary.metric, "exit 65");
  assert.equal(errSummary.detailLines.length, 1);
  assert.match(errSummary.detailLines[0], /Scheme DimoRemote not found/);

  const readSummary = summarizeToolResult("read", "1#k9|line1\n2#z4|line2\n3#m2|line3", { isError: false });
  assert.equal(readSummary.metric, "3 行");

  const row = formatToolRow({
    name: "read",
    preview: "ios/DimoRemote/Services/HostClient.swift (1–215)",
    mutating: false,
    isError: false,
    elapsedMs: 12,
    metric: "215 行",
    width: 84
  });
  const plainRow = stripAnsi(row);
  assert.equal(plainRow.includes("\n"), false);
  assert.ok(visibleWidth(plainRow) <= 84);
  assert.match(plainRow, /✓ read/);
  assert.match(plainRow, /215 行 · 12ms$/);
});

test("ui/screen: parses SGR mouse clicks, scroll wheel, PageUp/Down, and Ctrl+O/E/X/Y/T", () => {
  const evs = parseRawKeys("\x1b[<0;18;6M\x1b[<64;10;5M\x1b[<65;10;5M\x1b[5~\x1b[6~\x0f\x05\x18\x19\x14");
  assert.deepEqual(evs, [
    { type: "mouse_click", col: 18, row: 6 },
    { type: "mouse_wheel_up", col: 10, row: 5 },
    { type: "mouse_wheel_down", col: 10, row: 5 },
    { type: "page_up" },
    { type: "page_down" },
    { type: "ctrl_o" },
    { type: "ctrl_e" },
    { type: "ctrl_x" },
    { type: "ctrl_y" },
    { type: "ctrl_t" }
  ]);
});

test("ui/width: wrapStyledLine preserves ANSI sequences across CJK wrapped lines", () => {
  const wrapped = wrapStyledLine("\x1b[36m中文测试hello世界\x1b[39m", 8);
  assert.ok(wrapped.length >= 2);
  for (const seg of wrapped) {
    assert.ok(visibleWidth(seg) <= 8);
  }
  assert.equal(wrapped.map((s) => stripAnsi(s)).join(""), "中文测试hello世界");
});

test("ui/transcript & modals: collapses multi-tool runs into 1 row, expands into selectable items, and renders detail modal", () => {
  const items = [
    { id: "t1", name: "ls", args: { show_hidden: true }, preview: ". (hidden)", mutating: false, status: "ok", content: ". (5 entries)", elapsedMs: 3, metric: "5 项" },
    { id: "t2", name: "read", args: { path: "src/main.rs" }, preview: "src/main.rs (1–120)", mutating: false, status: "ok", content: "1#a1|fn main() {}", elapsedMs: 4, metric: "120 行" },
    { id: "t3", name: "grep", args: { pattern: "17920" }, preview: '"17920" in src', mutating: false, status: "ok", content: "src/app.rs:10#ab: 17920", elapsedMs: 8, metric: "1 处匹配" },
    { id: "t4", name: "bash", args: { command: "cargo test" }, preview: "cargo test", mutating: true, status: "ok", content: "Exit code: 0\n\n5 passed; 0 failed", elapsedMs: 420, metric: "1 行输出" }
  ];

  const summary = formatToolGroupSummary(items);
  assert.equal(summary.isRunning, false);
  assert.match(summary.headline, /已探索 2 个文件 · 1 次检索 · 执行 1 条命令/);

  const blocks = [
    { id: "u1", kind: "user", text: "分析项目", time: "11:32" },
    { id: "th1", kind: "thinking", text: "先看目录结构，再查关键入口。", durationMs: 1200, expanded: false },
    { id: "g1", kind: "tool_group", items, expanded: false, startedAt: 1000, finishedAt: 1500 },
    { id: "a1", kind: "assistant", markdown: "## 总结\n\n已完成分析。", footer: "◆ gpt-6.3-astra" }
  ];

  // Collapsed: all 4 tools occupy ONLY 1 row!
  const collapsed = buildViewportLines(blocks, { width: 100, focusId: "group:g1" });
  const toolRowsCollapsed = collapsed.rows.filter((r) => r.groupId === "g1");
  assert.equal(toolRowsCollapsed.length, 1);
  assert.match(stripAnsi(toolRowsCollapsed[0].text), /\[.*已探索 2 个文件 · 1 次检索 · 执行 1 条命令.*\]/);

  // Expanded: header + 4 selectable tool rows
  blocks[2].expanded = true;
  const expanded = buildViewportLines(blocks, { width: 100, focusId: "tool:g1:t4" });
  const itemRows = expanded.rows.filter((r) => r.targetType === "tool_item");
  assert.equal(itemRows.length, 4);
  assert.match(stripAnsi(itemRows[3].text), /bash.*cargo test.*Enter详情/);

  // Tool detail modal fits exact 100x26 frame and finds search matches
  const modal = renderToolDetailModal({
    tool: items[3],
    index: 3,
    total: 4,
    searchQuery: "passed",
    width: 100,
    height: 26
  });
  assert.equal(modal.rows.length, 26);
  assert.equal(modal.matchRows.length, 1);
  const modalPlain = modal.rows.map((r) => stripAnsi(r)).join("\n");
  assert.match(modalPlain, /Ran command/);
  assert.match(modalPlain, /\$ cargo test/);
  assert.match(modalPlain, /5 passed; 0 failed/);
  assert.match(modalPlain, /Esc:关闭/);

  // Thinking modal & shortcuts modal render cleanly to exact height
  const thModal = renderThinkingModal({ thinking: blocks[1], width: 100, height: 24 });
  assert.equal(thModal.rows.length, 24);
  assert.match(stripAnsi(thModal.rows.join("\n")), /先看目录结构/);

  const scModal = renderShortcutsModal({ width: 100, height: 24 });
  assert.equal(scModal.rows.length, 24);
  assert.match(stripAnsi(scModal.rows.join("\n")), /Ctrl\+O/);
  assert.match(stripAnsi(scModal.rows.join("\n")), /Ctrl\+G/);
});

test("ui/transcript: renders inline file_diff card with +added/-removed stats and colored unified diff", () => {
  const blocks = [
    {
      id: "d1",
      kind: "file_diff",
      path: "src/app.js",
      action: "modified",
      added: 3,
      removed: 1,
      diff: "--- a/src/app.js\n+++ b/src/app.js\n@@ -1,3 +1,5 @@\n const a = 1;\n-const b = 2;\n+const b = 20;\n+const c = 30;\n+const d = 40;",
      collapsed: false
    }
  ];
  const vp = buildViewportLines(blocks, { width: 100, focusId: "diff:d1" });
  const plain = vp.rows.map((r) => stripAnsi(r.text)).join("\n");
  assert.match(plain, /✎ 修改 src\/app\.js/);
  assert.match(plain, /\+3 -1/);
  assert.match(plain, /-const b = 2;/);
  assert.match(plain, /\+const b = 20;/);
  assert.ok(vp.focusOrder.includes("diff:d1"));
});
