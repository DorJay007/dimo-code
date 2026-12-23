import { memo } from 'react';
import { Box, Static, Text } from 'ink';
import { stripVTControlCharacters } from 'node:util';
import type { Approval, Choice, InkServices } from '../../agent/contracts.js';
import type { Message } from './store.js';

export const clean = (s: string) => stripVTControlCharacters(s).replace(/[\x00-\x08\x0b-\x1f\x7f]/g, '');
export const commands = ['/help', '/model', '/thinking', '/sessions', '/new', '/fork', '/ask', '/plan', '/agent', '/compact', '/tasks', '/mcp', '/confirm', '/tools', '/diff', '/exit'];
commands.push('/checkpoints', '/undo', '/redo', '/rewind', '/clear');
export const approvals = ['拒绝', '允许一次', '本会话允许此工具', '开启自动审批'];
export type Menu = { command: string; items: Choice[]; index: number; query: string };
export type Viewer = { title: string; lines: string[]; top: number; left: number };
export const pageSize = () => Math.max(2, Math.min(18, (process.stdout.rows || 24) - 10));
export const matches = (menu: Menu) => menu.items.filter(item => item.label.toLowerCase().includes(menu.query.toLowerCase()));

export const MessageList = memo(function MessageList({ items, services }: { items: Message[]; services: InkServices }) {
  return <Static items={items}>{item => {
    const text = clean(item.text);
    if (item.role === 'assistant') return <Text key={item.id}>{services.markdown(text, Math.max(24, (process.stdout.columns || 80) - 2))}</Text>;
    return <Text key={item.id} color={item.role === 'user' ? 'cyan' : item.role === 'notice' ? 'yellow' : 'gray'}>
      {item.role === 'user' ? '❯ ' : ''}{text}
    </Text>;
  }}</Static>;
});

export function PermissionDialog({ request, index }: { request: Approval; index: number }) {
  return <Box flexDirection="column" borderStyle="round" borderColor="yellow">
    <Text>{clean(request.toolName)} · {clean(request.preview)}</Text>
    {request.diff && <Text color="cyan">Ctrl+G 预览差异（可能截断）</Text>}
    {approvals.map((label, i) => <Text key={label} inverse={index === i}>{index === i ? '› ' : '  '}{label}</Text>)}
    <Text dimColor>↑↓ 选择 · Enter 确认 · Y 仅本次 · N / Esc 拒绝</Text>
  </Box>;
}

export function Picker({ menu }: { menu: Menu }) {
  const items = matches(menu);
  const size = Math.min(pageSize(), 8);
  const start = Math.max(0, menu.index - size + 1);
  return <Box flexDirection="column">
    <Text color="cyan">{menu.command} · 筛选: {menu.query} · {items.length} 项</Text>
    {items.slice(start, start + size).map((item, i) => <Text wrap="truncate" key={item.value} inverse={start + i === menu.index}>{clean(item.label)}</Text>)}
    <Text dimColor>↑↓ 选择 · Enter 确认 · Esc 返回</Text>
  </Box>;
}

export function DetailViewer({ viewer }: { viewer: Viewer }) {
  const { title, lines, top, left } = viewer;
  return <Box flexDirection="column">
    <Text color="cyan">{clean(title)} · {top + 1}/{lines.length}</Text>
    {lines.slice(top, top + pageSize()).map((line, i) => <Text key={i} wrap="truncate-end" color={
      line.startsWith('+') ? 'green' : line.startsWith('-') ? 'red' : line.startsWith('@@') ? 'cyan' : undefined
    }>{Array.from(line).slice(left).join('') || ' '}</Text>)}
    <Text dimColor>↑↓ 滚动 · ←→ 横移 · PgUp/PgDn 翻页 · Esc 返回</Text>
  </Box>;
}

export function Composer({ text, cursor }: { text: string; cursor: number }) {
  const suggestions = text.startsWith('/') && !text.includes(' ') ? commands.filter(c => c.startsWith(text)) : [];
  return <Box flexDirection="column">
    <Box borderStyle="round" borderColor="gray" paddingX={1}>
      <Text color="cyan">❯ </Text>
      <Box flexShrink={1}><Text>{text.slice(0, cursor)}<Text color="cyan">▏</Text>{text.slice(cursor)}{!text && <Text dimColor>描述任务，或输入 / 查看命令</Text>}</Text></Box>
    </Box>
    {suggestions.length > 0 && <Text wrap="truncate"> <Text color="cyan">Tab 补全  {suggestions[0]}</Text><Text dimColor>  {suggestions.slice(1, 5).join('  ')}{suggestions.length > 5 ? '  …' : ''}</Text></Text>}
  </Box>;
}