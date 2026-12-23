import { spawnSync } from "node:child_process";
import { stripVTControlCharacters } from 'node:util';
import path from "node:path";
import os from "node:os";
import { AUTHOR_NAME, AUTHOR_URL, CLI_VERSION, THINKING_LEVELS, getConfigPath } from "../config/defaults.js";
import { isProviderExecutable, redactConfigForDisplay, saveConfig } from "../config/store.js";
import { fetchProviderModels } from "../providers/index.js";
import { SANDBOX_MODES } from "../sandbox/engine.js";
import { Session, listSessions, resolveSessionFile } from "../agent/session.js";
import { estimateCostUsd, readRecentUsageRecords, summarizeUsage } from "../telemetry/usage.js";
import {
  extractAttachmentsFromPaste,
  formatAttachmentChip,
  loadAttachmentFromPath,
  looksLikeAttachmentFilenameList,
  readClipboardAttachment
} from "../context/attachments.js";
import { c, formatDuration, formatTokens } from "./ansi.js";
import { FullScreenFrame, enterAltScreen, leaveAltScreen, parseRawKeys, setMouseTracking } from "./screen.js";
import { padEndVisual, truncateVisual, visibleWidth, wrapLineWithMap } from "./width.js";
import {
  buildViewportLines,
  computeDiffCounts,
  formatDiffCountText,
  formatTimeShort,
  formatToolRow,
  summarizeToolResult
} from "./transcript.js";
import {
  copyToClipboard,
  getToolCopyCommand,
  renderPickerModal,
  renderShortcutsModal,
  renderThinkingModal,
  renderToolDetailModal
} from "./modals.js";

export { summarizeToolResult, formatToolRow };

const SPINNER_FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

import { historyCommand } from '../agent/checkpoints.js';
const SLASH_COMMANDS = [
  ...['/checkpoints', '/undo', '/redo', '/rewind'].map(cmd => ({ cmd, desc: '文件快照 · 回退最近修改轮次使用 /rewind', takesArg: false })),
  { cmd: "/model", desc: "切换模型（支持 /model --fetch 拉取远程列表）", takesArg: false },
  { cmd: "/diff", desc: "查看所有代码修改差异与新增/删除行数 (Ctrl+G)", takesArg: false },
  { cmd: "/image", desc: "粘贴剪贴板截图，或附加指定路径图片 (/image <path>)", takesArg: false },
  { cmd: "/attach", desc: "附加本地图片、PDF 或文本/日志文件 (/attach <path>)", takesArg: true },
  { cmd: "/paste", desc: "从系统剪贴板粘贴图片、文件或文本 (Ctrl+V)", takesArg: false },
  { cmd: "/thinking", desc: "切换推理深度 (off/low/medium/high/xhigh)", takesArg: false },
  { cmd: "/sandbox", desc: "切换 OS 内核沙箱策略与外网权限", takesArg: false },
  { cmd: "/auto", desc: "开启全自动执行（免逐次确认）", takesArg: false },
  { cmd: "/confirm", desc: "切回写文件/命令逐次确认模式", takesArg: false },
  { cmd: "/enhance", desc: "用提示词增强器优化草稿并可选直接执行", takesArg: true },
  { cmd: "/compact", desc: "立即压缩会话历史释放上下文", takesArg: false },
  { cmd: "/sessions", desc: "交互式浏览并切换历史会话", takesArg: false },
  { cmd: "/fork", desc: "从当前进度分支出新会话", takesArg: false },
  { cmd: "/new", desc: "开启全新会话", takesArg: false },
  { cmd: "/clear", desc: "清空上下文与快照（/clear yes 确认）", takesArg: true },
  { cmd: "/copy", desc: "复制最近一次助手回复到剪贴板 (Ctrl+Y)", takesArg: false },
  { cmd: "/mouse", desc: "开关鼠标捕获 (Ctrl+T，关闭可直接拖选文本)", takesArg: false },
  { cmd: "/index", desc: "查看或重建本地离线代码库索引 (rebuild)", takesArg: false },
  { cmd: "/mcp", desc: "查看 MCP 服务器连接与工具数", takesArg: false },
  { cmd: "/rules", desc: "查看已加载的工作区 Rules", takesArg: false },
  { cmd: "/skills", desc: "查看可用 Skills 列表", takesArg: false },
  { cmd: "/skill", desc: "按名称调用指定 Skill", takesArg: true },
  { cmd: "/tasks", desc: "查看当前任务清单", takesArg: false },
  { cmd: "/usage", desc: "查看与 VS Code 共享的用量与缓存统计", takesArg: false },
  { cmd: "/config", desc: "查看当前配置摘要与路径", takesArg: false },
  { cmd: "/help", desc: "显示全部斜杠指令与快捷键", takesArg: false },
  { cmd: "/exit", desc: "退出 Dimo Code", takesArg: false }
];

function shortenCwd(cwd) {
  const home = os.homedir();
  if (cwd === home) return "~";
  if (cwd.startsWith(home + path.sep)) return `~/${path.relative(home, cwd)}`;
  return cwd;
}

class FullScreenTuiApp {
  constructor(runtime, { indexStats, initialPrompt = "", initialAttachments = [], input = process.stdin, output = process.stdout } = {}) {
    this.runtime = runtime;
    this.indexStats = indexStats;
    this.initialPrompt = initialPrompt;
    this.initialAttachments = Array.isArray(initialAttachments) ? initialAttachments : [];
    this.input = input;
    this.output = output;
    this.frame = new FullScreenFrame(output);

    this.blocks = [];
    this.nextBlockId = 1;
    this.parseState = { inPaste: false, pasteBuf: "" };

    // Composer state
    this.chars = [];
    this.cursor = 0;
    this.pendingAttachments = [];
    this.inputHistory = [];
    this.historyIdx = 0;
    this.draftSaved = "";
    this.acIdx = 0;

    // Focus & viewport scroll state
    this.focusArea = "composer"; // "composer" | "transcript"
    this.focusId = null;
    this._revealFocusOnRender = false;
    this.scrollTop = 0;
    this.autoFollow = true;
    this.lastViewport = { rows: [], focusOrder: [], startRow: 1, vpHeight: 15, maxScroll: 0 };
    this.jumpBottomBounds = null;

    // Active agent turn state
    this.running = false;
    this.abortController = null;
    this.turnStartedAt = 0;
    this.phaseStartedAt = 0;
    this.statusLabel = "";
    this.spinnerIdx = 0;
    this.tickTimer = null;
    this.currentThinkingBlock = null;
    this.currentToolGroup = null;
    this.currentAssistantBlock = null;
    this.activeToolMap = new Map();
    this.sessionDiffs = [];

    // Modal state: null | { type: "tool_detail"|"thinking"|"picker"|"shortcuts", ... }
    this.modal = null;
    this.lastCloseBtnBounds = null;
    this.stopBtnBounds = null;

    // Mouse & toast state
    this.mouseEnabled = true;
    this.toastText = "";
    this.toastTimer = null;

    // Lifecycle
    this.closed = false;
    this._resolveExit = null;
    this._renderScheduled = false;
  }

  _size() {
    const w = Math.max(56, Number(this.output.columns || process.stdout.columns) || 100);
    const h = Math.max(16, Number(this.output.rows || process.stdout.rows) || 30);
    return { w, h };
  }

  _newId() {
    return String(this.nextBlockId++);
  }

  _getText() {
    return this.chars.join("");
  }

  _setText(str) {
    this.chars = Array.from(String(str || ""));
    this.cursor = this.chars.length;
  }

  _showToast(text, ms = 2400) {
    this.toastText = String(text || "");
    if (this.toastTimer) clearTimeout(this.toastTimer);
    if (this.toastText) {
      this.toastTimer = setTimeout(() => {
        this.toastText = "";
        this.toastTimer = null;
        this.scheduleRender();
      }, ms);
      this.toastTimer.unref();
    }
    this.scheduleRender();
  }

  _addSystem(text, tone = "info") {
    this.blocks.push({ id: this._newId(), kind: "system", text: String(text || ""), tone });
    this.autoFollow = true;
    this.scheduleRender();
  }

  _initWelcomeBlock() {
    const ready = isProviderExecutable(this.runtime.provider);
    this.blocks = [
      {
        id: this._newId(),
        kind: "welcome",
        subtitle: `v${CLI_VERSION}`,
        meta: ready
          ? "/model  切换模型     /sessions  历史会话"
          : "未配置 API Key — 运行 `dimo-code config init` 或设置 DIMO_CODE_API_KEY"
      }
    ];
    this.inputHistory = [];
    this.draftSaved = '';
    this.pendingAttachments = [];
    this.autoFollow = true;
    for (const msg of this.runtime.session.messages.slice(-100)) {
      if (typeof msg.content !== 'string' || !msg.content) continue;
      const text = stripVTControlCharacters(msg.content).replace(/[\x00-\x09\x0b-\x1f\x7f-\x9f]/g, '');
      if (msg.role === 'user') {
        this.blocks.push({ id: this._newId(), kind: 'user', text, attachments: [] });
        if (!text.trimStart().startsWith('/')) this.inputHistory.push(text);
      } else if (msg.role === 'assistant') {
        this.blocks.push({ id: this._newId(), kind: 'assistant', markdown: text, footer: '' });
      }
    }
    this.historyIdx = this.inputHistory.length;
  }

  _getAutocomplete() {
    if (this.focusArea !== "composer" || this.modal) return [];
    const text = this._getText();
    if (!text.startsWith("/") || text.includes("\n") || text.includes(" ")) return [];
    const prefix = text.toLowerCase();
    return SLASH_COMMANDS.filter((item) => item.cmd.toLowerCase().startsWith(prefix)).slice(0, 7);
  }

  _startTicker() {
    if (this.tickTimer) return;
    this.tickTimer = setInterval(() => {
      this.spinnerIdx = (this.spinnerIdx + 1) % SPINNER_FRAMES.length;
      this.render();
    }, 100);
    this.tickTimer.unref();
  }

  _stopTicker() {
    if (this.tickTimer) {
      clearInterval(this.tickTimer);
      this.tickTimer = null;
    }
  }

  scheduleRender() {
    if (this.closed || this._renderScheduled) return;
    this._renderScheduled = true;
    setImmediate(() => {
      this._renderScheduled = false;
      if (!this.closed) this.render();
    });
  }

  _ensureFocusVisible(vpRows, vpHeight) {
    if (!this.focusId) return;
    const idx = vpRows.findIndex((r) => r.focusId === this.focusId);
    if (idx === -1) return;
    if (idx < this.scrollTop) {
      this.scrollTop = idx;
      this.autoFollow = false;
    } else if (idx >= this.scrollTop + vpHeight) {
      this.scrollTop = Math.max(0, idx - vpHeight + 1);
    }
  }

