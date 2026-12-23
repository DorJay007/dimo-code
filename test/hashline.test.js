import test from "node:test";
import assert from "node:assert/strict";
import {
  applyHashlineEdits,
  computeLineHash,
  formatHashline,
  generateUnifiedDiff,
  parseAnchor
} from "../src/tools/hashline.js";

test("hashline: deterministic 2-char hash and CRLF parity", () => {
  const h1 = computeLineHash("export function hello() {");
  const h2 = computeLineHash("export function hello() {\r");
  assert.equal(h1.length, 2);
  assert.equal(h1, h2);
  assert.match(formatHashline(12, "return 42;"), /^12#[0-9a-z]{2}\| return 42;$/);
  const parsed = parseAnchor(`12#${h1}`);
  assert.deepEqual(parsed, { line: 12, hash: h1 });
});

test("hashline: replace, insert_after, insert_before, and delete apply atomically", () => {
  const src = ["line1", "line2", "line3", "line4", "line5"].join("\n") + "\n";
  const a1 = `1#${computeLineHash("line1")}`;
  const a2 = `2#${computeLineHash("line2")}`;
  const a3 = `3#${computeLineHash("line3")}`;
  const a5 = `5#${computeLineHash("line5")}`;

  const res = applyHashlineEdits(src, [
    { op: "insert_before", start_anchor: a1, content: "header" },
    { op: "replace", start_anchor: a2, end_anchor: a3, content: "line2_new\nline3_new" },
    { op: "delete", start_anchor: a5 }
  ]);

  assert.equal(res.editsApplied, 3);
  assert.equal(res.nextText, ["header", "line1", "line2_new", "line3_new", "line4"].join("\n") + "\n");
});

test("hashline: stale hash throws diagnostic with fresh anchors", () => {
  const src = "alpha\nbeta\ngamma\n";
  assert.throws(
    () => applyHashlineEdits(src, [{ op: "replace", start_anchor: "2#zz", content: "BETA" }]),
    /hash mismatch at line 2.*2#[0-9a-z]{2}\| beta/s
  );
});

test("hashline: rejects overlapping edit ranges", () => {
  const src = "a\nb\nc\nd\n";
  const a1 = `1#${computeLineHash("a")}`;
  const a2 = `2#${computeLineHash("b")}`;
  const a3 = `3#${computeLineHash("c")}`;
  assert.throws(
    () => applyHashlineEdits(src, [
      { op: "replace", start_anchor: a1, end_anchor: a3, content: "X" },
      { op: "replace", start_anchor: a2, content: "Y" }
    ]),
    /Overlapping edits/
  );
});

test("hashline: generates unified diff", () => {
  const diff = generateUnifiedDiff("demo.js", "const a = 1;\nconst b = 2;\n", "const a = 1;\nconst b = 99;\n");
  assert.match(diff, /--- a\/demo\.js/);
  assert.match(diff, /\+\+\+ b\/demo\.js/);
  assert.match(diff, /-const b = 2;/);
  assert.match(diff, /\+const b = 99;/);
});
