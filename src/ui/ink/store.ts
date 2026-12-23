import type { AgentEvent, Approval, Usage } from '../../agent/contracts.js';

export type Message = { id: number; role: 'user' | 'assistant' | 'tool' | 'notice'; text: string };
export type Detail = { label: string; content: string; diff?: string };
type State = {
  history: Message[]; draft: string; phase: string; approval: Approval | null;
  tools: Map<string, string>; usage: Usage | null;
};

// Only the active text is mutable between frames. Never delay approvals or final output.
export class Conversation {
  details: Detail[] = [];
  private group: Detail[] = [];
  private state: State = { history: [], draft: '', phase: '', approval: null, tools: new Map(), usage: null };
  private listeners = new Set<() => void>();
  private timer?: ReturnType<typeof setTimeout>;
  private buffer = '';
  private id = 0;
  private streamed = false;

  snapshot = () => this.state;
  subscribe = (fn: () => void) => {
    this.listeners.add(fn);
    return () => { this.listeners.delete(fn); };
  };

  update(change: Partial<State>) {
    this.state = { ...this.state, ...change };
    for (const fn of this.listeners) fn();
  }

  append(role: Message['role'], text: string) {
    if (text) this.update({ history: [...this.state.history, { id: ++this.id, role, text }] });
  }

  restore(messages: Array<{ role: string; content: string }>) {
    this.finish();
    this.details = [];
    const history: Message[] = [];
    for (const { role, content } of messages.slice(-100)) {
      if ((role === 'user' || role === 'assistant') && typeof content === 'string' && content) {
        history.push({ id: ++this.id, role, text: content });
      }
    }
    this.update({ history, usage: null });
  }

  private flushGroup() {
    if (!this.group.length) return;
    const summary = this.group.length === 1 ? this.group[0]!.label
      : `${this.group.length} 次工具调用 · ${this.group.filter(item => item.label.startsWith('✗')).length} 失败 · Ctrl+O 详情`;
    this.group = [];
    this.append('tool', summary);
  }

  private commit() {
    clearTimeout(this.timer);
    this.timer = undefined;
    const text = this.state.draft + this.buffer;
    this.buffer = '';
    if (text) {
      this.update({ draft: '' });
      this.append('assistant', text);
    }
  }

  finish() {
    this.flushGroup();
    this.commit();
    this.streamed = false;
    this.update({ phase: '', tools: new Map(), approval: null });
  }

  receive = (event: AgentEvent) => {
    switch (event.type) {
      case 'llm_start': this.flushGroup(); this.update({ phase: '生成中' }); break;
      case 'compaction_start': this.update({ phase: '压缩上下文' }); break;
      case 'thinking_delta':
        if (this.state.phase !== '思考中') this.update({ phase: '思考中' });
        break;
      case 'text_delta':
        this.flushGroup();
        this.streamed = true;
        this.buffer += event.text;
        this.timer ??= setTimeout(() => {
          this.timer = undefined;
          const draft = this.state.draft + this.buffer;
          this.buffer = '';
          this.update({ draft, phase: '生成中' });
        }, 33);
        break;
      case 'tool_start':
        this.commit();
        this.update({ tools: new Map(this.state.tools).set(event.id, `${event.name} ${event.preview}`) });
        break;
      case 'tool_end': {
        const tools = new Map(this.state.tools);
        const preview = tools.get(event.id);
        tools.delete(event.id);
        this.update({ tools });
        const item = {
          label: `${event.isError ? '✗' : '✓'} ${event.name}${event.diff ? ' · Ctrl+G 差异' : ''}`,
          content: `${preview || event.name}\n${event.content ?? ''}`, diff: event.diff
        };
        this.details = [...this.details.slice(-49), item];
        this.group.push(item);
        break;
      }
      case 'usage': this.update({ usage: event.usage }); break;
      case 'turn_end':
        this.flushGroup();
        this.commit();
        if (!this.streamed) this.append('assistant', event.text);
        if (event.hitMaxTurns) this.append('notice', '已达到最大轮次');
        this.update({ usage: event.usage });
        break;
    }
  };
}