  _buildTopHeader(w) {
    const cwdShort = shortenCwd(this.runtime.cwd).replace(/[\x00-\x1f\x7f]/g, "");
    const ctxEst = formatTokens(this.runtime.getEstimatedContextTokens());
    const u = this.runtime.session.usageTotals;
    const hit = w >= 100 && u.inputTokens > 0 ? `   缓存 ${Math.round((u.cachedTokens / u.inputTokens) * 100)}%` : "";
    const rightStyled = !this.mouseEnabled ? c.yellow("文本选择模式")
      : c.dim(`上下文 ${ctxEst}${hit}${w >= 84 ? "   Ctrl+X 快捷键" : ""}`);
    const rightW = visibleWidth(rightStyled);
    const brand = c.bold("❯") + c.cyan("●") + c.bold(" Dimo Code");
    if (w < rightW + visibleWidth(brand) + 4) return truncateVisual(` ${brand}`, w);
    const budget = w - rightW - visibleWidth(brand) - 7;
    const leftClipped = brand + (budget >= 10 ? "   " + c.dim(truncateVisual(cwdShort, budget)) : "");
    const gap = Math.max(2, w - 2 - visibleWidth(leftClipped) - rightW);
    return ` ${leftClipped}${" ".repeat(gap)}${rightStyled}`;
  }

  _buildStatusRow(w) {
    this.stopBtnBounds = null;
    if (this.running) {
      const glyph = SPINNER_FRAMES[this.spinnerIdx % SPINNER_FRAMES.length];
      const phaseSec = ((Date.now() - (this.phaseStartedAt || this.turnStartedAt)) / 1000).toFixed(1);
      const totalSec = Math.floor((Date.now() - this.turnStartedAt) / 1000);
      const ctxEst = formatTokens(this.runtime.getEstimatedContextTokens());
      const stopTag = "[Ctrl+C 停止]";
      const rightText = `${totalSec}s  ↓${ctxEst}  ${stopTag}`;
      const rightStyled = `${c.dim(`${totalSec}s  ↓${ctxEst}`)}  ${c.gray(stopTag)}`;
      const rightW = visibleWidth(rightText);
      const leftBudget = Math.max(16, w - rightW - 4);
      const leftTxt = `${c.cyan(glyph)} ${c.dim(truncateVisual(this.statusLabel || "等待模型响应…", leftBudget - 10))} ${c.gray(`${phaseSec}s`)}`;
      const gap = Math.max(2, w - 2 - visibleWidth(leftTxt) - rightW);
      this.stopBtnBounds = { colStart: w - visibleWidth(stopTag) - 2, colEnd: w - 1 };
      return ` ${leftTxt}${" ".repeat(gap)}${rightStyled}`;
    }
    if (this.toastText) {
      return `  ${c.green(truncateVisual(this.toastText, w - 4))}`;
    }
    return "";
  }

  _buildComposer(w) {
    const inner = Math.max(36, w - 6);
    const contentW = Math.max(16, inner - 2);
    const borderColor = c.gray;
    const accent = this.focusArea === "composer" && !this.modal ? c.cyan : c.gray;
    const text = this._getText();
    const logicalLines = text.split("\n");

    let rem = this.cursor;
    let curLogLine = 0;
    let curLogCol = 0;
    for (let i = 0; i < logicalLines.length; i++) {
      const len = Array.from(logicalLines[i]).length;
      if (rem <= len) {
        curLogLine = i;
        curLogCol = rem;
        break;
      }
      rem -= len + 1;
    }

    const lines = [];
    lines.push(` ${borderColor("╭")}${accent("───")}${borderColor("─".repeat(inner - 1) + "╮")}`);

    let attachmentRows = 0;
    if (this.pendingAttachments.length > 0) {
      const chips = this.pendingAttachments
        .map((att, idx) => c.cyan(`[${formatAttachmentChip(att, idx)}]`))
        .join(" ");
      const hint = c.dim("Backspace移最后");
      const hintW = visibleWidth(hint);
      const chipBudget = Math.max(12, inner - 3 - hintW - 2);
      const chipTxt = visibleWidth(chips) > chipBudget ? truncateVisual(chips, chipBudget) : chips;
      const gap = Math.max(2, inner - 3 - visibleWidth(chipTxt) - hintW);
      lines.push(` ${borderColor("│")} ${c.cyan("📎")} ${chipTxt}${" ".repeat(gap)}${hint} ${borderColor("│")}`);
      attachmentRows = 1;
    }

    let cursorRowOffset = 1 + attachmentRows;
    let cursorCol = 5; // " │ ❯ "

    if (text.length === 0) {
      const placeholder = this.running
        ? "正在处理…  Ctrl+O 查看工具"
        : this.pendingAttachments.length > 0
          ? "添加说明，或按 Enter 发送附件"
          : "描述任务，或输入 / 查看命令";
      const ph = `${c.cyan("❯")} ${c.dim(truncateVisual(placeholder, contentW))}`;
      lines.push(` ${borderColor("│")} ${padEndVisual(ph, inner)} ${borderColor("│")}`);
    } else {
      const visualRows = [];
      let activeVisualIdx = 0;
      for (let li = 0; li < logicalLines.length; li++) {
        const wrapped = wrapLineWithMap(logicalLines[li], contentW);
        for (let wi = 0; wi < wrapped.length; wi++) {
          const row = wrapped[wi];
          const vIdx = visualRows.length;
          visualRows.push({ li, wi, text: row.text });
          if (li === curLogLine) {
            const isLastWrap = wi === wrapped.length - 1;
            if (curLogCol >= row.start && (curLogCol < row.end || (isLastWrap && curLogCol <= row.end))) {
              activeVisualIdx = vIdx;
              const sub = Array.from(logicalLines[li]).slice(row.start, curLogCol).join("");
              cursorCol = 5 + visibleWidth(sub);
            }
          }
        }
      }
      const maxInputRows = 4;
      const winStart = Math.max(0, Math.min(activeVisualIdx - maxInputRows + 1, Math.max(0, visualRows.length - maxInputRows)));
      const shown = visualRows.slice(winStart, winStart + maxInputRows);
      for (let i = 0; i < shown.length; i++) {
        const vr = shown[i];
        const prefix = vr.li === 0 && vr.wi === 0 ? `${c.cyan("❯")} ` : "  ";
        lines.push(` ${borderColor("│")} ${padEndVisual(`${prefix}${vr.text}`, inner)} ${borderColor("│")}`);
        if (winStart + i === activeVisualIdx) {
          cursorRowOffset = 1 + attachmentRows + i;
        }
      }
    }

    // Bottom border with embedded right-aligned model + mode metadata (Grok style!)
    const perm = this.runtime.permissionGate.autoApprove ? c.yellow("⚡auto") : c.green("✋confirm");
    const sb = this.runtime.sandbox
      ? this.runtime.sandbox.mode === "danger-full-access"
        ? c.red("⚠ full")
        : c.cyan(`🛡 ${this.runtime.sandbox.mode}`)
      : "";
    const metaRight = ` ${c.dim(this.runtime.model || "-")}${c.gray(`(${this.runtime.thinking})`)} · ${perm}${sb ? ` · ${sb}` : ""} `;
    const metaW = visibleWidth(metaRight);
    const leftDash = Math.max(2, inner + 2 - metaW - 1);
    lines.push(` ${borderColor(`╰${"─".repeat(leftDash)}`)}${metaRight}${borderColor("─╯")}`);

    return { lines, cursorRowOffset, cursorCol };
  }

  _buildBottomLegend(w) {
    let parts;
    if (this.focusArea === "transcript") {
      parts = [
        `${c.bold("Enter")}${c.dim(":展开/详情")}`,
        `${c.bold("↑/↓")}${c.dim(":滚动/切换")}`,
        `${c.bold("PgUp/Dn")}${c.dim(":翻页")}`,
        `${c.bold("G")}${c.dim(":回到底部")}`,
        `${c.bold("Esc")}${c.dim(":返回输入")}`
      ];
    } else if (this.running) {
      parts = [
        `${c.bold("Ctrl+O")}${c.dim(":工具详情")}`,
        `${c.bold("Ctrl+E")}${c.dim(":思考")}`,
        `${c.bold("Tab")}${c.dim(":选中工具块")}`,
        `${c.bold("Ctrl+C")}${c.dim(":中断")}`,
        `${c.bold("PgUp/滚轮")}${c.dim(":滚动")}`
      ];
    } else {
      parts = [
        `${c.bold("Ctrl+V")}${c.dim(":贴图")}`,
        `${c.bold("Ctrl+G")}${c.dim(":代码差异")}`,
        `${c.bold("Ctrl+O")}${c.dim(":工具")}`,
        `${c.bold("Ctrl+E")}${c.dim(":思考")}`,
        `${c.bold("/")}${c.dim(":指令")}`,
        `${c.bold("Ctrl+X")}${c.dim(":快捷键")}`
      ];
    }
    return `  ${truncateVisual(parts.join(c.gray("  │  ")), w - 4)}`;
  }

