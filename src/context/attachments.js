import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { getAttachmentsRoot } from "../config/defaults.js";

const DIRECT_IMAGE_MIMES = Object.freeze({
  ".png": "image/png",
  ".jpg": "image/jpeg",
  ".jpeg": "image/jpeg",
  ".webp": "image/webp",
  ".gif": "image/gif"
});

const CONVERTIBLE_IMAGE_EXTS = new Set([".heic", ".heif", ".bmp", ".tif", ".tiff"]);
const MAX_IMAGE_BYTES = 8 * 1024 * 1024;
const MAX_PDF_BYTES = 15 * 1024 * 1024;
const MAX_TEXT_FILE_BYTES = 120 * 1024;

export function formatByteSize(bytes) {
  const n = Number(bytes) || 0;
  if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)}MB`;
  if (n >= 1024) return `${Math.round(n / 1024)}KB`;
  return `${n}B`;
}

export function isImageExtension(filePath) {
  const ext = path.extname(String(filePath || "")).toLowerCase();
  return Boolean(DIRECT_IMAGE_MIMES[ext] || CONVERTIBLE_IMAGE_EXTS.has(ext));
}

export function isPdfExtension(filePath) {
  return path.extname(String(filePath || "")).toLowerCase() === ".pdf";
}

function unescapeShellPath(raw) {
  let s = String(raw || "").trim();
  if (!s) return "";
  if ((s.startsWith("'") && s.endsWith("'")) || (s.startsWith('"') && s.endsWith('"'))) {
    s = s.slice(1, -1);
  } else {
    // Unescape POSIX backslash escapes (e.g. macOS Terminal drag-drop `My\ Screenshot.png`)
    s = s.replace(/\\([ ()[\]{}'"&;!#$*?~<>|`\\])/g, "$1");
  }
  if (s.startsWith("file://")) {
    try {
      s = decodeURIComponent(new URL(s).pathname);
    } catch {
      s = s.replace(/^file:\/\//, "");
    }
  }
  if (s === "~") return os.homedir();
  if (s.startsWith("~/")) return path.join(os.homedir(), s.slice(2));
  return s;
}

/**
 * Splits a pasted string (e.g. Finder drag-drop of 1 or more files) into shell-like path tokens.
 */
export function splitPastedPathTokens(text) {
  const s = String(text || "").trim();
  if (!s) return [];
  const tokens = [];
  let cur = "";
  let quote = null;
  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else {
        cur += ch;
      }
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      continue;
    }
    if (ch === "\\" && i + 1 < s.length && !/\r|\n/.test(s[i + 1])) {
      cur += s[i + 1];
      i += 1;
      continue;
    }
    if (/\s/.test(ch)) {
      if (cur) {
        tokens.push(cur);
        cur = "";
      }
      continue;
    }
    cur += ch;
  }
  if (cur) tokens.push(cur);
  return tokens;
}

function ensureAttachmentsDir() {
  const dir = getAttachmentsRoot();
  fs.mkdirSync(dir, { recursive: true });
  return dir;
}

