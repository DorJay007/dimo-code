# 功能对照（Rust 预览）

|Node 1.2.0 基线|Rust 首批范围及差距|
|---|---|
|CLI、配置 JSON v1、四协议 BYOK|只读配置、环境回退、脱敏概要、本地模型；向导、合并导入、修改、远程列表待迁|
|JSONL、分支、压缩、附件|当前工作区列举、查看、重放压缩、纯文本续聊；不改旧日志。摘要生成、附件和工具历史续聊待迁|
|四种 SSE、工具参数拼接、usage.jsonl|文本流优先；工具调用、费用、缓存统计、重试待迁|
|Hashline、文件工具、后台 Shell、任务、Web、权限与 OS 沙箱|未开放；无工具执行，不等同沙箱|
|双 TUI、审批、Diff、快照|保留 Node 实现；Rust 尚无 TUI 或工作文件写入|
|stdio/HTTP MCP、ACP/RPC、BM25 indexes/*.json、Rules/Skills/Memory|待迁，禁用外部进程和索引|

快照基线：DIMO_CODE_CHECKPOINTS=1 且磁盘会话；checkpoints 下以 SHA256(JSON.stringify([cwd,绝对日志路径,会话 ID,首条 ID])) 命名。v1 past/future 存 anchor、count、index、前后 base64 和权限。目录 0700、新文件 0600，未加密。单文件 8 MiB，合计 64 MiB 或 30 次，超限淘汰最旧；拒绝 ≥96 MiB 存档。仅 write/edit/delete_file。预检外部冲突、沙箱与整轮完整性；/rewind yes 和 /clear yes 需显式确认。旧版 clear 先删快照再写日志，失败不保证原子性；未解决多进程竞写。集中审批、Ink 鼠标仍缺失。