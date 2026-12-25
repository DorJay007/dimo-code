# Dimo Code 原生架构

Rust 依赖方向：dimo-cli（Clap、信号、输出、Ratatui TUI）→ dimo-core（配置选择、JSONL 回放、Runtime → Provider → HTTP/SSE）。核心通过类型化事件回调输出，不引用终端。同步文件操作放在网络运行时之外。保留 JSONL，避免引入数据库迁移。TUI、无头 exec 等入口各自消费同一事件；工具注册时过滤 schema，执行前再校验模式与授权。