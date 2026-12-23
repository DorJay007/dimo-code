import { enableRawTerminal, disableRawTerminal, parseRawKeys } from "./screen.js";
import { createInkServices } from "./ink-services.js";

export async function runInteractiveTui(runtime, options) {
  if (!process.stdin.isTTY || !process.stdout.isTTY) throw new Error("Ink requires an interactive terminal");
  const { mount } = await import("../../dist/ui/ink/app.js").catch(error => {
    throw new Error(`Ink 加载失败，请执行 npm ci && npm run build 或使用 --tui native: ${error.message}`);
  });
  const paste = { inPaste: false, pasteBuf: "" };
  let app;
  const read = chunk => {
    for (const key of parseRawKeys(chunk, paste)) app.handle(key);
  };
  try {
    process.stdin.setEncoding("utf8");
    enableRawTerminal();
    app = mount(runtime, options, createInkServices(runtime));
    process.stdin.on("data", read);
    process.once("SIGTERM", app.close);
    await app.done;
  } finally {
    if (app) process.removeListener("SIGTERM", app.close);
    process.stdin.removeListener("data", read);
    disableRawTerminal();
    process.stdin.pause();
  }
}