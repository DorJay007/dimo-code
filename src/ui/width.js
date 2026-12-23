const ANSI_RE = /\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)/g;

export function stripAnsi(str) {
  return String(str ?? "").replace(ANSI_RE, "");
}

/**
 * Terminal cell width for a single Unicode code point (handles CJK, fullwidth, combining, emoji).
 */
export function codePointWidth(cp) {
  if (cp === 0) return 0;
  if (cp < 32 || (cp >= 0x7f && cp < 0xa0)) return 0;
  // Combining diacritical marks & variation selectors & ZWJ
  if (
    (cp >= 0x0300 && cp <= 0x036f) ||
    (cp >= 0x1ab0 && cp <= 0x1aff) ||
    (cp >= 0x1dc0 && cp <= 0x1dff) ||
    (cp >= 0x20d0 && cp <= 0x20ff) ||
    (cp >= 0xfe00 && cp <= 0xfe0f) ||
    (cp >= 0xfe20 && cp <= 0xfe2f) ||
    cp === 0x200d
  ) {
    return 0;
  }
  // East Asian Wide / Fullwidth & common Emoji blocks
  if (
    cp >= 0x1100 &&
    (cp <= 0x115f ||
      cp === 0x2329 ||
      cp === 0x232a ||
      (cp >= 0x2e80 && cp <= 0x303e) ||
      (cp >= 0x3040 && cp <= 0xa4cf) ||
      (cp >= 0xac00 && cp <= 0xd7a3) ||
      (cp >= 0xf900 && cp <= 0xfaff) ||
      (cp >= 0xfe10 && cp <= 0xfe19) ||
      (cp >= 0xfe30 && cp <= 0xfe6f) ||
      (cp >= 0xff00 && cp <= 0xff60) ||
      (cp >= 0xffe0 && cp <= 0xffe6) ||
      (cp >= 0x1f300 && cp <= 0x1faf8) ||
      (cp >= 0x20000 && cp <= 0x3fffd))
  ) {
    return 2;
  }
  // Common Emoji_Presentation symbols in BMP (U+2300..U+2BFF) that render double-width
  if (
    cp === 0x231a ||
    cp === 0x231b ||
    (cp >= 0x23e9 && cp <= 0x23ec) ||
    cp === 0x23f0 ||
    cp === 0x23f3 ||
    cp === 0x25fd ||
    cp === 0x25fe ||
    cp === 0x2614 ||
    cp === 0x2615 ||
    (cp >= 0x2648 && cp <= 0x2653) ||
    cp === 0x267f ||
    cp === 0x2693 ||
    cp === 0x26a1 ||
    cp === 0x26aa ||
    cp === 0x26ab ||
    cp === 0x26bd ||
    cp === 0x26be ||
    cp === 0x26c4 ||
    cp === 0x26c5 ||
    cp === 0x26ce ||
    cp === 0x26d4 ||
    cp === 0x26ea ||
    cp === 0x26f2 ||
    cp === 0x26f3 ||
    cp === 0x26f5 ||
    cp === 0x26fa ||
    cp === 0x26fd ||
    cp === 0x2705 ||
    cp === 0x270a ||
    cp === 0x270b ||
    cp === 0x2728 ||
    cp === 0x274c ||
    cp === 0x274e ||
    (cp >= 0x2753 && cp <= 0x2755) ||
    cp === 0x2757 ||
    (cp >= 0x2795 && cp <= 0x2797) ||
    cp === 0x27b0 ||
    cp === 0x27bf ||
    cp === 0x2b1b ||
    cp === 0x2b1c ||
    cp === 0x2b50 ||
    cp === 0x2b55
  ) {
    return 2;
  }
  return 1;
}

export function visibleWidth(str) {
  const plain = stripAnsi(str);
  const chars = Array.from(plain);
  let w = 0;
  for (let i = 0; i < chars.length; i++) {
    const cp = chars[i].codePointAt(0);
    let cw = codePointWidth(cp);
    // Text-presentation symbols followed by VS16 (U+FE0F, e.g. ⚠️) widen to 2 cells
    if (cw === 1 && i + 1 < chars.length && chars[i + 1].codePointAt(0) === 0xfe0f) {
      cw = 2;
    }
    w += cw;
  }
  return w;
}

