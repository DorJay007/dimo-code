import { budgetToolResult } from "./fs-utils.js";

function htmlToReadableText(html) {
  return String(html || "")
    .replace(/<script[\s\S]*?<\/script>/gi, " ")
    .replace(/<style[\s\S]*?<\/style>/gi, " ")
    .replace(/<noscript[\s\S]*?<\/noscript>/gi, " ")
    .replace(/<\/(p|div|li|tr|h[1-6]|pre|blockquote|section|article)>/gi, "\n")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<[^>]+>/g, " ")
    .replace(/&nbsp;/g, " ")
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, "\"")
    .replace(/&#39;/g, "'")
    .replace(/[ \t]+\n/g, "\n")
    .replace(/\n{3,}/g, "\n\n")
    .replace(/[ \t]{2,}/g, " ")
    .trim();
}

export function createWebTools(searchConfig = {}) {
  const webFetchTool = {
    name: "web_fetch",
    mutating: false,
    description: "Fetch an HTTP(S) web page or API endpoint and return cleaned readable text.",
    parameters: {
      type: "object",
      properties: {
        url: { type: "string", description: "HTTP(S) URL to fetch." },
        max_chars: { type: "integer", description: "Max characters to return (default: 16000)." }
      },
      required: ["url"]
    },
    preview(args) {
      const u = String(args?.url || "");
      return u.length > 68 ? `${u.slice(0, 68)}…` : u;
    },
    async execute(args, ctx = {}) {
      const url = String(args?.url || "").trim();
      if (!/^https?:\/\//i.test(url)) {
        return { content: "Error: URL must start with http:// or https://", isError: true };
      }
      const maxChars = Math.min(30000, Math.max(1000, Number(args?.max_chars) || 16000));
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 20000);
      const onAbort = () => controller.abort();
      ctx.signal?.addEventListener("abort", onAbort, { once: true });

      try {
        const res = await fetch(url, {
          headers: { "user-agent": "dimo-code/1.2 (+https://github.com/DorJay007)" },
          signal: controller.signal
        });
        const contentType = String(res.headers.get("content-type") || "");
        const raw = await res.text();
        if (!res.ok) {
          return { content: `Error: HTTP ${res.status} fetching ${url}\n${raw.slice(0, 400)}`, isError: true };
        }
        const cleaned = contentType.includes("html") ? htmlToReadableText(raw) : raw;
        return {
          content: `URL: ${url} (${res.status}, ${contentType || "text"})\n\n${budgetToolResult(cleaned, maxChars)}`,
          isError: false
        };
      } catch (err) {
        return { content: `Error fetching ${url}: ${err.message}`, isError: true };
      } finally {
        clearTimeout(timer);
        ctx.signal?.removeEventListener("abort", onAbort);
      }
    }
  };

  const webSearchTool = {
    name: "web_search",
    mutating: false,
    description: "Search the web for documentation, APIs, error messages, or current facts.",
    parameters: {
      type: "object",
      properties: {
        query: { type: "string", description: "Search query string." },
        num_results: { type: "integer", description: "Number of results (default: 5, max: 10)." }
      },
      required: ["query"]
    },
    preview(args) {
      return `"${String(args?.query || "").slice(0, 52)}"`;
    },
    async execute(args, ctx = {}) {
      const query = String(args?.query || "").trim();
      if (!query) return { content: "Error: query is required.", isError: true };
      const limit = Math.min(10, Math.max(1, Number(args?.num_results) || 5));

      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 15000);
      const onAbort = () => controller.abort();
      ctx.signal?.addEventListener("abort", onAbort, { once: true });

      try {
        if (searchConfig?.endpoint) {
          const headers = { "content-type": "application/json" };
          if (searchConfig.apiKey) headers["authorization"] = `Bearer ${searchConfig.apiKey}`;
          const res = await fetch(searchConfig.endpoint, {
            method: "POST",
            headers,
            body: JSON.stringify({ query, num_results: limit }),
            signal: controller.signal
          });
          const text = await res.text();
          return { content: budgetToolResult(text, 12000), isError: !res.ok };
        }

        const url = `https://html.duckduckgo.com/html/?q=${encodeURIComponent(query)}`;
        const res = await fetch(url, {
          headers: { "user-agent": "Mozilla/5.0 (compatible; dimo-code/1.2)" },
          signal: controller.signal
        });
        const html = await res.text();
        if (!res.ok) return { content: `Error: search HTTP ${res.status}`, isError: true };

        const results = [];
        const regex = /<a[^>]*class="result__a"[^>]*href="([^"]+)"[^>]*>([\s\S]*?)<\/a>[\s\S]*?(?:<a[^>]*class="result__snippet"[^>]*>([\s\S]*?)<\/a>)?/gi;
        let m;
        while ((m = regex.exec(html)) && results.length < limit) {
          let href = m[1];
          const uddg = href.match(/uddg=([^&]+)/);
          if (uddg) href = decodeURIComponent(uddg[1]);
          const title = htmlToReadableText(m[2]);
          const snippet = htmlToReadableText(m[3] || "");
          if (title && href) results.push(`${results.length + 1}. ${title}\n   ${href}${snippet ? `\n   ${snippet}` : ""}`);
        }
        if (!results.length) return { content: `No web results extracted for "${query}".`, isError: false };
        return { content: results.join("\n\n"), isError: false };
      } catch (err) {
        return { content: `Error searching "${query}": ${err.message}`, isError: true };
      } finally {
        clearTimeout(timer);
        ctx.signal?.removeEventListener("abort", onAbort);
      }
    }
  };

  return { webFetchTool, webSearchTool };
}
