#!/usr/bin/env node
import { runCli } from "../src/cli/main.js";

// Harden stdout/stderr against EPIPE when piped into head/grep/etc.
for (const stream of [process.stdout, process.stderr]) {
  stream?.on("error", (err) => {
    if (err && (err.code === "EPIPE" || err.code === "ENOBUFS")) return;
    throw err;
  });
}

runCli(process.argv.slice(2)).catch((err) => {
  console.error(`dimo-code error: ${err?.message || String(err)}`);
  process.exit(1);
});
