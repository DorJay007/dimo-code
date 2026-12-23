import { spawnSync } from "node:child_process";
import { c, colorizeDiff, formatDuration } from "./ansi.js";
import { padEndVisual, stripAnsi, truncateVisual, visibleWidth, wrapStyledLine } from "./width.js";

/**
 * Copies text to the OS clipboard (macOS pbcopy, Linux wl-copy/xclip) with OSC 52 fallback.
 */
export function copyToClipboard(text, output = process.stdout) {
  const payload = String(text ?? "");
  try {
    if (process.platform === "darwin") {
      const r = spawnSync("pbcopy", [], { input: payload, encoding: "utf8" });
      if (r.status === 0) return true;
    } else if (process.platform === "linux") {
      for (const [cmd, args] of [["wl-copy", []], ["xclip", ["-selection", "clipboard"]], ["xsel", ["--clipboard", "--input"]]]) {
        const r = spawnSync(cmd, args, { input: payload, encoding: "utf8" });
        if (r.status === 0) return true;
      }
    }
  } catch {}
  try {
    if (output?.isTTY) {
      const b64 = Buffer.from(payload, "utf8").toString("base64");
      output.write(`\x1b]52;c;${b64}\x07`);
      return true;
    }
  } catch {}
  return false;
}

function formatToolActionHeading(tool) {
  const n = tool?.name || "tool";
  if (n === "bash") return "Ran command";
  if (n === "read") return `Read ${tool.args?.path || ""}`.trim();
  if (n === "edit") return `Edited ${tool.args?.path || ""}`.trim();
  if (n === "write") return `Wrote ${tool.args?.path || ""}`.trim();
  if (n === "delete_file") return "Deleted file(s)";
  if (n === "grep") return `Grep ${tool.args?.pattern ? `"${tool.args.pattern}"` : ""}`.trim();
  if (n === "find") return `Find ${tool.args?.pattern || "*"}`;
  if (n === "ls") return `List ${tool.args?.path || "."}`;
  if (n === "codebase_search") return `Search codebase`;
  return `Tool ${n}`;
}

export function getToolCopyCommand(tool) {
  if (!tool) return "";
  if (tool.name === "bash" && tool.args?.command) return String(tool.args.command);
  if (tool.args && Object.keys(tool.args).length > 0) {
    return `${tool.name} ${JSON.stringify(tool.args, null, 2)}`;
  }
  return `${tool.name} ${tool.preview || ""}`.trim();
}

function highlightQuery(line, query) {
  if (!query) return line;
  const plain = stripAnsi(line);
  const qLower = query.toLowerCase();
  const pLower = plain.toLowerCase();
  if (!pLower.includes(qLower)) return line;
  let out = "";
  let idx = 0;
  while (idx < plain.length) {
    const found = pLower.indexOf(qLower, idx);
    if (found === -1) {
      out += plain.slice(idx);
      break;
    }
    out += plain.slice(idx, found);
    out += c.bgMatch(plain.slice(found, found + query.length));
    idx = found + query.length;
  }
  return out;
}

function buildContentLines(rawText, { maxWidth, wrap = true, searchQuery = "", isDiff = false } = {}) {
  const sourceLines = isDiff ? colorizeDiff(rawText, 2000).split("\n") : String(rawText || "(无输出)").split("\n");
  const out = [];
  const matchRowIndices = [];

  for (const line of sourceLines) {
    const segments = wrap ? wrapStyledLine(line, maxWidth) : [truncateVisual(line, maxWidth)];
    for (const seg of segments) {
      const styled = searchQuery ? highlightQuery(seg, searchQuery) : seg;
      if (searchQuery && stripAnsi(seg).toLowerCase().includes(searchQuery.toLowerCase())) {
        matchRowIndices.push(out.length);
      }
      out.push(styled);
    }
  }
  return { lines: out, matchRowIndices };
}

/**
 * Renders a Grok-CLI-style full-screen Tool Execution Detail Modal.
 * Returns `{ rows, maxScroll, matchRows, closeBtnBounds }`.
 */
