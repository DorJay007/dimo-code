import { c } from "./ansi.js";
import { InlineSurface, disableRawTerminal, enableRawTerminal, parseRawKeys } from "./screen.js";
import { padEndVisual, truncateVisual, visibleWidth, wrapLineWithMap } from "./width.js";

/**
 * Interactive Up/Down arrow-key option picker with optional incremental type-to-filter.
 * Returns the selected option's `value`, or `null` if cancelled via Escape / Ctrl+C.
 */
export function selectOptionMenu({
  title = "Select option",
  subtitle = "",
  options = [],
  initialValue = null,
  searchable = true,
  input = process.stdin,
  output = process.stdout
} = {}) {
  if (!options.length) return Promise.resolve(null);
  return new Promise((resolve) => {
    const surface = new InlineSurface(output);
    const parseState = { inPaste: false, pasteBuf: "" };
    let query = "";
    let filtered = [...options];
    let selectedIdx = Math.max(0, options.findIndex((o) => o.value === initialValue));

    const refilter = () => {
      const q = query.trim().toLowerCase();
      filtered = q
        ? options.filter(
            (o) =>
              String(o.label || "").toLowerCase().includes(q) ||
              String(o.description || "").toLowerCase().includes(q) ||
              String(o.value || "").toLowerCase().includes(q)
          )
        : [...options];
      if (selectedIdx >= filtered.length) selectedIdx = Math.max(0, filtered.length - 1);
    };

    const render = () => {
      const w = Math.min(120, Math.max(56, Number(output?.columns || process.stdout.columns) || 96));
      const inner = Math.max(40, w - 4);
      const lines = [];
      lines.push(c.cyan(`╭─ ${c.bold(title)} ${"─".repeat(Math.max(2, inner - visibleWidth(title) - 2))}╮`));
      if (subtitle) {
        lines.push(`${c.cyan("│")} ${padEndVisual(c.dim(truncateVisual(subtitle, inner)), inner)} ${c.cyan("│")}`);
      }
      if (searchable) {
        const filterLine = query
          ? `${c.gray("筛选:")} ${c.brightWhite(query)}${c.cyan("▎")}`
          : c.dim("↑/↓ 选择 · Enter 确认 · 输入关键词筛选 · Esc 取消");
        lines.push(`${c.cyan("│")} ${padEndVisual(truncateVisual(filterLine, inner), inner)} ${c.cyan("│")}`);
      }
      lines.push(c.cyan(`├${"─".repeat(inner + 2)}┤`));

      const maxVisible = 10;
      const start = Math.max(0, Math.min(selectedIdx - Math.floor(maxVisible / 2), Math.max(0, filtered.length - maxVisible)));
      const slice = filtered.slice(start, start + maxVisible);

      if (!slice.length) {
        lines.push(`${c.cyan("│")} ${padEndVisual(c.yellow("  无匹配项"), inner)} ${c.cyan("│")}`);
      } else {
        for (let i = 0; i < slice.length; i++) {
          const item = slice[i];
          const active = start + i === selectedIdx;
          const marker = active ? c.cyan("▸ ") : "  ";
          const badge = item.badge ? ` ${c.gray(`[${item.badge}]`)}` : "";
          const labelPart = active ? c.bold(c.brightWhite(item.label)) : item.label;
          const descBudget = Math.max(0, inner - visibleWidth(marker) - visibleWidth(item.label) - visibleWidth(badge) - 4);
          const descPart = item.description && descBudget > 6
            ? `  ${c.dim(truncateVisual(item.description, descBudget))}`
            : "";
          const row = `${marker}${labelPart}${badge}${descPart}`;
          lines.push(`${c.cyan("│")} ${padEndVisual(row, inner)} ${c.cyan("│")}`);
        }
      }

      if (filtered.length > maxVisible) {
        lines.push(`${c.cyan("│")} ${padEndVisual(c.gray(`  (${selectedIdx + 1}/${filtered.length})`), inner)} ${c.cyan("│")}`);
      }
      lines.push(c.cyan(`╰${"─".repeat(inner + 2)}╯`));
      surface.render(lines, null);
    };

    const onResize = () => render();

    const finish = (val) => {
      input.removeListener("data", onData);
      if (typeof output.removeListener === "function") output.removeListener("resize", onResize);
      surface.clear({ showCursor: true });
      disableRawTerminal(input, output);
      resolve(val);
    };

    const onData = (chunk) => {
      for (const ev of parseRawKeys(chunk, parseState)) {
        if (ev.type === "escape" || ev.type === "ctrl_c" || ev.type === "ctrl_d") {
          finish(null);
          return;
        }
        if (ev.type === "enter") {
          finish(filtered[selectedIdx]?.value ?? null);
          return;
        }
        if (ev.type === "up") {
          if (filtered.length) selectedIdx = (selectedIdx - 1 + filtered.length) % filtered.length;
        } else if (ev.type === "down" || ev.type === "tab") {
          if (filtered.length) selectedIdx = (selectedIdx + 1) % filtered.length;
        } else if (ev.type === "backspace" && searchable && query.length > 0) {
          const arr = Array.from(query);
          arr.pop();
          query = arr.join("");
          refilter();
        } else if (ev.type === "char" && searchable) {
          query += ev.text;
          refilter();
        }
      }
      render();
    };

    enableRawTerminal(input, output);
    input.on("data", onData);
    if (typeof output.on === "function") output.on("resize", onResize);
    render();
  });
}

