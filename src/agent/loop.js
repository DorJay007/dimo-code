import { isProviderExecutable, resolveActiveProviderAndModel } from "../config/store.js";
import { streamModelTurn } from "../providers/index.js";
import { budgetToolResult } from "../tools/fs-utils.js";
import { review } from './checkpoints.js';
import { scheduleTools } from "../tools/scheduler.js";
import { AgentEvents } from "./events.js";
import { turnPolicy, waitForTools } from "./modes.js";
import { compactMessages, estimateMessagesTokens, shouldCompact } from "../context/compaction.js";
import { enhancePrompt } from "../context/enhancer.js";
import { buildSystemPrompt } from "../context/system-prompt.js";
import { loadWorkspaceMemories } from "../tools/memory.js";

export class AgentRuntime {
  events = new AgentEvents();
  constructor({
    cwd,
    config,
    provider,
    model,
    thinking,
    session,
    toolRegistry,
    permissionGate,
    sandbox = null,
    codebaseIndex = null,
    mcpManager = null,
    rules = [],
    skills = [],
    taskStore = null,
    processManager = null,
    extraSystem = ""
  }) {
    this.cwd = cwd;
    this.config = config;
    this.provider = provider;
    this.model = model;
    this.thinking = thinking || config?.thinking || "medium";
    this.session = session;
    this.toolRegistry = toolRegistry;
    this.permissionGate = permissionGate;
    this.sandbox = sandbox;
    this.codebaseIndex = codebaseIndex;
    this.mcpManager = mcpManager;
    this.rules = rules;
    this.skills = skills;
    this.taskStore = taskStore;
    this.processManager = processManager;
    this.extraSystem = extraSystem;
    this.rebuildSystemPrompt();
  }

  rebuildSystemPrompt() {
    this.systemPrompt = buildSystemPrompt({
      cwd: this.cwd,
      rules: this.rules,
      skills: this.skills,
      memories: loadWorkspaceMemories(this.cwd),
      sandbox: this.sandbox,
      extraSystem: this.extraSystem
    });
  }

  setModel(modelSpec, providerId = "") {
    const resolved = resolveActiveProviderAndModel(this.config, { providerId, model: modelSpec });
    if (!resolved.provider) throw new Error(`Provider not found for "${providerId || modelSpec}"`);
    this.provider = resolved.provider;
    this.model = resolved.model || modelSpec;
    return { provider: this.provider, model: this.model };
  }

  setThinking(level) {
    this.thinking = level;
  }

  setAutoApprove(flag) {
    this.permissionGate.setAutoApprove(flag);
  }

  getEstimatedContextTokens() {
    return estimateMessagesTokens(this.systemPrompt, this.session.messages);
  }

  _resolveAuxiliaryTarget() {
    const auxPid = this.config?.auxiliary?.providerId;
    const auxModel = this.config?.auxiliary?.model;
    if (auxPid || auxModel) {
      const r = resolveActiveProviderAndModel(this.config, { providerId: auxPid, model: auxModel });
      if (r.provider && isProviderExecutable(r.provider) && r.model) return r;
    }
    return { provider: this.provider, model: this.model };
  }

  _resolveEnhancerTarget() {
    const enhPid = this.config?.enhancer?.providerId;
    const enhModel = this.config?.enhancer?.model;
    if (enhPid || enhModel) {
      const r = resolveActiveProviderAndModel(this.config, { providerId: enhPid, model: enhModel });
      if (r.provider && isProviderExecutable(r.provider) && r.model) return r;
    }
    return { provider: this.provider, model: this.model };
  }

  async compactNow({ signal } = {}) {
    const aux = this._resolveAuxiliaryTarget();
    const res = await compactMessages({
      messages: this.session.messages,
      provider: this.provider,
      model: this.model,
      auxiliaryProvider: aux.provider,
      auxiliaryModel: aux.model,
      keepRecentMessages: this.config?.compaction?.keepRecentMessages || 8,
      maxSummaryTokens: this.config?.compaction?.maxSummaryTokens || 1536,
      sessionId: this.session.id,
      signal
    });
    if (res.compacted) {
      this.session.recordCompaction(res.messages, {
        summary: res.summary,
        droppedCount: res.droppedCount
      });
    }
    return res;
  }

