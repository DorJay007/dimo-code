import { c, termWidth } from "./ansi.js";
import { padEndVisual, stripAnsi, truncateVisual, visibleWidth } from "./width.js";

function formatInline(line) {
  // Protect inline code spans first so **bold** or links inside backticks are not altered
  const codeSpans = [];
  const masked = String(line ?? "").replace(/`([^`]+)`/g, (_, code) => {
    const idx = codeSpans.length;
    codeSpans.push(c.cyan(code));
    return `\u0000CODE${idx}\u0000`;
  });

  const formatted = masked
    .replace(/\*\*([^*]+)\*\*/g, (_, b) => c.bold(b))
    .replace(/\[([^\]]+)\]\((https?:\/\/[^)]+)\)/g, (_, label, url) => `${c.underline(label)} ${c.dim(`(${url})`)}`);

  return formatted.replace(/\u0000CODE(\d+)\u0000/g, (_, idx) => codeSpans[Number(idx)] ?? "");
}

function isTableRow(line) {
  const t = String(line || "").trim();
  return t.startsWith("|") && t.endsWith("|") && t.length >= 3;
}

function isTableSeparator(line) {
  const t = String(line || "").trim();
  return /^\|[\s:|-]+\|$/.test(t) && t.includes("-");
}

function splitTableCells(line) {
  const t = String(line || "").trim();
  return t.slice(1, -1).split("|").map((cell) => cell.trim());
}

function parseTableAlignments(sepRow) {
  return splitTableCells(sepRow).map((cell) => {
    const left = cell.startsWith(":");
    const right = cell.endsWith(":");
    if (left && right) return "center";
    if (right) return "right";
    return "left";
  });
}

function padCellVisual(str, targetWidth, align = "left") {
  const w = visibleWidth(str);
  if (w >= targetWidth) return String(str);
  const gap = targetWidth - w;
  if (align === "right") return " ".repeat(gap) + String(str);
  if (align === "center") {
    const left = Math.floor(gap / 2);
    return " ".repeat(left) + String(str) + " ".repeat(gap - left);
  }
  return padEndVisual(str, targetWidth);
}

function renderTableBlock(rawRows, maxWidth) {
  const parsed = [];
  let hasHeaderSep = false;
  let alignments = [];
  for (let i = 0; i < rawRows.length; i++) {
    if (i === 1 && isTableSeparator(rawRows[i])) {
      hasHeaderSep = true;
      alignments = parseTableAlignments(rawRows[i]);
      continue;
    }
    if (isTableSeparator(rawRows[i])) continue;
    parsed.push(splitTableCells(rawRows[i]));
  }
  if (!parsed.length) return rawRows;

  const colCount = Math.max(...parsed.map((r) => r.length));
  const widths = new Array(colCount).fill(3);
  for (const row of parsed) {
    for (let j = 0; j < colCount; j++) {
      const cell = row[j] || "";
      widths[j] = Math.max(widths[j], visibleWidth(formatInline(cell)));
    }
  }

  // Proportionally cap columns if wider than terminal, guaranteeing total width fits
  const chrome = colCount * 3 + 1;
  const avail = Math.max(colCount * 4, maxWidth - chrome);
  let sumW = widths.reduce((a, b) => a + b, 0);
  if (sumW > avail) {
    const scale = avail / sumW;
    for (let j = 0; j < colCount; j++) {
      widths[j] = Math.max(4, Math.floor(widths[j] * scale));
    }
    sumW = widths.reduce((a, b) => a + b, 0);
    while (sumW > avail) {
      let maxIdx = 0;
      for (let j = 1; j < colCount; j++) {
        if (widths[j] > widths[maxIdx]) maxIdx = j;
      }
      if (widths[maxIdx] <= 4) break;
      widths[maxIdx] -= 1;
      sumW -= 1;
    }
  }

  const hBorder = (left, mid, right) =>
    c.gray(`${left}${widths.map((w) => "─".repeat(w + 2)).join(mid)}${right}`);

  const out = [hBorder("┌", "┬", "┐")];
  for (let r = 0; r < parsed.length; r++) {
    const cells = [];
    for (let j = 0; j < colCount; j++) {
      const raw = parsed[r][j] || "";
      const align = alignments[j] || "left";
      let content;
      if (r === 0 && hasHeaderSep) {
        const plain = stripAnsi(formatInline(raw));
        content = c.bold(c.cyan(truncateVisual(plain, widths[j])));
      } else {
        const styled = formatInline(raw);
        content = visibleWidth(styled) > widths[j] ? truncateVisual(stripAnsi(styled), widths[j]) : styled;
      }
      cells.push(` ${padCellVisual(content, widths[j], align)} `);
    }
    out.push(`${c.gray("│")}${cells.join(c.gray("│"))}${c.gray("│")}`);
    if (r === 0 && hasHeaderSep && parsed.length > 1) {
      out.push(hBorder("├", "┼", "┤"));
    }
  }
  out.push(hBorder("└", "┴", "┘"));
  return out;
}

/**
 * Line-buffered streaming Markdown renderer for interactive terminal output.
 * Buffers incomplete lines and consecutive Markdown table rows so headings,
 * code blocks, tables, lists, and rules render cleanly as chunks arrive.
 */
export class StreamingMarkdownWriter {
  constructor(writeFn = (s) => process.stdout.write(s), { maxWidth = null } = {}) {
    this.writeFn = writeFn;
    this.maxWidth = maxWidth;
    this.lineBuf = "";
    this.inCode = false;
    this.codeLang = "";
    this.tableBuf = [];
    this.hasOutput = false;
    this.lastWasBlank = false;
  }

  _width() {
    return this.maxWidth || termWidth(96);
  }

  hasPending() {
    return this.lineBuf.length > 0 || this.tableBuf.length > 0 || this.inCode;
  }

  _emitLine(rendered, { isBlank = false } = {}) {
    if (isBlank && this.lastWasBlank) return;
    this.lastWasBlank = isBlank;
    this.hasOutput = true;
    this.writeFn(`${rendered}\n`);
  }

  _flushTable() {
    if (!this.tableBuf.length) return;
    const rows = this.tableBuf;
    this.tableBuf = [];
    const lines = renderTableBlock(rows, this._width());
    for (const l of lines) this._emitLine(l);
  }

  _processCompleteLine(raw) {
    const w = this._width();
    const trimmed = raw.trimStart();

    if (trimmed.startsWith("```")) {
      this._flushTable();
      if (!this.inCode) {
        this.inCode = true;
        this.codeLang = raw.trim().slice(3).trim() || "code";
        const bar = "─".repeat(Math.max(4, Math.min(72, w - 6) - visibleWidth(this.codeLang)));
        this._emitLine(c.gray(`┌─ ${c.cyan(this.codeLang)} ${bar}`));
      } else {
        this.inCode = false;
        this.codeLang = "";
        this._emitLine(c.gray(`└${"─".repeat(Math.min(76, w - 2))}`));
      }
      return;
    }

    if (this.inCode) {
      const isPlainDiagram = this.codeLang === "text" || this.codeLang === "txt" || this.codeLang === "plain";
      this._emitLine(`${c.gray("│")} ${isPlainDiagram ? raw : c.cyan(raw)}`);
      return;
    }

    if (isTableRow(raw)) {
      this.tableBuf.push(raw);
      return;
    }
    this._flushTable();

    if (raw.trim() === "") {
      if (this.hasOutput) this._emitLine("", { isBlank: true });
      return;
    }

    if (/^\s*([-*_])\1{2,}\s*$/.test(raw)) {
      this._emitLine(c.gray("─".repeat(Math.min(78, w - 2))));
      return;
    }

    const h1 = raw.match(/^#\s+(.+)$/);
    if (h1) {
      const title = h1[1].trim();
      this._emitLine(c.bold(c.cyan(title)));
      this._emitLine(c.cyan("━".repeat(Math.min(visibleWidth(title) + 2, w - 2))));
      return;
    }

    const h2 = raw.match(/^##\s+(.+)$/);
    if (h2) {
      this._emitLine(`${c.cyan("▌")} ${c.bold(h2[1].trim())}`);
      return;
    }

    const h3 = raw.match(/^#{3,6}\s+(.+)$/);
    if (h3) {
      this._emitLine(c.bold(c.cyan(h3[1].trim())));
      return;
    }

    const bq = raw.match(/^\s*>\s?(.*)$/);
    if (bq) {
      this._emitLine(`${c.gray("┃")} ${c.dim(formatInline(bq[1]))}`);
      return;
    }

    const bullet = raw.match(/^(\s*)[-*]\s+(.*)$/);
    if (bullet) {
      this._emitLine(`${bullet[1]}${c.cyan("•")} ${formatInline(bullet[2])}`);
      return;
    }

    const numList = raw.match(/^(\s*)(\d+\.)\s+(.*)$/);
    if (numList) {
      this._emitLine(`${numList[1]}${c.cyan(numList[2])} ${formatInline(numList[3])}`);
      return;
    }

    this._emitLine(formatInline(raw));
  }

  write(chunk) {
    this.lineBuf += String(chunk ?? "").replace(/\r\n/g, "\n");
    let nlIdx;
    while ((nlIdx = this.lineBuf.indexOf("\n")) !== -1) {
      const line = this.lineBuf.slice(0, nlIdx);
      this.lineBuf = this.lineBuf.slice(nlIdx + 1);
      this._processCompleteLine(line);
    }
  }

  flush() {
    if (this.lineBuf.length > 0) {
      const tail = this.lineBuf;
      this.lineBuf = "";
      this._processCompleteLine(tail);
    }
    this._flushTable();
    if (this.inCode) {
      this.inCode = false;
      this.codeLang = "";
      this._emitLine(c.gray(`└${"─".repeat(Math.min(76, this._width() - 2))}`));
    }
  }
}

export function renderMarkdownForTerminal(md, opts = {}) {
  let out = "";
  const writer = new StreamingMarkdownWriter((s) => { out += s; }, opts);
  writer.write(String(md || ""));
  writer.flush();
  return out.replace(/\n$/, "");
}