export function renderToolDetailModal({
  tool,
  index = 0,
  total = 1,
  scroll = 0,
  wrap = true,
  searchQuery = "",
  searchActive = false,
  toast = "",
  width = 100,
  height = 30
}) {
  const w = Math.max(52, width);
  const h = Math.max(14, height);
  const boxW = w - 4;
  const innerW = boxW - 4;

  const rows = [];
  const topTitle = ` 工具详情 (${index + 1}/${total}) `;
  const closeTag = "[x]";
  const topBarFill = Math.max(2, boxW - 2 - visibleWidth(topTitle) - visibleWidth(closeTag) - 2);
  rows.push(`  ${c.gray("╭─")}${c.bold(c.cyan(topTitle))}${c.gray("─".repeat(topBarFill))}${c.gray(closeTag)}${c.gray("─╮")}`);
  const closeBtnBounds = { row: 0, colStart: w - 7, colEnd: w - 3 };

  // Heading + status badge (with colored +added / -removed diff counts when available!)
  const heading = formatToolActionHeading(tool);
  const diffCountPart = tool.diffStats && (tool.diffStats.added > 0 || tool.diffStats.removed > 0)
    ? `${tool.diffStats.added > 0 ? c.green(`+${tool.diffStats.added}`) : ""}${tool.diffStats.added > 0 && tool.diffStats.removed > 0 ? " " : ""}${tool.diffStats.removed > 0 ? c.red(`-${tool.diffStats.removed}`) : ""}`
    : "";
  const badge =
    tool.status === "running"
      ? c.cyan("⠋ 运行中")
      : tool.status === "denied"
        ? c.yellow("⊘ 已拒绝")
        : tool.status === "error"
          ? c.red(`✗ ${tool.metric || "失败"} · ${formatDuration(tool.elapsedMs)}`)
          : diffCountPart
            ? `${c.green("✓")} ${diffCountPart}${tool.elapsedMs ? c.gray(` · ${formatDuration(tool.elapsedMs)}`) : ""}`
            : c.green(`✓ ${[tool.metric, formatDuration(tool.elapsedMs)].filter(Boolean).join(" · ")}`);
  const badgeW = visibleWidth(badge);
  const hClipped = truncateVisual(heading, Math.max(12, innerW - badgeW - 2));
  const hGap = Math.max(2, innerW - visibleWidth(hClipped) - badgeW);
  rows.push(`  ${c.gray("│")} ${c.bold(hClipped)}${" ".repeat(hGap)}${badge} ${c.gray("│")}`);

  // Command / Arguments lines (up to 5 lines so long bash commands read cleanly like Screenshot 3)
  const cmdDisplay =
    tool.name === "bash" && tool.args?.command
      ? `$ ${String(tool.args.command).trim()}`
      : tool.args && Object.keys(tool.args).length > 0
        ? `${tool.name} ${JSON.stringify(tool.args)}`
        : tool.preview || "";
  const cmdWrapped = [];
  for (const rl of cmdDisplay.split("\n")) {
    for (const seg of wrapStyledLine(rl, Math.max(16, innerW - 2))) {
      cmdWrapped.push(seg);
    }
  }
  const cmdLines = cmdWrapped.slice(0, 5);
  for (let i = 0; i < cmdLines.length; i++) {
    const styledCmd = i === 0 && cmdLines[i].startsWith("$ ")
      ? `${c.gray("$")} ${c.cyan(cmdLines[i].slice(2))}`
      : c.cyan(cmdLines[i]);
    rows.push(`  ${c.gray("│")} ${padEndVisual(styledCmd, innerW)} ${c.gray("│")}`);
  }
  if (cmdWrapped.length > 5) {
    rows.push(`  ${c.gray("│")} ${padEndVisual(c.dim(`… (+${cmdWrapped.length - 5} 行命令，按 y 复制完整命令)`), innerW)} ${c.gray("│")}`);
  }

  // Optional search bar line
  if (searchActive || searchQuery) {
    const qLine = searchActive
      ? `${c.cyan("/")} ${c.brightWhite(searchQuery)}${c.cyan("▎")}  ${c.dim("(Enter确认 · Esc清除)")}`
      : `${c.cyan("筛选:")} ${c.yellow(searchQuery)}  ${c.dim("(n/N跳转 · /重搜 · Esc关闭)")}`;
    rows.push(`  ${c.gray("│")} ${padEndVisual(truncateVisual(qLine, innerW), innerW)} ${c.gray("│")}`);
  }

  // Divider into scrollable output pane
  const paneInnerW = Math.max(20, innerW - 2);
  rows.push(`  ${c.gray("│")} ${c.gray(`┌${"─".repeat(paneInnerW)}┐`)} ${c.gray("│")}`);

  // Remaining height for output pane (reserve 1 bottom pane border + 1 box bottom border + 1 footer legend)
  const paneHeight = Math.max(4, h - rows.length - 3);

  const hasDiff = Boolean(tool.diff);
  const rawBody = hasDiff
    ? [colorizeDiff(tool.diff, 2000), tool.content ? `\n${c.dim("─ 摘要 ─")}\n${tool.content}` : ""].filter(Boolean).join("\n")
    : String(tool.content || (tool.status === "running" ? "正在执行中，请稍候…" : "(无输出)"));

  const built = buildContentLines(rawBody, {
    maxWidth: Math.max(16, paneInnerW - 2),
    wrap,
    searchQuery,
    isDiff: false
  });
  const totalLines = built.lines.length;
  const maxScroll = Math.max(0, totalLines - paneHeight);
  const safeScroll = Math.max(0, Math.min(scroll, maxScroll));
  const slice = built.lines.slice(safeScroll, safeScroll + paneHeight);

  for (let i = 0; i < paneHeight; i++) {
    const contentLine = slice[i] ?? "";
    const cell = ` ${padEndVisual(contentLine, paneInnerW - 2)} `;
    const bar =
      i === 0 && safeScroll > 0
        ? c.cyan("▲")
        : i === paneHeight - 1 && safeScroll < maxScroll
          ? c.cyan("▼")
          : c.gray("│");
    rows.push(`  ${c.gray("│")} ${c.gray("│")}${c.bgModal(cell)}${bar} ${c.gray("│")}`);
  }

  const posText = totalLines > 0
    ? ` ${safeScroll + 1}-${Math.min(totalLines, safeScroll + paneHeight)} / ${totalLines}${built.matchRowIndices.length ? ` · ${built.matchRowIndices.length} 匹配` : ""} `
    : " 0/0 ";
  const paneFootFill = Math.max(1, paneInnerW - visibleWidth(posText));
  rows.push(`  ${c.gray("│")} ${c.gray(`└${"─".repeat(paneFootFill)}`)}${c.dim(posText)}${c.gray("┘")} ${c.gray("│")}`);

  // Bottom border with optional toast
  if (toast) {
    const tLabel = ` ${toast} `;
    const fill = Math.max(1, boxW - 2 - visibleWidth(tLabel));
    rows.push(`  ${c.gray(`╰${"─".repeat(fill)}`)}${c.green(tLabel)}${c.gray("╯")}`);
  } else {
    rows.push(`  ${c.gray(`╰${"─".repeat(boxW - 2)}╯`)}`);
  }

  // Contextual bottom legend (Grok Screenshot 3 style!)
  const legend = [
    `${c.bold("Esc")}${c.dim(":关闭")}`,
    `${c.bold("↑/↓")}${c.dim(":滚动")}`,
    total > 1 ? `${c.bold("←/→")}${c.dim(":切换工具")}` : "",
    `${c.bold("/")}${c.dim(":搜索")}`,
    `${c.bold("w")}${c.dim(`:换行(${wrap ? "开" : "关"})`)}`,
    `${c.bold("y")}${c.dim(":复制命令")}`,
    `${c.bold("Y")}${c.dim(":复制输出")}`
  ].filter(Boolean).join(c.gray("  │  "));
  rows.push(`  ${truncateVisual(legend, w - 4)}`);

  while (rows.length < h) rows.push("");
  return { rows: rows.slice(0, h), maxScroll, matchRows: built.matchRowIndices, closeBtnBounds };
}