  async enhance(draftPrompt, { signal } = {}) {
    const target = this._resolveEnhancerTarget();
    return await enhancePrompt({
      draftPrompt,
      recentMessages: this.session.messages,
      provider: target.provider,
      model: target.model,
      sessionId: this.session.id,
      signal
    });
  }

  async runTurn(userInput, { attachments = [], signal, onEvent: callback, maxTurns, mode = "agent" } = {}) {
    const onEvent = event => {
      callback?.(event);
      this.events.publish(event);
    };
    let textInput = String(userInput ?? "").trim();
    const list = Array.isArray(attachments) ? attachments : [];
    const textFiles = list.filter((a) => a?.kind === "file" && a.textContent !== undefined);
    const mediaAttachments = list.filter((a) => a?.kind === "image" || a?.kind === "pdf");

    if (!textInput && list.length === 0) return { text: "", turns: 0, usage: null };
    if (!textInput && list.length > 0) {
      textInput = "请查看并分析附带的图片或文件内容。";
    }
    if (textFiles.length > 0) {
      const fileBlocks = textFiles
        .map((f) => `<attached_file name="${f.name}" path="${f.filePath || f.name}">\n${f.textContent}\n</attached_file>`)
        .join("\n\n");
      textInput = `${fileBlocks}\n\n${textInput}`;
    }

    if (!this.provider || !isProviderExecutable(this.provider)) {
      throw new Error("未配置可用的 API Key。请先运行 `dimo-code config init`、`dimo-code config import <file.json>` 或设置环境变量 `DIMO_CODE_API_KEY` / `OPENAI_API_KEY`。");
    }

    if (mode === "agent" && this.mcpReady) await waitForTools(this.mcpReady, signal);
    if (mode === "agent" && this.mcpError) throw this.mcpError;
    const policy = turnPolicy(mode, this.toolRegistry, this.systemPrompt);
    const checkpointTurn = { messages: this.session.messages.slice(), anchor: this.session.lastEntryId, count: 0 };
    this.session.appendMessage({
      role: "user",
      content: textInput,
      ...(mediaAttachments.length ? { attachments: mediaAttachments } : {})
    });
    const limitTurns = Math.max(1, Number(maxTurns) || this.config?.maxTurns || 40);
    const toolSchemas = policy.schemas;
    const toolBudget = this.config?.toolResultMaxChars || 24000;

    let finalText = "";
    let turnCount = 0;
    const turnUsage = { inputTokens: 0, cachedTokens: 0, outputTokens: 0 };
    const startedAt = Date.now();

    for (let step = 0; step < limitTurns; step++) {
      if (signal?.aborted) {
        onEvent?.({ type: "aborted" });
        break;
      }

      // Automatic context compaction check
      if (shouldCompact({
        system: this.systemPrompt,
        messages: this.session.messages,
        model: this.model,
        compactionConfig: this.config?.compaction
      })) {
        onEvent?.({ type: "compaction_start" });
        const cmp = await this.compactNow({ signal });
        if (cmp.compacted) {
          onEvent?.({ type: "compaction_done", droppedCount: cmp.droppedCount });
        }
      }

      turnCount += 1;
      onEvent?.({ type: "llm_start", step: turnCount, model: this.model, provider: this.provider.id });

      const result = await streamModelTurn({
        provider: this.provider,
        model: this.model,
        system: mode === "agent" ? this.systemPrompt : policy.system,
        messages: this.session.messages,
        tools: toolSchemas,
        thinking: this.thinking,
        sessionId: this.session.id,
        endpointTag: "cli-chat",
        timeoutMs: this.config?.timeoutMs || 180000,
        signal,
        onEvent: (ev) => onEvent?.(ev)
      });

      if (result.usage) {
        turnUsage.inputTokens += result.usage.inputTokens || 0;
        turnUsage.cachedTokens += result.usage.cachedTokens || 0;
        turnUsage.outputTokens += result.usage.outputTokens || 0;
        this.session.recordUsage(result.usage);
        onEvent?.({ type: "usage", usage: result.usage, elapsedMs: result.elapsedMs, model: this.model });
      }

      this.session.appendMessage({
        role: "assistant",
        content: result.text || "",
        ...(result.toolCalls.length ? { toolCalls: result.toolCalls } : {})
      });

      if (result.text) finalText = result.text;

      if (!result.toolCalls.length) {
        onEvent?.({
          type: "turn_end",
          text: finalText,
          turns: turnCount,
          usage: turnUsage,
          elapsedMs: Date.now() - startedAt
        });
        return { text: finalText, turns: turnCount, usage: turnUsage, elapsedMs: Date.now() - startedAt };
      }

      const runSingleTool = async (tc) => {
        const tool = policy.get(tc.name);
        if (!tool) {
          const errText = `Error: Tool "${tc.name}" unavailable in ${mode} mode. Available tools: ${toolSchemas.map(t => t.name).join(", ")}`;
          onEvent?.({ type: "tool_end", id: tc.id, name: tc.name, isError: true, content: errText, elapsedMs: 0 });
          return { toolCallId: tc.id, toolName: tc.name, content: errText, isError: true };
        }

        const preview = typeof tool.preview === "function"
          ? tool.preview(tc.arguments)
          : `${tc.name}(${JSON.stringify(tc.arguments || {}).slice(0, 100)})`;
        onEvent?.({ type: "tool_start", id: tc.id, name: tc.name, arguments: tc.arguments, preview, mutating: Boolean(tool.mutating) });

        const t0 = Date.now();
        const gate = tool.checkpoint ? { approved: true } : await this.permissionGate.check(tool, tc.arguments);
        if (signal?.aborted) {
          const content = "Cancelled before execution.";
          onEvent?.({ type: "tool_end", id: tc.id, name: tc.name, isError: true, content, elapsedMs: Date.now() - t0 });
          return { toolCallId: tc.id, toolName: tc.name, content, isError: true };
        }
        if (!gate.approved) {
          const deniedMsg = `Permission denied for ${tc.name}: ${gate.reason || "user declined"}`;
          onEvent?.({ type: "tool_end", id: tc.id, name: tc.name, isError: true, denied: true, content: deniedMsg, elapsedMs: Date.now() - t0 });
          return { toolCallId: tc.id, toolName: tc.name, content: deniedMsg, isError: true };
        }

        let execRes;
        try {
          execRes = tool.checkpoint ? await review(this, tool, tc.arguments, signal, checkpointTurn) : await tool.execute(tc.arguments, {
            signal,
            onOutput: (chunk) => onEvent?.({ type: "tool_output", id: tc.id, name: tc.name, chunk })
          });
        } catch (err) {
          execRes = { content: `Tool "${tc.name}" threw error: ${err?.message || String(err)}`, isError: true };
        }

        const content = budgetToolResult(execRes?.content ?? "", toolBudget);
        const isError = Boolean(execRes?.isError);
        const elapsedMs = Date.now() - t0;

        onEvent?.({
          type: "tool_end",
          id: tc.id,
          name: tc.name,
          isError,
          content,
          diff: execRes?.diff || "",
          diffStats: execRes?.diffStats || null,
          elapsedMs
        });
        if (tc.name === "remember" && !isError) this.rebuildSystemPrompt();
        return { toolCallId: tc.id, toolName: tc.name, content, isError };
      };

      await scheduleTools(result.toolCalls, {
        registry: policy, execute: runSingleTool, signal, onEvent,
        maxParallelReads: this.config?.maxParallelReads,
        record: out => this.session.appendMessage({ role: "tool", ...out })
      });
    }

    onEvent?.({
      type: "turn_end",
      text: finalText,
      turns: turnCount,
      usage: turnUsage,
      elapsedMs: Date.now() - startedAt,
      hitMaxTurns: turnCount >= limitTurns
    });
    return { text: finalText, turns: turnCount, usage: turnUsage, elapsedMs: Date.now() - startedAt };
  }

  dispose() {
    this.events.clear();
    this.codebaseIndex?.dispose?.();
    try { this.processManager?.killAll(); } catch {}
    try { this.mcpManager?.closeAll(); } catch {}
    try { this.sandbox?.cleanup(); } catch {}
  }
}
