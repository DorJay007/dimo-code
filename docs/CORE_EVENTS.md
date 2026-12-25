# dimo-core 诊断旁路 v1

原 `runtime::run`、`Event` 和 `Usage` 保持原签名与枚举变体。无需接入旁路也能在错误的 `Display` 中看到请求阶段和分类。以下为可选接口（`Result` 指 `anyhow::Result`，`Value` 指 `serde_json::Value`）：

```rust
pub type Observer = Arc<dyn Fn(Diagnostic) + Send + Sync>;
pub async fn run_observed(
    provider: &impl TextProvider,
    turn: Turn<'_>,
    emit: impl FnMut(Event<'_>) -> Result<()>,
    observer: Option<Observer>,
) -> Result<Vec<Value>>;
```

回调同步执行，建议只发送到通道，不做磁盘操作或绘制。`runtime::Diagnostic { version: u8, step: u32, attempt: u32, summary: bool, detail: Detail }` 序列化为 `{version,step,attempt,summary,type,data}`，字段 camelCase；无参数事件没有 `data`。`summary:true` 是额外历史简编请求，不代表主请求失败。每次调用分配独立观察者，跨会话由调用者补充关联 ID。

| `runtime::Detail` | 含义 |
|---|---|
| `Error(RequestError)` | 单次请求失败，可能随即重试。`stage` 为 build/connect/send/http/sse/authorization，`code` 和 `safeDetail` 是分类及安全提示，`causes` 是脱敏原因标签；另有 `requestBytes,elapsedMs,status,requestId,step,attempt,retryable,partial`。是否真的重试以 `Retry` 为准。 |
| `Retry { reason, delay_ms }` | 下一次尝试前的等待；缩包为 0。 |
| `ToolState { call_id, state, duration_ms, truncated, next_offset, local_cache_hit }` | 只读工具按 ID 关联：running → completed / recoverableError / failed / timeout / cancelled。可恢复错误有配对 `ToolResult` 和历史 `isError:true`，不是成功。整轮预检拒绝时无开始事件。 |
| `Context { request_bytes, original_bytes, limit_bytes, stale, duplicates, compacted, memory_rows, semantic, input_tokens_limit }` | 请求体预算和历史整理，字节与 token 分开；缩包重试有独立尝试序号。 |
| `Usage { usage }` | 单次 HTTP 响应最后一次实际报告的 `Usage`，本地工具命中不计入。旧 `Event::Usage` 是本轮累计值，不可再次相加。 |
| `UsageLogUnavailable` | 用量日志未写入，主请求不因此失败。 |
| `TurnFailed { save_state, transaction_state, has_partial_text }` | 终态：`notPublished`，事务为 `notApplied` 或 `pendingReview`。错误与取消不会自动发布失败历史。主动 drop Future 不保证收到终态。 |

`anyhow::Error::downcast_ref::<runtime::RequestError>()` 适用于请求失败；`downcast_ref::<runtime::FailedDraft>()` 读取 `question: String, partial_text: String, transaction_state: &'static str`。也可用 `config::Provider::take_failed_draft(&self) -> Option<runtime::FailedDraft>` 取走最近一次失败草稿；下一次成功即清除。仅保留内存，禁止写进统计或自动重发。提交发生在 `run` 返回之后，失败时另查 `transaction::TransactionFailure { id: String, state: Option<State>, recovery_required: bool, .. }`；`None` 表示日志不可确认，不能显示为已回滚。

`session::Store::list_summaries(&self) -> Result<Vec<session::SessionSummary>>` 返回本工作区按修改时间倒序的 `id: String, title: String, updated_at: String, message_count: usize`。标题取首条非空用户输入，去控制字符、最多 80 字符；`updated_at` 为 UTC RFC 3339。跳过不可读、损坏和工作区不匹配的条目。同步读取历史，长会话列表请放在阻塞任务中；标题可能含用户文本，不应上传。

