import { parentPort, workerData } from "node:worker_threads";
import { LocalCodebaseIndex } from "./codebase-index.js";

const index = new LocalCodebaseIndex(workerData.cwd, workerData.options);
parentPort.on("message", ({ id, method, args }) => {
  try {
    const value = method === "build" ? index.build(...args) : index.search(...args);
    parentPort.postMessage({ id, value });
  } catch (error) {
    parentPort.postMessage({ id, error: String(error.message ?? error) });
  }
});