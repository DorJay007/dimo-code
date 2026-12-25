<div align="center">
  <img src="./src/ui/brand/dimo.svg" alt="Dimo Code Logo" width="104" height="104" />

  <h1>Dimo Code</h1>

  <p>
    <a href="./README.md">English</a> · <strong>简体中文</strong>
  </p>

  <p><strong>纯 Rust 架构、省 Token、本地优先的终端编程助手 CLI</strong></p>
  <p>
    专为自带 API Key（BYOK）开发流打造 —— 内置 Append-Only Prompt Cache 稳前缀引擎、<br/>
    防降智上下文管理、原生无头 <code>exec</code> 模式，单二进制开箱即用，零运行时依赖。
  </p>

  <p>
    <a href="https://github.com/DorJay007/dimo-code"><img src="https://img.shields.io/badge/Author-DorJay007-2563EB?style=for-the-badge" alt="Author" /></a>
    <a href="https://github.com/DorJay007/dimo-code/releases"><img src="https://img.shields.io/badge/Version-2.0.0-0F172A?style=for-the-badge" alt="Version 2.0.0" /></a>
    <a href="./Cargo.toml"><img src="https://img.shields.io/badge/Pure-Rust-EA580C?style=for-the-badge" alt="Pure Rust" /></a>
    <a href="https://github.com/DorJay007/dimo-code/releases"><img src="https://img.shields.io/badge/License-MIT-4F46E5?style=for-the-badge" alt="MIT License" /></a>
  </p>
</div>

---

## 安装指南

单文件原生 Rust 二进制，安装脚本自动校验 `checksums.txt`（SHA-256），无需 Node.js 或 Python 环境。

### macOS / Linux 一键安装

自动识别 macOS（Apple Silicon / Intel）与 Linux（`x86_64` / `arm64`）：

```sh
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh
```

### Windows PowerShell 一键安装（`x86_64`）

```powershell
irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
```

### Cargo 源码安装

```sh
cargo install --git https://github.com/DorJay007/dimo-code --bin dimo-code
```

### 指定版本、自定义安装目录与卸载

```sh
# 指定安装特定版本（macOS / Linux）
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --version v2.0.0

# 安装到自定义目录（默认 ~/.local/bin）
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --dir /usr/local/bin

# 干净卸载（macOS / Linux）
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --uninstall
```

```powershell
# Windows PowerShell 指定版本安装
$env:DIMO_VERSION = "v2.0.0"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex

# Windows PowerShell 干净卸载（自动清理用户级 PATH）
$env:DIMO_UNINSTALL = "1"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
```

---

## 快速配置与使用

### 1. 配置模型供应商（BYOK）

Dimo Code 默认读取 `~/.dimo-code/cli-config.json`（可通过 `dimo-code config path` 查看路径），也支持直接通过环境变量启动：

```sh
# 方式一：通用 BYOK 环境变量（适配各类兼容中转与官方端点）
export DIMO_CODE_API_KEY="your-api-key"
export DIMO_CODE_BASE_URL="https://api.openai.com/v1"
export DIMO_CODE_MODEL="gpt-5.3-codex"
# 可选协议：openai_responses | openai_compatible | anthropic | gemini_ai_studio
export DIMO_CODE_PROVIDER_TYPE="openai_responses"

# 方式二：标准供应商环境变量（自动识别）
export OPENAI_API_KEY="your-key"      # 或 ANTHROPIC_API_KEY / GEMINI_API_KEY

# 检查配置、可用模型与 Prompt Cache 实测
dimo-code config show
dimo-code models
dimo-code doctor
dimo-code doctor --cache
```

### 2. 交互式终端界面（TUI）

```sh
# 启动纯 Rust 交互式 TUI（默认 agent 模式）
dimo-code

# 授权本地项目索引与项目级上下文
dimo-code --allow-project-context

# 指定交互模式：ask | plan | agent
dimo-code --agent-mode plan

# 继续最近一次会话，或从指定历史会话分支续聊
dimo-code --continue
dimo-code --resume <session-id>
```

### 3. 原生无头自动化模式（`dimo-code exec`）

完全跳过 TUI/PTY，适合脚本编排、CI 流水线与批量任务：

