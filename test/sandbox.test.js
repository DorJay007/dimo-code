import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { SandboxController, detectSandboxBackend } from "../src/sandbox/engine.js";
import { createBashTools, ProcessManager } from "../src/tools/bash.js";
import { createWriteTool, createDeleteFileTool } from "../src/tools/write.js";
import { createEditTool } from "../src/tools/edit.js";

test("sandbox: workspace-write allows inside workspace and blocks outside writes (file tools + OS kernel bash)", async () => {
  const ws = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-code-sb-ws-"));
  const extra = fs.mkdtempSync(path.join(os.tmpdir(), "dimo-code-sb-extra-"));
  const outsideFile = path.join(os.tmpdir(), `dimo-code-sb-blocked-${process.pid}-${Date.now()}.txt`);
  fs.rmSync(outsideFile, { force: true });

  const sb = new SandboxController({ mode: "workspace-write", cwd: ws, extraWritableDirs: [extra] });
  const pm = new ProcessManager();
  const write = createWriteTool(ws, { sandbox: sb });
  const edit = createEditTool(ws, { sandbox: sb });
  const del = createDeleteFileTool(ws, { sandbox: sb });
  const { bashTool } = createBashTools(ws, pm, { sandbox: sb });

  try {
    // Inside workspace file tool succeeds
    const wIn = await write.execute({ path: "ok.txt", content: "hello\n" });
    assert.equal(wIn.isError, false);
    assert.equal(fs.readFileSync(path.join(ws, "ok.txt"), "utf8"), "hello\n");

    // Extra --add-dir write succeeds
    const wExtra = await write.execute({ path: path.join(extra, "allowed.txt"), content: "yes\n" });
    assert.equal(wExtra.isError, false);

    // Outside workspace file tool is blocked
    const wOut = await write.execute({ path: outsideFile, content: "nope\n" });
    assert.equal(wOut.isError, true);
    assert.match(wOut.content, /Sandbox.*blocked write outside workspace/i);
    assert.equal(fs.existsSync(outsideFile), false);

    // Bash inside workspace succeeds (including node execution)
    const bIn = await bashTool.execute({ command: 'echo "inside-ok" > bash-ok.txt && node -e "console.log(6*7)"' });
    assert.equal(bIn.isError, false);
    assert.match(bIn.content, /42/);
    assert.equal(fs.readFileSync(path.join(ws, "bash-ok.txt"), "utf8").trim(), "inside-ok");

    // On macOS Seatbelt / Linux bwrap: bash outside workspace is KERNEL-BLOCKED!
    const backend = detectSandboxBackend();
    if (backend === "seatbelt" || backend === "bwrap") {
      const bOut = await bashTool.execute({ command: `echo "escaped" > "${outsideFile}"` });
      assert.equal(bOut.isError, true);
      assert.equal(fs.existsSync(outsideFile), false);
    }

    // On macOS Seatbelt: xcrun toolchain cache works inside workspace-write without breaking outside block
    if (backend === "seatbelt") {
      const xc = await bashTool.execute({ command: "xcrun --find swiftc" });
      assert.equal(xc.isError, false, `xcrun should succeed in workspace-write Seatbelt: ${xc.content}`);
      assert.doesNotMatch(xc.content, /Operation not permitted/);
    }

    // Switch live to read-only: blocks even inside workspace!
    sb.setMode("read-only");
    const eRo = await edit.execute({ path: "ok.txt", old_str: "hello", new_str: "world" });
    assert.equal(eRo.isError, true);
    assert.match(eRo.content, /read-only/i);

    const dRo = await del.execute({ paths: ["ok.txt"] });
    assert.equal(dRo.isError, true);

    if (backend === "seatbelt" || backend === "bwrap") {
      const bRo = await bashTool.execute({ command: 'echo "blocked" > ro-fail.txt' });
      assert.equal(bRo.isError, true);
      assert.equal(fs.existsSync(path.join(ws, "ro-fail.txt")), false);
    }
  } finally {
    pm.killAll();
    sb.cleanup();
    fs.rmSync(ws, { recursive: true, force: true });
    fs.rmSync(extra, { recursive: true, force: true });
    fs.rmSync(outsideFile, { force: true });
  }
});