  render() {
    if (this.closed) return;
    const { w, h } = this._size();
    this.lastCloseBtnBounds = null;

    // Active full-screen overlay modal takes priority
    if (this.modal) {
      if (this.modal.type === "tool_detail") {
        const group = this.blocks.find((b) => b.id === this.modal.groupId);
        const items = group?.items || [];
        const idx = Math.max(0, Math.min(this.modal.itemIndex, Math.max(0, items.length - 1)));
        const tool = items[idx] || this.modal.fallbackTool;
        const res = renderToolDetailModal({
          tool,
          index: idx,
          total: Math.max(1, items.length),
          scroll: this.modal.scroll,
          wrap: this.modal.wrap,
          searchQuery: this.modal.searchQuery,
          searchActive: this.modal.searchActive,
          toast: this.toastText,
          width: w,
          height: h
        });
        this.modal.maxScroll = res.maxScroll;
        this.modal.matchRows = res.matchRows;
        this.lastCloseBtnBounds = res.closeBtnBounds;
        this.frame.paint(res.rows, null);
        return;
      }

      if (this.modal.type === "diff_viewer") {
        const items = this.modal.items || [];
        const idx = Math.max(0, Math.min(this.modal.itemIndex, Math.max(0, items.length - 1)));
        const d = items[idx];
        const toolObj = {
          name: d.action === "created" ? "write" : d.action === "deleted" ? "delete_file" : "edit",
          args: { path: d.path },
          preview: d.path,
          status: "ok",
          diff: d.diff || "(无文本差异)",
          content: d.summary || "",
          diffStats: { path: d.path, action: d.action, added: d.added, removed: d.removed },
          elapsedMs: d.elapsedMs || 0
        };
        const res = renderToolDetailModal({
          tool: toolObj,
          index: idx,
          total: Math.max(1, items.length),
          scroll: this.modal.scroll,
          wrap: this.modal.wrap,
          searchQuery: this.modal.searchQuery,
          searchActive: this.modal.searchActive,
          toast: this.toastText,
          width: w,
          height: h
        });
        this.modal.maxScroll = res.maxScroll;
        this.modal.matchRows = res.matchRows;
        this.lastCloseBtnBounds = res.closeBtnBounds;
        this.frame.paint(res.rows, null);
        return;
      }

      if (this.modal.type === "thinking") {
        const block = this.blocks.find((b) => b.id === this.modal.blockId);
        const res = renderThinkingModal({
          thinking: block,
          scroll: this.modal.scroll,
          searchQuery: this.modal.searchQuery,
          searchActive: this.modal.searchActive,
          toast: this.toastText,
          width: w,
          height: h
        });
        this.modal.maxScroll = res.maxScroll;
        this.modal.matchRows = res.matchRows;
        this.lastCloseBtnBounds = res.closeBtnBounds;
        this.frame.paint(res.rows, null);
        return;
      }

      if (this.modal.type === "picker") {
        const filtered = this._getFilteredPickerOptions();
        if (this.modal.selectedIdx >= filtered.length) {
          this.modal.selectedIdx = Math.max(0, filtered.length - 1);
        }
        const res = renderPickerModal({
          title: this.modal.title,
          subtitle: this.modal.subtitle,
          options: filtered,
          selectedIdx: this.modal.selectedIdx,
          query: this.modal.query,
          searchable: this.modal.searchable,
          width: w,
          height: h
        });
        this.frame.paint(res.rows, null);
        return;
      }

      if (this.modal.type === "shortcuts") {
        const res = renderShortcutsModal({ width: w, height: h });
        this.frame.paint(res.rows, null);
        return;
      }
    }

    // Normal full-screen chat layout
    const headerRow = this._buildTopHeader(w);
    const statusRow = this._buildStatusRow(w);
    const composer = this._buildComposer(w);
    const legendRow = this._buildBottomLegend(w);

    const fixedChrome = 1 + 1 + composer.lines.length + 1; // header + status + composer + legend
    const vpHeight = Math.max(4, h - fixedChrome);

    const spinnerGlyph = SPINNER_FRAMES[this.spinnerIdx % SPINNER_FRAMES.length];
    const vp = buildViewportLines(this.blocks, {
      width: w,
      focusId: this.focusArea === "transcript" ? this.focusId : null,
      spinnerGlyph
    });

    const maxScroll = Math.max(0, vp.rows.length - vpHeight);
    if (this.autoFollow) {
      this.scrollTop = maxScroll;
    } else {
      this.scrollTop = Math.max(0, Math.min(this.scrollTop, maxScroll));
      if (this._revealFocusOnRender && this.focusArea === "transcript") {
        this._ensureFocusVisible(vp.rows, vpHeight);
      }
    }
    this._revealFocusOnRender = false;
    this.jumpBottomBounds = null;

    const visibleSlice = vp.rows.slice(this.scrollTop, this.scrollTop + vpHeight).map((r) => r.text);
    while (visibleSlice.length < vpHeight) visibleSlice.push("");

    // Overlay slash-command autocomplete popup cleanly at bottom of viewport
    const acMatches = this._getAutocomplete();
    if (acMatches.length > 0 && vpHeight >= 3) {
      if (this.acIdx >= acMatches.length) this.acIdx = 0;
      const boxLines = acMatches.slice(0, Math.max(2, vpHeight - 1)).map((item, i) => {
        const active = i === this.acIdx;
        const pre = active ? c.cyan(" ▸ ") : "   ";
        const cmdTxt = active ? c.bold(c.cyan(item.cmd.padEnd(14))) : c.dim(item.cmd.padEnd(14));
        const desc = truncateVisual(item.desc, Math.max(12, w - 24));
        const inner = padEndVisual(`${pre}${cmdTxt} ${c.dim(desc)}`, w - 4);
        return ` ${active ? c.bgFocus(inner) : c.bgCard(inner)}`;
      });
      const startAt = Math.max(0, vpHeight - boxLines.length);
      for (let i = 0; i < boxLines.length; i++) {
        visibleSlice[startAt + i] = boxLines[i];
      }
    } else if (maxScroll > 0 && this.scrollTop < maxScroll) {
      // Clickable jump-to-bottom pill on last viewport row right edge when scrolled up
      const hint = ` ↓ ${maxScroll - this.scrollTop} 行 `;
      const last = visibleSlice[vpHeight - 1] || "";
      const hintW = visibleWidth(hint);
      const lastW = visibleWidth(last);
      const maxLast = Math.max(0, w - hintW - 3);
      const trimmedLast = lastW > maxLast ? truncateVisual(last, maxLast) : last;
      const space = Math.max(1, w - 2 - visibleWidth(trimmedLast) - hintW);
      visibleSlice[vpHeight - 1] = `${trimmedLast}${" ".repeat(space)}${c.cyan(hint)}`;
      this.jumpBottomBounds = { row: 1 + vpHeight - 1, colStart: w - hintW - 2, colEnd: w - 1 };
    }

    const statusRowIndex = 1 + vpHeight;
    if (this.stopBtnBounds) this.stopBtnBounds.row = statusRowIndex;

    const composerStartRow = statusRowIndex + 1;
    this.lastViewport = {
      rows: vp.rows,
      focusOrder: vp.focusOrder,
      startRow: 1,
      vpHeight,
      maxScroll,
      scrollTop: this.scrollTop,
      composerStartRow
    };

    const allRows = [headerRow, ...visibleSlice, statusRow, ...composer.lines, legendRow];
    const cursor = this.focusArea === "composer"
      ? { row: composerStartRow + composer.cursorRowOffset, col: composer.cursorCol }
      : null;

    this.frame.paint(allRows.slice(0, h), cursor);
  }

  _getFilteredPickerOptions() {
    if (!this.modal || this.modal.type !== "picker") return [];
    const q = (this.modal.query || "").trim().toLowerCase();
    if (!q) return this.modal.options;
    return this.modal.options.filter(
      (o) =>
        String(o.label || "").toLowerCase().includes(q) ||
        String(o.description || "").toLowerCase().includes(q) ||
        String(o.value || "").toLowerCase().includes(q)
    );
  }

  _openPicker({ title, subtitle = "", options = [], initialValue = null, searchable = true, hotkeys = null }) {
    return new Promise((resolve) => {
      const initIdx = Math.max(0, options.findIndex((o) => o.value === initialValue));
      this.modal = {
        type: "picker",
        title,
        subtitle,
        options,
        selectedIdx: initIdx,
        query: "",
        searchable,
        hotkeys,
        resolve
      };
      this.render();
    });
  }

  _openToolDetail(groupId, toolId) {
    const group = this.blocks.find((b) => b.id === groupId);
    if (!group || !group.items?.length) return;
    const idx = Math.max(0, group.items.findIndex((it) => it.id === toolId));
    this.modal = {
      type: "tool_detail",
      groupId,
      itemIndex: idx,
      fallbackTool: group.items[idx],
      scroll: 0,
      maxScroll: 0,
      wrap: true,
      searchQuery: "",
      searchActive: false,
      matchRows: [],
      matchCursor: 0
    };
    this.render();
  }

  _openDiffViewer(diffId = null) {
    if (this.sessionDiffs.length > 0) {
      let idx = this.sessionDiffs.length - 1;
      if (diffId) {
        const found = this.sessionDiffs.findIndex((d) => d.id === diffId);
        if (found !== -1) idx = found;
      }
      this.modal = {
        type: "diff_viewer",
        items: this.sessionDiffs,
        itemIndex: idx,
        scroll: 0,
        maxScroll: 0,
        wrap: true,
        searchQuery: "",
        searchActive: false,
        matchRows: [],
        matchCursor: 0
      };
      this.render();
      return;
    }

    // Fallback: inspect live git diff in workspace!
    const st = spawnSync("git", ["diff", "--stat"], { cwd: this.runtime.cwd, encoding: "utf8" });
    const df = spawnSync("git", ["diff"], { cwd: this.runtime.cwd, encoding: "utf8", maxBuffer: 4 * 1024 * 1024 });
    const diffText = String(df.stdout || "").trim();
    if (df.status === 0 && diffText) {
      const counts = computeDiffCounts(diffText);
      this.modal = {
        type: "diff_viewer",
        items: [{
          id: "git-diff",
          path: "git diff (工作区未暂存变更)",
          action: "modified",
          added: counts.added,
          removed: counts.removed,
          diff: diffText,
          summary: String(st.stdout || "").trim()
        }],
        itemIndex: 0,
        scroll: 0,
        maxScroll: 0,
        wrap: true,
        searchQuery: "",
        searchActive: false,
        matchRows: [],
        matchCursor: 0
      };
      this.render();
      return;
    }
    this._showToast("当前会话和工作区暂无代码修改差异");
  }

  _openLatestToolGroup() {
    for (let i = this.blocks.length - 1; i >= 0; i--) {
      const b = this.blocks[i];
      if (b.kind === "tool_group" && b.items.length > 0) {
        if (!b.expanded) {
          b.expanded = true;
          this.focusArea = "transcript";
          const lastItem = b.items[b.items.length - 1];
          this.focusId = `tool:${b.id}:${lastItem.id}`;
          this.autoFollow = false;
          this._revealFocusOnRender = true;
        } else if (this.focusArea === "transcript" && this.focusId?.startsWith(`tool:${b.id}:`)) {
          b.expanded = false;
          this.focusArea = "composer";
          this.focusId = null;
          this.autoFollow = true;
        } else {
          this.focusArea = "transcript";
          const lastItem = b.items[b.items.length - 1];
          this.focusId = `tool:${b.id}:${lastItem.id}`;
          this.autoFollow = false;
          this._revealFocusOnRender = true;
        }
        this.render();
        return;
      }
    }
    this._showToast("当前会话暂无工具执行记录");
  }

  _openLatestThinking() {
    for (let i = this.blocks.length - 1; i >= 0; i--) {
      const b = this.blocks[i];
      if (b.kind === "thinking" && b.text) {
        this.modal = {
          type: "thinking",
          blockId: b.id,
          scroll: 0,
          maxScroll: 0,
          searchQuery: "",
          searchActive: false,
          matchRows: [],
          matchCursor: 0
        };
        this.render();
        return;
      }
    }
    this._showToast("当前会话暂无模型思考记录");
  }