```sh
# 临时无状态 JSONL 事件流输出（不读写持久化会话历史）
dimo-code exec --json --ephemeral "分析当前仓库的模块架构"

# 精确授权文件读写，开启 Tree-sitter 提交前严格语法校验
dimo-code exec --json --ephemeral \
  --allow-read src/lib.rs --allow-edit src/lib.rs \
  --permission-mode edits --strict-syntax \
  "修复 parser 中的边界条件问题"

# 启用 Plan -> Execute -> Verify 状态机与自动验证命令
dimo-code exec --json --ephemeral \
  --allow-project-context --permission-mode auto \
  --workflow --verify-cmd "cargo test --workspace" \
  "运行测试并修复失败用例"

# 导出 / 载入零失真里程碑交接胶囊，在全新干净上下文中继续推进
dimo-code exec --ephemeral --handoff-out handoff.json "梳理模块重构方案"
dimo-code exec --ephemeral --handoff-in handoff.json "按方案实施代码重构"
```

### 4. 本地索引、MCP、技能目录与离线文件事务

```sh
# 本地离线代码索引（Tree-sitter AST + BM25 与本地向量混合检索）
dimo-code index refresh
dimo-code index search "PrefixDiffGuard" --rank hybrid
dimo-code index graph

# 查看纯 Rust stdio MCP 服务与项目/用户级 SKILL.md 技能目录
dimo-code mcp list
dimo-code mcp check
dimo-code skills list

# 离线原子文件事务（macOS / Linux）
dimo-code txn list
dimo-code txn undo <txn-id>
```

---

## 纯 Rust v2 核心特性

<p align="center">
  <img src="./docs/readme/architecture-minimal.svg" alt="Dimo Code 架构全景" width="100%" />
</p>

### 1. Append-Only Prompt Cache 稳前缀引擎
- 严格保持请求前缀只追加不抖动，内置 `PrefixDiffGuard` 与稳定 `cache_session_id`，最大化多轮对话中的 Prompt Cache 命中率。
- 内置首包响应超时与有界重试机制，自动应对半开连接、EOF 与 `502`/`503`/`504` 网关波动。

### 2. 防降智上下文工程管线
- **三层入口蒸馏漏斗（3-Tier Ingress Funnel）**：超长工具输出零延迟归档至 `ObservationStore`，仅注入精炼结构化摘要，避免噪声污染活跃窗口。
- **水位批量冷凝与 AST 掩码**：按软上限批量压缩历史并保留近期关键上下文，兼顾长程推理稳定性与缓存前缀复用。
- **事实账本、因果失败片段与交接胶囊**：保留已验证事实，支持 `--handoff-out` / `--handoff-in` 零失真跨上下文交接。

### 3. 并行只读子代理、工作流与预算护栏
- **并行只读探索子代理（`delegate_explore`）**：并发探索大型仓库，并支持为辅助摘要与子代理独立配置 `--aux-model` / `--subagent-model`。
- **Plan-Execute-Verify 工作流**：支持 `--workflow`、`--verify-cmd`、`--post-edit-check`、`--strict-syntax`（Tree-sitter 提交前语法防线），以及输入/总 Token 与墙钟耗时预算护栏。

### 4. 四协议 BYOK、多模态与纯 Rust 生态
- 原生支持 `openai_responses`、`openai_compatible`、`anthropic`、`gemini_ai_studio` 四协议，全协议支持 `--image` 本地多模态图片输入。
- 内置纯 Rust stdio MCP 客户端、项目记忆与 `SKILL.md` 技能发现、原生 Git 工具、Tree-sitter + 混合向量索引及多文件原子事务（`dimo-code txn`）。

---

## 本地构建与文档导航

```sh
# 运行全部 Rust Workspace 单元测试与集成测试
cargo test --workspace

# 编译 Release 优化二进制
cargo build --release --bin dimo-code
```

- 架构说明：[**`docs/ARCHITECTURE.md`**](./docs/ARCHITECTURE.md)
- 上下文工程设计：[**`docs/AUGMENT_CONTEXT_MANAGEMENT.md`**](./docs/AUGMENT_CONTEXT_MANAGEMENT.md)
- 本地引擎与文件事务：[**`docs/LOCAL_ENGINE.md`**](./docs/LOCAL_ENGINE.md) · [**`docs/TRANSACTIONS.md`**](./docs/TRANSACTIONS.md)
- 核心事件与 Rust 迁移记录：[**`docs/CORE_EVENTS.md`**](./docs/CORE_EVENTS.md) · [**`docs/RUST_MIGRATION.md`**](./docs/RUST_MIGRATION.md)

---

<div align="center">
  <p>Maintained by <a href="https://github.com/DorJay007"><strong>DorJay007</strong></a> · 欢迎提交 Issue、反馈与 PR</p>
</div>
