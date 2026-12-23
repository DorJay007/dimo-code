import { Worker } from "node:worker_threads";

// One lazy worker owns the index. Only search hits and build stats cross threads.
export class BackgroundIndex {
  #worker;
  #pending = new Map();
  #nextId = 0;
  #disposed = false;

  constructor(cwd, options = {}) {
    this.data = { cwd, options };
  }

  #start() {
    const worker = new Worker(new URL("./worker.js", import.meta.url), { workerData: this.data });
    this.#worker = worker;
    worker.on("message", ({ id, value, error }) => {
      const request = this.#pending.get(id);
      if (!request) return;
      this.#pending.delete(id);
      if (error !== undefined) request.reject(new Error(error));
      else request.resolve(value);
    });
    worker.on("error", error => this.#stop(worker, error));
    worker.on("exit", code => this.#stop(worker, new Error(`Index worker exited (${code})`)));
  }

  #stop(worker, error) {
    if (worker !== this.#worker) return;
    this.#worker = undefined;
    for (const request of this.#pending.values()) request.reject(error);
    this.#pending.clear();
  }

  async #request(method, args, signal) {
    signal?.throwIfAborted();
    if (this.#disposed) throw new Error("Index closed");
    if (!this.#worker) this.#start();
    const id = ++this.#nextId;
    const cancel = () => this.#pending.get(id)?.reject(signal.reason);
    try {
      return await new Promise((resolve, reject) => {
        this.#pending.set(id, { resolve, reject });
        signal?.addEventListener("abort", cancel, { once: true });
        this.#worker.postMessage({ id, method, args });
      });
    } finally {
      signal?.removeEventListener("abort", cancel);
      this.#pending.delete(id);
    }
  }

  build(options) { return this.#request("build", [options]); }
  search(query, options, signal) { return this.#request("search", [query, options], signal); }

  dispose() {
    this.#disposed = true;
    const worker = this.#worker;
    if (!worker) return;
    this.#stop(worker, new Error("Index closed"));
    return worker.terminate();
  }
}