import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

export const SANDBOX_MODES = Object.freeze([
  "workspace-write",
  "read-only",
  "danger-full-access"
]);

let cachedBackend = null;
export function detectSandboxBackend() {
  if (cachedBackend) return cachedBackend;
  if (process.platform === "darwin") {
    const probe = spawnSync("/usr/bin/sandbox-exec", ["-p", "(version 1)(allow default)", "/usr/bin/true"], {
      encoding: "utf8"
    });
    if (probe.status === 0) {
      cachedBackend = "seatbelt";
      return cachedBackend;
    }
  } else if (process.platform === "linux") {
    const probe = spawnSync("bwrap", ["--version"], { encoding: "utf8" });
    if (probe.status === 0) {
      cachedBackend = "bwrap";
      return cachedBackend;
    }
  }
  cachedBackend = "path-guard";
  return cachedBackend;
}

function escapeSbpl(str) {
  return String(str || "").replace(/\\/g, "\\\\").replace(/"/g, '\\"');
}

function safeRealpath(p) {
  const resolved = path.resolve(String(p || ""));
  try {
    return fs.realpathSync(resolved);
  } catch {
    // Walk up until an existing parent is found to resolve symlinks (e.g. /var -> /private/var)
    const parts = [];
    let cur = resolved;
    while (true) {
      const parent = path.dirname(cur);
      if (parent === cur) return resolved;
      parts.unshift(path.basename(cur));
      cur = parent;
      if (fs.existsSync(cur)) {
        try {
          return path.join(fs.realpathSync(cur), ...parts);
        } catch {
          return resolved;
        }
      }
    }
  }
}

function isInsideRoot(targetPath, rootPath) {
  const t = safeRealpath(targetPath);
  const r = safeRealpath(rootPath);
  if (process.platform === "darwin" || process.platform === "win32") {
    const tl = t.toLowerCase();
    const rl = r.toLowerCase();
    return tl === rl || tl.startsWith(rl + path.sep);
  }
  return t === r || t.startsWith(r + path.sep);
}

let cachedDarwinToolchainDirs = null;
function detectDarwinToolchainDirs() {
  if (cachedDarwinToolchainDirs !== null) return cachedDarwinToolchainDirs;
  if (process.platform !== "darwin") {
    cachedDarwinToolchainDirs = { tempDir: "", cacheDir: "" };
    return cachedDarwinToolchainDirs;
  }
  const get = (key) => {
    const r = spawnSync("/usr/bin/getconf", [key], { encoding: "utf8" });
    return r.status === 0 ? String(r.stdout || "").trim().replace(/\/+$/, "") : "";
  };
  cachedDarwinToolchainDirs = {
    tempDir: get("DARWIN_USER_TEMP_DIR"),
    cacheDir: get("DARWIN_USER_CACHE_DIR")
  };
  return cachedDarwinToolchainDirs;
}

function escapeSbplRegex(str) {
  return escapeSbpl(String(str || "").replace(/[.*+?^${}()|[\]\\]/g, "\\$&"));
}

export class SandboxController {
  constructor({
    mode = "workspace-write",
    cwd = process.cwd(),
    extraWritableDirs = [],
    allowNetwork = false
  } = {}) {
    this.mode = SANDBOX_MODES.includes(mode) ? mode : "workspace-write";
    this.cwd = path.resolve(cwd);
    this.extraWritableDirs = (extraWritableDirs || []).map((d) => path.resolve(this.cwd, d));
    this.allowNetwork = Boolean(allowNetwork);
    this.backend = detectSandboxBackend();
    this.scopedTmpDir = null;
  }

  setMode(nextMode) {
    if (!SANDBOX_MODES.includes(nextMode)) {
      throw new Error(`Invalid sandbox mode "${nextMode}". Expected: ${SANDBOX_MODES.join(", ")}`);
    }
    this.mode = nextMode;
  }

  setAllowNetwork(flag) {
    this.allowNetwork = Boolean(flag);
  }

  _ensureScopedTmpDir() {
    if (this.scopedTmpDir && fs.existsSync(this.scopedTmpDir)) return this.scopedTmpDir;
    const dir = path.join(os.tmpdir(), `dimo-code-sb-${randomUUID().slice(0, 10)}`);
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
    this.scopedTmpDir = dir;
    return dir;
  }

  getWritableRoots() {
    if (this.mode === "read-only") return [];
    const roots = [safeRealpath(this.cwd)];
    for (const extra of this.extraWritableDirs) {
      roots.push(safeRealpath(extra));
    }
    return Array.from(new Set(roots));
  }

  /**
   * Enforces sandbox write boundaries for direct file tools (edit, write, delete_file).
   */
  assertWritablePath(absPath) {
    if (this.mode === "danger-full-access") return;
    if (this.mode === "read-only") {
      throw new Error(`Sandbox is in "read-only" mode: file mutations are blocked. Switch via \`/sandbox workspace-write\` or \`--sandbox workspace-write\`.`);
    }
    const roots = this.getWritableRoots();
    const ok = roots.some((root) => isInsideRoot(absPath, root));
    if (!ok) {
      throw new Error(
        `Sandbox ("workspace-write") blocked write outside workspace: ${absPath}. ` +
        `Allowed root(s): ${roots.join(", ")}. Pass \`--add-dir\` or switch to \`danger-full-access\` if intended.`
      );
    }
  }

  /**
   * Generates a macOS Seatbelt (SBPL) profile for /usr/bin/sandbox-exec.
   */
  buildSeatbeltProfile(targetCwd) {
    const lines = [
      "(version 1)",
      "(allow default)",
      "(deny file-write*)"
    ];

    const writeRules = [
      '(literal "/dev/null")',
      '(literal "/dev/zero")',
      '(literal "/dev/tty")',
      '(literal "/dev/ptmx")',
      '(literal "/dev/dtracehelper")',
      '(subpath "/dev/fd")'
    ];

    if (this.mode === "workspace-write") {
      const tmp = safeRealpath(this._ensureScopedTmpDir());
      const roots = new Set([...this.getWritableRoots(), tmp]);
      if (targetCwd && this.getWritableRoots().some((r) => isInsideRoot(targetCwd, r))) {
        roots.add(safeRealpath(targetCwd));
      }
      for (const r of roots) {
        writeRules.push(`(subpath "${escapeSbpl(r)}")`);
      }
      // Allow Apple toolchain ephemeral caches (xcrun_db, swiftc, clang) without opening arbitrary os.tmpdir() files
      const darwinDirs = detectDarwinToolchainDirs();
      if (darwinDirs.cacheDir) {
        writeRules.push(`(subpath "${escapeSbpl(safeRealpath(darwinDirs.cacheDir))}")`);
      }
      if (darwinDirs.tempDir) {
        const realT = safeRealpath(darwinDirs.tempDir);
        writeRules.push(`(regex #"^${escapeSbplRegex(realT)}/(xcrun_db|com\\.apple\\.dt\\.|swift-|clang-|llvm-)")`);
      }
    }
    lines.push(`(allow file-write* ${writeRules.join(" ")})`);

    if (!this.allowNetwork) {
      lines.push("(deny network-outbound)");
      lines.push("(allow network-outbound (local ip))");
      lines.push('(allow network-outbound (remote unix-socket))');
    }

    return lines.join("\n");
  }

  /**
   * Wraps a shell command for child_process.spawn() according to the active OS sandbox.
   */
  wrapSpawn(command, targetCwd, baseEnv = process.env) {
    const env = { ...baseEnv };
    if (this.mode === "danger-full-access") {
      return {
        file: command,
        args: [],
        options: { cwd: targetCwd, shell: true, env }
      };
    }

    if (this.mode === "workspace-write") {
      const scopedTmp = safeRealpath(this._ensureScopedTmpDir());
      env.TMPDIR = scopedTmp;
      env.TMP = scopedTmp;
      env.TEMP = scopedTmp;
    }

    if (this.backend === "seatbelt") {
      const profile = this.buildSeatbeltProfile(targetCwd);
      return {
        file: "/usr/bin/sandbox-exec",
        args: ["-p", profile, "/bin/sh", "-c", command],
        options: { cwd: targetCwd, shell: false, env }
      };
    }

    if (this.backend === "bwrap") {
      const bwrapArgs = ["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"];
      if (this.mode === "workspace-write") {
        const tmp = safeRealpath(this._ensureScopedTmpDir());
        for (const r of [...this.getWritableRoots(), tmp]) {
          bwrapArgs.push("--bind", r, r);
        }
      }
      if (!this.allowNetwork) bwrapArgs.push("--unshare-net");
      bwrapArgs.push("--chdir", targetCwd, "/bin/sh", "-c", command);
      return {
        file: "bwrap",
        args: bwrapArgs,
        options: { cwd: targetCwd, shell: false, env }
      };
    }

    // Fallback when OS kernel sandbox tool is unavailable
    return {
      file: command,
      args: [],
      options: { cwd: targetCwd, shell: true, env }
    };
  }

  describe() {
    if (this.mode === "danger-full-access") return "danger-full-access (无沙箱)";
    const net = this.allowNetwork ? "net:on" : "net:local-only";
    return `${this.mode} (${this.backend}, ${net})`;
  }

  cleanup() {
    if (this.scopedTmpDir) {
      try { fs.rmSync(this.scopedTmpDir, { recursive: true, force: true }); } catch {}
      this.scopedTmpDir = null;
    }
  }
}
