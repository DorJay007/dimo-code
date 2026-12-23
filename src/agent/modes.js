// Do not trust a provider to only request tools advertised in the schema.
const inspection = new Set(['read', 'ls', 'grep', 'find', 'codebase_search']);

export function turnPolicy(mode, registry, system) {
  if (!['agent', 'ask', 'plan'].includes(mode)) throw new Error(`Unknown agent mode: ${mode}`);
  const allowed = name => mode === 'agent' || (inspection.has(name) && registry.get(name)?.mutating === false);
  const hint = mode === 'plan'
    ? 'Inspect only. Return a proposed plan with files, ordered steps, risks and verification. Do not implement it. Wait for explicit user approval.'
    : 'Answer using read-only inspection. Do not modify files or run commands.';
  return {
    system: mode === 'agent' ? system : `${system}\n\n${hint}`,
    schemas: registry.toProviderSchemas().filter(tool => allowed(tool.name)),
    get: name => allowed(name) ? registry.get(name) : null
  };
}

export async function waitForTools(ready, signal) {
  if (!signal) return ready;
  signal.throwIfAborted();
  let abort;
  try {
    await Promise.race([ready, new Promise((_, reject) => {
      abort = () => reject(signal.reason);
      signal.addEventListener('abort', abort, { once: true });
    })]);
  } finally {
    signal.removeEventListener('abort', abort);
  }
}