function maybeNormalizeImageOnDarwin(absPath, ext) {
  if (process.platform !== "darwin") return { path: absPath, mimeType: DIRECT_IMAGE_MIMES[ext] || "image/png" };
  const needsConvert = CONVERTIBLE_IMAGE_EXTS.has(ext);
  let size = 0;
  try {
    size = fs.statSync(absPath).size;
  } catch {
    return { path: absPath, mimeType: DIRECT_IMAGE_MIMES[ext] || "image/png" };
  }

  // Convert HEIC/TIFF/BMP or downscale huge Retina screenshots (> 3MB) via built-in macOS sips
  if (!needsConvert && size <= 3 * 1024 * 1024) {
    return { path: absPath, mimeType: DIRECT_IMAGE_MIMES[ext] || "image/png" };
  }

  const outDir = ensureAttachmentsDir();
  const stem = path.basename(absPath, ext).replace(/[^\w.-]+/g, "_").slice(0, 40) || "img";
  const targetExt = needsConvert || ext === ".png" ? ".png" : ".jpg";
  const format = targetExt === ".png" ? "png" : "jpeg";
  const outPath = path.join(outDir, `${stem}-${randomUUID().slice(0, 6)}${targetExt}`);

  const sipsArgs = ["-s", "format", format];
  if (size > 3 * 1024 * 1024) sipsArgs.push("-Z", "2048");
  sipsArgs.push(absPath, "--out", outPath);

  const r = spawnSync("/usr/bin/sips", sipsArgs, { encoding: "utf8" });
  if (r.status === 0 && fs.existsSync(outPath)) {
    return { path: outPath, mimeType: format === "png" ? "image/png" : "image/jpeg" };
  }
  return { path: absPath, mimeType: DIRECT_IMAGE_MIMES[ext] || "image/png" };
}

/**
 * Loads an image, PDF, or optional text file from disk into a structured attachment object.
 */
export function loadAttachmentFromPath(rawPath, cwd = process.cwd(), { allowTextFile = false } = {}) {
  const cleaned = unescapeShellPath(rawPath);
  if (!cleaned) throw new Error("Empty attachment path.");
  const absPath = path.isAbsolute(cleaned) ? cleaned : path.resolve(cwd, cleaned);
  if (!fs.existsSync(absPath)) throw new Error(`文件不存在: ${cleaned}`);
  const st = fs.statSync(absPath);
  if (!st.isFile()) throw new Error(`不是文件: ${cleaned}`);

  const name = path.basename(absPath);
  const ext = path.extname(absPath).toLowerCase();

  if (isImageExtension(absPath)) {
    const norm = maybeNormalizeImageOnDarwin(absPath, ext);
    const buf = fs.readFileSync(norm.path);
    if (buf.length > MAX_IMAGE_BYTES) {
      throw new Error(`图片过大 (${formatByteSize(buf.length)}，上限 ${formatByteSize(MAX_IMAGE_BYTES)}): ${name}`);
    }
    return {
      id: `att_${randomUUID().slice(0, 8)}`,
      kind: "image",
      name,
      mimeType: norm.mimeType,
      filePath: norm.path,
      originalPath: absPath,
      size: buf.length,
      base64: buf.toString("base64")
    };
  }

  if (isPdfExtension(absPath)) {
    const buf = fs.readFileSync(absPath);
    if (buf.length > MAX_PDF_BYTES) {
      throw new Error(`PDF 过大 (${formatByteSize(buf.length)}，上限 ${formatByteSize(MAX_PDF_BYTES)}): ${name}`);
    }
    return {
      id: `att_${randomUUID().slice(0, 8)}`,
      kind: "pdf",
      name,
      mimeType: "application/pdf",
      filePath: absPath,
      originalPath: absPath,
      size: buf.length,
      base64: buf.toString("base64")
    };
  }

  if (!allowTextFile) {
    throw new Error(`不支持自动作为图片附件的文件类型: ${name}（可使用 /attach ${cleaned} 附加文本文件）`);
  }

  const buf = fs.readFileSync(absPath);
  // Quick binary check
  const sample = buf.subarray(0, Math.min(buf.length, 4096));
  if (sample.includes(0)) {
    throw new Error(`暂不支持此二进制文件类型: ${name}`);
  }
  const truncated = buf.length > MAX_TEXT_FILE_BYTES;
  const textContent = buf.subarray(0, MAX_TEXT_FILE_BYTES).toString("utf8") +
    (truncated ? `\n\n... [file truncated at ${formatByteSize(MAX_TEXT_FILE_BYTES)}]` : "");

  return {
    id: `att_${randomUUID().slice(0, 8)}`,
    kind: "file",
    name,
    mimeType: "text/plain",
    filePath: absPath,
    originalPath: absPath,
    size: buf.length,
    textContent
  };
}

