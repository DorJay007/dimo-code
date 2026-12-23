import { historyCommand } from '../agent/checkpoints.js';
import { Session, listSessions } from '../agent/session.js';
import { THINKING_LEVELS, inferContextWindow } from '../config/defaults.js';
import { isProviderExecutable } from '../config/store.js';
import { renderMarkdownForTerminal } from './markdown.js';

// Expose presentation data and actions, not provider credentials or session files.
export function createInkServices(runtime) {
  let sessions = [];
  const cwd = runtime.cwd;
  const switchSession = session => {
    runtime.session = session;
    runtime.permissionGate.allowedTools.clear();
    return `会话 ${session.id}`;
  };
  return {
    workspace: cwd,
    providerReady: () => isProviderExecutable(runtime.provider),
    markdown: (text, width) => renderMarkdownForTerminal(text, { maxWidth: width }),
    context() {
      const used = runtime.getEstimatedContextTokens();
      const limit = inferContextWindow(runtime.model);
      return `上下文 ≈${used}/${limit} (${Math.round(used * 100 / limit)}%)`;
    },
    choices(command) {
      if (command === '/model') return runtime.config.providers.flatMap(p => p.models.map(model => ({
        value: `${p.id}:${model}`, label: `${p.id}:${model}${isProviderExecutable(p) ? '' : ' · 未配置密钥'}`
      })));
      if (command === '/thinking') return THINKING_LEVELS.map(value => ({ value, label: value }));
      if (command === '/sessions') {
        if (runtime.session.inMemory) throw new Error('--no-session 模式下不能切换到磁盘会话');
        sessions = listSessions(cwd, { limit: 50 });
        return sessions.map(s => ({ value: s.id, label: `${s.id} · ${s.title || '空会话'} · ${s.messageCount} 条` }));
      }
      return [];
    },
    select(command, value, mode) {
      switch (command) {
        case '/undo': case '/redo': case '/rewind': case '/checkpoints': case '/clear':
          return historyCommand(runtime, command, value, mode);
        case '/model': {
          const { model, provider } = runtime.setModel(value);
          return `当前模型 ${provider.id}:${model}`;
        }
        case '/thinking':
          if (!THINKING_LEVELS.includes(value)) throw new Error('无效推理强度');
          runtime.setThinking(value);
          return `推理强度 ${value}`;
        case '/sessions': {
          const selected = sessions.find(s => s.id === value);
          if (!selected || runtime.session.inMemory) throw new Error('当前工作区找不到该会话');
          if (value === runtime.session.id) return `当前会话 ${value}`;
          return switchSession(Session.loadFromFile(selected.path, { cwd }));
        }
        case '/new': return switchSession(Session.create({ cwd, inMemory: runtime.session.inMemory }));
        case '/fork': return switchSession(Session.forkFrom(runtime.session, { cwd }));
        case '/confirm':
          runtime.setAutoApprove(false);
          runtime.permissionGate.allowedTools.clear();
          return '已恢复逐次审批';
        default: throw new Error('未知操作');
      }
    },
    status(command) {
      if (command === '/tasks') return runtime.taskStore.formatMarkdown();
      if (runtime.mcpError) return String(runtime.mcpError);
      const entries = runtime.mcpManager?.listStatuses() ?? [];
      return entries.map(s => `${s.name} · ${s.connected ? `${s.tools} 个工具` : s.error || '连接中'}`).join('\n') || '暂无 MCP 服务';
    }
  };
}