  _copyLatestAssistant() {
    for (let i = this.blocks.length - 1; i >= 0; i--) {
      const b = this.blocks[i];
      if (b.kind === "assistant" && b.markdown) {
        const ok = copyToClipboard(b.markdown, this.output);
        this._showToast(ok ? "✓ 已复制最近一条回复到剪贴板" : "复制失败");
        return;
      }
    }
    this._showToast("当前暂无可复制的助手回复");
  }

  _toggleFocusIntoTranscript() {
    const order = this.lastViewport.focusOrder;
    if (!order.length) {
      this._showToast("当前没有可展开的工具块或思考块");
      return;
    }
    if (this.focusArea === "composer") {
      this.focusArea = "transcript";
      if (!this.focusId || !order.includes(this.focusId)) {
        this.focusId = order[order.length - 1];
      }
      this.autoFollow = false;
      this._revealFocusOnRender = true;
    } else {
      this.focusArea = "composer";
    }
    this.render();
  }

  _activateFocusedTarget() {
    if (!this.focusId) return;
    if (this.focusId.startsWith("group:")) {
      const gid = this.focusId.slice(6);
      const group = this.blocks.find((b) => b.id === gid);
      if (!group) return;
      group.expanded = !group.expanded;
      if (group.expanded && group.items.length > 0) {
        this.focusId = `tool:${gid}:${group.items[0].id}`;
        this._revealFocusOnRender = true;
      }
      this.render();
      return;
    }
    if (this.focusId.startsWith("tool:")) {
      const [, gid, ...rest] = this.focusId.split(":");
      const tid = rest.join(":");
      this._openToolDetail(gid, tid);
      return;
    }
    if (this.focusId.startsWith("diff:")) {
      const did = this.focusId.slice(5);
      this._openDiffViewer(did);
      return;
    }
    if (this.focusId.startsWith("thinking:")) {
      const bid = this.focusId.slice(9);
      const block = this.blocks.find((b) => b.id === bid);
      if (block) {
        block.expanded = !block.expanded;
        this.render();
      }
    }
  }

  _handleMouse(ev) {
    const row0 = ev.row - 1; // 0-based screen row
    const col0 = ev.col - 1;

    if (this.modal) {
      if (ev.type === "mouse_wheel_up") {
        if (typeof this.modal.scroll === "number") {
          this.modal.scroll = Math.max(0, this.modal.scroll - 3);
          this.render();
        }
        return;
      }
      if (ev.type === "mouse_wheel_down") {
        if (typeof this.modal.scroll === "number") {
          this.modal.scroll = Math.min(this.modal.maxScroll || 0, this.modal.scroll + 3);
          this.render();
        }
        return;
      }
      if (ev.type === "mouse_click" && this.lastCloseBtnBounds) {
        const b = this.lastCloseBtnBounds;
        if (row0 === b.row && col0 >= b.colStart && col0 <= b.colEnd) {
          this.modal = null;
          this.render();
        }
      }
      return;
    }

    if (ev.type === "mouse_wheel_up") {
      this.autoFollow = false;
      this.scrollTop = Math.max(0, this.scrollTop - 3);
      this.render();
      return;
    }
    if (ev.type === "mouse_wheel_down") {
      this.scrollTop = Math.min(this.lastViewport.maxScroll, this.scrollTop + 3);
      if (this.scrollTop >= this.lastViewport.maxScroll) this.autoFollow = true;
      this.render();
      return;
    }

    if (ev.type === "mouse_click") {
      // Top-right [Ctrl+X] button
      const { w } = this._size();
      if (row0 === 0 && col0 >= w - 12) {
        this.modal = { type: "shortcuts" };
        this.render();
        return;
      }
      // Clickable ↓ N 行 jump-to-bottom pill
      if (this.jumpBottomBounds && row0 === this.jumpBottomBounds.row && col0 >= this.jumpBottomBounds.colStart) {
        this.autoFollow = true;
        this.scrollTop = this.lastViewport.maxScroll;
        this.focusArea = "composer";
        this.render();
        return;
      }
      // Clickable [Ctrl+C 停止] button while running
      if (this.running && this.stopBtnBounds && row0 === this.stopBtnBounds.row && col0 >= this.stopBtnBounds.colStart) {
        this.abortController?.abort();
        this._showToast("⊘ 已请求中断当前生成");
        return;
      }
      // Clicked composer area -> focus composer
      if (row0 >= this.lastViewport.composerStartRow) {
        this.focusArea = "composer";
        this.render();
        return;
      }
      // Clicked inside viewport -> inspect target row
      const vpIdx = row0 - this.lastViewport.startRow;
      if (vpIdx >= 0 && vpIdx < this.lastViewport.vpHeight) {
        const rowObj = this.lastViewport.rows[this.lastViewport.scrollTop + vpIdx];
        if (!rowObj) return;
        if (rowObj.targetType === "tool_group") {
          const g = this.blocks.find((b) => b.id === rowObj.groupId);
          if (g) {
            g.expanded = !g.expanded;
            this.focusArea = "transcript";
            this.focusId = g.expanded && g.items.length ? `tool:${g.id}:${g.items[0].id}` : `group:${g.id}`;
            this.autoFollow = false;
            this._revealFocusOnRender = true;
            this.render();
          }
        } else if (rowObj.targetType === "tool_item") {
          this.focusArea = "transcript";
          this.focusId = `tool:${rowObj.groupId}:${rowObj.toolId}`;
          this._openToolDetail(rowObj.groupId, rowObj.toolId);
        } else if (rowObj.targetType === "file_diff") {
          this.focusArea = "transcript";
          this.focusId = `diff:${rowObj.diffId}`;
          this._openDiffViewer(rowObj.diffId);
        } else if (rowObj.targetType === "thinking" || rowObj.targetType === "thinking_body") {
          this.modal = {
            type: "thinking",
            blockId: rowObj.blockId,
            scroll: 0,
            maxScroll: 0,
            searchQuery: "",
            searchActive: false,
            matchRows: [],
            matchCursor: 0
          };
          this.render();
        }
      }
    }
  }

  _handleModalKey(ev) {
    const m = this.modal;
    if (!m) return;

    if (m.type === "shortcuts") {
      this.modal = null;
      this.render();
      return;
    }

    if (m.type === "picker") {
      const filtered = this._getFilteredPickerOptions();
      if (ev.type === "escape" || ev.type === "ctrl_c") {
        const res = m.resolve;
        this.modal = null;
        this.render();
        res(null);
        return;
      }
      if (ev.type === "enter") {
        const val = filtered[m.selectedIdx]?.value ?? null;
        const res = m.resolve;
        this.modal = null;
        this.render();
        res(val);
        return;
      }
      if (ev.type === "up") {
        if (filtered.length) m.selectedIdx = (m.selectedIdx - 1 + filtered.length) % filtered.length;
      } else if (ev.type === "down" || ev.type === "tab") {
        if (filtered.length) m.selectedIdx = (m.selectedIdx + 1) % filtered.length;
      } else if (ev.type === "backspace" && m.searchable && m.query.length > 0) {
        const arr = Array.from(m.query);
        arr.pop();
        m.query = arr.join("");
        m.selectedIdx = 0;
      } else if (ev.type === "char") {
        if (!m.searchable && m.hotkeys && Object.prototype.hasOwnProperty.call(m.hotkeys, ev.text)) {
          const val = m.hotkeys[ev.text];
          const res = m.resolve;
          this.modal = null;
          this.render();
          res(val);
          return;
        }
        if (m.searchable) {
          m.query += ev.text;
          m.selectedIdx = 0;
        }
      }
      this.render();
      return;
    }

    if (m.type === "tool_detail" || m.type === "diff_viewer" || m.type === "thinking") {
      if (m.searchActive) {
        if (ev.type === "escape") {
          m.searchActive = false;
          m.searchQuery = "";
        } else if (ev.type === "enter") {
          m.searchActive = false;
          this.render();
          if (m.matchRows?.length) {
            m.matchCursor = 0;
            m.scroll = Math.min(m.maxScroll, Math.max(0, m.matchRows[0] - 2));
          }
        } else if (ev.type === "backspace") {
          const arr = Array.from(m.searchQuery);
          arr.pop();
          m.searchQuery = arr.join("");
        } else if (ev.type === "char") {
          m.searchQuery += ev.text;
        }
        this.render();
        return;
      }

      if (ev.type === "escape" || ev.type === "ctrl_c" || (ev.type === "char" && ev.text === "q")) {
        this.modal = null;
        this.render();
        return;
      }
      if (ev.type === "up" || (ev.type === "char" && ev.text === "k")) {
        m.scroll = Math.max(0, m.scroll - 1);
      } else if (ev.type === "down" || (ev.type === "char" && ev.text === "j")) {
        m.scroll = Math.min(m.maxScroll, m.scroll + 1);
      } else if (ev.type === "page_up") {
        m.scroll = Math.max(0, m.scroll - 12);
      } else if (ev.type === "page_down") {
        m.scroll = Math.min(m.maxScroll, m.scroll + 12);
      } else if (ev.type === "home") {
        m.scroll = 0;
      } else if (ev.type === "end") {
        m.scroll = m.maxScroll;
      } else if (ev.type === "char" && ev.text === "/") {
        m.searchActive = true;
      } else if (ev.type === "char" && ev.text === "n" && m.matchRows?.length) {
        m.matchCursor = (m.matchCursor + 1) % m.matchRows.length;
        m.scroll = Math.min(m.maxScroll, Math.max(0, m.matchRows[m.matchCursor] - 2));
      } else if (ev.type === "char" && ev.text === "N" && m.matchRows?.length) {
        m.matchCursor = (m.matchCursor - 1 + m.matchRows.length) % m.matchRows.length;
        m.scroll = Math.min(m.maxScroll, Math.max(0, m.matchRows[m.matchCursor] - 2));
      } else if (m.type === "tool_detail") {
        const group = this.blocks.find((b) => b.id === m.groupId);
        const items = group?.items || [];
        if (ev.type === "left" || (ev.type === "char" && ev.text === "[")) {
          if (items.length > 1) {
            m.itemIndex = (m.itemIndex - 1 + items.length) % items.length;
            m.scroll = 0;
            this.focusId = `tool:${m.groupId}:${items[m.itemIndex].id}`;
          }
        } else if (ev.type === "right" || (ev.type === "char" && ev.text === "]")) {
          if (items.length > 1) {
            m.itemIndex = (m.itemIndex + 1) % items.length;
            m.scroll = 0;
            this.focusId = `tool:${m.groupId}:${items[m.itemIndex].id}`;
          }
        } else if (ev.type === "char" && ev.text === "w") {
          m.wrap = !m.wrap;
          m.scroll = 0;
        } else if (ev.type === "char" && ev.text === "y") {
          const tool = items[m.itemIndex] || m.fallbackTool;
          const ok = copyToClipboard(getToolCopyCommand(tool), this.output);
          this._showToast(ok ? "✓ 已复制命令/参数" : "复制失败");
          return;
        } else if (ev.type === "char" && ev.text === "Y") {
          const tool = items[m.itemIndex] || m.fallbackTool;
          const ok = copyToClipboard(tool?.diff || tool?.content || "", this.output);
          this._showToast(ok ? "✓ 已复制工具输出" : "复制失败");
          return;
        }
      } else if (m.type === "diff_viewer") {
        const items = m.items || [];
        if (ev.type === "left" || (ev.type === "char" && ev.text === "[")) {
          if (items.length > 1) {
            m.itemIndex = (m.itemIndex - 1 + items.length) % items.length;
            m.scroll = 0;
          }
        } else if (ev.type === "right" || (ev.type === "char" && ev.text === "]")) {
          if (items.length > 1) {
            m.itemIndex = (m.itemIndex + 1) % items.length;
            m.scroll = 0;
          }
        } else if (ev.type === "char" && ev.text === "w") {
          m.wrap = !m.wrap;
          m.scroll = 0;
        } else if (ev.type === "char" && (ev.text === "y" || ev.text === "Y")) {
          const cur = items[m.itemIndex];
          const ok = copyToClipboard(cur?.diff || "", this.output);
          this._showToast(ok ? "✓ 已复制完整代码 Diff" : "复制失败");
          return;
        }
      } else if (m.type === "thinking" && ev.type === "char" && ev.text === "y") {
        const block = this.blocks.find((b) => b.id === m.blockId);
        const ok = copyToClipboard(block?.text || "", this.output);
        this._showToast(ok ? "✓ 已复制思考内容" : "复制失败");
        return;
      }
      this.render();
    }
  }

