// Per-runtime fan-out. Observers never decide permissions or control execution.
export class AgentEvents {
  #listeners = new Set();

  subscribe(listener) {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  publish(event) {
    for (const listener of this.#listeners) {
      try { listener(event); }
      catch (error) { process.emitWarning(error instanceof Error ? error : String(error)); }
    }
  }

  clear() { this.#listeners.clear(); }
}