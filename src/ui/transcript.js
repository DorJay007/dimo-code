import { c, formatDuration, formatTokens, termWidth } from "./ansi.js";
import { dimoMark } from "./brand/mark.js";
import { renderMarkdownForTerminal } from "./markdown.js";
import { padEndVisual, truncateVisual, visibleWidth, wrapStyledLine } from "./width.js";

const ERROR_SIGNAL_RE = /(?:error:|err:|failed|failure|not permitted|permission denied|no such file|not found|cannot |panic|exception|timed out|sandbox.*blocked|exit code: [1-9])/i;
const ERROR_BOILERPLATE_RE = /^(?:exit code:\s*\d+|command line invocation:|user defaults from command line:)$/i;

export function formatDiffCountText(added = 0, removed = 0) {
  const parts = [];
  if (added > 0) parts.push(`+${added}`);
  if (removed > 0) parts.push(`-${removed}`);
  return parts.join(" ");
}

export function formatDiffCountStyled(added = 0, removed = 0) {
  const parts = [];
  if (added > 0) parts.push(c.green(`+${added}`));
  if (removed > 0) parts.push(c.red(`-${removed}`));
  return parts.join(" ");
}

export function computeDiffCounts(diffText) {
  if (!diffText) return { added: 0, removed: 0 };
  let added = 0;
  let removed = 0;
  for (const line of String(diffText).split("\n")) {
    if (line.startsWith("+") && !line.startsWith("+++")) added += 1;
    else if (line.startsWith("-") && !line.startsWith("---")) removed += 1;
  }
  return { added, removed };
}

