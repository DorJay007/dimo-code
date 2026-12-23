import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createReadTool } from "../src/tools/read.js";
import { createEditTool } from "../src/tools/edit.js";
import { createDeleteFileTool, createWriteTool } from "../src/tools/write.js";
import { createFindTool, createGrepTool, createLsTool } from "../src/tools/search.js";
import { createBashTools, ProcessManager } from "../src/tools/bash.js";
import { createTasklistTool, TaskStore } from "../src/tools/tasklist.js";
import { PermissionGate } from "../src/tools/permissions.js";
import { LocalCodebaseIndex, createCodebaseSearchTool, tokenizeCode } from "../src/index/codebase-index.js";
import { computeLineHash } from "../src/tools/hashline.js";

async function withTempWorkspace(fn) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-code-tools-"));
  try {
    return await fn(dir);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

test("tools: write, read (hashline), edit (hashline + exact), grep, find, ls, delete", async () => {
  await withTempWorkspace(async (cwd) => {
    const write = createWriteTool(cwd);
    const read = createReadTool(cwd);
    const edit = createEditTool(cwd);
    const grep = createGrepTool(cwd);
    const find = createFindTool(cwd);
    const ls = createLsTool(cwd);
    const del = createDeleteFileTool(cwd);

    const wRes = await write.execute({ path: "src/math.js", content: "export function add(a, b) {\n  return a + b;\n}\n" });
    assert.equal(wRes.isError, false);

    const rRes = await read.execute({ path: "src/math.js" });
    assert.equal(rRes.isError, false);
    const anchor2 = `2#${computeLineHash("  return a + b;")}`;
    assert.ok(rRes.content.includes(`${anchor2}|   return a + b;`));

    const eRes = await edit.execute({
      path: "src/math.js",
      edits: [{ op: "replace", start_anchor: anchor2, content: "  return Number(a) + Number(b);" }]
    });
    assert.equal(eRes.isError, false);
    assert.match(eRes.diff, /\+  return Number\(a\) \+ Number\(b\);/);

    const e2 = await edit.execute({ path: "src/math.js", old_str: "add(a, b)", new_str: "sum(a, b)" });
    assert.equal(e2.isError, false);

    const gRes = await grep.execute({ pattern: "sum\\(a, b\\)" });
    assert.equal(gRes.isError, false);
    assert.match(gRes.content, /src\/math\.js:1#[0-9a-z]{2}: export function sum/);

    const fRes = await find.execute({ pattern: "**/*.js" });
    assert.match(fRes.content, /src\/math\.js/);

    const lsRes = await ls.execute({ path: "src" });
    assert.match(lsRes.content, /\[file\] math\.js/);

    const dRes = await del.execute({ paths: ["src/math.js"] });
    assert.equal(dRes.isError, false);
    assert.equal(fs.existsSync(path.join(cwd, "src/math.js")), false);
  });
});

test("tools: bash sync and background process management", async () => {
  await withTempWorkspace(async (cwd) => {
    const pm = new ProcessManager();
    const { bashTool, processManageTool } = createBashTools(cwd, pm);
    try {
      const res = await bashTool.execute({ command: "echo hello-dimo-code" });
      assert.equal(res.isError, false);
      assert.match(res.content, /hello-dimo-code/);

      const bg = await bashTool.execute({ command: "node -e \"setTimeout(() => console.log('bg-ok'), 50)\"", background: true });
      assert.equal(bg.isError, false);
      const id = bg.content.match(/(bg_[0-9a-f]+)/)[1];
      // Node startup can exceed 150 ms when the test suite runs in parallel.
      const deadline = Date.now() + 3000;
      let out;
      do {
        await new Promise((r) => setTimeout(r, 50));
        out = await processManageTool.execute({ action: "output", process_id: id });
      } while (!out.isError && !out.content.includes("bg-ok") && Date.now() < deadline);
      assert.match(out.content, /bg-ok/);
      await processManageTool.execute({ action: "kill", process_id: id });
    } finally {
      pm.killAll();
    }
  });
});

test("tools: tasklist lifecycle & PermissionGate modes", async () => {
  const store = new TaskStore();
  const taskTool = createTasklistTool(store);
  await taskTool.execute({ action: "add", tasks: [{ title: "Write tests" }] });
  const updated = await taskTool.execute({ action: "update", tasks: [{ id: "1", status: "done" }] });
  assert.match(updated.content, /\[x\] #1 Write tests/);

  // PermissionGate: read-only passes, mutating requires prompt unless auto/whitelisted
  let prompts = 0;
  const gate = new PermissionGate({
    autoApprove: false,
    promptApproval: async () => {
      prompts++;
      return prompts === 1 ? "allow_tool" : "deny";
    }
  });
  assert.equal((await gate.check({ name: "read", mutating: false }, {})).approved, true);
  assert.equal(prompts, 0);
  assert.equal((await gate.check({ name: "edit", mutating: true }, {})).approved, true);
  assert.equal(prompts, 1);
  // Second edit should be session-whitelisted without re-prompting
  assert.equal((await gate.check({ name: "edit", mutating: true }, {})).approved, true);
  assert.equal(prompts, 1);
  // Different mutating tool prompts and gets denied
  assert.equal((await gate.check({ name: "bash", mutating: true }, {})).approved, false);
  assert.equal(prompts, 2);
});

test("codebase-index: camelCase tokenization, symbol boost, and incremental cache", async () => {
  await withTempWorkspace(async (cwd) => {
    const cacheDir = path.join(cwd, ".idx-cache");
    fs.mkdirSync(path.join(cwd, "src"), { recursive: true });
    fs.writeFileSync(
      path.join(cwd, "src/auth-token.js"),
      "export async function refreshOAuthToken(userId) {\n  return `tok_${userId}`;\n}\n",
      "utf8"
    );
    fs.writeFileSync(
      path.join(cwd, "src/billing.js"),
      "export function calculateInvoiceTotal(items) {\n  return items.length;\n}\n",
      "utf8"
    );

    assert.ok(tokenizeCode("refreshOAuthToken").includes("refresh"));
    assert.ok(tokenizeCode("refreshOAuthToken").includes("token"));

    const idx = new LocalCodebaseIndex(cwd, { cacheDir });
    const s1 = idx.build();
    assert.equal(s1.totalFiles, 2);
    assert.equal(s1.indexed, 2);

    // Reload from cache: 0 files re-indexed
    const idx2 = new LocalCodebaseIndex(cwd, { cacheDir });
    const s2 = idx2.build();
    assert.equal(s2.reused, 2);
    assert.equal(s2.indexed, 0);

    const searchTool = createCodebaseSearchTool(idx2);
    const res = await searchTool.execute({ query: "oauth token refresh" });
    assert.equal(res.isError, false);
    assert.match(res.content, /src\/auth-token\.js/);
    assert.match(res.content, /refreshOAuthToken:1/);
  });
});
