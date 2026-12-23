import { truncateVisual } from "./width.js";

const useColor = () => Boolean(process.stdout.isTTY) && !process.env.NO_COLOR;

const wrap = (open, close) => (text) => (useColor() ? `\x1b[${open}m${text}\x1b[${close}m` : String(text));
const wrapBg = (open) => (text) =>
  useColor()
    ? `\x1b[${open}m${String(text).replace(/\x1b\[0m/g, `\x1b[0m\x1b[${open}m`)}\x1b[49m`
    : String(text);

export const c = {
  reset: (s) => (useColor() ? `\x1b[0m${s}\x1b[0m` : String(s)),
  bold: wrap("1", "22"),
  dim: wrap("2", "22"),
  italic: wrap("3", "23"),
  underline: wrap("4", "24"),
  red: wrap("31", "39"),
  green: wrap("32", "39"),
  yellow: wrap("33", "39"),
  blue: wrap("34", "39"),
  magenta: wrap("35", "39"),
  cyan: wrap("36", "39"),
  gray: wrap("90", "39"),
  brightWhite: wrap("97", "39"),
  bgDark: wrapBg("48;5;236"),
  bgCard: wrapBg("48;5;235"),
  bgModal: wrapBg("48;5;234"),
  bgFocus: wrapBg("48;5;237"),
  bgMatch: wrap("43;30", "49;39")
};

export function termWidth(fallback = 96) {
  return Math.min(120, Math.max(56, Number(process.stdout.columns) || fallback));
}

export function divider(char = "─") {
  return c.gray(char.repeat(termWidth()));
}

export function formatTokens(n) {
  const num = Number(n) || 0;
  if (num >= 1_000_000) return `${(num / 1_000_000).toFixed(2)}M`;
  if (num >= 1000) return `${(num / 1000).toFixed(1)}k`;
  return String(num);
}

export function formatDuration(ms) {
  const n = Number(ms) || 0;
  if (n < 1000) return `${n}ms`;
  return `${(n / 1000).toFixed(1)}s`;
}

export function colorizeDiff(diffText, maxLines = 40) {
  if (!diffText) return "";
  const lines = String(diffText).split("\n");
  const shown = lines.slice(0, maxLines).map((line) => {
    if (line.startsWith("+++") || line.startsWith("---")) return `    ${c.bold(line)}`;
    if (line.startsWith("@@")) return `    ${c.cyan(line)}`;
    if (line.startsWith("+")) return `    ${c.green(line)}`;
    if (line.startsWith("-")) return `    ${c.red(line)}`;
    return `    ${c.dim(line)}`;
  });
  if (lines.length > maxLines) {
    shown.push(`    ${c.gray(`... (+${lines.length - maxLines} 行 diff 省略)`)}`);
  }
  return shown.join("\n");
}

const FRAMES = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
let currentGlobalSpinner = null;

export function stopActiveSpinner() {
  if (currentGlobalSpinner) {
    const prev = currentGlobalSpinner;
    currentGlobalSpinner = null;
    prev.stop();
  }
}

/**
 * Singleton-guarded terminal spinner writing to stdout (unified stream with content,
 * zero leaked intervals, single-line CJK-safe truncation so it never wraps/corrupts).
 */
export function startSpinner(label, stream = process.stdout) {
  stopActiveSpinner();
  if (!stream?.isTTY) return { stop() {}, update() {} };

  let idx = 0;
  let text = String(label || "");
  let active = true;

  const render = () => {
    if (!active) return;
    const maxW = Math.max(24, (Number(stream.columns) || 80) - 4);
    const clipped = truncateVisual(text, maxW);
    stream.write(`\r\x1b[2K${c.cyan(FRAMES[idx % FRAMES.length])} ${c.dim(clipped)}`);
    idx++;
  };

  const handle = {
    isActive() {
      return active;
    },
    update(nextLabel) {
      text = String(nextLabel || "");
      if (active) render();
    },
    stop() {
      if (!active) return;
      active = false;
      clearInterval(timer);
      if (currentGlobalSpinner === handle) currentGlobalSpinner = null;
      stream.write("\r\x1b[2K");
    }
  };

  currentGlobalSpinner = handle;
  render();
  const timer = setInterval(render, 90);
  timer.unref();
  return handle;
}

export function updateOrStartSpinner(label, stream = process.stdout) {
  if (currentGlobalSpinner && currentGlobalSpinner.isActive()) {
    currentGlobalSpinner.update(label);
    return currentGlobalSpinner;
  }
  return startSpinner(label, stream);
}