/**
 * Detects whether a pasted/dropped string consists strictly of 1 or more existing local image/PDF paths.
 */
export function extractAttachmentsFromPaste(pastedText, cwd = process.cwd()) {
  const raw = String(pastedText || "").trim();
  if (!raw || raw.length > 4096) return { matched: false, attachments: [] };

  // First try the entire pasted line as a single unescaped path (e.g. path containing unescaped spaces)
  const whole = unescapeShellPath(raw);
  if (whole && !raw.includes("\n") && (isImageExtension(whole) || isPdfExtension(whole))) {
    const absWhole = path.isAbsolute(whole) ? whole : path.resolve(cwd, whole);
    if (fs.existsSync(absWhole) && fs.statSync(absWhole).isFile()) {
      return { matched: true, attachments: [loadAttachmentFromPath(absWhole, cwd)] };
    }
  }

  const tokens = splitPastedPathTokens(raw);
  if (!tokens.length || tokens.length > 10) return { matched: false, attachments: [] };

  const resolved = [];
  for (const tok of tokens) {
    const candidate = unescapeShellPath(tok);
    if (!candidate || (!isImageExtension(candidate) && !isPdfExtension(candidate))) {
      return { matched: false, attachments: [] };
    }
    const abs = path.isAbsolute(candidate) ? candidate : path.resolve(cwd, candidate);
    if (!fs.existsSync(abs) || !fs.statSync(abs).isFile()) {
      return { matched: false, attachments: [] };
    }
    resolved.push(abs);
  }

  return {
    matched: true,
    attachments: resolved.map((abs) => loadAttachmentFromPath(abs, cwd))
  };
}

/**
 * Checks whether pasted text looks like Finder's plain-text basename representation
 * (e.g. Cmd+C on `IMG_001.png` in Finder puts `"IMG_001.png"` as plain text while
 * the real full path lives in NSPasteboard's NSFilenamesPboardType / public.file-url).
 */
export function looksLikeAttachmentFilenameList(text) {
  const raw = String(text || "").trim();
  if (!raw || raw.length > 1024) return false;
  const lines = raw.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  if (!lines.length || lines.length > 10) return false;
  return lines.every((line) => isImageExtension(line) || isPdfExtension(line));
}

/**
 * Reads an image, copied file, or text from the OS clipboard (macOS AppKit NSPasteboard / Linux wl-paste & xclip).
 * Returns:
 * - `{ kind: "attachments", attachments: [...] }`
 * - `{ kind: "text", text: "..." }`
 * - `{ kind: "empty" }`
 */