export function summarizeToolResult(name, content, { isError = false, denied = false, diffStats = null } = {}) {
  const text = String(content || "").trim();
  if (denied) return { metric: "已拒绝", detailLines: [] };

  if (isError) {
    const rawLines = text.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
    const exitMatch = rawLines[0]?.match(/^Exit code:\s*(\d+)/i);
    const metric = exitMatch ? `exit ${exitMatch[1]}` : "失败";
    const bodyLines = rawLines.filter((l) => !/^Exit code:\s*\d+$/i.test(l));
    const signalLines = bodyLines.filter((l) => ERROR_SIGNAL_RE.test(l) && !ERROR_BOILERPLATE_RE.test(l));
    const nonBoiler = bodyLines.filter((l) => !ERROR_BOILERPLATE_RE.test(l));
    const picked = (signalLines.length ? signalLines : nonBoiler.length ? nonBoiler : rawLines).slice(0, 2);
    return { metric, detailLines: picked };
  }

  if (name === "ls") {
    const m = text.match(/\((\d+) entries\)/);
    if (m) return { metric: `${m[1]} 项`, detailLines: [] };
    if (text.includes("(empty directory)")) return { metric: "空目录", detailLines: [] };
  } else if (name === "read") {
    const lines = text.split("\n");
    const hashLines = lines.filter((l) => /^\s*\d+#[0-9a-z]{2}\|/i.test(l)).length;
    const count = hashLines || lines.length;
    if (count > 0) return { metric: `${count} 行`, detailLines: [] };
  } else if (name === "grep") {
    if (/^No matches found/i.test(text)) return { metric: "0 匹配", detailLines: [] };
    const count = text.split("\n").filter((l) => l && !l.startsWith("... (capped")).length;
    return { metric: `${count} 处匹配`, detailLines: [] };
  } else if (name === "find") {
    if (/^No files matched/i.test(text)) return { metric: "0 文件", detailLines: [] };
    const count = text.split("\n").filter((l) => l && !l.startsWith("... (capped")).length;
    return { metric: `${count} 文件`, detailLines: [] };
  } else if (name === "codebase_search") {
    const hits = text.split("\n").filter((l) => /^\d+\.\s+/.test(l)).length;
    if (hits > 0) return { metric: `${hits} 命中`, detailLines: [] };
  } else if (name === "bash") {
    const bg = text.match(/^Started background process (bg_\w+)/);
    if (bg) return { metric: `后台 ${bg[1]}`, detailLines: [] };
    const outLines = text.split("\n").slice(2).filter((l) => l.trim()).length;
    if (outLines > 0) return { metric: `${outLines} 行输出`, detailLines: [] };
  } else if (name === "process_manage") {
    const pm = text.match(/^(bg_\w+)\s+\((running|exit=\d+)\)/);
    if (pm) return { metric: `${pm[1]} · ${pm[2]}`, detailLines: [] };
  } else if (name === "edit") {
    const stat = diffStats ? formatDiffCountText(diffStats.added, diffStats.removed) : "";
    return { metric: stat || "已修改", detailLines: [] };
  } else if (name === "write") {
    const stat = diffStats ? formatDiffCountText(diffStats.added, diffStats.removed) : "";
    return { metric: stat || "已写入", detailLines: [] };
  } else if (name === "delete_file") {
    const stat = diffStats ? formatDiffCountText(diffStats.added, diffStats.removed) : "";
    return { metric: stat || "已删除", detailLines: [] };
  } else if (name === "remember") {
    return { metric: "已记忆", detailLines: [] };
  }
  return { metric: "", detailLines: [] };
}

export function formatToolRow({
  name,
  preview = "",
  mutating = false,
  isError = false,
  denied = false,
  elapsedMs = 0,
  metric = "",
  width = null
}) {
  const w = width || termWidth(104);
  const icon = denied ? c.yellow("⊘") : isError ? c.red("✗") : c.green("✓");
  const nameCol = Math.max(12, Math.min(16, visibleWidth(name)));
  const nameText = truncateVisual(name, nameCol);
  const nameStyled = denied
    ? c.yellow(nameText)
    : isError
      ? c.red(nameText)
      : mutating
        ? c.yellow(nameText)
        : c.cyan(nameText);

  const rightPlain = [metric, formatDuration(elapsedMs)].filter(Boolean).join(" · ");
  const rightStyled = denied ? c.yellow(rightPlain) : isError ? c.red(rightPlain) : c.gray(rightPlain);

  const leftPrefix = `  ${icon} ${padEndVisual(nameStyled, nameCol)} `;
  const prefixW = visibleWidth(leftPrefix);
  const rightW = visibleWidth(rightPlain);
  const previewBudget = Math.max(10, w - prefixW - rightW - 2);
  const cleanPreview = String(preview || "").replace(/\s+/g, " ").trim();
  const clippedPreview = truncateVisual(cleanPreview, previewBudget);
  const usedW = prefixW + visibleWidth(clippedPreview);
  const gap = Math.max(2, w - usedW - rightW);

  return `${leftPrefix}${clippedPreview}${" ".repeat(gap)}${rightStyled}`;
}

/**
 * Produces a concise Grok-style single-line summary for a batch/turn of tool calls:
 * e.g. "已探索 6 个文件 · 3 次检索 · 执行 4 条命令 · 修改 1 个文件"
 */
export function formatToolGroupSummary(items = []) {
  const readTargets = new Set();
  let readCalls = 0;
  let searches = 0;
  let commands = 0;
  let edits = 0;
  let others = 0;
  let failed = 0;
  let totalAdded = 0;
  let totalRemoved = 0;
  const runningItems = [];

  for (const item of items) {
    if (item.status === "running") runningItems.push(item);
    if (item.status === "error" || item.status === "denied") failed += 1;
    if (item.diffStats) {
      totalAdded += Number(item.diffStats.added) || 0;
      totalRemoved += Number(item.diffStats.removed) || 0;
    }

    const n = item.name;
    if (n === "read" || n === "ls") {
      readCalls += 1;
      const target = String(item.args?.path || item.preview || n);
      readTargets.add(target);
    } else if (n === "grep" || n === "find" || n === "codebase_search" || n === "web_search" || n === "web_fetch") {
      searches += 1;
    } else if (n === "bash" || n === "process_manage") {
      commands += 1;
    } else if (n === "edit" || n === "write" || n === "delete_file") {
      edits += 1;
    } else {
      others += 1;
    }
  }

  const parts = [];
  if (readCalls > 0) {
    const fileCount = Math.max(1, readTargets.size);
    parts.push(`${fileCount} 个文件`);
  }
  if (searches > 0) parts.push(`${searches} 次检索`);
  if (commands > 0) parts.push(`执行 ${commands} 条命令`);
  if (edits > 0) parts.push(`修改 ${edits} 处文件`);
  if (others > 0) parts.push(`${others} 项其他工具`);

  const isRunning = runningItems.length > 0;
  const verb = isRunning ? "正在探索" : "已探索";
  let headline = parts.length ? `${verb} ${parts.join(" · ")}` : `${verb} ${items.length} 次工具调用`;

  if (isRunning && runningItems.length === 1) {
    const cur = runningItems[0];
    const curShort = truncateVisual(`${cur.name} ${cur.preview || ""}`.trim(), 36);
    headline += ` · ${curShort}`;
  } else if (isRunning && runningItems.length > 1) {
    headline += ` · 并行 ${runningItems.length} 项`;
  }

  return { headline, isRunning, failed, total: items.length, totalAdded, totalRemoved };
}

export function formatTimeShort(date = new Date()) {
  const d = date instanceof Date ? date : new Date(date);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

function renderFocusFrame(innerText, width, focused, { active = false } = {}) {
  const usable = Math.max(16, width - 4);
  const clipped = padEndVisual(truncateVisual(innerText, usable - 2), usable - 2);
  if (focused) {
    return ` ${c.cyan("[")} ${c.bgFocus(clipped)} ${c.cyan("]")}`;
  }
  if (active) {
    return ` ${c.gray("[")} ${clipped} ${c.gray("]")}`;
  }
  return `   ${clipped}  `;
}

/**
 * Compiles structured transcript blocks into exact visual viewport rows.
 * Each returned row carries optional click/focus target metadata so keyboard
 * navigation (Tab / ↑ / ↓ / Enter) and mouse clicks map 1:1 with zero drift.
 */
// Keep only the latest layout per live message; streaming mutates block.markdown in place.
const assistantLayouts = new WeakMap();

function assistantLines(block, width) {
  const markdown = block.markdown || "";
  const cached = assistantLayouts.get(block);
  if (cached?.width === width && cached.markdown === markdown) return cached.lines;
  const rendered = renderMarkdownForTerminal(markdown, { maxWidth: width });
  const lines = [];
  if (rendered) {
    for (const raw of rendered.split("\n")) {
      if (!raw) lines.push("");
      else for (const part of wrapStyledLine(raw, width)) lines.push(`  ${part}`);
    }
  }
  assistantLayouts.set(block, { width, markdown, lines });
  return lines;
}

export function buildViewportLines(blocks, { width = 100, focusId = null, spinnerGlyph = "⠋" } = {}) {
  const w = Math.max(44, Number(width) || 100);
  const rows = [];
  const focusOrder = [];
  const seenFocus = new Set();

  const pushRow = (text, meta = {}) => {
    rows.push({ text, ...meta });
    if (meta.focusId && !seenFocus.has(meta.focusId)) {
      seenFocus.add(meta.focusId);
      focusOrder.push(meta.focusId);
    }
  };

  for (let bi = 0; bi < blocks.length; bi++) {
    const block = blocks[bi];

    if (block.kind === "welcome") {
      pushRow("");
      const title = `${c.bold("Dimo Code")}  ${c.dim(block.subtitle || "")}`;
      const meta = c.dim(block.meta || "");
      const [top, middle, bottom] = dimoMark();
      const inline = visibleWidth(meta) + 12 <= w;
      pushRow(`  ${top}`);
      pushRow(truncateVisual(`  ${middle}   ${title}`, w));
      pushRow(`  ${bottom}${inline ? `   ${meta}` : ""}`);
      if (!inline) for (const line of wrapStyledLine(meta, w - 2)) pushRow(`  ${line}`);
      pushRow("");
      continue;
    }

    if (block.kind === "user") {
      if (rows.length > 0 && rows[rows.length - 1].text !== "") pushRow("");
      const timeStr = block.time || "";
      const timeW = visibleWidth(timeStr);
      const innerW = Math.max(20, w - 4);
      const firstLineBudget = Math.max(16, innerW - 2 - timeW - 2);
      const rawLines = String(block.text || "").split("\n");
      let isFirstVisual = true;
      for (const rl of rawLines) {
        const wrapped = wrapStyledLine(rl, isFirstVisual ? firstLineBudget : innerW - 2);
        for (const seg of wrapped) {
          if (isFirstVisual) {
            const left = `${c.cyan("❯")} ${c.brightWhite(seg)}`;
            const gap = Math.max(2, innerW - visibleWidth(left) - timeW);
            const full = ` ${left}${" ".repeat(gap)}${c.gray(timeStr)} `;
            pushRow(` ${c.bgCard(padEndVisual(full, innerW + 2))}`);
            isFirstVisual = false;
          } else {
            const full = `   ${c.brightWhite(seg)} `;
            pushRow(` ${c.bgCard(padEndVisual(full, innerW + 2))}`);
          }
        }
      }
      if (Array.isArray(block.attachments) && block.attachments.length > 0) {
        const chips = block.attachments
          .map((a) => {
            const icon = a.kind === "image" ? "🖼" : a.kind === "pdf" ? "📑" : "📄";
            return `${icon} ${a.name}`;
          })
          .join("  ·  ");
        const attLine = `   ${c.cyan("📎")} ${c.dim(truncateVisual(chips, Math.max(16, innerW - 6)))} `;
        pushRow(` ${c.bgCard(padEndVisual(attLine, innerW + 2))}`);
      }
      pushRow("");
      continue;
    }

    if (block.kind === "thinking") {
      const fId = `thinking:${block.id}`;
      const isFocused = focusId === fId;
      const chev = block.expanded ? "▾" : "▸";
      const chars = (block.text || "").length;
      const dur = block.durationMs ? ` · ${formatDuration(block.durationMs)}` : "";
      const status = block.streaming ? c.cyan(`${spinnerGlyph} 思考中… (${chars} 字)`) : `${c.dim(`${chev} 思考过程${dur} · ${chars} 字`)}`;
      const hint = isFocused ? c.dim(block.expanded ? "  Enter收起 · Ctrl+E全屏" : "  Enter展开") : "";
      const rowText = renderFocusFrame(`${status}${hint}`, w, isFocused);
      pushRow(rowText, { focusId: fId, targetType: "thinking", blockId: block.id });

      if (block.expanded && block.text) {
        const previewLines = [];
        for (const raw of String(block.text).split("\n")) {
          for (const wrapped of wrapStyledLine(raw, Math.max(20, w - 10))) {
            previewLines.push(wrapped);
          }
        }
        const maxInline = 10;
        for (const l of previewLines.slice(0, maxInline)) {
          pushRow(`     ${c.gray("┃")} ${c.dim(l)}`, { targetType: "thinking_body", blockId: block.id });
        }
        if (previewLines.length > maxInline) {
          pushRow(
            `     ${c.gray("┃")} ${c.cyan(`… 还有 ${previewLines.length - maxInline} 行，按 Ctrl+E 全屏查看完整思考过程`)}`,
            { targetType: "thinking_body", blockId: block.id }
          );
        }
      }
      continue;
    }

    if (block.kind === "tool_group") {
      const fId = `group:${block.id}`;
      const isFocused = focusId === fId;
      const sum = formatToolGroupSummary(block.items);
      const elapsed = block.finishedAt
        ? block.finishedAt - block.startedAt
        : Date.now() - block.startedAt;
      const chev = sum.isRunning ? c.cyan(spinnerGlyph) : block.expanded ? c.cyan("▾") : c.gray("▸");
      const titleStyled = c.bold(sum.headline);
      const diffBadge = sum.totalAdded > 0 || sum.totalRemoved > 0
        ? ` (${formatDiffCountStyled(sum.totalAdded, sum.totalRemoved)})`
        : "";
      const failBadge = sum.failed > 0 ? ` ${c.red(`(${sum.failed} 失败)`)}` : "";
      const rightHint = isFocused
        ? c.cyan(block.expanded ? "Enter收起" : "Enter展开")
        : c.gray(elapsed > 0 ? formatDuration(elapsed) : "");

      const usable = Math.max(20, w - 6);
      const leftPart = `${chev} ${titleStyled}${diffBadge}${failBadge}`;
      const rightW = visibleWidth(rightHint);
      const leftBudget = Math.max(12, usable - rightW - 2);
      const leftClipped = visibleWidth(leftPart) > leftBudget ? truncateVisual(leftPart, leftBudget) : leftPart;
      const gap = Math.max(2, usable - visibleWidth(leftClipped) - rightW);
      const inner = `${leftClipped}${" ".repeat(gap)}${rightHint}`;

      pushRow(renderFocusFrame(inner, w, isFocused, { active: sum.isRunning || block.expanded }), {
        focusId: fId,
        targetType: "tool_group",
        groupId: block.id
      });

      if (block.expanded) {
        const innerW = Math.max(30, w - 6);
        for (const item of block.items) {
          const itemFocusId = `tool:${block.id}:${item.id}`;
          const itemFocused = focusId === itemFocusId;
          const icon =
            item.status === "running"
              ? c.cyan(spinnerGlyph)
              : item.status === "denied"
                ? c.yellow("⊘")
                : item.status === "error"
                  ? c.red("✗")
                  : c.green("✓");
          const nameCol = 13;
          const nameTxt = padEndVisual(truncateVisual(item.name, nameCol), nameCol);
          const nameStyled =
            item.status === "error"
              ? c.red(nameTxt)
              : item.status === "denied"
                ? c.yellow(nameTxt)
                : item.mutating
                  ? c.yellow(nameTxt)
                  : c.cyan(nameTxt);
          const rightText =
            item.status === "running"
              ? c.cyan("运行中…")
              : itemFocused
                ? c.cyan(`${[item.metric, formatDuration(item.elapsedMs)].filter(Boolean).join(" · ")} · Enter详情`)
                : c.gray([item.metric, formatDuration(item.elapsedMs)].filter(Boolean).join(" · "));
          const rightW2 = visibleWidth(rightText);
          const pre = `${icon} ${nameStyled} `;
          const preW = visibleWidth(pre);
          const pvBudget = Math.max(8, innerW - preW - rightW2 - 4);
          const pv = truncateVisual(String(item.preview || "").replace(/\s+/g, " ").trim(), pvBudget);
          const gap2 = Math.max(2, innerW - preW - visibleWidth(pv) - rightW2 - 2);
          const rowInner = `${pre}${pv}${" ".repeat(gap2)}${rightText}`;

          const lineStr = itemFocused
            ? `   ${c.cyan("▸")} ${c.bgFocus(padEndVisual(rowInner, innerW))}`
            : `     ${padEndVisual(rowInner, innerW)}`;

          pushRow(lineStr, {
            focusId: itemFocusId,
            targetType: "tool_item",
            groupId: block.id,
            toolId: item.id
          });

          if (item.status === "error" && item.detailLines?.length) {
            const errLine = truncateVisual(item.detailLines[0], Math.max(20, w - 12));
            pushRow(`       ${c.red(`└ ${errLine}`)}`, {
              targetType: "tool_item",
              groupId: block.id,
              toolId: item.id
            });
          }
        }
      }
      continue;
    }

    if (block.kind === "file_diff") {
      const fId = `diff:${block.id}`;
      const isFocused = focusId === fId;
      const actionIcon =
        block.action === "created" ? c.green("✚ 新建") : block.action === "deleted" ? c.red("✖ 删除") : c.yellow("✎ 修改");
      const countsStyled = formatDiffCountStyled(block.added, block.removed) || c.dim("无变更");
      const hint = isFocused ? c.cyan("Enter完整差异") : c.dim("单击/Enter看完整差异");
      const usable = Math.max(24, w - 6);
      const rightPart = `${countsStyled}  ${c.gray("·")} ${hint}`;
      const rightW = visibleWidth(rightPart);
      const leftPart = `${actionIcon} ${c.bold(block.path || "")}`;
      const leftBudget = Math.max(12, usable - rightW - 2);
      const leftClipped = visibleWidth(leftPart) > leftBudget ? truncateVisual(leftPart, leftBudget) : leftPart;
      const gap = Math.max(2, usable - visibleWidth(leftClipped) - rightW);

      pushRow(renderFocusFrame(`${leftClipped}${" ".repeat(gap)}${rightPart}`, w, isFocused, { active: true }), {
        focusId: fId,
        targetType: "file_diff",
        diffId: block.id
      });

      // Render compact colorized inline diff preview right underneath so user sees code changes immediately!
      const rawDiffLines = String(block.diff || "")
        .split("\n")
        .filter((l) => l && !l.startsWith("--- ") && !l.startsWith("+++ "));
      if (rawDiffLines.length > 0 && !block.collapsed) {
        const boxInner = Math.max(24, w - 10);
        const maxPreview = 10;
        const shown = rawDiffLines.slice(0, maxPreview);
        pushRow(`    ${c.gray(`┌${"─".repeat(boxInner + 2)}┐`)}`, { targetType: "file_diff", diffId: block.id });
        for (const dl of shown) {
          const clipped = truncateVisual(dl, boxInner);
          let styled = c.dim(clipped);
          if (dl.startsWith("@@")) styled = c.cyan(clipped);
          else if (dl.startsWith("+")) styled = c.green(clipped);
          else if (dl.startsWith("-")) styled = c.red(clipped);
          pushRow(`    ${c.gray("│")} ${padEndVisual(styled, boxInner)} ${c.gray("│")}`, {
            targetType: "file_diff",
            diffId: block.id
          });
        }
        if (rawDiffLines.length > maxPreview) {
          const more = `… 还有 ${rawDiffLines.length - maxPreview} 行（新增 ${block.added} 行 / 删除 ${block.removed} 行），单击或按 Enter 查看完整 Diff`;
          pushRow(`    ${c.gray("│")} ${padEndVisual(c.dim(truncateVisual(more, boxInner)), boxInner)} ${c.gray("│")}`, {
            targetType: "file_diff",
            diffId: block.id
          });
        }
        pushRow(`    ${c.gray(`└${"─".repeat(boxInner + 2)}┘`)}`, { targetType: "file_diff", diffId: block.id });
      }
      continue;
    }

    if (block.kind === "assistant") {
      if (rows.length > 0 && rows[rows.length - 1].text !== "") pushRow("");
      const mdWidth = Math.max(36, w - 4);
      for (const line of assistantLines(block, mdWidth)) pushRow(line);
      if (block.footer) {
        pushRow("");
        pushRow(`  ${c.gray(truncateVisual(block.footer, w - 4))}`);
      }
      continue;
    }

    if (block.kind === "system") {
      const colorFn =
        block.tone === "error"
          ? c.red
          : block.tone === "warn"
            ? c.yellow
            : block.tone === "success"
              ? c.green
              : c.dim;
      const maxW = Math.max(28, w - 4);
      for (const rawLine of String(block.text || "").split("\n")) {
        for (const wrapped of wrapStyledLine(colorFn(rawLine), maxW)) {
          pushRow(`  ${wrapped}`);
        }
      }
      continue;
    }
  }

  return { rows, focusOrder };
}
