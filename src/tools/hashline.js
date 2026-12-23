const ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"; // 32-char Crockford-like alphabet

/**
 * Deterministic 2-char content hash per line (FNV-1a 32-bit).
 * Trailing CR is ignored so CRLF and LF hash consistently.
 */
export function computeLineHash(line) {
  const s = String(line ?? "").replace(/\r$/, "");
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  const c1 = ALPHABET[(h >>> 5) & 31];
  const c2 = ALPHABET[h & 31];
  return `${c1}${c2}`;
}

export function splitLinesPreserve(text) {
  const raw = String(text ?? "");
  if (raw === "") return { lines: [], eol: "\n", trailingNewline: false };
  const eol = raw.includes("\r\n") ? "\r\n" : "\n";
  const trailingNewline = raw.endsWith("\n");
  const normalized = raw.replace(/\r\n/g, "\n");
  const parts = normalized.split("\n");
  if (trailingNewline) parts.pop();
  return { lines: parts, eol, trailingNewline };
}

export function formatHashline(lineNumber, lineContent) {
  return `${lineNumber}#${computeLineHash(lineContent)}| ${lineContent}`;
}

export function formatHashlineBlock(lines, startLine = 1) {
  return lines.map((line, i) => formatHashline(startLine + i, line)).join("\n");
}