export function truncateVisual(str, maxWidth, suffix = "…") {
  const s = String(str ?? "");
  if (maxWidth <= 0) return "";
  if (visibleWidth(s) <= maxWidth) return s;
  const suffixW = visibleWidth(suffix);
  const budget = Math.max(0, maxWidth - suffixW);
  const plain = stripAnsi(s);
  let out = "";
  let w = 0;
  for (const ch of plain) {
    const cw = codePointWidth(ch.codePointAt(0));
    if (w + cw > budget) break;
    out += ch;
    w += cw;
  }
  return out + suffix;
}

export function padEndVisual(str, targetWidth) {
  const w = visibleWidth(str);
  if (w >= targetWidth) return String(str);
  return String(str) + " ".repeat(targetWidth - w);
}

/**
 * Wraps a plain single line into visual rows of at most `maxWidth` cells,
 * returning each row's text plus character index bounds for exact cursor mapping.
 */
export function wrapLineWithMap(line, maxWidth) {
  const chars = Array.from(String(line ?? ""));
  const width = Math.max(4, Number(maxWidth) || 60);
  const rows = [];
  let rowText = "";
  let rowWidth = 0;
  let rowStart = 0;

  for (let i = 0; i < chars.length; i++) {
    const ch = chars[i];
    const cw = codePointWidth(ch.codePointAt(0));
    if (rowWidth + cw > width && rowText.length > 0) {
      rows.push({ text: rowText, start: rowStart, end: i, width: rowWidth });
      rowText = ch;
      rowWidth = cw;
      rowStart = i;
    } else {
      rowText += ch;
      rowWidth += cw;
    }
  }
  rows.push({ text: rowText, start: rowStart, end: chars.length, width: rowWidth });
  return rows;
}

const SGR_TOKEN_RE = /^(\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\))/;

/**
 * Wraps an ANSI-styled line to at most `maxWidth` terminal cells,
 * preserving active SGR color/weight codes cleanly across wrapped rows.
 */
export function wrapStyledLine(line, maxWidth) {
  const width = Math.max(8, Number(maxWidth) || 80);
  const str = String(line ?? "");
  if (visibleWidth(str) <= width) return [str];

  const rows = [];
  let activeSgr = [];
  let row = "";
  let rowW = 0;
  let i = 0;

  while (i < str.length) {
    if (str.charCodeAt(i) === 0x1b) {
      const m = str.slice(i).match(SGR_TOKEN_RE);
      if (m) {
        const seq = m[1];
        row += seq;
        if (seq.endsWith("m")) {
          if (seq === "\x1b[0m" || seq === "\x1b[m") {
            activeSgr = [];
          } else {
            activeSgr.push(seq);
          }
        }
        i += seq.length;
        continue;
      }
    }

    const cp = str.codePointAt(i);
    const glyph = String.fromCodePoint(cp);
    let step = glyph.length;
    let cw = codePointWidth(cp);
    // Keep trailing VS16 (U+FE0F) attached to its base symbol
    if (i + step < str.length && str.codePointAt(i + step) === 0xfe0f) {
      step += 1;
      if (cw === 1) cw = 2;
    }
    const cluster = str.slice(i, i + step);

    if (rowW + cw > width && rowW > 0) {
      rows.push(activeSgr.length ? `${row}\x1b[0m` : row);
      row = activeSgr.join("") + cluster;
      rowW = cw;
    } else {
      row += cluster;
      rowW += cw;
    }
    i += step;
  }

  rows.push(row);
  return rows;
}

/**
 * Slices a styled or plain string to at most `maxWidth` cells, preserving ANSI codes when possible.
 */
export function clipStyledLine(line, maxWidth, suffix = "…") {
  const str = String(line ?? "");
  if (visibleWidth(str) <= maxWidth) return str;
  return truncateVisual(str, maxWidth, suffix);
}