/**
 * Renders full-screen scrollable Thinking trace modal (triggered by Ctrl+E).
 */
export function renderThinkingModal({
  thinking,
  scroll = 0,
  searchQuery = "",
  searchActive = false,
  toast = "",
  width = 100,
  height = 30
}) {
  const w = Math.max(52, width);
  const h = Math.max(14, height);
  const boxW = w - 4;
  const innerW = boxW - 4;
  const rows = [];

  const dur = thinking?.durationMs ? ` · ${formatDuration(thinking.durationMs)}` : "";
  const title = ` 思考过程${dur} (${(thinking?.text || "").length} 字) `;
  const closeTag = "[x]";
  const fill = Math.max(2, boxW - 2 - visibleWidth(title) - visibleWidth(closeTag) - 2);
  rows.push(`  ${c.gray("╭─")}${c.bold(c.cyan(title))}${c.gray("─".repeat(fill))}${c.gray(closeTag)}${c.gray("─╮")}`);
  const closeBtnBounds = { row: 0, colStart: w - 7, colEnd: w - 3 };

  if (searchActive || searchQuery) {
    const qLine = searchActive
      ? `${c.cyan("/")} ${c.brightWhite(searchQuery)}${c.cyan("▎")}  ${c.dim("(Enter确认 · Esc清除)")}`
      : `${c.cyan("筛选:")} ${c.yellow(searchQuery)}`;
    rows.push(`  ${c.gray("│")} ${padEndVisual(truncateVisual(qLine, innerW), innerW)} ${c.gray("│")}`);
  }

  const paneHeight = Math.max(4, h - rows.length - 2);
  const built = buildContentLines(thinking?.text || "(暂无思考内容)", {
    maxWidth: Math.max(16, innerW - 2),
    wrap: true,
    searchQuery
  });
  const totalLines = built.lines.length;
  const maxScroll = Math.max(0, totalLines - paneHeight);
  const safeScroll = Math.max(0, Math.min(scroll, maxScroll));
  const slice = built.lines.slice(safeScroll, safeScroll + paneHeight);

  for (let i = 0; i < paneHeight; i++) {
    const line = slice[i] ?? "";
    const cell = ` ${padEndVisual(line, innerW - 2)} `;
    const bar =
      i === 0 && safeScroll > 0
        ? c.cyan("▲")
        : i === paneHeight - 1 && safeScroll < maxScroll
          ? c.cyan("▼")
          : c.gray("│");
    rows.push(`  ${c.gray("│")} ${c.bgModal(cell)} ${bar}`);
  }

  const footLabel = toast
    ? c.green(` ${toast} `)
    : c.dim(` ${safeScroll + 1}-${Math.min(totalLines, safeScroll + paneHeight)} / ${totalLines} `);
  const footFill = Math.max(1, boxW - 2 - visibleWidth(footLabel));
  rows.push(`  ${c.gray(`╰${"─".repeat(footFill)}`)}${footLabel}${c.gray("╯")}`);

  const legend = [
    `${c.bold("Esc")}${c.dim(":关闭")}`,
    `${c.bold("↑/↓")}${c.dim(":滚动")}`,
    `${c.bold("/")}${c.dim(":搜索")}`,
    `${c.bold("y")}${c.dim(":复制思考内容")}`
  ].join(c.gray("  │  "));
  rows.push(`  ${truncateVisual(legend, w - 4)}`);

  while (rows.length < h) rows.push("");
  return { rows: rows.slice(0, h), maxScroll, matchRows: built.matchRowIndices, closeBtnBounds };
}