  _pasteFromClipboard() {
    this.focusArea = "composer";
    try {
      const res = readClipboardAttachment(this.runtime.cwd);
      if (res.kind === "attachments" && res.attachments?.length) {
        this.pendingAttachments.push(...res.attachments);
        const names = res.attachments.map((a) => a.name).join(", ");
        this._showToast(`📎 已从剪贴板附加: ${names}`);
        return;
      }
      if (res.kind === "text" && res.text) {
        const normalized = String(res.text).replace(/\r\n/g, "\n").replace(/\r/g, "\n");
        const pasted = Array.from(normalized);
        this.chars.splice(this.cursor, 0, ...pasted);
        this.cursor += pasted.length;
        this.render();
        return;
      }
      this._showToast(res.error || "剪贴板为空（可截图后按 Ctrl+V，或直接把图片拖入窗口）");
    } catch (err) {
      this._showToast(`粘贴失败: ${err?.message || String(err)}`);
    }
  }

  _handleKey(ev) {
    if (ev.type === "mouse_click" || ev.type === "mouse_wheel_up" || ev.type === "mouse_wheel_down") {
      this._handleMouse(ev);
      return;
    }

    if (this.modal) {
      this._handleModalKey(ev);
      return;
    }

    // Global shortcuts available in both composer and transcript focus
    if (ev.type === "ctrl_o") {
      this._openLatestToolGroup();
      return;
    }
    if (ev.type === "ctrl_g") {
      this._openDiffViewer();
      return;
    }
    if (ev.type === "ctrl_e") {
      this._openLatestThinking();
      return;
    }
    if (ev.type === "ctrl_x") {
      this.modal = { type: "shortcuts" };
      this.render();
      return;
    }
    if (ev.type === "ctrl_y") {
      this._copyLatestAssistant();
      return;
    }
    if (ev.type === "ctrl_t") {
      this.mouseEnabled = !this.mouseEnabled;
      setMouseTracking(this.output, this.mouseEnabled);
      this._showToast(this.mouseEnabled ? "已开启鼠标点击与滚轮" : "已暂停鼠标捕获（可直接拖选复制，Ctrl+T 恢复）");
      return;
    }
    if (ev.type === "page_up") {
      this.autoFollow = false;
      this.scrollTop = Math.max(0, this.scrollTop - Math.max(4, this.lastViewport.vpHeight - 2));
      this.render();
      return;
    }
    if (ev.type === "page_down") {
      this.scrollTop = Math.min(this.lastViewport.maxScroll, this.scrollTop + Math.max(4, this.lastViewport.vpHeight - 2));
      if (this.scrollTop >= this.lastViewport.maxScroll) this.autoFollow = true;
      this.render();
      return;
    }
    if (ev.type === "ctrl_v") {
      this._pasteFromClipboard();
      return;
    }
    if (ev.type === "ctrl_c") {
      if (this.running && this.abortController) {
        this.abortController.abort();
        this._showToast("⊘ 已中断当前请求");
        return;
      }
      if (this.chars.length > 0 || this.pendingAttachments.length > 0) {
        this.chars = [];
        this.cursor = 0;
        this.pendingAttachments = [];
        this.focusArea = "composer";
        this.render();
        return;
      }
      this._showToast("提示：输入 /exit 或按 Ctrl+D 退出");
      return;
    }
    if (ev.type === "ctrl_d" && this.chars.length === 0 && !this.running) {
      this.close();
      return;
    }
    if (ev.type === "ctrl_l") {
      this.render();
      return;
    }

    // Transcript-focus navigation mode (smooth scroll + focus navigation!)
    if (this.focusArea === "transcript") {
      const order = this.lastViewport.focusOrder;
      const curRowIdx = this.lastViewport.rows.findIndex((r) => r.focusId === this.focusId);
      const focusInView =
        curRowIdx !== -1 &&
        curRowIdx >= this.scrollTop &&
        curRowIdx < this.scrollTop + this.lastViewport.vpHeight;

      if (ev.type === "escape" || ev.type === "tab" || ev.type === "shift_tab") {
        this.focusArea = "composer";
        this.render();
        return;
      }
      if (ev.type === "home" || (ev.type === "char" && ev.text === "g")) {
        this.autoFollow = false;
        this.scrollTop = 0;
        this.render();
        return;
      }
      if (ev.type === "end" || (ev.type === "char" && ev.text === "G")) {
        this.autoFollow = true;
        this.scrollTop = this.lastViewport.maxScroll;
        this.render();
        return;
      }
      if (ev.type === "up" || (ev.type === "char" && ev.text === "k")) {
        const i = order.indexOf(this.focusId);
        if (focusInView && i > 0) {
          this.focusId = order[i - 1];
          this.autoFollow = false;
          this._revealFocusOnRender = true;
        } else {
          this.autoFollow = false;
          this.scrollTop = Math.max(0, this.scrollTop - 3);
        }
        this.render();
        return;
      }
      if (ev.type === "down" || (ev.type === "char" && ev.text === "j")) {
        const i = order.indexOf(this.focusId);
        if (focusInView && i !== -1 && i < order.length - 1) {
          this.focusId = order[i + 1];
          this.autoFollow = false;
          this._revealFocusOnRender = true;
        } else {
          this.scrollTop = Math.min(this.lastViewport.maxScroll, this.scrollTop + 3);
          if (this.scrollTop >= this.lastViewport.maxScroll) this.autoFollow = true;
        }
        this.render();
        return;
      }
      if (ev.type === "enter" || (ev.type === "char" && ev.text === " ")) {
        if (focusInView) {
          this._activateFocusedTarget();
        } else {
          this.scrollTop = Math.min(this.lastViewport.maxScroll, this.scrollTop + Math.max(4, this.lastViewport.vpHeight - 2));
          if (this.scrollTop >= this.lastViewport.maxScroll) this.autoFollow = true;
          this.render();
        }
        return;
      }
      // Typing any other character snaps focus seamlessly back to composer!
      if (ev.type === "char" || ev.type === "paste") {
        this.focusArea = "composer";
      } else {
        return;
      }
    }

    // Composer editing mode
    const matches = this._getAutocomplete();

    if (ev.type === "shift_tab") {
      this._toggleFocusIntoTranscript();
      return;
    }
    if (ev.type === "tab") {
      if (matches.length > 0) {
        const picked = matches[this.acIdx];
        this._setText(picked.cmd + (picked.takesArg ? " " : ""));
        this.render();
        return;
      }
      this._toggleFocusIntoTranscript();
      return;
    }
    if (ev.type === "enter") {
      if (this.running) {
        this._showToast("当前正在执行中，按 Ctrl+C 可中断或 Ctrl+O 查看工具");
        return;
      }
      if (matches.length > 0 && this._getText().startsWith("/") && !this._getText().includes(" ")) {
        const picked = matches[this.acIdx];
        if (picked && picked.cmd !== this._getText()) {
          this._setText(picked.cmd + (picked.takesArg ? " " : ""));
          if (!picked.takesArg) {
            this._submitCurrentInput();
            return;
          }
          this.render();
          return;
        }
      }
      const raw = this._getText();
      if (raw.endsWith("\\")) {
        this.chars.pop();
        this.chars.push("\n");
        this.cursor = this.chars.length;
        this.render();
        return;
      }
      this._submitCurrentInput();
      return;
    }
    if (ev.type === "newline") {
      this.chars.splice(this.cursor, 0, "\n");
      this.cursor += 1;
    } else if (ev.type === "paste") {
      // 1. Empty bracketed paste (emitted by some terminals on image Cmd+V) -> read OS clipboard
      if (!String(ev.text || "").trim()) {
        this._pasteFromClipboard();
        return;
      }
      // 2. Dragged or pasted full image/PDF file path(s)
      try {
        const detected = extractAttachmentsFromPaste(ev.text, this.runtime.cwd);
        if (detected.matched && detected.attachments.length > 0) {
          this.pendingAttachments.push(...detected.attachments);
          const names = detected.attachments.map((a) => a.name).join(", ");
          this._showToast(`📎 已附加图片/文件: ${names}`);
          return;
        }
      } catch (err) {
        this._showToast(`附加图片失败: ${err?.message || String(err)}`);
        return;
      }
      // 3. Finder Cmd+C -> Cmd+V in macOS Terminal pastes only the bare filename ("IMG_1234.png"):
      //    check macOS pasteboard for the real full Finder file URL or clipboard image!
      if (looksLikeAttachmentFilenameList(ev.text)) {
        try {
          const cb = readClipboardAttachment(this.runtime.cwd);
          if (cb.kind === "attachments" && cb.attachments?.length) {
            this.pendingAttachments.push(...cb.attachments);
            const names = cb.attachments.map((a) => a.name).join(", ");
            this._showToast(`📎 已粘贴图片/文件: ${names}`);
            return;
          }
        } catch {}
      }
      const normalized = String(ev.text || "").replace(/\r\n/g, "\n").replace(/\r/g, "\n");
      const pasted = Array.from(normalized);
      this.chars.splice(this.cursor, 0, ...pasted);
      this.cursor += pasted.length;
    } else if (ev.type === "left") {
      if (this.cursor > 0) this.cursor -= 1;
    } else if (ev.type === "right") {
      if (this.cursor < this.chars.length) this.cursor += 1;
    } else if (ev.type === "home") {
      while (this.cursor > 0 && this.chars[this.cursor - 1] !== "\n") this.cursor -= 1;
    } else if (ev.type === "end") {
      while (this.cursor < this.chars.length && this.chars[this.cursor] !== "\n") this.cursor += 1;
    } else if (ev.type === "up") {
      if (matches.length > 0) {
        this.acIdx = (this.acIdx - 1 + matches.length) % matches.length;
      } else if (this.inputHistory.length > 0 && this.historyIdx > 0) {
        if (this.historyIdx === this.inputHistory.length) this.draftSaved = this._getText();
        this.historyIdx -= 1;
        this._setText(this.inputHistory[this.historyIdx]);
      } else if (this.chars.length === 0 && this.lastViewport.focusOrder.length > 0) {
        this._toggleFocusIntoTranscript();
        return;
      }
    } else if (ev.type === "down") {
      if (matches.length > 0) {
        this.acIdx = (this.acIdx + 1) % matches.length;
      } else if (this.historyIdx < this.inputHistory.length) {
        this.historyIdx += 1;
        this._setText(this.historyIdx === this.inputHistory.length ? this.draftSaved : this.inputHistory[this.historyIdx]);
      }
    } else if (ev.type === "backspace") {
      if (this.cursor > 0) {
        this.chars.splice(this.cursor - 1, 1);
        this.cursor -= 1;
      } else if (this.chars.length === 0 && this.pendingAttachments.length > 0) {
        const removed = this.pendingAttachments.pop();
        this._showToast(`已移除附件: ${removed.name}`);
      }
    } else if (ev.type === "delete") {
      if (this.cursor < this.chars.length) {
        this.chars.splice(this.cursor, 1);
      }
    } else if (ev.type === "ctrl_u") {
      let start = this.cursor;
      while (start > 0 && this.chars[start - 1] !== "\n") start -= 1;
      this.chars.splice(start, this.cursor - start);
      this.cursor = start;
    } else if (ev.type === "ctrl_k") {
      let end = this.cursor;
      while (end < this.chars.length && this.chars[end] !== "\n") end += 1;
      this.chars.splice(this.cursor, end - this.cursor);
    } else if (ev.type === "ctrl_w") {
      let start = this.cursor;
      while (start > 0 && /\s/.test(this.chars[start - 1])) start -= 1;
      while (start > 0 && !/\s/.test(this.chars[start - 1])) start -= 1;
      this.chars.splice(start, this.cursor - start);
      this.cursor = start;
    } else if (ev.type === "char") {
      this.chars.splice(this.cursor, 0, ev.text);
      this.cursor += 1;
      this.acIdx = 0;
    }
    this.render();
  }

