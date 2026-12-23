import { createReadTool } from "./read.js";
import { createEditTool } from "./edit.js";
import { createDeleteFileTool, createWriteTool } from "./write.js";
import { createFindTool, createGrepTool, createLsTool } from "./search.js";
import { createBashTools, ProcessManager } from "./bash.js";
import { createWebTools } from "./web.js";
import { createTasklistTool, TaskStore } from "./tasklist.js";
import { createRememberTool } from "./memory.js";
import { createCodebaseSearchTool } from "../index/codebase-index.js";

export class ToolRegistry {
  constructor() {
    this.tools = new Map();
  }

  register(tool) {
    if (!tool?.name) throw new Error("Tool must have a name");
    this.tools.set(tool.name, tool);
  }

  get(name) {
    return this.tools.get(name) || null;
  }

  list() {
    // Deterministic alphabetical sort keeps tool definitions stable for LLM prompt caching!
    return Array.from(this.tools.values()).sort((a, b) => a.name.localeCompare(b.name));
  }

  toProviderSchemas() {
    return this.list().map((t) => ({
      name: t.name,
      description: t.description,
      parameters: t.parameters || { type: "object", properties: {} }
    }));
  }
}

export function createDefaultToolRegistry({
  cwd,
  config,
  sandbox = null,
  codebaseIndex = null,
  mcpManager = null,
  taskStore = new TaskStore(),
  processManager = new ProcessManager(),
  enabledToolsFilter = null
} = {}) {
  const registry = new ToolRegistry();
  const maxOutputChars = config?.toolResultMaxChars || 24000;
  const { bashTool, processManageTool } = createBashTools(cwd, processManager, { maxOutputChars, sandbox });
  const { webFetchTool, webSearchTool } = createWebTools(config?.search);

  const builtIns = [
    createReadTool(cwd),
    createEditTool(cwd, { sandbox }),
    createWriteTool(cwd, { sandbox }),
    createDeleteFileTool(cwd, { sandbox }),
    createGrepTool(cwd),
    createFindTool(cwd),
    createLsTool(cwd),
    bashTool,
    processManageTool,
    webFetchTool,
    webSearchTool,
    createTasklistTool(taskStore),
    createRememberTool(cwd)
  ];

  if (codebaseIndex) {
    builtIns.push(createCodebaseSearchTool(codebaseIndex));
  }

  const filterSet = Array.isArray(enabledToolsFilter) && enabledToolsFilter.length
    ? new Set(enabledToolsFilter.map((s) => String(s).trim()))
    : null;

  for (const t of builtIns) {
    if (!filterSet || filterSet.has(t.name)) registry.register(t);
  }

  if (mcpManager) {
    for (const mcpTool of mcpManager.getToolAdapters()) {
      if (!filterSet || filterSet.has(mcpTool.name)) registry.register(mcpTool);
    }
  }

  return { registry, taskStore, processManager };
}
