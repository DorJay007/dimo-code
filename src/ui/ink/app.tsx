import { useSyncExternalStore } from 'react';
import { dimoMark } from '../../../src/ui/brand/mark.js';
import { Box, Static, Text, render } from 'ink';
import type { RuntimePort, Mode, InkServices } from '../../agent/contracts.js';
import { Conversation } from './store.js';
import { clean, commands, matches, pageSize, MessageList, Composer, Picker, DetailViewer, PermissionDialog, type Menu, type Viewer } from './panels.js';

type Options = { initialPrompt?: string; initialAttachments?: unknown[]; maxTurns?: number; enhance?: boolean };
type Editor = { text: string; cursor: number };
type Key = { type: string; text?: string };
const segments = new Intl.Segmenter(undefined, { granularity: 'grapheme' });

export function edit(input: Editor, key: Key): Editor {
  const { text, cursor } = input;
  const parts = segments.segment(text);
  const prev = parts.containing(cursor - 1)?.index ?? 0;
  const next = cursor + (parts.containing(cursor)?.segment.length ?? 0);
  switch (key.type) {
    case 'left': return { text, cursor: prev };
    case 'right': return { text, cursor: next };
    case 'home': return { text, cursor: 0 };
    case 'end': return { text, cursor: text.length };
    case 'backspace': return { text: text.slice(0, prev) + text.slice(cursor), cursor: prev };
    case 'delete': return { text: text.slice(0, cursor) + text.slice(next), cursor };
    case 'tab': {
      const match = commands.find(c => c.startsWith(text));
      return text.startsWith('/') && match ? { text: match, cursor: match.length } : input;
    }
    case 'paste': case 'char': case 'newline': {
      const value = key.type === 'newline' ? '\n' : clean((key.text ?? '').replace(/\r\n?/g, '\n'));
      return { text: text.slice(0, cursor) + value + text.slice(cursor), cursor: cursor + value.length };
    }
    default: return input;
  }
}

type Screen = { store: Conversation; runtime: RuntimePort; editor: Editor; services: InkServices;
  mode: Mode; menu?: Menu; viewer?: Viewer; decision: number; context: string };
function App({ store, runtime, editor, services, mode, menu, viewer, decision, context }: Screen) {
  const { history, draft, tools, phase, usage, approval } = useSyncExternalStore(store.subscribe, store.snapshot);
  const width = process.stdout.columns || 80;
  return <Box flexDirection="column">
    <MessageList key={runtime.session.id + ':' + history[0]?.id} items={history} services={services} />
    {!history.length && !draft && !phase && !approval && !menu && !viewer && (process.stdout.columns || 80) >= 50 &&
      <Box marginY={1} paddingX={1} gap={3}>
        <Text>{dimoMark().join('\n')}</Text>
        <Box flexDirection="column" justifyContent="center">
          <Text bold>Dimo Code</Text>
          {services.providerReady() ? <Text dimColor>/model  切换模型    /sessions  历史会话</Text>
            : <Text color="yellow">未配置 API Key · dimo-code config init</Text>}
        </Box>
      </Box>}
    <Text dimColor wrap="truncate-start"> {clean(services.workspace).replace(/\s+/g, ' ')}</Text>
    <Box paddingX={1} gap={2}>
      <Text bold color="cyan">{mode}</Text>
      <Box flexGrow={1} flexShrink={1}><Text wrap="truncate">{clean(runtime.model)}{width >= 72 && <Text dimColor>  {runtime.thinking} · {runtime.sandbox?.mode}</Text>}</Text></Box>
      <Text color={runtime.permissionGate.autoApprove ? 'yellow' : undefined}>{mode !== 'agent' ? '只读' : runtime.permissionGate.autoApprove ? '自动审批' : '操作确认'}</Text>
    </Box>
    {draft && <Text>{clean(draft)}</Text>}
    {[...tools].map(([id, tool]) => <Text key={id} color="yellow" wrap="truncate">… {clean(tool)}</Text>)}
    {viewer ? <DetailViewer viewer={viewer} /> : approval ? <PermissionDialog request={approval} index={decision} /> :
      menu ? <Picker menu={menu} /> :
      phase ? <Text color="green">{phase} · Ctrl+C 取消</Text> : <Composer {...editor} />}
    <Text dimColor wrap="truncate"> {context}{usage && width >= 105 ? `   输入 ${usage.inputTokens} · 缓存 ${usage.cachedTokens} · 输出 ${usage.outputTokens}` : ''}{width >= 58 ? '   Ctrl+J 换行   /help' : ''}</Text>
  </Box>;
}