  _submitCurrentInput() {
    const trimmed = this._getText().trim();
    this.chars = [];
    this.cursor = 0;
    this.acIdx = 0;

    if (trimmed.startsWith("/")) {
      this.render();
      this.inputHistory.push(trimmed);
      this.historyIdx = this.inputHistory.length;
      void this._handleSlashCommand(trimmed);
      return;
    }

    const attachments = [...this.pendingAttachments];
    this.pendingAttachments = [];
    let finalText = trimmed;
    if (finalText) {
      try {
        const directPath = extractAttachmentsFromPaste(finalText, this.runtime.cwd);
        if (directPath.matched && directPath.attachments.length > 0) {
          attachments.push(...directPath.attachments);
          finalText = "";
        }
      } catch {}
    }
    this.render();
    if (!finalText && attachments.length === 0) return;

    if (finalText) {
      this.inputHistory.push(finalText);
      this.historyIdx = this.inputHistory.length;
    }
    void this._executeAgentTurn(finalText, attachments);
  }

  async _executeAgentTurn(promptText, attachments = []) {
    this.running = true;
    this.abortController = new AbortController();
    this.turnStartedAt = Date.now();
    this.phaseStartedAt = this.turnStartedAt;
    this.statusLabel = `思考中 (${this.runtime.model})…`;
    this.currentThinkingBlock = null;
    this.currentToolGroup = null;
    this.currentAssistantBlock = null;
    this.activeToolMap.clear();
    this.autoFollow = true;

    this.blocks.push({
      id: this._newId(),
      kind: "user",
      text: promptText || "(附带图片/文件)",
      attachments,
      time: formatTimeShort(new Date())
    });

    this._startTicker();
    this.render();

    let totalToolCalls = 0;
    let failedToolCalls = 0;
    let turnAdded = 0;
    let turnRemoved = 0;

    try {
      const res = await this.runtime.runTurn(promptText, {
        attachments,
        signal: this.abortController.signal,
        onEvent: (ev) => {
          if (ev.type === "llm_start") {
            this.phaseStartedAt = Date.now();
            this.statusLabel = ev.step > 1
              ? `第 ${ev.step} 步推理 (${this.runtime.model})…`
              : `等待模型响应 (${this.runtime.model})…`;
            this.currentThinkingBlock = null;
            this.scheduleRender();
          } else if (ev.type === "compaction_start") {
            this.phaseStartedAt = Date.now();
            this.statusLabel = "上下文接近上限，正在自动压缩历史…";
            this.scheduleRender();
          } else if (ev.type === "compaction_done") {
            this._addSystem(`✦ 已自动压缩 ${ev.droppedCount} 条较早历史消息`, "info");
            this.statusLabel = `继续推理 (${this.runtime.model})…`;
            this.scheduleRender();
          } else if (ev.type === "thinking_delta") {
            if (!this.currentThinkingBlock) {
              this.currentThinkingBlock = {
                id: this._newId(),
                kind: "thinking",
                text: "",
                startedAt: Date.now(),
                durationMs: 0,
                streaming: true,
                expanded: false
              };
              this.blocks.push(this.currentThinkingBlock);
              this.phaseStartedAt = Date.now();
            }
            this.currentThinkingBlock.text += ev.text;
            this.currentThinkingBlock.durationMs = Date.now() - this.currentThinkingBlock.startedAt;
            this.statusLabel = `思考中 (${this.runtime.model} · ${this.currentThinkingBlock.text.length} 字)…`;
            this.scheduleRender();
          } else if (ev.type === "text_delta") {
            if (this.currentThinkingBlock?.streaming) {
              this.currentThinkingBlock.streaming = false;
              this.currentThinkingBlock.durationMs = Date.now() - this.currentThinkingBlock.startedAt;
            }
            if (this.currentToolGroup && !this.currentToolGroup.finishedAt) {
              this.currentToolGroup.finishedAt = Date.now();
            }
            if (!this.currentAssistantBlock) {
              this.currentAssistantBlock = {
                id: this._newId(),
                kind: "assistant",
                markdown: "",
                footer: ""
              };
              this.blocks.push(this.currentAssistantBlock);
              this.phaseStartedAt = Date.now();
              this.statusLabel = `生成回复中 (${this.runtime.model})…`;
            }
            this.currentAssistantBlock.markdown += ev.text;
            this.scheduleRender();
          } else if (ev.type === "tool_start") {
            if (this.currentThinkingBlock?.streaming) {
              this.currentThinkingBlock.streaming = false;
              this.currentThinkingBlock.durationMs = Date.now() - this.currentThinkingBlock.startedAt;
            }
            // Start a fresh assistant block after tools finish so text before & after stay ordered
            this.currentAssistantBlock = null;

            if (!this.currentToolGroup) {
              this.currentToolGroup = {
                id: this._newId(),
                kind: "tool_group",
                items: [],
                expanded: false,
                startedAt: Date.now(),
                finishedAt: null
              };
              this.blocks.push(this.currentToolGroup);
            } else {
              this.currentToolGroup.finishedAt = null;
            }

            const record = {
              id: ev.id,
              name: ev.name,
              args: ev.arguments || {},
              preview: ev.preview || "",
              mutating: Boolean(ev.mutating),
              status: "running",
              content: "",
              diff: "",
              elapsedMs: 0,
              metric: "",
              detailLines: []
            };
            this.currentToolGroup.items.push(record);
            this.activeToolMap.set(ev.id, record);
            this.phaseStartedAt = Date.now();
            this.statusLabel = `执行 ${ev.name}: ${truncateVisual(ev.preview || "", 46)}`;
            this.scheduleRender();
          } else if (ev.type === "tool_output") {
            const rec = this.activeToolMap.get(ev.id);
            if (rec) {
              rec.content = (rec.content + String(ev.chunk || "")).slice(-32000);
              if (this.modal?.type === "tool_detail") this.scheduleRender();
            }
          } else if (ev.type === "tool_end") {
            totalToolCalls += 1;
            if (ev.isError) failedToolCalls += 1;
            const rec = this.activeToolMap.get(ev.id);
            this.activeToolMap.delete(ev.id);

            const diffText = String(ev.diff || "");
            let diffStats = ev.diffStats || null;
            if (!diffStats && diffText && !ev.isError && !ev.denied) {
              const counts = computeDiffCounts(diffText);
              diffStats = {
                path: rec?.args?.path || rec?.preview || ev.name,
                action: ev.name === "write" ? "created" : ev.name === "delete_file" ? "deleted" : "modified",
                added: counts.added,
                removed: counts.removed
              };
            }

            const { metric, detailLines } = summarizeToolResult(ev.name, ev.content, {
              isError: ev.isError,
              denied: ev.denied,
              diffStats
            });
            if (rec) {
              rec.status = ev.denied ? "denied" : ev.isError ? "error" : "ok";
              rec.content = String(ev.content || "");
              rec.diff = diffText;
              rec.diffStats = diffStats;
              rec.elapsedMs = ev.elapsedMs || 0;
              rec.metric = metric;
              rec.detailLines = detailLines;
            }

            // Always surface code modifications visibly with +added/-removed counts & inline diff card!
            if (!ev.isError && !ev.denied && (diffText || diffStats)) {
              const added = Number(diffStats?.added) || 0;
              const removed = Number(diffStats?.removed) || 0;
              turnAdded += added;
              turnRemoved += removed;
              const diffBlock = {
                id: this._newId(),
                kind: "file_diff",
                path: diffStats?.path || rec?.args?.path || ev.name,
                action: diffStats?.action || "modified",
                added,
                removed,
                diff: diffText,
                summary: String(ev.content || ""),
                elapsedMs: ev.elapsedMs || 0,
                collapsed: false
              };
              this.blocks.push(diffBlock);
              this.sessionDiffs.push(diffBlock);
            }

            if (this.activeToolMap.size === 0) {
              if (this.currentToolGroup) this.currentToolGroup.finishedAt = Date.now();
              this.phaseStartedAt = Date.now();
              this.statusLabel = `分析工具结果 (${this.runtime.model})…`;
            } else {
              const first = this.activeToolMap.values().next().value;
              this.statusLabel = `并行执行 ${this.activeToolMap.size} 项 (${first?.name || "tool"})…`;
            }
            this.scheduleRender();
          }
        }
      });

      if (this.currentThinkingBlock?.streaming) {
        this.currentThinkingBlock.streaming = false;
        this.currentThinkingBlock.durationMs = Date.now() - this.currentThinkingBlock.startedAt;
      }
      if (this.currentToolGroup && !this.currentToolGroup.finishedAt) {
        this.currentToolGroup.finishedAt = Date.now();
      }

      const u = res.usage;
      if (u && (u.inputTokens || u.outputTokens)) {
        const hit = u.inputTokens > 0 ? `${Math.round((u.cachedTokens / u.inputTokens) * 100)}%` : "0%";
        const cost = estimateCostUsd({
          model: this.runtime.model,
          input: u.inputTokens,
          cached: u.cachedTokens,
          output: u.outputTokens
        });
        const toolMeta = totalToolCalls > 0
          ? failedToolCalls > 0
            ? `${res.turns} 步 · ${totalToolCalls} 工具 (${failedToolCalls} 失败)`
            : `${res.turns} 步 · ${totalToolCalls} 工具`
          : `${res.turns} 步`;
        const diffMeta = turnAdded > 0 || turnRemoved > 0
          ? ` · ${formatDiffCountText(turnAdded, turnRemoved)}`
          : "";
        const footer = `◆ ${this.runtime.model} · ${toolMeta}${diffMeta} · 输入 ${formatTokens(u.inputTokens)} (缓存 ${hit}) · 输出 ${formatTokens(u.outputTokens)} · ~$${cost.toFixed(4)} · ${formatDuration(res.elapsedMs)}`;
        if (this.currentAssistantBlock) {
          this.currentAssistantBlock.footer = footer;
        } else {
          this._addSystem(footer, "info");
        }
      }
    } catch (err) {
      if (this.abortController?.signal.aborted) {
        this._addSystem("⊘ 已中断本次生成", "warn");
      } else {
        this._addSystem(`✖ 错误: ${err?.message || String(err)}`, "error");
      }
    } finally {
      this.running = false;
      this.abortController = null;
      this.statusLabel = "";
      this._stopTicker();
      this.render();
    }
  }