本地回归：`CARGO_TARGET_DIR=target/worker-codex cargo test --locked -p dimo-core --test relay`。模拟中转不使用真实凭据。真实中转的断连原因、账单及缓存转发仍需对照现场 requestId 和连续请求的供应商用量，不可用本地命中推断。

## 可选扩展旁路（不增加 v1 变体）

以下签名位于 `runtime`；`ExtendedDiagnostic` 为 `#[non_exhaustive]`，匹配时保留 `_`。序列化为 `{type,data}`，类型名和字段均为 camelCase。调用方按会话复用 `Policy`，同步回调只做入队，后台任务可能跨轮、跨线程发出统计。

```rust
pub type ExtendedObserver = std::sync::Arc<dyn Fn(ExtendedDiagnostic) + Send + Sync>;
pub enum ExtendedDiagnostic {
    ShellGain { call_id: String, handle: String, raw_bytes: u64,
        compressed_bytes: u64, estimated_tokens_saved: u64,
        exit_code: Option<i32>, timed_out: bool },
    Cache { step: u32, hit_rate: Option<f64>, previous_rate: Option<f64>,
        cache_cliff: bool, ttl_expired: bool },
}
pub struct CacheProbeRound {
    pub ttft_ms: Option<u64>, pub usage: Usage, pub hit: Option<bool>,
}
pub async fn cache_probe(provider: &config::Provider, model: &str,
    timeout: std::time::Duration) -> Result<[CacheProbeRound; 2]>;
```

`tools::Policy` 的增量接口（各组独立启用）：

```rust
pub fn observe_extended(&mut self, observer: runtime::ExtendedObserver);
pub fn enable_shell(&mut self) -> Result<()>;
pub fn set_repo_map_token_counter(&mut self,
    counter: impl Fn(&str) -> usize + Send + Sync + 'static) -> Result<()>;
pub fn enable_engrams(&mut self) -> Result<usize>;
pub fn enable_history_slices(&mut self, capacity: usize) -> Result<()>;
pub fn forget_history_slices(&self);
```

### 编辑失败自纠和事务

macOS/Linux 下 `transaction::EditValidationFailure` 可从 `anyhow::Error` 直接 `downcast_ref`。公开字段 `path: String`（去控制字符，最多 256 字符）、`reason: String`（白名单原因）、`suggestion: &'static str`；不序列化底层 source。仅在无写入的提案校验失败、还有模型轮次且本轮自纠未满 3 次时，依次发送 `Event::Tool(call,false)`、`Detail::ToolState {state:"recoverableError",..}` 和 `Event::ToolResult(call,content)`。`content` 是 JSON 字符串，例如：

```json
{"type":"tool_result","toolCallId":"edit1","toolName":"propose_edits","isError":true,"recoverable":true,"applied":false,"error":{"path":"guide.md","reason":"未找到原文","suggestion":"文件未写入。请先 read_file（或 read）核对最新内容、唯一原文和行锚点，再重试失败的分块。"}}
```

错误仅以本轮临时消息反馈模型，不持久化原编辑正文或错误配对，不增加只读历史权限。已有暂存块保留，成功只发最终 `Event::Proposal`。耗尽时保留类型和原因。撤权、I/O、审批、事件失败仍向上返回；实际提交失败读取 `TransactionFailure.message: String`（完整错误链），结合 `state` 与 `recovery_required` 展示，不能当作可自动重试的提案。

`project_edits()` 为真（Agent、已 `enable_project_files()` 且无显式快照）时新增 `create_file(path,content)`、`delete_file(path)`、`rename_file(path,to)`。后两者须先 `read_file`，目标不能覆盖。生命周期调用可同批，不与只读或 `propose_edits` 混用；复用原审批和撤销流程，见 `TRANSACTIONS.md`。

### Shell 与统计

先 `observe_extended`，再配置 `require_approval`，最后 `enable_shell()`（仅 Unix Agent，默认关闭）。`tools::shell::risk(command: &str) -> Risk` 返回 `ReadOnly | WorkspaceWrite | NetworkOrExternal | Destructive`，只是启发式提示，不能代替审批。Shell 工具须单独调用；审批界面应展示完整命令。`tools::shell::compress(command: &str, raw: &str) -> String` 可单独用于本地文本。

