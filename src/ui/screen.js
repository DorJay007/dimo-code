import { visibleWidth } from "./width.js";

const SYNC_START = "\x1b[?2026h";
const SYNC_END = "\x1b[?2026l";
const ALT_SCREEN_ON = "\x1b[?1049h";
const ALT_SCREEN_OFF = "\x1b[?1049l";
const MOUSE_ON = "\x1b[?1000h\x1b[?1006h";
const MOUSE_OFF = "\x1b[?1006l\x1b[?1000l";
const BRACKET_PASTE_ON = "\x1b[?2004h";
const BRACKET_PASTE_OFF = "\x1b[?2004l";
const PASTE_START = "\x1b[200~";
const PASTE_END = "\x1b[201~";

/**
 * Flicker-free inline surface anchored below terminal scrollback.
 * Uses DEC synchronized output mode (2026) and remembers exact cursor row offset
 * so interactive widgets, multi-line composers, pickers, and status bars redraw smoothly
 * without sacrificing native scrollback or copy-paste.
 */
export class InlineSurface {
  constructor(output = process.stdout) {
    this.output = output;
    this.renderedLines = 0;
    this.cursorRow = 0;
  }

  render(lines, cursor = null) {
    const arr = Array.isArray(lines) ? lines : [];
    let buf = SYNC_START;

    // Move back up to top of previous frame and erase to bottom of screen
    if (this.cursorRow > 0) buf += `\x1b[${this.cursorRow}A`;
    buf += "\r\x1b[J";

    if (arr.length > 0) {
      buf += arr.join("\n");
    }

    const lastRow = Math.max(0, arr.length - 1);
    if (cursor && typeof cursor.row === "number" && typeof cursor.col === "number") {
      const targetRow = Math.min(lastRow, Math.max(0, cursor.row));
      const up = lastRow - targetRow;
      if (up > 0) buf += `\x1b[${up}A`;
      const targetCol = Math.max(0, cursor.col);
      buf += `\r${targetCol > 0 ? `\x1b[${targetCol}C` : ""}`;
      buf += "\x1b[?25h"; // show cursor
      this.cursorRow = targetRow;
    } else {
      buf += "\x1b[?25l"; // hide cursor during pickers/spinners
      this.cursorRow = lastRow;
    }

    this.renderedLines = arr.length;
    buf += SYNC_END;
    this.output.write(buf);
  }

  clear({ showCursor = true } = {}) {
    if (this.renderedLines === 0 && this.cursorRow === 0) {
      if (showCursor) this.output.write("\x1b[?25h");
      return;
    }
    let buf = SYNC_START;
    if (this.cursorRow > 0) buf += `\x1b[${this.cursorRow}A`;
    buf += "\r\x1b[J";
    if (showCursor) buf += "\x1b[?25h";
    buf += SYNC_END;
    this.output.write(buf);
    this.renderedLines = 0;
    this.cursorRow = 0;
  }
}

/**
 * Parses raw stdin byte streams into structured key events, handling:
 * - UTF-8 multi-byte characters (Chinese/Japanese/Emoji)
 * - Arrow keys, Home/End, Delete, Backspace, Tab, Escape
 * - Shift+Enter / Alt+Enter / Ctrl+J multi-line newlines
 * - Bracketed paste (multi-line paste emitted as a single `{ type: "paste", text }` event)
 */
export function parseRawKeys(chunkStr, state = { inPaste: false, pasteBuf: "" }) {
  const events = [];
  let s = String(chunkStr || "");

  while (s.length > 0) {
    if (state.inPaste) {
      const endIdx = s.indexOf(PASTE_END);
      if (endIdx === -1) {
        state.pasteBuf += s;
        return events;
      }
      state.pasteBuf += s.slice(0, endIdx);
      events.push({ type: "paste", text: state.pasteBuf });
      state.inPaste = false;
      state.pasteBuf = "";
      s = s.slice(endIdx + PASTE_END.length);
      continue;
    }

    if (s.startsWith(PASTE_START)) {
      state.inPaste = true;
      state.pasteBuf = "";
      s = s.slice(PASTE_START.length);
      continue;
    }

    // Kitty / CSI-u Ctrl+V or Cmd+V -> clipboard paste
    if (s.startsWith("\x1b[118;5u") || s.startsWith("\x1b[118;9u") || s.startsWith("\x1b[86;5u")) {
      const len = s.startsWith("\x1b[86;5u") ? 7 : 8;
      events.push({ type: "ctrl_v" });
      s = s.slice(len);
      continue;
    }

    // Kitty / CSI-u Shift+Enter or Ctrl+Enter
    if (s.startsWith("\x1b[13;2u") || s.startsWith("\x1b[13;5u") || s.startsWith("\x1b[27;2;13~")) {
      const len = s.startsWith("\x1b[27;2;13~") ? 10 : 7;
      events.push({ type: "newline" });
      s = s.slice(len);
      continue;
    }

    // Alt+Enter
    if (s.startsWith("\x1b\r") || s.startsWith("\x1b\n")) {
      events.push({ type: "newline" });
      s = s.slice(2);
      continue;
    }

    // SGR mouse events (\x1b[<btn;col;rowM or m)
    const mouse = s.match(/^\x1b\[<(\d+);(\d+);(\d+)([Mm])/);
    if (mouse) {
      const btn = Number(mouse[1]);
      const col = Number(mouse[2]);
      const row = Number(mouse[3]);
      const kind = mouse[4];
      if (btn === 64) {
        events.push({ type: "mouse_wheel_up", col, row });
      } else if (btn === 65) {
        events.push({ type: "mouse_wheel_down", col, row });
      } else if (btn === 0 && kind === "M") {
        events.push({ type: "mouse_click", col, row });
      }
      s = s.slice(mouse[0].length);
      continue;
    }

    // Legacy X10 mouse fallback (\x1b[M + 3 raw bytes)
    if (s.startsWith("\x1b[M") && s.length >= 6) {
      const btn = s.charCodeAt(3) - 32;
      const col = s.charCodeAt(4) - 32;
      const row = s.charCodeAt(5) - 32;
      if (btn === 64) events.push({ type: "mouse_wheel_up", col, row });
      else if (btn === 65) events.push({ type: "mouse_wheel_down", col, row });
      else if (btn === 0) events.push({ type: "mouse_click", col, row });
      s = s.slice(6);
      continue;
    }

    // Standard CSI sequences
    const csi = s.match(/^\x1b\[([0-9;]*[A-Za-z~])/);
    if (csi) {
      const seq = csi[1];
      if (seq === "A") events.push({ type: "up" });
      else if (seq === "B") events.push({ type: "down" });
      else if (seq === "C") events.push({ type: "right" });
      else if (seq === "D") events.push({ type: "left" });
      else if (seq === "H" || seq === "1~" || seq === "7~") events.push({ type: "home" });
      else if (seq === "F" || seq === "4~" || seq === "8~") events.push({ type: "end" });
      else if (seq === "3~") events.push({ type: "delete" });
      else if (seq === "5~") events.push({ type: "page_up" });
      else if (seq === "6~") events.push({ type: "page_down" });
      else if (seq === "Z") events.push({ type: "shift_tab" });
      s = s.slice(csi[0].length);
      continue;
    }

    // SS3 arrow / home / end (some terminals)
    const ss3 = s.match(/^\x1bO([A-Za-z])/);
    if (ss3) {
      const ch = ss3[1];
      if (ch === "A") events.push({ type: "up" });
      else if (ch === "B") events.push({ type: "down" });
      else if (ch === "C") events.push({ type: "right" });
      else if (ch === "D") events.push({ type: "left" });
      else if (ch === "H") events.push({ type: "home" });
      else if (ch === "F") events.push({ type: "end" });
      s = s.slice(ss3[0].length);
      continue;
    }

    // Standalone Escape
    if (s === "\x1b") {
      events.push({ type: "escape" });
      s = "";
      continue;
    }
    if (s.startsWith("\x1b")) {
      // Unknown alt-chord: skip 2 chars safely
      s = s.slice(2);
      continue;
    }

    const ch = s[0];
    const code = ch.charCodeAt(0);
    if (ch === "\r") {
      events.push({ type: "enter" });
      s = s.slice(1);
    } else if (ch === "\n") {
      // Ctrl+J sends LF (0x0a) -> insert newline in multi-line composer
      events.push({ type: "newline" });
      s = s.slice(1);
    } else if (ch === "\t") {
      events.push({ type: "tab" });
      s = s.slice(1);
    } else if (code === 127 || code === 8) {
      events.push({ type: "backspace" });
      s = s.slice(1);
    } else if (code === 3) {
      events.push({ type: "ctrl_c" });
      s = s.slice(1);
    } else if (code === 4) {
      events.push({ type: "ctrl_d" });
      s = s.slice(1);
    } else if (code === 1) {
      events.push({ type: "home" }); // Ctrl+A
      s = s.slice(1);
    } else if (code === 5) {
      events.push({ type: "ctrl_e" }); // Ctrl+E
      s = s.slice(1);
    } else if (code === 7) {
      events.push({ type: "ctrl_g" }); // Ctrl+G (view diffs)
      s = s.slice(1);
    } else if (code === 11) {
      events.push({ type: "ctrl_k" });
      s = s.slice(1);
    } else if (code === 12) {
      events.push({ type: "ctrl_l" });
      s = s.slice(1);
    } else if (code === 15) {
      events.push({ type: "ctrl_o" }); // Ctrl+O
      s = s.slice(1);
    } else if (code === 20) {
      events.push({ type: "ctrl_t" }); // Ctrl+T
      s = s.slice(1);
    } else if (code === 21) {
      events.push({ type: "ctrl_u" });
      s = s.slice(1);
    } else if (code === 22) {
      events.push({ type: "ctrl_v" }); // Ctrl+V (paste clipboard image/file/text)
      s = s.slice(1);
    } else if (code === 23) {
      events.push({ type: "ctrl_w" });
      s = s.slice(1);
    } else if (code === 24) {
      events.push({ type: "ctrl_x" }); // Ctrl+X
      s = s.slice(1);
    } else if (code === 25) {
      events.push({ type: "ctrl_y" }); // Ctrl+Y
      s = s.slice(1);
    } else if (code < 32) {
      s = s.slice(1);
    } else {
      // Grab full Unicode grapheme/code point (including surrogate pairs)
      const cp = s.codePointAt(0);
      const glyph = String.fromCodePoint(cp);
      events.push({ type: "char", text: glyph });
      s = s.slice(glyph.length);
    }
  }
  return events;
}

export function enableRawTerminal(input = process.stdin, output = process.stdout) {
  if (input.isTTY && typeof input.setRawMode === "function") {
    input.setRawMode(true);
  }
  input.setEncoding("utf8");
  input.resume();
  if (output.isTTY) output.write(BRACKET_PASTE_ON);
}

export function disableRawTerminal(input = process.stdin, output = process.stdout) {
  if (output.isTTY) output.write(`${BRACKET_PASTE_OFF}\x1b[?25h`);
  if (input.isTTY && typeof input.setRawMode === "function") {
    try { input.setRawMode(false); } catch {}
  }
  input.pause();
}

export function enterAltScreen(input = process.stdin, output = process.stdout, { mouse = true } = {}) {
  if (input.isTTY && typeof input.setRawMode === "function") {
    input.setRawMode(true);
  }
  input.setEncoding("utf8");
  input.resume();
  if (output.isTTY) {
    output.write(`${ALT_SCREEN_ON}${BRACKET_PASTE_ON}${mouse ? MOUSE_ON : ""}\x1b[2J\x1b[H`);
  }
}

export function setMouseTracking(output = process.stdout, enabled = true) {
  if (output.isTTY) {
    output.write(enabled ? MOUSE_ON : MOUSE_OFF);
  }
}

export function leaveAltScreen(input = process.stdin, output = process.stdout) {
  if (output.isTTY) {
    output.write(`${MOUSE_OFF}${BRACKET_PASTE_OFF}\x1b[?25h${ALT_SCREEN_OFF}`);
  }
  if (input.isTTY && typeof input.setRawMode === "function") {
    try { input.setRawMode(false); } catch {}
  }
  input.pause();
}

/**
 * Flicker-free synchronized full-screen frame painter for alternate-screen TUI.
 * Position changed rows absolutely. Invalidate after resize or external redraws.
 */
export class FullScreenFrame {
  constructor(output = process.stdout) {
    this.output = output;
    this.invalidate();
  }

  invalidate() {
    this.previous = null;
    this.cursor = null;
  }

  paint(rows, cursor = null) {
    const previous = this.previous;
    let buf = previous && previous.length > rows.length ? "\x1b[2J" : "";
    for (let i = 0; i < rows.length; i++) {
      if (previous?.length === rows.length && previous[i] === rows[i]) continue;
      buf += `\x1b[${i + 1};1H${rows[i]}\x1b[K`;
    }
    let position = "";
    if (cursor && typeof cursor.row === "number" && typeof cursor.col === "number") {
      const r = Math.max(1, Math.min(rows.length, cursor.row + 1));
      const col = Math.max(1, cursor.col + 1);
      position = `\x1b[${r};${col}H\x1b[?25h`;
    }
    if (!buf && position === this.cursor) return;
    this.output.write(`${SYNC_START}\x1b[?25l${buf}${position}${SYNC_END}`);
    this.previous = rows.slice();
    this.cursor = position;
  }
}

export function clampStatusBar(leftText, rightText, width) {
  const rw = visibleWidth(rightText);
  const lw = visibleWidth(leftText);
  const gap = Math.max(1, width - lw - rw);
  return `${leftText}${" ".repeat(gap)}${rightText}`;
}