export function mount(runtime: RuntimePort, options: Options, services: InkServices) {
  const store = new Conversation();
  store.restore(runtime.session.messages);
  let mode: Mode = 'agent';
  let menu: Menu | undefined;
  let viewer: Viewer | undefined;
  let decision = 0;
  let context = services.context();
  let editor = { text: '', cursor: 0 };
  let active: AbortController | undefined;
  let answer: ((decision: string) => void) | undefined;
  const view = () => <App {...{ store, runtime, editor, services, mode, menu, viewer, decision, context }} />;
  const instance = render(view(), { incrementalRendering: true, maxFps: 30, exitOnCtrlC: false });
  const unsubscribe = runtime.events.subscribe(store.receive);
  const previous = runtime.permissionGate.promptApproval;
  const redraw = () => instance.rerender(view());
  const notice = (text: string) => store.append('notice', text);
  runtime.permissionGate.promptApproval = request => new Promise(resolve => {
    if (!active || active.signal.aborted || answer) return resolve('deny');
    decision = 0;
    redraw();
    answer = decision => {
      answer = undefined;
      viewer = undefined;
      store.update({ approval: null });
      resolve(decision);
    };
    store.update({ approval: request });
  });

  function select(command: string, value: string) {
    try {
      if (command === '/tools' || command === '/diff') {
        const item = store.details[Number(value)];
        const body = command === '/diff' ? item.diff : item.content;
        viewer = { title: item.label, lines: clean(body ?? '').split('\n'), top: 0, left: 0 };
        return;
      }
      const session = runtime.session;
      const result = services.select(command, value, mode);
      if (session !== runtime.session || command === '/rewind' || command === '/clear') store.restore(runtime.session.messages);
      context = services.context();
      notice(result);
    } catch (error) { notice(String(error)); }
    finally { redraw(); }
  }

  function open(command: string, arg = '') {
    const items = command === '/tools' || command === '/diff'
      ? store.details.map((d, i) => ({ value: String(i), label: `${d.label} · ${d.content.split('\n', 1)[0]}`, diff: d.diff }))
        .filter(d => command !== '/diff' || d.diff).reverse()
      : services.choices(command);
    if (!items.length) return notice('暂无可选记录');
    if (arg && items.some(item => item.value === arg)) return select(command, arg);
    menu = { command, items, index: 0, query: arg };
    redraw();
  }

  async function submit(prompt: string, attachments: unknown[] = []) {
    if (active || (!prompt && !attachments.length)) return;
    if (prompt === '/exit') return instance.unmount();
    if (prompt === '/help') return notice(`Enter 发送 · Tab 补全 · Ctrl+O 工具 · Ctrl+G 差异 · Ctrl+C 取消或退出\n${commands.join('  ')}`);
    const command = prompt.split(/\s+/, 1)[0];
    const arg = prompt.slice(command.length).trim();
    if (command === '/ask' || command === '/plan' || command === '/agent') {
      mode = command === '/ask' ? 'ask' : command === '/plan' ? 'plan' : 'agent';
      redraw();
      if (!arg && !attachments.length) return notice(`已切换 ${mode} 模式`);
      prompt = arg;
    } else if (prompt.startsWith('/') && prompt !== '/compact') {
      try {
        if (['/model', '/thinking', '/sessions', '/tools', '/diff'].includes(command)) return open(command, arg);
        if (command === '/clear' || command === '/rewind') return select(command, arg);
        if (['/new', '/fork', '/confirm', '/checkpoints', '/undo', '/redo'].includes(prompt)) return select(command, '');
        if (prompt === '/tasks' || prompt === '/mcp') return notice(services.status(command));
        return notice('未知命令，输入 /help 查看列表');
      } catch (error) { return notice(String(error)); }
    }
    active = new AbortController();
    const { signal } = active;
    store.update({ phase: '处理中' });
    try {
      if (command === '/compact') {
        const result = await runtime.compactNow({ signal });
        return notice(result.compacted ? `已压缩 ${result.droppedCount} 条消息` : '无需压缩');
      }
      store.append('user', prompt || '[附件]');
      const input = options.enhance && prompt ? await runtime.enhance(prompt, { signal }) : prompt;
      signal.throwIfAborted();
      await runtime.runTurn(input, { attachments, signal, mode, maxTurns: options.maxTurns });
    } catch (error) {
      if (!signal.aborted) store.append('notice', String(error));
    } finally {
      store.finish();
      if (signal.aborted) store.append('notice', '已取消');
      active = undefined;
      context = services.context();
      redraw();
    }
  }

  function handle(key: Key) {
    if (key.type === 'ctrl_c' || key.type === 'ctrl_d') {
      if (!active) return instance.unmount();
      active.abort();
      answer?.('deny');
      return;
    }
    if (answer && !viewer) {
      const request = store.snapshot().approval;
      if (key.type === 'ctrl_g' && request?.diff) {
        viewer = { title: request.preview, lines: clean(request.diff).split('\n'), top: 0, left: 0 };
        return redraw();
      }
      if (key.type === 'up' || key.type === 'down') {
        decision = Math.max(0, Math.min(3, decision + (key.type === 'up' ? -1 : 1)));
        redraw();
      } else if (key.type === 'enter') answer(['deny', 'allow', 'allow_tool', 'allow_all'][decision]);
      else if (key.type === 'char' && key.text?.toLowerCase() === 'y') answer('allow');
      else if (key.type === 'escape' || (key.type === 'char' && key.text?.toLowerCase() === 'n')) answer('deny');
      return;
    }
    if (active && !viewer) return;
    if (viewer) {
      const delta: Record<string, number> = { up: -1, down: 1, page_up: -pageSize(), page_down: pageSize() };
      viewer.top = Math.max(0, Math.min(viewer.lines.length - pageSize(), viewer.top + (delta[key.type] ?? 0)));
      if (key.type === 'left' || key.type === 'right') viewer.left = Math.max(0, viewer.left + (key.type === 'left' ? -10 : 10));
      if (key.type === 'escape' || key.text === 'q') viewer = undefined;
      return redraw();
    }
    if (menu) {
      const list = matches(menu);
      if (key.type === 'escape') menu = undefined;
      else if (key.type === 'enter' && list[menu.index]) {
        const { command, index } = menu;
        if (command !== '/tools' && command !== '/diff') menu = undefined;
        return select(command, list[index].value);
      } else if (key.type === 'up' || key.type === 'down') {
        menu.index = Math.max(0, Math.min(list.length - 1, menu.index + (key.type === 'up' ? -1 : 1)));
      } else if (key.type === 'char' || key.type === 'backspace') {
        menu.query = key.type === 'char' ? menu.query + clean(key.text ?? '') : Array.from(menu.query).slice(0, -1).join('');
        menu.index = 0;
      }
      return redraw();
    }
    if (key.type === 'ctrl_o' || key.type === 'ctrl_g') return open(key.type === 'ctrl_o' ? '/tools' : '/diff');
    if (key.type === 'enter') {
      const prompt = editor.text.trim();
      editor = { text: '', cursor: 0 };
      instance.rerender(view());
      void submit(prompt);
    } else {
      editor = edit(editor, key);
      instance.rerender(view());
    }
  }

  void submit(options.initialPrompt ?? '', options.initialAttachments);
  return { handle, close: instance.unmount, done: instance.waitUntilExit().finally(() => {
    unsubscribe();
    active?.abort();
    answer?.('deny');
    store.finish();
    runtime.permissionGate.promptApproval = previous;
    instance.cleanup();
  }) };
}