export function readClipboardAttachment(cwd = process.cwd()) {
  if (process.platform === "darwin") {
    const outDir = ensureAttachmentsDir();
    const stamp = new Date().toTimeString().slice(0, 8).replace(/:/g, "");
    const baseStem = `clipboard-${stamp}-${randomUUID().slice(0, 4)}`;
    const outPng = path.join(outDir, `${baseStem}.png`);
    const outJpg = path.join(outDir, `${baseStem}.jpg`);

    const jxa = `
(() => {
  ObjC.import("AppKit");
  ObjC.import("Foundation");
  const has = (o) => {
    try { return Boolean(o && !o.isNil()); } catch { return Boolean(o); }
  };
  const outPng = ${JSON.stringify(outPng)};
  const outJpg = ${JSON.stringify(outJpg)};
  const pb = $.NSPasteboard.generalPasteboard;

  // 1. Check Finder copied file paths first (NSFilenamesPboardType + NSURL.filePathURL)
  const filePaths = [];
  const legacyList = pb.propertyListForType("NSFilenamesPboardType");
  if (has(legacyList)) {
    const unwrapped = ObjC.deepUnwrap(legacyList);
    if (Array.isArray(unwrapped)) {
      for (const p of unwrapped) {
        if (typeof p === "string" && p.length > 0 && !filePaths.includes(p)) filePaths.push(p);
      }
    }
  }
  if (filePaths.length === 0) {
    const classes = $.NSArray.arrayWithObject($.NSURL);
    const urls = pb.readObjectsForClassesOptions(classes, $({ NSPasteboardURLReadingFileURLsOnlyKey: true }));
    if (has(urls) && Number(urls.count) > 0) {
      for (let i = 0; i < Number(urls.count); i++) {
        const item = urls.objectAtIndex(i);
        if (!has(item)) continue;
        // Resolve macOS file-reference URLs (file:///.file/id=...) to real filesystem paths!
        const targetUrl = has(item.filePathURL) ? item.filePathURL : item;
        if (has(targetUrl) && has(targetUrl.path)) {
          const p = String(ObjC.unwrap(targetUrl.path) || "");
          if (p && !p.startsWith("/.file/id=") && !filePaths.includes(p)) filePaths.push(p);
        }
      }
    }
  }
  if (filePaths.length > 0) {
    return "DIMO_CB:" + JSON.stringify({ kind: "files", paths: filePaths });
  }

  // 2. Direct clipboard image bytes (PNG, JPEG, TIFF, GIF, WebP, HEIC, or NSImage)
  let pngData = pb.dataForType("public.png");
  if (!has(pngData) || Number(pngData.length) === 0) {
    pngData = pb.dataForType("Apple PNG pasteboard type");
  }
  if (has(pngData) && Number(pngData.length) > 0) {
    const ok = Boolean(pngData.writeToFileAtomically(outPng, true));
    return "DIMO_CB:" + JSON.stringify(ok ? { kind: "image", path: outPng } : { kind: "empty" });
  }

  const jpgData = pb.dataForType("public.jpeg");
  if (has(jpgData) && Number(jpgData.length) > 0) {
    const ok = Boolean(jpgData.writeToFileAtomically(outJpg, true));
    return "DIMO_CB:" + JSON.stringify(ok ? { kind: "image", path: outJpg } : { kind: "empty" });
  }

  // Convert TIFF / HEIC / generic NSImage via NSBitmapImageRep -> PNG
  const rawImgCandidates = [
    pb.dataForType("public.tiff"),
    pb.dataForType("public.heic"),
    pb.dataForType("com.compuserve.gif"),
    pb.dataForType("org.webmproject.webp")
  ];
  for (const data of rawImgCandidates) {
    if (has(data) && Number(data.length) > 0) {
      const rep = $.NSBitmapImageRep.imageRepWithData(data);
      if (has(rep)) {
        const converted = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}));
        if (has(converted) && Number(converted.length) > 0) {
          const ok = Boolean(converted.writeToFileAtomically(outPng, true));
          if (ok) return "DIMO_CB:" + JSON.stringify({ kind: "image", path: outPng });
        }
      }
    }
  }

  const img = $.NSImage.alloc.initWithPasteboard(pb);
  if (has(img)) {
    const tiff = img.TIFFRepresentation;
    if (has(tiff) && Number(tiff.length) > 0) {
      const rep = $.NSBitmapImageRep.imageRepWithData(tiff);
      if (has(rep)) {
        const converted = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $({}));
        if (has(converted) && Number(converted.length) > 0) {
          const ok = Boolean(converted.writeToFileAtomically(outPng, true));
          if (ok) return "DIMO_CB:" + JSON.stringify({ kind: "image", path: outPng });
        }
      }
    }
  }

  // 3. Fallback to plain UTF-8 clipboard text
  const txt = pb.stringForType("public.utf8-plain-text");
  if (has(txt)) {
    return "DIMO_CB:" + JSON.stringify({ kind: "text", text: String(ObjC.unwrap(txt) || "") });
  }
  return "DIMO_CB:" + JSON.stringify({ kind: "empty" });
})();
`;
    const r = spawnSync("/usr/bin/osascript", ["-l", "JavaScript", "-e", jxa], {
      encoding: "utf8",
      timeout: 5000
    });
    if (r.status !== 0) {
      return { kind: "empty", error: (r.stderr || "").trim() };
    }
    const markerLine = String(r.stdout || "")
      .split("\n")
      .map((l) => l.trim())
      .find((l) => l.startsWith("DIMO_CB:"));
    if (!markerLine) return { kind: "empty" };
    let parsed;
    try {
      parsed = JSON.parse(markerLine.slice("DIMO_CB:".length));
    } catch {
      return { kind: "empty" };
    }

    if (parsed.kind === "files" && Array.isArray(parsed.paths)) {
      const atts = [];
      for (const p of parsed.paths.slice(0, 8)) {
        try {
          atts.push(loadAttachmentFromPath(p, cwd, { allowTextFile: true }));
        } catch {}
      }
      if (atts.length) return { kind: "attachments", attachments: atts };
      return { kind: "empty", error: "剪贴板文件暂不支持作为附件" };
    }

    if (parsed.kind === "image" && parsed.path && fs.existsSync(parsed.path)) {
      const att = loadAttachmentFromPath(parsed.path, cwd);
      return { kind: "attachments", attachments: [att] };
    }

    if (parsed.kind === "text" && parsed.text) {
      const fromPaste = extractAttachmentsFromPaste(parsed.text, cwd);
      if (fromPaste.matched) {
        return { kind: "attachments", attachments: fromPaste.attachments };
      }
      return { kind: "text", text: parsed.text };
    }
    return { kind: "empty" };
  }

  if (process.platform === "linux") {
    const outDir = ensureAttachmentsDir();
    const outPng = path.join(outDir, `clipboard-${randomUUID().slice(0, 6)}.png`);
    for (const [cmd, args] of [
      ["wl-paste", ["--type", "image/png"]],
      ["xclip", ["-selection", "clipboard", "-t", "image/png", "-o"]]
    ]) {
      const r = spawnSync(cmd, args, { maxBuffer: MAX_IMAGE_BYTES });
      if (r.status === 0 && r.stdout && r.stdout.length > 16) {
        fs.writeFileSync(outPng, r.stdout);
        return { kind: "attachments", attachments: [loadAttachmentFromPath(outPng, cwd)] };
      }
    }
    for (const [cmd, args] of [["wl-paste", ["--no-newline"]], ["xclip", ["-selection", "clipboard", "-o"]]]) {
      const r = spawnSync(cmd, args, { encoding: "utf8" });
      if (r.status === 0 && r.stdout) {
        const fromPaste = extractAttachmentsFromPaste(r.stdout, cwd);
        if (fromPaste.matched) return { kind: "attachments", attachments: fromPaste.attachments };
        return { kind: "text", text: r.stdout };
      }
    }
  }

  return { kind: "empty" };
}

/**
 * Ensures an attachment has `base64` hydrated (reads back from `filePath` when reloaded from JSONL).
 */
export function hydrateAttachmentBase64(att) {
  if (!att) return "";
  if (att.base64) return att.base64;
  if (att.filePath && fs.existsSync(att.filePath)) {
    try {
      const b64 = fs.readFileSync(att.filePath).toString("base64");
      att.base64 = b64;
      return b64;
    } catch {}
  }
  return "";
}

/**
 * Strips heavy inline base64 payloads before writing messages to JSONL session files.
 */
export function stripAttachmentBlobsForStorage(attachments) {
  if (!Array.isArray(attachments) || !attachments.length) return undefined;
  return attachments.map((a) => ({
    id: a.id,
    kind: a.kind,
    name: a.name,
    mimeType: a.mimeType,
    filePath: a.filePath,
    size: a.size
  }));
}

export function formatAttachmentChip(att, index = null) {
  const icon = att.kind === "image" ? "🖼" : att.kind === "pdf" ? "📑" : "📄";
  const prefix = index !== null ? `${index + 1}: ` : "";
  return `${prefix}${icon} ${att.name} (${formatByteSize(att.size)})`;
}
