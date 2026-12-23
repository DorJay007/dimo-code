// A write (or unknown tool) is a barrier. Reads can finish out of order, but the
// model must receive exactly one result per call, in the original request order.
export async function scheduleTools(calls, {
  registry, execute, record, onEvent, signal, maxParallelReads = 4
}) {
  let failedEdit = false;
  const canOverlap = call => {
    const tool = registry.get(call.name);
    return tool && !tool.mutating;
  };
  const skip = (call, content) => {
    onEvent?.({ type: "tool_end", id: call.id, name: call.name, isError: true, content, elapsedMs: 0 });
    return { toolCallId: call.id, toolName: call.name, content, isError: true };
  };
  const run = call => signal?.aborted ? skip(call, "Cancelled before execution.") : execute(call);
  for (let i = 0; i < calls.length;) {
    const call = calls[i];
    if (!canOverlap(call)) {
      i++;
      const result = failedEdit && call.name === "bash" && !signal?.aborted
        ? skip(call, "Skipped bash execution because an earlier file edit/write in the same turn failed.")
        : await run(call);
      record(result);
      if (result.isError && ["edit", "write", "delete_file"].includes(call.name)) failedEdit = true;
      continue;
    }

    const start = i++;
    while (i < calls.length && canOverlap(calls[i])) i++;
    const results = new Array(i - start);
    let next = start;
    async function worker() {
      while (next < i) {
        const index = next++;
        results[index - start] = await run(calls[index]);
      }
    }
    const count = Math.min(results.length, maxParallelReads);
    await Promise.all(Array.from({ length: count }, worker));
    for (const result of results) record(result);
  }
}