import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import {
  extractAttachmentsFromPaste,
  hydrateAttachmentBase64,
  loadAttachmentFromPath,
  looksLikeAttachmentFilenameList,
  splitPastedPathTokens
} from "../src/context/attachments.js";
import { streamModelTurn } from "../src/providers/index.js";
import { Session } from "../src/agent/session.js";
import { estimateMessagesTokens } from "../src/context/compaction.js";
import { parseRawKeys } from "../src/ui/screen.js";

// Valid 1x1 red PNG
const TINY_RED_PNG = Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
  "base64"
);

test("attachments: detects shell-escaped, quoted, file://, and multi-file pasted image paths without hijacking text", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-att-test-"));
  const p1 = path.join(dir, "my screen shot.png");
  const p2 = path.join(dir, "diagram.png");
  const txt = path.join(dir, "notes.txt");
  fs.writeFileSync(p1, TINY_RED_PNG);
  fs.writeFileSync(p2, TINY_RED_PNG);
  fs.writeFileSync(txt, "hello world\n");

  try {
    assert.deepEqual(splitPastedPathTokens("'/tmp/a b.png' /tmp/c\\ d.png"), ["/tmp/a b.png", "/tmp/c d.png"]);

    // Shell-escaped drag-drop path
    const escaped = p1.replace(/ /g, "\\ ");
    const r1 = extractAttachmentsFromPaste(escaped, dir);
    assert.equal(r1.matched, true);
    assert.equal(r1.attachments.length, 1);
    assert.equal(r1.attachments[0].kind, "image");
    assert.equal(r1.attachments[0].mimeType, "image/png");
    assert.ok(r1.attachments[0].base64.length > 20);

    // Multi-file paste + file:// URI
    const r2 = extractAttachmentsFromPaste(`'${p1}' file://${encodeURI(p2)}`, dir);
    assert.equal(r2.matched, true);
    assert.equal(r2.attachments.length, 2);

    // Normal prose or non-image path must NOT be hijacked
    const rText = extractAttachmentsFromPaste("请帮我看看 my screen shot.png 里的报错", dir);
    assert.equal(rText.matched, false);
    const rTxtPath = extractAttachmentsFromPaste(txt, dir);
    assert.equal(rTxtPath.matched, false);

    // Explicit /attach allows text files
    const textAtt = loadAttachmentFromPath(txt, dir, { allowTextFile: true });
    assert.equal(textAtt.kind, "file");
    assert.match(textAtt.textContent, /hello world/);

    // Ctrl+V and Kitty CSI-u Ctrl+V / Cmd+V parse cleanly
    assert.deepEqual(parseRawKeys("\x16\x1b[118;5u\x1b[118;9u"), [
      { type: "ctrl_v" },
      { type: "ctrl_v" },
      { type: "ctrl_v" }
    ]);

    // Finder Cmd+C -> Cmd+V bare filename detection
    assert.equal(looksLikeAttachmentFilenameList("Screenshot 2026-12-23.png"), true);
    assert.equal(looksLikeAttachmentFilenameList("a.jpg\nb.pdf"), true);
    assert.equal(looksLikeAttachmentFilenameList("hello world"), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("attachments: session JSONL strips base64 blobs and hydrates lazily; compaction estimates realistic tokens", () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-att-sess-"));
  const imgPath = path.join(dir, "sample.png");
  fs.writeFileSync(imgPath, TINY_RED_PNG);

  try {
    const att = loadAttachmentFromPath(imgPath, dir);
    const sess = Session.create({ cwd: dir, root: dir });
    sess.appendMessage({ role: "user", content: "看看这张图", attachments: [att] });

    const rawJsonl = fs.readFileSync(sess.filePath, "utf8");
    assert.equal(rawJsonl.includes(att.base64), false, "JSONL must not embed raw base64 blobs");
    assert.match(rawJsonl, /sample\.png/);

    const reloaded = Session.loadFromFile(sess.filePath, { cwd: dir });
    const reloadedAtt = reloaded.messages[0].attachments[0];
    assert.equal(reloadedAtt.base64, undefined);
    assert.equal(hydrateAttachmentBase64(reloadedAtt), att.base64);

    const est = estimateMessagesTokens("sys", reloaded.messages);
    assert.ok(est >= 1000 && est < 2500, `Expected ~1000 tokens for 1 image, got ${est}`);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("attachments: all 4 provider protocols serialize multimodal image attachments accurately", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-att-prov-"));
  const imgPath = path.join(dir, "red.png");
  fs.writeFileSync(imgPath, TINY_RED_PNG);
  const att = loadAttachmentFromPath(imgPath, dir);

  const captured = {};
  const server = http.createServer((req, res) => {
    let body = "";
    req.on("data", (c) => { body += c; });
    req.on("end", () => {
      const json = JSON.parse(body || "{}");
      res.writeHead(200, { "content-type": "text/event-stream" });
      if (req.url.includes("/responses")) {
        captured.responses = json;
        res.end(`data: ${JSON.stringify({ type: "response.output_text.delta", delta: "ok" })}\n\ndata: ${JSON.stringify({ type: "response.completed", response: {} })}\n\n`);
      } else if (req.url.includes("/chat/completions")) {
        captured.compatible = json;
        res.end(`data: ${JSON.stringify({ choices: [{ delta: { content: "ok" } }] })}\n\ndata: [DONE]\n\n`);
      } else if (req.url.includes("/messages")) {
        captured.anthropic = json;
        res.end(`data: ${JSON.stringify({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "ok" } })}\n\n`);
      } else {
        captured.gemini = json;
        res.end(`data: ${JSON.stringify({ candidates: [{ content: { parts: [{ text: "ok" }] } }] })}\n\n`);
      }
    });
  });

  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const baseUrl = `http://127.0.0.1:${server.address().port}/v1`;
  const messages = [{ role: "user", content: "describe", attachments: [att] }];

  try {
    await streamModelTurn({ provider: { id: "p1", type: "openai_responses", baseUrl, apiKey: "k" }, model: "gpt-6", system: "s", messages });
    await streamModelTurn({ provider: { id: "p2", type: "openai_compatible", baseUrl, apiKey: "k" }, model: "gpt-4o", system: "s", messages });
    await streamModelTurn({ provider: { id: "p3", type: "anthropic", baseUrl, apiKey: "k" }, model: "claude-4", system: "s", messages });
    await streamModelTurn({ provider: { id: "p4", type: "gemini_ai_studio", baseUrl, apiKey: "k" }, model: "gemini-2.5", system: "s", messages });

    // OpenAI Responses
    const rParts = captured.responses.input[0].content;
    assert.equal(rParts[1].type, "input_image");
    assert.match(rParts[1].image_url, /^data:image\/png;base64,/);

    // OpenAI Compatible
    const cParts = captured.compatible.messages[1].content;
    assert.equal(cParts[1].type, "image_url");
    assert.match(cParts[1].image_url.url, /^data:image\/png;base64,/);

    // Anthropic
    const aParts = captured.anthropic.messages[0].content;
    assert.equal(aParts[0].type, "image");
    assert.equal(aParts[0].source.media_type, "image/png");
    assert.equal(aParts[0].source.data, att.base64);

    // Gemini
    const gParts = captured.gemini.contents[0].parts;
    assert.equal(gParts[0].inlineData.mimeType, "image/png");
    assert.equal(gParts[0].inlineData.data, att.base64);
  } finally {
    server.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
