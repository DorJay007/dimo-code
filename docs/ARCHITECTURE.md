# Dimo Code 原生架构

旧入口 bin/dimo-code.js → cli/{args,main,subcommands} → app/create-runtime。显式模式优先于 -p 和 TTY。工厂组合配置、会话、规则、懒加载索引、沙箱、注册表、权限和 MCP；交互模式后台发现工具。agent/loop 在上下文压缩后经 providers/index 分派协议，事件送往 UI 或协议适配器。连续只读批次限并发（默认 4，上限 32），按调用顺序记录，写操作形成屏障。原生全屏支持鼠标，Ink 使用滚动历史及模式白名单。

Rust 依赖方向：dimo-cli（Clap、信号、输出）→ dimo-core（配置选择、JSONL 回放、Runtime → Provider → HTTP/SSE）。核心通过类型化事件回调输出，不引用终端。同步文件操作放在网络运行时之外。保留 JSONL，避免引入数据库迁移。后续 TUI、RPC、ACP 各自消费同一事件；工具注册时过滤 schema，执行前再校验模式与授权。OS 隔离未对齐前不开放命令执行。