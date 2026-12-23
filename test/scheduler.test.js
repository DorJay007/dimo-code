import test from "node:test";
import assert from "node:assert/strict";
import { scheduleTools } from "../src/tools/scheduler.js";

const registry = new Map([["read", { mutating: false }], ["edit", { mutating: true }]]);
const calls = ["read", "read", "read", "edit", "read"].map((name, id) => ({ name, id }));

test("read workers respect cap, preserve result order and do not cross writes", async () => {
  let active = 0, peak = 0;
  const completed = [], recorded = [];
  await scheduleTools(calls, {
    registry, maxParallelReads: 2, record: result => recorded.push(result.toolCallId),
    async execute({ id }) {
      peak = Math.max(peak, ++active);
      if (id === 0) await new Promise(resolve => setImmediate(resolve));
      completed.push(id);
      active--;
      return { toolCallId: id };
    }
  });
  assert.equal(peak, 2);
  assert.deepEqual(completed, [1, 2, 0, 3, 4]);
  assert.deepEqual(recorded, [0, 1, 2, 3, 4]);
});

test("cancelled queue records pending calls without executing them", async () => {
  const controller = new AbortController();
  const executed = [], results = [];
  await scheduleTools(calls, {
    registry, signal: controller.signal, maxParallelReads: 1, record: out => results.push(out),
    execute({ id }) {
      executed.push(id);
      controller.abort();
      return { toolCallId: id };
    }
  });
  assert.deepEqual(executed, [0]);
  assert.deepEqual(results.map(r => r.toolCallId), [0, 1, 2, 3, 4]);
  assert.ok(results.slice(1).every(r => r.isError));
});