export function parseAnchor(anchor) {
  const raw = String(anchor ?? "").trim();
  const m = raw.match(/^(\d+)#([0-9a-zA-Z]{2})(?:\|.*)?$/);
  if (!m) {
    throw new Error(`Invalid anchor "${raw}". Expected format "<line>#<2-char-hash>", e.g. "42#k9".`);
  }
  const line = Number(m[1]);
  if (!Number.isInteger(line) || line < 1) {
    throw new Error(`Invalid line number in anchor "${raw}".`);
  }
  return { line, hash: m[2].toLowerCase() };
}

function buildContextHint(lines, centerLine) {
  const from = Math.max(1, centerLine - 3);
  const to = Math.min(lines.length, centerLine + 3);
  const snippet = [];
  for (let ln = from; ln <= to; ln++) {
    snippet.push(formatHashline(ln, lines[ln - 1]));
  }
  return snippet.join("\n");
}

function stripLeadingHashlinePrefix(content) {
  // Defensive: if a model accidentally echoed `42#k9| ` prefixes in replacement text, strip them cleanly
  const lines = String(content ?? "").replace(/\r\n/g, "\n").split("\n");
  if (lines.length > 0 && lines.every((l) => /^\d+#[0-9a-zA-Z]{2}\|\s?/.test(l))) {
    return lines.map((l) => l.replace(/^\d+#[0-9a-zA-Z]{2}\| ?/, ""));
  }
  return lines;
}

/**
 * Apply one or more Hashline-anchored edits atomically.
 * Each edit: { op: "replace"|"insert_after"|"insert_before"|"delete", start_anchor, end_anchor?, content? }
 */
export function applyHashlineEdits(sourceText, edits) {
  if (!Array.isArray(edits) || edits.length === 0) {
    throw new Error("edits must be a non-empty array");
  }
  const { lines, eol, trailingNewline } = splitLinesPreserve(sourceText);
  const totalLines = lines.length;

  const validated = edits.map((ed, idx) => {
    const op = String(ed?.op || "replace").trim().toLowerCase();
    if (!["replace", "insert_after", "insert_before", "delete"].includes(op)) {
      throw new Error(`Edit #${idx + 1}: unsupported op "${op}". Use replace, insert_after, insert_before, or delete.`);
    }
    const start = parseAnchor(ed.start_anchor ?? ed.anchor);
    if (start.line > totalLines) {
      throw new Error(`Edit #${idx + 1}: anchor ${start.line}#${start.hash} exceeds file length (${totalLines} lines).`);
    }
    const actualStartHash = computeLineHash(lines[start.line - 1]);
    if (actualStartHash !== start.hash) {
      throw new Error(
        `Edit #${idx + 1}: hash mismatch at line ${start.line} (expected ${start.hash}, actual ${actualStartHash}). ` +
        `Re-read fresh anchors:\n${buildContextHint(lines, start.line)}`
      );
    }

    let end = start;
    if (ed.end_anchor) {
      end = parseAnchor(ed.end_anchor);
      if (end.line < start.line || end.line > totalLines) {
        throw new Error(`Edit #${idx + 1}: invalid end_anchor ${end.line}#${end.hash} (start=${start.line}, total=${totalLines}).`);
      }
      const actualEndHash = computeLineHash(lines[end.line - 1]);
      if (actualEndHash !== end.hash) {
        throw new Error(
          `Edit #${idx + 1}: end_anchor hash mismatch at line ${end.line} (expected ${end.hash}, actual ${actualEndHash}). ` +
          `Re-read fresh anchors:\n${buildContextHint(lines, end.line)}`
        );
      }
    }

    const replacementLines = op === "delete"
      ? []
      : ed.content === ""
        ? []
        : stripLeadingHashlinePrefix(String(ed.content ?? ""));

    return { op, startLine: start.line, endLine: end.line, replacementLines, idx };
  });

  // Sort descending by startLine to apply bottom-up without shifting earlier line numbers
  validated.sort((a, b) => b.startLine - a.startLine || b.endLine - a.endLine);

  // Detect overlapping ranges
  for (let i = 0; i < validated.length - 1; i++) {
    const lower = validated[i];
    const upper = validated[i + 1];
    if (upper.endLine >= lower.startLine) {
      const bothInserts = upper.op.startsWith("insert_") && lower.op.startsWith("insert_") && upper.startLine !== lower.startLine;
      if (!bothInserts) {
        throw new Error(`Overlapping edits detected between lines ${upper.startLine}-${upper.endLine} and ${lower.startLine}-${lower.endLine}.`);
      }
    }
  }

  const nextLines = [...lines];
  for (const ed of validated) {
    if (ed.op === "replace") {
      nextLines.splice(ed.startLine - 1, ed.endLine - ed.startLine + 1, ...ed.replacementLines);
    } else if (ed.op === "delete") {
      nextLines.splice(ed.startLine - 1, ed.endLine - ed.startLine + 1);
    } else if (ed.op === "insert_after") {
      nextLines.splice(ed.endLine, 0, ...ed.replacementLines);
    } else if (ed.op === "insert_before") {
      nextLines.splice(ed.startLine - 1, 0, ...ed.replacementLines);
    }
  }

  const joined = nextLines.join(eol);
  const nextText = nextLines.length === 0 ? "" : (trailingNewline || sourceText === "" ? joined + eol : joined);
  return {
    nextText,
    linesBefore: totalLines,
    linesAfter: nextLines.length,
    editsApplied: validated.length
  };
}

/**
 * Compact unified diff generator (line-level LCS for reasonable file sizes, trimmed fallback for huge files).
 */
export function generateUnifiedDiff(label, oldText, newText, { context = 3, maxOutputLines = 160 } = {}) {
  const a = splitLinesPreserve(oldText).lines;
  const b = splitLinesPreserve(newText).lines;
  if (a.length === b.length && a.every((l, i) => l === b[i])) return "(no changes)";

  // Trim common prefix and suffix to keep LCS table small and fast
  let prefix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix]) prefix++;
  let suffix = 0;
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  ) {
    suffix++;
  }

  const aMid = a.slice(prefix, a.length - suffix);
  const bMid = b.slice(prefix, b.length - suffix);

  let ops = [];
  if (aMid.length * bMid.length <= 250000) {
    const m = aMid.length;
    const n = bMid.length;
    const dp = Array.from({ length: m + 1 }, () => new Int32Array(n + 1));
    for (let i = m - 1; i >= 0; i--) {
      for (let j = n - 1; j >= 0; j--) {
        dp[i][j] = aMid[i] === bMid[j] ? dp[i + 1][j + 1] + 1 : Math.max(dp[i + 1][j], dp[i][j + 1]);
      }
    }
    let i = 0;
    let j = 0;
    while (i < m && j < n) {
      if (aMid[i] === bMid[j]) {
        ops.push({ type: " ", line: aMid[i], oldLn: prefix + i + 1, newLn: prefix + j + 1 });
        i++;
        j++;
      } else if (dp[i + 1][j] >= dp[i][j + 1]) {
        ops.push({ type: "-", line: aMid[i], oldLn: prefix + i + 1 });
        i++;
      } else {
        ops.push({ type: "+", line: bMid[j], newLn: prefix + j + 1 });
        j++;
      }
    }
    while (i < m) ops.push({ type: "-", line: aMid[i], oldLn: prefix + i + 1 }), i++;
    while (j < n) ops.push({ type: "+", line: bMid[j], newLn: prefix + j + 1 }), j++;
  } else {
    ops = [
      ...aMid.map((line, i) => ({ type: "-", line, oldLn: prefix + i + 1 })),
      ...bMid.map((line, j) => ({ type: "+", line, newLn: prefix + j + 1 }))
    ];
  }

  const full = [
    ...a.slice(0, prefix).map((line, i) => ({ type: " ", line, oldLn: i + 1, newLn: i + 1 })),
    ...ops,
    ...a.slice(a.length - suffix).map((line, k) => ({
      type: " ",
      line,
      oldLn: a.length - suffix + k + 1,
      newLn: b.length - suffix + k + 1
    }))
  ];

  // Collect hunks around changed lines
  const changedIndices = [];
  full.forEach((entry, idx) => {
    if (entry.type !== " ") changedIndices.push(idx);
  });
  if (!changedIndices.length) return "(no changes)";

  const hunks = [];
  let start = Math.max(0, changedIndices[0] - context);
  let end = Math.min(full.length - 1, changedIndices[0] + context);
  for (let k = 1; k < changedIndices.length; k++) {
    const ns = Math.max(0, changedIndices[k] - context);
    const ne = Math.min(full.length - 1, changedIndices[k] + context);
    if (ns <= end + 1) end = ne;
    else {
      hunks.push([start, end]);
      start = ns;
      end = ne;
    }
  }
  hunks.push([start, end]);

  const out = [`--- a/${label}`, `+++ b/${label}`];
  for (const [hs, he] of hunks) {
    const slice = full.slice(hs, he + 1);
    const oldStart = slice.find((x) => x.oldLn)?.oldLn || 1;
    const newStart = slice.find((x) => x.newLn)?.newLn || 1;
    const oldCount = slice.filter((x) => x.type !== "+").length;
    const newCount = slice.filter((x) => x.type !== "-").length;
    out.push(`@@ -${oldStart},${oldCount} +${newStart},${newCount} @@`);
    for (const item of slice) {
      out.push(`${item.type}${item.line}`);
      if (out.length >= maxOutputLines) {
        out.push(`... (diff truncated at ${maxOutputLines} lines)`);
        return out.join("\n");
      }
    }
  }
  return out.join("\n");
}