- `run_shell(command,background?:bool=false,timeout_ms?:integer=30000)`：1–600000 ms，最多 8 个运行中任务。前台首行 `handle=… exit_code=Some(0) timed_out=false raw_bytes=… compressed_bytes=…` 后接降噪文本；信号退出可能为 `None`。后台先返回 `{"handle":"…","running":true}`。
- `shell_status(handle)` 返回运行中标记或最终结果；`shell_kill(handle)` 异步请求停止，再查状态确认。`output_slice(handle,start_line,line_count)` 原始合并 stdout/stderr，按 LF 从 1 起，1–2000 行，每次最多 23000 字节，非 UTF-8 有损转换。原始输出在会话私有临时目录，运行期间切片可能不完整；临时文件不设总字节上限，注意磁盘占用。
- `/gain` 按 `handle` 去重统计 `shellGain`。超 1 MiB 日志仅处理头 256 KiB 和尾 768 KiB，展示约 18 KB；节省量为非负字节差整除 4，非账单。日志可能含敏感信息或控制序列，前端不要直接执行转义序列。
- macOS 强制 `sandbox-exec` 限制工作区外写入（允许 `/dev/null`），不限制网络及读取；其他 Unix 无此写隔离。`revoke()`、会话释放、超时或父进程管道关闭会触发进程组清理，不保证回收另建会话的进程。Shell 写入不走事务，不能依靠 `/txn undo` 回滚。

### 缓存与辅助模型

`cache_probe` 供 `doctor --cache` 显式调用：连发两次同前缀的合成请求，不附用户会话，可能计费。比较 TTFT 和供应商报告的命中；`None` 表示未知，快不等于命中。Claude 在系统、工具尾和末消息块设置 ephemeral 断点；Gemini 默认依赖隐式缓存，显式 `requestDefaults.cachedContent` 只能配合空系统、无工具请求使用。`promptCache:false` 禁用主动缓存设置，不保证服务端关闭隐式缓存。两种协议使用各自原生工具请求和响应。

配置根及 Provider 可选 `auxModel: string`，Provider 优先；摘要失败回退主模型。Provider 可选 `cacheTtlSeconds: u64`。同一策略按最近同供应商和模型的有效样本比较命中率（0–1）；下降至少 0.4 或间隔达到配置 TTL 标记 `cacheCliff`，后者另标 `ttlExpired`，两字段同时进入用量审计。TTL 为本地推断，不是服务端驱逐证明。

### 按需上下文与遗忘

- 配置项目索引后 `enable_project_files()` 开放 `file_outline(path)` → `{symbols:[{name,kind,scope,start,end,signature}],clipped}` 和 `repo_map(focus?:string[],tokens?:integer)`。省略关注列表取已读路径最多 32 个。预算 1–16384，默认 1536，仅约束 `map` 正文；默认按 UTF-8 字节保守估算，精确计数须用 `set_repo_map_token_counter` 注入目标模型计数器。图谱只作工具结果，不改系统前缀。
- `enable_engrams()` 在项目文件授权后扫描，返回规则/技能条数；重调刷新。根 `AGENTS.md`、`CLAUDE.md` 及 `.dimo`、`.agents`、`.dimo-code`、`.claude` 下 `rules/*`、`skills/*/SKILL.md` 最多 256 项，每项 ≤64 KiB。按本轮词项、路径及 globs 选择最多四项，校验摘要后作为不可信参考注入，不常驻系统消息。
- `enable_history_slices(1..=16)` 开启冷层临时原文存储，热层保留近期消息，温层保留事实和摘要；摘要中的 `history_slice_handle` 供 `history_slice(handle,start_line,line_count)` 调用，边界同 `output_slice`。须复用同一策略且版本仍有效；淘汰、撤权、释放或 `forget_history_slices()` 后失效，不删除原会话日志。