/**
 * Renders centered interactive picker/approval modal inside full-screen frame.
 */
export function renderPickerModal({
  title = "选择",
  subtitle = "",
  options = [],
  selectedIdx = 0,
  query = "",
  searchable = true,
  width = 100,
  height = 30
}) {
  const w = Math.max(52, width);
  const h = Math.max(14, height);
  const boxW = Math.min(92, w - 6);
  const innerW = boxW - 4;
  const padLeft = " ".repeat(Math.max(1, Math.floor((w - boxW) / 2)));

  const card = [];
  const tStr = ` ${title} `;
  const tFill = Math.max(2, boxW - 2 - visibleWidth(tStr) - 1);
  card.push(`${padLeft}${c.cyan("╭─")}${c.bold(c.cyan(tStr))}${c.cyan(`${"─".repeat(tFill)}╮`)}`);

  if (subtitle) {
    for (const seg of wrapStyledLine(subtitle, innerW).slice(0, 3)) {
      card.push(`${padLeft}${c.cyan("│")} ${padEndVisual(c.dim(seg), innerW)} ${c.cyan("│")}`);
    }
  }
  if (searchable) {
    const qLine = query
      ? `${c.gray("筛选:")} ${c.brightWhite(query)}${c.cyan("▎")}`
      : c.dim("↑/↓ 选择 · Enter 确认 · 键入筛选 · Esc 取消");
    card.push(`${padLeft}${c.cyan("│")} ${padEndVisual(truncateVisual(qLine, innerW), innerW)} ${c.cyan("│")}`);
  }
  card.push(`${padLeft}${c.cyan(`├${"─".repeat(boxW - 2)}┤`)}`);

  const maxVisible = Math.max(4, Math.min(12, h - 10));
  const start = Math.max(0, Math.min(selectedIdx - Math.floor(maxVisible / 2), Math.max(0, options.length - maxVisible)));
  const slice = options.slice(start, start + maxVisible);

  if (!slice.length) {
    card.push(`${padLeft}${c.cyan("│")} ${padEndVisual(c.yellow("  无匹配项"), innerW)} ${c.cyan("│")}`);
  } else {
    for (let i = 0; i < slice.length; i++) {
      const item = slice[i];
      const active = start + i === selectedIdx;
      const marker = active ? c.cyan("▸ ") : "  ";
      const badge = item.badge ? ` ${c.gray(`[${item.badge}]`)}` : "";
      const labelStyled = active ? c.bold(c.brightWhite(item.label)) : item.label;
      const descBudget = Math.max(0, innerW - visibleWidth(marker) - visibleWidth(item.label) - visibleWidth(badge) - 4);
      const descPart = item.description && descBudget > 6
        ? `  ${c.dim(truncateVisual(item.description, descBudget))}`
        : "";
      const row = `${marker}${labelStyled}${badge}${descPart}`;
      const cell = padEndVisual(truncateVisual(row, innerW), innerW);
      card.push(`${padLeft}${c.cyan("│")} ${active ? c.bgFocus(cell) : cell} ${c.cyan("│")}`);
    }
  }

  if (options.length > maxVisible) {
    card.push(`${padLeft}${c.cyan("│")} ${padEndVisual(c.gray(`  (${selectedIdx + 1}/${options.length})`), innerW)} ${c.cyan("│")}`);
  }
  card.push(`${padLeft}${c.cyan(`╰${"─".repeat(boxW - 2)}╯`)}`);

  const topPad = Math.max(1, Math.floor((h - card.length - 1) / 2));
  const rows = [];
  for (let i = 0; i < topPad; i++) rows.push("");
  rows.push(...card);
  while (rows.length < h - 1) rows.push("");
  rows.push(`  ${c.dim("↑/↓:选择  │  Enter:确认  │  Esc:取消")}`);
  return { rows: rows.slice(0, h) };
}

