# 功能对照（Rust 预览）

|Node 1.2.0 基线|Rust 首批范围及差距|
|---|---|
|CLI、配置 JSON v1、四协议 BYOK|只读配置、环境回退、脱敏概要、本地模型；向导、合并导入、修改、远程列表待迁|
|JSONL、分支、压缩、附件|当前工作区会话摘要列表、查看、重放压缩、历史摘要与检查点、纯文本和重新授权的工具历史续聊；不改旧日志。附件待迁|
|四种 SSE、工具参数拼接、usage.jsonl|四协议文本；Chat 分片拼接、Responses 完成帧调用、多轮用量合计、脱敏日志、有限安全重试、[诊断旁路](CORE_EVENTS.md)；Anthropic/Gemini 工具待迁|
|Hashline、文件工具、后台 Shell、任务、Web、权限与 OS 沙箱|Unix 显式授权内存快照：只读工具每批最多 4 个并发，按请求顺序回传；项目检索单独授权、索引线程串行处理；模型无工作文件写入或 Shell 权限，不等同沙箱|
|双 TUI、审批、Diff、快照|[Rust 原生 TUI](RUST_MIGRATION.md) 支持流式多轮对话、会话恢复、`--confirm-tools` 逐轮只读审批和 Ctrl+C 撤销。macOS/Linux 的 `agent` 可用 `--allow-edit` 开启模型提案，必须人工审批 Diff 才能写入。[交互 `/txn` 与单次 `txn`](TRANSACTIONS.md) 支持撤销、重做、中断恢复和历史清理（每工作区 30 条 / 64 MiB）；不支持会话回退或自动写入|
|BM25、Rules/Skills/Memory|快照内存索引；另有本地项目缓存、监听与混合检索。可选项目规则、技能目录与记忆；用户级上下文与记忆写入待迁|
|stdio/HTTP MCP、ACP/RPC|待迁。独立项目索引见 [本地引擎](LOCAL_ENGINE.md)|

快照基线：DIMO_CODE_CHECKPOINTS=1 且磁盘会话；checkpoints 下以 SHA256(JSON.stringify([cwd,绝对日志路径,会话 ID,首条 ID])) 命名。v1 past/future 存 anchor、count、index、前后 base64 和权限。目录 0700、新文件 0600，未加密。单文件 8 MiB，合计 64 MiB 或 30 次，超限淘汰最旧；拒绝 ≥96 MiB 存档。仅 write/edit/delete_file。预检外部冲突、沙箱与整轮完整性；/rewind yes 和 /clear yes 需显式确认。旧版 clear 先删快照再写日志，失败不保证原子性；未解决多进程竞写。集中审批、Ink 鼠标仍缺失。