  async _handleSlashCommand(rawLine) {
    const parts = rawLine.trim().split(/\s+/);
    const cmd = parts[0].toLowerCase();
    const rest = rawLine.trim().slice(cmd.length).trim();

    if (cmd === "/exit" || cmd === "/quit" || cmd === "/q") {
      this.close();
      return;
    }
    if (cmd === "/help" || cmd === "/?") {
      const list = SLASH_COMMANDS.map((item) => `  ${item.cmd.padEnd(14)} ${item.desc}`).join("\n");
      this._addSystem(`全部斜杠指令:\n${list}\n\n提示: 按 Ctrl+O 展开工具详情 · Ctrl+E 查看思考 · Ctrl+X 查看全部快捷键`, "info");
      return;
    }
    if (['/checkpoints', '/undo', '/redo', '/rewind', '/clear'].includes(cmd)) {
      if (this.running) return this._showToast('请等待当前任务结束');
      try {
        const result = historyCommand(this.runtime, cmd, rest);
        if (cmd === '/rewind' || cmd === '/clear') {
          this._initWelcomeBlock();
          this.sessionDiffs = [];
          this.focusId = null;
          this.focusArea = 'composer';
        }
        this._addSystem(result);
      } catch (error) { this._addSystem(error.message, 'error'); }
      return;
    }
    if (cmd === "/diff") {
      this._openDiffViewer();
      return;
    }
    if (cmd === "/paste" || (cmd === "/image" && !rest)) {
      this._pasteFromClipboard();
      return;
    }
    if (cmd === "/image" || cmd === "/attach") {
      if (!rest) {
        this._addSystem("用法: /attach <图片/PDF/文本文件路径>  或直接按 Ctrl+V 粘贴剪贴板截图 / 把图片拖进窗口", "info");
        return;
      }
      try {
        const att = loadAttachmentFromPath(rest, this.runtime.cwd, { allowTextFile: cmd === "/attach" });
        this.pendingAttachments.push(att);
        this._showToast(`📎 已附加: ${att.name}`);
      } catch (err) {
        this._addSystem(`附加失败: ${err?.message || String(err)}`, "error");
      }
      return;
    }
    if (cmd === "/copy") {
      this._copyLatestAssistant();
      return;
    }
    if (cmd === "/mouse") {
      this.mouseEnabled = !this.mouseEnabled;
      setMouseTracking(this.output, this.mouseEnabled);
      this._showToast(this.mouseEnabled ? "已开启鼠标点击与滚轮" : "已暂停鼠标捕获（可直接拖选复制）");
      return;
    }
    if (cmd === "/auto") {
      this.runtime.setAutoApprove(true);
      this._showToast("⚡ 已开启全自动执行模式（/confirm 可切回）");
      return;
    }
    if (cmd === "/confirm") {
      this.runtime.setAutoApprove(false);
      this._showToast("✋ 已切回危险操作逐次确认模式");
      return;
    }
    if (cmd === "/sandbox") {
      if (!this.runtime.sandbox) {
        this._addSystem("当前未启用沙箱控制器。", "info");
        return;
      }
      if (rest === "net-on" || rest === "net-off") {
        this.runtime.sandbox.setAllowNetwork(rest === "net-on");
        this.runtime.config.sandboxNetwork = this.runtime.sandbox.allowNetwork;
        saveConfig(this.runtime.config);
        this._showToast(`🛡 沙箱网络策略已更新: ${this.runtime.sandbox.describe()}`);
        return;
      }
      let nextMode = rest;
      if (!nextMode) {
        nextMode = await this._openPicker({
          title: "选择 OS 内核沙箱策略",
          subtitle: `当前: ${this.runtime.sandbox.describe()}`,
          initialValue: this.runtime.sandbox.mode,
          searchable: false,
          options: [
            { value: "workspace-write", label: "workspace-write", badge: "推荐", description: "仅允许写入当前工作区与独立临时目录，阻断外网" },
            { value: "read-only", label: "read-only", badge: "最严格", description: "禁止一切文件写入和外网连接，仅允许只读分析" },
            { value: "danger-full-access", label: "danger-full-access", badge: "无沙箱", description: "关闭内核沙箱隔离（仍受权限审批门控保护）" },
            { value: "__toggle_net__", label: this.runtime.sandbox.allowNetwork ? "关闭沙箱外网访问" : "开启沙箱外网访问", badge: "网络", description: "仅影响 workspace-write / read-only 下的 bash 外网" }
          ]
        });
        if (!nextMode) return;
        if (nextMode === "__toggle_net__") {
          this.runtime.sandbox.setAllowNetwork(!this.runtime.sandbox.allowNetwork);
          this.runtime.config.sandboxNetwork = this.runtime.sandbox.allowNetwork;
          saveConfig(this.runtime.config);
          this._showToast(`🛡 沙箱策略已更新: ${this.runtime.sandbox.describe()}`);
          return;
        }
      }
      if (!SANDBOX_MODES.includes(nextMode)) {
        this._addSystem(`无效沙箱模式 "${nextMode}"，可选: ${SANDBOX_MODES.join(" | ")} | net-on | net-off`, "error");
        return;
      }
      this.runtime.sandbox.setMode(nextMode);
      this.runtime.config.sandbox = nextMode;
      saveConfig(this.runtime.config);
      this._showToast(`🛡 沙箱策略已切换为: ${this.runtime.sandbox.describe()}`);
      return;
    }
    if (cmd === "/thinking") {
      let level = rest;
      if (!level) {
        level = await this._openPicker({
          title: "选择推理强度 (Thinking Effort)",
          initialValue: this.runtime.thinking,
          searchable: false,
          options: THINKING_LEVELS.map((lv) => ({
            value: lv,
            label: lv,
            badge: lv === this.runtime.thinking ? "当前" : "",
            description: lv === "off" ? "关闭深度思考" : `reasoning.effort = ${lv}`
          }))
        });
        if (!level) return;
      }
      if (!THINKING_LEVELS.includes(level)) {
        this._addSystem(`可选强度: ${THINKING_LEVELS.join(", ")}`, "error");
      } else {
        this.runtime.setThinking(level);
        this.runtime.config.thinking = level;
        saveConfig(this.runtime.config);
        this._showToast(`✦ 推理强度已切换为 ${level}`);
      }
      return;
    }
    if (cmd === "/model") {
      if (rest === "--fetch") {
        this._showToast(`正在从 ${this.runtime.provider.id} 拉取模型列表…`, 8000);
        try {
          const models = await fetchProviderModels(this.runtime.provider);
          this._showToast("");
          const picked = await this._openPicker({
            title: `选择 ${this.runtime.provider.id} 远程模型 (${models.length})`,
            options: models.map((m) => ({ value: `${this.runtime.provider.id}:${m}`, label: m, badge: this.runtime.provider.id }))
          });
          if (picked) {
            const { provider, model } = this.runtime.setModel(picked);
            if (!provider.models.includes(model)) provider.models.push(model);
            this.runtime.config.defaultProviderId = provider.id;
            this.runtime.config.defaultModel = model;
            saveConfig(this.runtime.config);
            this._showToast(`✦ 已切换模型为 ${provider.id}:${model}`);
          }
        } catch (err) {
          this._addSystem(`拉取模型失败: ${err.message}`, "error");
        }
        return;
      }
      let spec = rest;
      if (!spec) {
        const opts = [];
        for (const p of this.runtime.config.providers) {
          const ready = isProviderExecutable(p);
          for (const m of p.models) {
            opts.push({
              value: `${p.id}:${m}`,
              label: `${p.id}:${m}`,
              badge: ready ? p.type : "no-key",
              description: p.baseUrl
            });
          }
        }
        spec = await this._openPicker({
          title: "选择模型（键入筛选，或运行 /model --fetch 拉取远程列表）",
          initialValue: `${this.runtime.provider?.id}:${this.runtime.model}`,
          options: opts
        });
        if (!spec) return;
      }
      try {
        const { provider, model } = this.runtime.setModel(spec);
        this.runtime.config.defaultProviderId = provider.id;
        this.runtime.config.defaultModel = model;
        saveConfig(this.runtime.config);
        this._showToast(`✦ 已切换模型为 ${provider.id}:${model}`);
      } catch (err) {
        this._addSystem(`切换模型失败: ${err.message}`, "error");
      }
      return;
    }
    if (cmd === "/compact") {
      this._showToast("正在压缩会话上下文…", 10000);
      try {
        const res = await this.runtime.compactNow();
        if (res.compacted) this._showToast(`✦ 压缩完成：已折叠 ${res.droppedCount} 条较早消息`);
        else this._showToast("当前会话较短，无需压缩");
      } catch (err) {
        this._addSystem(`压缩失败: ${err.message}`, "error");
      }
      return;
    }
    if (cmd === "/enhance") {
      if (!rest) {
        this._addSystem("用法: /enhance <你想优化的提示词草稿>", "info");
        return;
      }
      this._showToast("正在增强提示词…", 10000);
      try {
        const enhanced = await this.runtime.enhance(rest);
        this._showToast("");
        this.blocks.push({ id: this._newId(), kind: "assistant", markdown: `### ✦ 增强后的提示词\n\n${enhanced}`, footer: "" });
        this.render();
        const act = await this._openPicker({
          title: "是否立即执行增强后的提示词？",
          searchable: false,
          options: [
            { value: "run", label: "立即执行", badge: "Enter" },
            { value: "cancel", label: "取消", badge: "Esc" }
          ]
        });
        if (act === "run") void this._executeAgentTurn(enhanced);
      } catch (err) {
        this._addSystem(`增强失败: ${err.message}`, "error");
      }
      return;
    }
    if (cmd === "/sessions") {
      if (this.runtime.session.inMemory) return this._showToast('--no-session 模式下不能切换到磁盘会话');
      const list = listSessions(this.runtime.cwd, { limit: 25 });
      if (!list.length) {
        this._showToast("当前工作区暂无历史会话");
        return;
      }
      const picked = await this._openPicker({
        title: "切换或恢复工作区会话",
        initialValue: this.runtime.session.id,
        options: list.map((s) => ({
          value: s.id,
          label: `${s.id}  ${s.title}`,
          badge: s.id === this.runtime.session.id ? "当前" : `${s.messageCount} msgs`,
          description: s.updatedAt.slice(0, 19).replace("T", " ")
        }))
      });
      if (picked && picked !== this.runtime.session.id) {
        const file = resolveSessionFile(picked, this.runtime.cwd);
        if (file) {
          this.runtime.session = Session.loadFromFile(file, { cwd: this.runtime.cwd });
          this.runtime.permissionGate.allowedTools.clear();
          this.sessionDiffs = [];
          this._initWelcomeBlock();
          this._showToast(`✦ 已切换到会话 ${this.runtime.session.id} (${this.runtime.session.messages.length} msgs)`);
        }
      }
      return;
    }
    if (cmd === "/fork") {
      this.runtime.session = Session.forkFrom(this.runtime.session, { cwd: this.runtime.cwd });
      this.runtime.permissionGate.allowedTools.clear();
      this.sessionDiffs = [];
      this._showToast(`✦ 已分支出新会话: ${this.runtime.session.id}`);
      return;
    }
    if (cmd === "/new") {
      this.runtime.session = Session.create({ cwd: this.runtime.cwd, inMemory: this.runtime.session.inMemory });
      this.runtime.permissionGate.allowedTools.clear();
      this._initWelcomeBlock();
      this.sessionDiffs = [];
      this.focusId = null;
      this.focusArea = "composer";
      this._showToast(`✦ 已创建全新会话: ${this.runtime.session.id}`);
      return;
    }
    if (cmd === "/index") {
      if (!this.runtime.codebaseIndex) {
        this._showToast("本地代码索引已禁用（--no-index）");
        return;
      }
      const force = rest === "rebuild";
      const stats = await this.runtime.codebaseIndex.build({ force });
      this.indexStats = stats;
      this._showToast(`✦ 索引完成: ${stats.totalFiles} 文件（更新 ${stats.indexed}，耗时 ${stats.elapsedMs}ms）`);
      return;
    }
    if (cmd === "/mcp") {
      const list = this.runtime.mcpManager ? this.runtime.mcpManager.listStatuses() : [];
      if (!list.length) {
        this._addSystem("未配置 MCP 服务器（可在 ~/.dimo-code/cli-config.json 或项目 .mcp.json 中添加）。", "info");
      } else {
        const lines = list.map((m) => `• ${m.name}: ${m.connected ? `已连接 (${m.tools} tools)` : `失败: ${m.error}`}`);
        this._addSystem(`MCP 服务器状态:\n${lines.join("\n")}`, "info");
      }
      return;
    }
    if (cmd === "/rules") {
      if (!this.runtime.rules.length) {
        this._addSystem("未发现工作区规则（支持 AGENTS.md / CLAUDE.md / .dimo-code/rules/*.md）。", "info");
      } else {
        const lines = this.runtime.rules.map((r) => `• ${r.name} (${r.scope}) — ${r.path}`);
        this._addSystem(`已加载 Rules (${this.runtime.rules.length}):\n${lines.join("\n")}`, "info");
      }
      return;
    }
    if (cmd === "/skills") {
      if (!this.runtime.skills.length) {
        this._addSystem("未发现 Skills。", "info");
      } else {
        const lines = this.runtime.skills.map((s) => `• ${s.name} (${s.scope}) — ${s.description || s.path}`);
        this._addSystem(`可用 Skills (${this.runtime.skills.length}):\n${lines.join("\n")}\n\n用法: /skill <name> <任务>`, "info");
      }
      return;
    }
    if (cmd === "/skill") {
      const [skillName, ...taskParts] = rest.split(/\s+/);
      const skill = this.runtime.skills.find((s) => s.name === skillName);
      if (!skill) {
        this._addSystem(`未找到 Skill "${skillName || ""}"，运行 /skills 查看列表。`, "error");
        return;
      }
      const prompt = `Follow skill "${skill.name}" (${skill.path}):\n\n${skill.body}\n\n---\nTask: ${taskParts.join(" ") || "Execute this skill for the current workspace."}`;
      void this._executeAgentTurn(prompt);
      return;
    }
    if (cmd === "/tasks") {
      this._addSystem(this.runtime.taskStore ? this.runtime.taskStore.formatMarkdown() : "无任务", "info");
      return;
    }
    if (cmd === "/usage") {
      const recs = readRecentUsageRecords({ maxRecords: 500 });
      const sum = summarizeUsage(recs);
      this._addSystem(
        `Dimo Code 共享用量统计 (~/.dimo-code/usage.jsonl)\n` +
        `  调用次数: ${sum.calls}  ·  缓存命中率: ${(sum.cacheHitRate * 100).toFixed(1)}%  ·  估算费用: $${sum.totalCost.toFixed(4)}\n` +
        `  总输入: ${formatTokens(sum.totalInput)} (缓存 ${formatTokens(sum.totalCached)})  ·  总输出: ${formatTokens(sum.totalOutput)}`,
        "info"
      );
      return;
    }
    if (cmd === "/config") {
      this._addSystem(`配置文件: ${getConfigPath()}\n${JSON.stringify(redactConfigForDisplay(this.runtime.config), null, 2)}`, "info");
      return;
    }

    this._addSystem(`未知指令: ${cmd}（输入 /help 查看列表）`, "warn");
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    this.abortController?.abort();
    this._stopTicker();
    if (this.toastTimer) clearTimeout(this.toastTimer);
    this.input.removeListener("data", this._onData);
    if (typeof this.output.removeListener === "function") {
      this.output.removeListener("resize", this._onResize);
    }
    process.removeListener("SIGTERM", this._onSignal);
    leaveAltScreen(this.input, this.output);
    this._resolveExit?.();
  }

