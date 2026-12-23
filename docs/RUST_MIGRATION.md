# 渐进迁移

Darwin arm64，Stable 1.99.1，Node 24.22.2。无 Git，保留 npm 入口与品牌。先在隔离目录验证，不执行全局安装。

1. Workspace、配置和会话兼容、独立 CLI。
2. 无头对话 → SSE、取消、事件 → 多轮工具、统计、压缩。
3. 调度与权限 → 文件 Diff、快照事务 → 各平台隔离后开放 Shell。
4. Ratatui/Crossterm、Unicode 输入、增量渲染、PTY 验证。
5. MCP、ACP/RPC、索引、附件与剩余命令差分测试。
6. 三平台发布前对比启动、空闲 CPU/RSS、布局、索引、流式延迟、长稳与体积，达标再切换。