export function joinBaseUrl(baseUrl, suffix) {
  const base = String(baseUrl || "").trim().replace(/\/+$/, "");
  const tail = String(suffix || "").trim().replace(/^\/+/, "");
  if (!base) throw new Error("Provider baseUrl is empty");
  return `${base}/${tail}`;
}

export function normalizeHeaders(extraHeaders = {}) {
  const out = {};
  if (!extraHeaders || typeof extraHeaders !== "object") return out;
  for (const [k, v] of Object.entries(extraHeaders)) {
    const key = String(k || "").trim();
    if (!key || v === undefined || v === null) continue;
    out[key] = String(v);
  }
  return out;
}

export function hasHeaderCaseInsensitive(headers, name) {
  const target = String(name || "").toLowerCase();
  return Object.keys(headers || {}).some((k) => k.toLowerCase() === target);
}

export function buildBearerHeaderValue(apiKey) {
  const raw = String(apiKey || "").trim();
  if (!raw) return "";
  return /^bearer\s+/i.test(raw) ? raw : `Bearer ${raw}`;
}

export function extractErrorMessage(status, rawText) {
  const text = String(rawText || "").trim();
  if (!text) return `HTTP ${status}`;
  try {
    const parsed = JSON.parse(text);
    const err = parsed?.error ?? parsed;
    if (typeof err === "string") return `HTTP ${status}: ${err}`;
    if (err && typeof err === "object") {
      const msg = err.message || err.detail || err.error || JSON.stringify(err);
      const code = err.code || err.type ? `${err.type || ""}${err.type && err.code ? "/" : ""}${err.code || ""}: ` : "";
      return `HTTP ${status}: ${code}${msg}`;
    }
  } catch {}
  const preview = text.length > 400 ? `${text.slice(0, 400)}...` : text;
  return `HTTP ${status}: ${preview}`;
}

function isRetryableStatus(status) {
  return status === 429 || status === 502 || status === 503 || status === 504;
}

export async function fetchWithRetry(url, init, { timeoutMs = 180000, signal, maxRetries = 2 } = {}) {
  let attempt = 0;
  while (true) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(new Error(`Request timed out after ${timeoutMs}ms`)), timeoutMs);
    const onParentAbort = () => controller.abort(signal?.reason || new Error("Aborted"));
    if (signal) {
      if (signal.aborted) {
        clearTimeout(timer);
        throw new Error("Request aborted");
      }
      signal.addEventListener("abort", onParentAbort, { once: true });
    }

    try {
      const res = await fetch(url, { ...init, signal: controller.signal });
      if (res.ok) {
        clearTimeout(timer);
        if (signal) signal.removeEventListener("abort", onParentAbort);
        return res;
      }

      const bodyText = await res.text().catch(() => "");
      clearTimeout(timer);
      if (signal) signal.removeEventListener("abort", onParentAbort);

      if (attempt < maxRetries && isRetryableStatus(res.status)) {
        const retryAfter = Number(res.headers.get("retry-after"));
        const delayMs = Number.isFinite(retryAfter) && retryAfter > 0
          ? Math.min(10000, retryAfter * 1000)
          : Math.min(6000, 800 * (2 ** attempt));
        attempt += 1;
        await new Promise((r) => setTimeout(r, delayMs));
        continue;
      }

      const err = new Error(extractErrorMessage(res.status, bodyText));
      err.status = res.status;
      err.bodyText = bodyText;
      throw err;
    } catch (err) {
      clearTimeout(timer);
      if (signal) signal.removeEventListener("abort", onParentAbort);
      if (signal?.aborted) throw new Error("Request aborted");
      if (attempt < maxRetries && err && !err.status && err.name !== "AbortError") {
        attempt += 1;
        await new Promise((r) => setTimeout(r, 800 * (2 ** (attempt - 1))));
        continue;
      }
      throw err;
    }
  }
}