  run() {
    this._initWelcomeBlock();

    // Wire permission approval modal directly into the full-screen UI
    this.runtime.permissionGate.promptApproval = async ({ toolName, preview, diff }) => {
      if (diff) preview += ' · 摘要: ' + diff.split('\n').slice(3, 7).join(' ').replace(/[\x00-\x1f\x7f]/g, '').slice(0, 160);
      const picked = await this._openPicker({
        title: `⚠ 请求执行权限: ${toolName}`,
        subtitle: preview,
        searchable: false,
        hotkeys: { y: "allow", a: "allow_tool", A: "allow_all", n: "deny" },
        options: [
          { value: "allow", label: "允许执行一次", badge: "y", description: `仅本次放行 ${toolName}` },
          { value: "allow_tool", label: `本次会话始终放行 ${toolName}`, badge: "a", description: "当前会话内不再重复询问此工具" },
          { value: "allow_all", label: "开启全自动模式 (Auto)", badge: "A", description: "后续所有工具自动执行（/confirm 可切回）" },
          { value: "deny", label: "拒绝执行", badge: "n", description: "阻止本次调用并告知模型" }
        ]
      });
      if (picked === "allow_all") {
        this._showToast("⚡ 已切换为全自动执行模式（/confirm 可切回）");
        return "allow_all";
      }
      if (picked === "allow_tool") {
        this._showToast(`✓ 本次会话已放行工具 ${toolName}`);
        return "allow_tool";
      }
      if (picked === "allow") return "allow";
      return { approved: false, reason: "User declined via interactive prompt." };
    };

    this._onData = (chunk) => {
      for (const ev of parseRawKeys(chunk, this.parseState)) {
        if (this.closed) return;
        this._handleKey(ev);
      }
    };
    this._onResize = () => {
      this.frame.invalidate();
      this.render();
    };
    this._onSignal = () => this.close();

    return new Promise((resolve) => {
      this._resolveExit = resolve;
      enterAltScreen(this.input, this.output, { mouse: this.mouseEnabled });
      this.input.on("data", this._onData);
      if (typeof this.output.on === "function") {
        this.output.on("resize", this._onResize);
      }
      process.once("SIGTERM", this._onSignal);
      this.render();

      if (this.initialPrompt || this.initialAttachments.length > 0) {
        void this._executeAgentTurn(this.initialPrompt, this.initialAttachments);
      }
    });
  }
}

export async function runInteractiveTui(runtime, { indexStats, initialPrompt = "", initialAttachments = [] } = {}) {
  const app = new FullScreenTuiApp(runtime, { indexStats, initialPrompt, initialAttachments });
  await app.run();
}