export function renderShortcutsModal({ width = 100, height = 30 }) {
  const w = Math.max(52, width);
  const h = Math.max(14, height);
  const boxW = Math.min(78, w - 6);
  const innerW = boxW - 4;
  const padLeft = " ".repeat(Math.max(1, Math.floor((w - boxW) / 2)));

  const items = [
    ["Ctrl+V / 拖入图片", "截图后按 Ctrl+V；访达 Cmd+C 后可直接 Cmd+V 或拖入图片/PDF"],
    ["/diff · Ctrl+G", "查看本次会话及工作区的完整代码 Diff 与增删行数 (+N/-M)"],
    ["/image · /attach", "从剪贴板或指定路径附加图片、PDF、日志与代码文件"],
    ["Ctrl+O", "展开/折叠最近一次工具执行记录"],
    ["Ctrl+E", "查看完整模型思考过程（弹窗）"],
    ["Tab / ↑(空输入)", "焦点切入工具块，↑/↓ 选择，Enter 展开或看详情"],
    ["鼠标单击工具块", "直接展开列表，单击单条工具弹出详情窗口"],
    ["鼠标滚轮 / PgUp·PgDn", "上下滚动浏览历史对话"],
    ["Ctrl+Y / /copy", "复制最近一次助手回复到剪贴板"],
    ["Ctrl+T / /mouse", "开关鼠标捕获（关闭后可直接拖选复制文本）"],
    ["Shift+Enter / Ctrl+J", "多行输入换行（或行尾输入 \\ 回车）"],
    ["/", "打开斜杠命令联想（/model /sandbox /thinking 等）"],
    ["Ctrl+C", "中断当前生成 / 清空输入"],
    ["Ctrl+D / /exit", "退出 Dimo Code"]
  ];

  const card = [];
  const tStr = " 快捷键与操作说明 ";
  card.push(`${padLeft}${c.cyan("╭─")}${c.bold(c.cyan(tStr))}${c.cyan(`${"─".repeat(Math.max(2, boxW - 2 - visibleWidth(tStr) - 1))}╮`)}`);
  for (const [k, desc] of items) {
    const line = `  ${c.bold(c.cyan(padEndVisual(k, 22)))} ${desc}`;
    card.push(`${padLeft}${c.cyan("│")} ${padEndVisual(truncateVisual(line, innerW), innerW)} ${c.cyan("│")}`);
  }
  card.push(`${padLeft}${c.cyan(`╰${"─".repeat(boxW - 2)}╯`)}`);

  const topPad = Math.max(1, Math.floor((h - card.length - 1) / 2));
  const rows = [];
  for (let i = 0; i < topPad; i++) rows.push("");
  rows.push(...card);
  while (rows.length < h - 1) rows.push("");
  rows.push(`  ${c.dim("按 Esc 或任意键关闭")}`);
  return { rows: rows.slice(0, h) };
}
