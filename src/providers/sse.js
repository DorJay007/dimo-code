/**
 * Streaming Server-Sent Events (SSE) parser for Fetch ReadableStream bodies.
 * Handles LF/CRLF, multi-line data events, event names, and trailing buffers.
 */
export async function* parseSseStream(body, { signal } = {}) {
  if (!body || typeof body.getReader !== "function") return;
  const reader = body.getReader();
  const decoder = new TextDecoder("utf-8");
  let buffer = "";
  let currentEvent = "";
  let dataLines = [];

  const flushEvent = () => {
    if (!dataLines.length && !currentEvent) return null;
    const data = dataLines.join("\n");
    const evt = { event: currentEvent || "message", data };
    currentEvent = "";
    dataLines = [];
    return evt;
  };

  try {
    while (true) {
      if (signal?.aborted) break;
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });

      let nlIdx;
      while ((nlIdx = buffer.indexOf("\n")) !== -1) {
        let line = buffer.slice(0, nlIdx);
        buffer = buffer.slice(nlIdx + 1);
        if (line.endsWith("\r")) line = line.slice(0, -1);

        if (line === "") {
          const evt = flushEvent();
          if (evt) yield evt;
          continue;
        }
        if (line.startsWith(":")) continue;

        const colonIdx = line.indexOf(":");
        const field = colonIdx === -1 ? line : line.slice(0, colonIdx);
        let val = colonIdx === -1 ? "" : line.slice(colonIdx + 1);
        if (val.startsWith(" ")) val = val.slice(1);

        if (field === "event") currentEvent = val;
        else if (field === "data") dataLines.push(val);
      }
    }

    buffer += decoder.decode();
    if (buffer.trim()) {
      for (const rawLine of buffer.split(/\r?\n/)) {
        if (rawLine.startsWith("data:")) {
          const v = rawLine.slice(5);
          dataLines.push(v.startsWith(" ") ? v.slice(1) : v);
        } else if (rawLine.startsWith("event:")) {
          const v = rawLine.slice(6);
          currentEvent = v.startsWith(" ") ? v.slice(1) : v;
        }
      }
    }
    const tail = flushEvent();
    if (tail) yield tail;
  } finally {
    try {
      reader.releaseLock();
    } catch {}
  }
}

export function safeJsonParse(text) {
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}
