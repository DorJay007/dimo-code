export type Usage = { inputTokens: number; outputTokens: number; cachedTokens: number };
export type AgentEvent =
  | { type: 'llm_start'; step: number; model: string; provider: string }
  | { type: 'thinking_delta' | 'text_delta'; text: string }
  | { type: 'tool_start'; id: string; name: string; preview: string; mutating: boolean }
  | { type: 'tool_output'; id: string; name: string; chunk: string }
  | { type: 'tool_end'; id: string; name: string; content: string; isError: boolean; diff?: string }
  | { type: 'usage'; usage: Usage; elapsedMs: number; model: string }
  | { type: 'compaction_start' | 'aborted' }
  | { type: 'compaction_done'; droppedCount: number }
  | { type: 'turn_end'; text: string; turns: number; usage: Usage; hitMaxTurns?: boolean };

export type Approval = { toolName: string; preview: string; diff?: string };
export type Mode = 'agent' | 'ask' | 'plan';
export type Choice = { label: string; value: string };
export interface InkServices {
  markdown(text: string, width: number): string;
  context(): string;
  workspace: string;
  providerReady(): boolean;
  choices(command: string): Choice[];
  select(command: string, value: string, mode?: Mode): string;
  status(command: string): string;
}
export interface RuntimePort {
  model: string;
  thinking: string;
  session: { id: string; messages: Array<{ role: string; content: string }> };
  compactNow(options: { signal: AbortSignal }): Promise<{ compacted: boolean; droppedCount?: number }>;
  sandbox: { mode: string } | null;
  permissionGate: { autoApprove: boolean; promptApproval: null | ((request: Approval) => Promise<string>) };
  events: { subscribe(listener: (event: AgentEvent) => void): () => void };
  enhance(prompt: string, options: { signal: AbortSignal }): Promise<string>;
  runTurn(prompt: string, options: { signal: AbortSignal; maxTurns?: number; attachments: unknown[]; mode: Mode }): Promise<{ text: string }>;
}