/**
 * Multi-line CJK-aware composer with bracketed paste, command history,
 * live `/` slash-command autocomplete dropdown, and pinned bottom status bar.
 */
export function readComposerInput({
  history = [],
  slashCommands = [],
  getStatusBar = () => "",
  placeholder = "输入任务开始对话 · Shift+Enter / Ctrl+J 换行 · / 查看指令",
  input = process.stdin,
  output = process.stdout
} = {}) {
  return new Promise((resolve) => {
    const surface = new InlineSurface(output);
    const parseState = { inPaste: false, pasteBuf: "" };

    let chars = []; // Unicode code-point array for accurate CJK editing
    let cursor = 0;
    let historyIdx = history.length;
    let draftSaved = "";
    let acIdx = 0;

    const getText = () => chars.join("");
    const setText = (str) => {
      chars = Array.from(String(str || ""));
      cursor = chars.length;
    };

    const getAutocomplete = () => {
      const text = getText();
      if (!text.startsWith("/") || text.includes("\n") || text.includes(" ")) return [];
      const prefix = text.toLowerCase();
      return slashCommands.filter((item) => item.cmd.toLowerCase().startsWith(prefix)).slice(0, 7);
    };

    const render = () => {
      const w = Math.min(120, Math.max(56, Number(output?.columns || process.stdout.columns) || 100));
      const inner = Math.max(40, w - 4);
      const contentWidth = Math.max(20, inner - 2); // leave room for "❯ " / "  "
      const text = getText();
      const logicalLines = text.split("\n");

      // Map character cursor index to (logicalLine, colInLogicalLine)
      let rem = cursor;
      let curLogLine = 0;
      let curLogCol = 0;
      for (let i = 0; i < logicalLines.length; i++) {
        const len = Array.from(logicalLines[i]).length;
        if (rem <= len) {
          curLogLine = i;
          curLogCol = rem;
          break;
        }
        rem -= len + 1; // +1 for '\n'
      }

      const topLabel = " dimo-code ";
      const frame = [];
      frame.push(c.gray(`╭─${c.cyan(c.bold(topLabel))}${"─".repeat(Math.max(2, inner - visibleWidth(topLabel) + 1))}╮`));

      let cursorVisualRow = 1;
      let cursorVisualCol = 4; // "│ ❯ "

      if (text.length === 0) {
        const ph = `${c.cyan("❯")} ${c.dim(truncateVisual(placeholder, contentWidth))}`;
        frame.push(`${c.gray("│")} ${padEndVisual(ph, inner)} ${c.gray("│")}`);
        cursorVisualRow = 1;
        cursorVisualCol = 4;
      } else {
        for (let li = 0; li < logicalLines.length; li++) {
          const wrapped = wrapLineWithMap(logicalLines[li], contentWidth);
          for (let wi = 0; wi < wrapped.length; wi++) {
            const row = wrapped[wi];
            const prefix = li === 0 && wi === 0 ? `${c.cyan("❯")} ` : "  ";
            const rowIndexInFrame = frame.length;
            frame.push(`${c.gray("│")} ${padEndVisual(`${prefix}${row.text}`, inner)} ${c.gray("│")}`);

            if (li === curLogLine) {
              const isLastWrap = wi === wrapped.length - 1;
              if (curLogCol >= row.start && (curLogCol < row.end || (isLastWrap && curLogCol <= row.end))) {
                const sub = Array.from(logicalLines[li]).slice(row.start, curLogCol).join("");
                cursorVisualRow = rowIndexInFrame;
                cursorVisualCol = 4 + visibleWidth(sub);
              }
            }
          }
        }
      }

      frame.push(c.gray(`╰${"─".repeat(inner + 2)}╯`));

      // Slash command autocomplete popup
      const matches = getAutocomplete();
      if (matches.length > 0) {
        if (acIdx >= matches.length) acIdx = 0;
        for (let i = 0; i < matches.length; i++) {
          const item = matches[i];
          const active = i === acIdx;
          const prefix = active ? c.cyan("  ▸ ") : "    ";
          const cmdTxt = active ? c.bold(c.cyan(item.cmd.padEnd(16))) : c.dim(item.cmd.padEnd(16));
          const descTxt = truncateVisual(item.desc, Math.max(12, w - 24));
          frame.push(`${prefix}${cmdTxt} ${c.dim(descTxt)}`);
        }
      }

      // Live pinned bottom status bar
      const status = getStatusBar(w);
      if (status) {
        frame.push(` ${truncateVisual(status, w - 2)}`);
      }

      surface.render(frame, { row: cursorVisualRow, col: cursorVisualCol });
    };

    const onResize = () => render();

    const finish = (result) => {
      input.removeListener("data", onData);
      if (typeof output.removeListener === "function") output.removeListener("resize", onResize);
      surface.clear({ showCursor: true });
      disableRawTerminal(input, output);
      resolve(result);
    };

    const onData = (chunk) => {
      for (const ev of parseRawKeys(chunk, parseState)) {
        const matches = getAutocomplete();

        if (ev.type === "ctrl_c") {
          if (chars.length > 0) {
            chars = [];
            cursor = 0;
          } else {
            finish({ action: "sigint", text: "" });
            return;
          }
        } else if (ev.type === "ctrl_d") {
          if (chars.length === 0) {
            finish({ action: "eof", text: "" });
            return;
          }
        } else if (ev.type === "ctrl_l") {
          output.write("\x1b[2J\x1b[H");
        } else if (ev.type === "enter") {
          if (matches.length > 0 && getText().startsWith("/") && !getText().includes(" ")) {
            const picked = matches[acIdx]?.cmd;
            if (picked && picked !== getText()) {
              setText(picked + (matches[acIdx]?.takesArg ? " " : ""));
              if (!matches[acIdx]?.takesArg) {
                finish({ action: "submit", text: picked });
                return;
              }
              continue;
            }
          }
          const raw = getText();
          // Trailing backslash inserts newline (convenient fallback if terminal swallows Shift+Enter)
          if (raw.endsWith("\\")) {
            chars.pop();
            chars.push("\n");
            cursor = chars.length;
          } else {
            finish({ action: "submit", text: raw });
            return;
          }
        } else if (ev.type === "newline") {
          chars.splice(cursor, 0, "\n");
          cursor += 1;
        } else if (ev.type === "paste") {
          const normalized = String(ev.text || "").replace(/\r\n/g, "\n").replace(/\r/g, "\n");
          const pasted = Array.from(normalized);
          chars.splice(cursor, 0, ...pasted);
          cursor += pasted.length;
        } else if (ev.type === "tab") {
          if (matches.length > 0) {
            const picked = matches[acIdx];
            setText(picked.cmd + (picked.takesArg ? " " : ""));
          }
        } else if (ev.type === "left") {
          if (cursor > 0) cursor -= 1;
        } else if (ev.type === "right") {
          if (cursor < chars.length) cursor += 1;
        } else if (ev.type === "home") {
          while (cursor > 0 && chars[cursor - 1] !== "\n") cursor -= 1;
        } else if (ev.type === "end" || ev.type === "ctrl_e") {
          while (cursor < chars.length && chars[cursor] !== "\n") cursor += 1;
        } else if (ev.type === "up") {
          if (matches.length > 0) {
            acIdx = (acIdx - 1 + matches.length) % matches.length;
          } else if (history.length > 0 && historyIdx > 0) {
            if (historyIdx === history.length) draftSaved = getText();
            historyIdx -= 1;
            setText(history[historyIdx]);
          }
        } else if (ev.type === "down") {
          if (matches.length > 0) {
            acIdx = (acIdx + 1) % matches.length;
          } else if (historyIdx < history.length) {
            historyIdx += 1;
            setText(historyIdx === history.length ? draftSaved : history[historyIdx]);
          }
        } else if (ev.type === "backspace") {
          if (cursor > 0) {
            chars.splice(cursor - 1, 1);
            cursor -= 1;
          }
        } else if (ev.type === "delete") {
          if (cursor < chars.length) {
            chars.splice(cursor, 1);
          }
        } else if (ev.type === "ctrl_u") {
          let start = cursor;
          while (start > 0 && chars[start - 1] !== "\n") start -= 1;
          chars.splice(start, cursor - start);
          cursor = start;
        } else if (ev.type === "ctrl_k") {
          let end = cursor;
          while (end < chars.length && chars[end] !== "\n") end += 1;
          chars.splice(cursor, end - cursor);
        } else if (ev.type === "ctrl_w") {
          let start = cursor;
          while (start > 0 && /\s/.test(chars[start - 1])) start -= 1;
          while (start > 0 && !/\s/.test(chars[start - 1])) start -= 1;
          chars.splice(start, cursor - start);
          cursor = start;
        } else if (ev.type === "char") {
          chars.splice(cursor, 0, ev.text);
          cursor += 1;
          acIdx = 0;
        }
      }
      render();
    };

    enableRawTerminal(input, output);
    input.on("data", onData);
    if (typeof output.on === "function") output.on("resize", onResize);
    render();
  });
}
