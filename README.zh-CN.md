<div align="center">
  <img src="./src/ui/brand/dimo.svg" alt="Dimo Code Logo" width="104" height="104" />

  <h1>Dimo Code</h1>

  <p>
    <a href="./README.md">English</a> · <strong>简体中文</strong>
  </p>

  <p><strong>轻量、省 Token、本地优先的终端 Coding Agent CLI</strong></p>
  <p>
    面向自备 API Key（BYOK）与日常高频开发场景，尝试在保证代码质量的前提下，<br/>
    减少上下文冗余开销与工具臃肿，提供简洁、可控、跨模型协议的终端编码体验。
  </p>

  <p>
    <a href="https://github.com/DorJay007/dimo-code"><img src="https://img.shields.io/badge/Author-DorJay007-2563EB?style=for-the-badge" alt="Author" /></a>
    <a href="./package.json"><img src="https://img.shields.io/badge/Version-1.2.0-0F172A?style=for-the-badge" alt="Version" /></a>
    <a href="./package.json"><img src="https://img.shields.io/badge/Node.js-%3E%3D20-059669?style=for-the-badge" alt="Node 20+" /></a>
    <a href="./docs/RUST_MIGRATION.md"><img src="https://img.shields.io/badge/Rust-Preview-EA580C?style=for-the-badge" alt="Rust Preview" /></a>
    <a href="./package.json"><img src="https://img.shields.io/badge/License-MIT-4F46E5?style=for-the-badge" alt="MIT License" /></a>
  </p>
</div>

---

## 初衷与设计取舍

市面上已有不少非常优秀的终端 Coding Agent，各自在生态与工程能力上都有独到之处。不过在日常高频开发、尤其是使用自有 API Key（BYOK）的场景里，我们也常常会遇到一些现实困扰：

- **固定上下文偏重**：部分工具每轮对话会附带较大的系统提示词、全量工具定义或无关的全局技能，长任务下 Token 消耗较快；
- **重复往返与冗余回显**：文件分段读取、大段 Diff 原样回传给模型，往往会让模型花费额外的输入 Token 重读自己刚写出的代码；
- **多模型与环境切换不便**：不同模型厂商的接口协议各异，有时不得不在多个 CLI 工具之间来回切换。

**Dimo Code (`dimo-code`)** 希望围绕 **「轻量、省 Token、可预期」** 做一次务实的开源尝试，为偏好精简工作流的开发者提供一个补充选择：

- **精简上下文与按需加载**：保持基础系统输入紧凑（约 `1.8k` Token），仅自动注入当前项目规则，其他技能按 `/skill <name>` 按需调用；
- **减少无效 Token 与多余轮次**：大 Diff 仅在终端侧展示完整彩色差异，返回给模型时自动精简为变更统计；同轮只读工具并发执行、写操作串行熔断，减少额外网络往返；
- **四协议原生 BYOK 与本地安全边界**：无需官方账号登录，支持主流四类模型接口，并默认运行在操作系统内核级沙箱与交互审批保护之下。

---

## 实测参考数据

为了验证「轻量与省 Token」的设计是否真实有效，我们在严格同模型、同中转、同验证脚本的离线环境下进行了配对对比测试（采用官方 Aider Polyglot 多语言题库，分层随机抽样 10 Python + 10 JavaScript 共 20 题，判分前校验测试文件防篡改）。

<p align="center">
  <img src="./docs/readme/benchmark-comparison.svg" alt="Dimo Code 离线配对基准实测概览" width="100%" />
</p>

### 1. 20 题配对基准参考（对比 Codex CLI `0.167.0`）

| 观察指标（20 题汇总 / 均值） | 参照组（Codex CLI `0.167.0`） | **Dimo Code** | 变化参考 |
| :--- | ---: | ---: | :--- |
| **测试通过率（离线防篡改）** | `20 / 20` (100%) | **`20 / 20` (100%)** | 持平（0 篡改、0 工具错误） |
| **总原始输入 Token** | `1,311,210` | **`325,273`** | 减少约 **75.2%**（20/20 题更低） |
| **未缓存输入 Token** | `363,321` | **`154,272`** | 减少约 **57.5%**（20/20 题更低） |
| **统一口径有效总成本（USD）** | `$0.7369` | **`$0.3778`** | 降低约 **48.7%**（20/20 题更低，`p = 9.57e-5`） |
| **总输出 Token** | `16,426` | **`16,362`** | 基本持平（`-0.39%`） |
| **平均单题耗时** | `28.50s` | **`24.35s`** | 快约 **14.5%**（17/20 题更快，中位轮次同为 3 轮） |

> **口径与客观说明**：
> - 以上数据仅代表该组 20 题离线样本在统一标价口径（未缓存输入 `$1.25/M`、缓存命中 `$0.125/M`、输出 `$10.00/M`）下的表现，实际体验会因仓库规模、模型与网络环境而异；
> - 参照组工具在大型复杂仓库、官方深度集成等方向有着成熟的工程积累，Dimo Code 仅在“精简上下文与控制 Token 成本”这一细分取舍上做了针对性优化。

### 2. 本地轻量与渲染基准（`npm run bench`）

在 Apple Silicon (`darwin/arm64`, Node.js `v24`) 上运行本地离线基准（预热 1 次、采样 20 次）：

| 基准项 | 中位数 (P50) | P95 / 汇总 | 说明 |
| :--- | ---: | ---: | :--- |
| **CLI 启动（`--version`）** | **`48.5 ms`** | `82.7 ms` | 轻量启动，无冗余重依赖 |
| **千条历史 + 流式消息布局** | **`3.05 ms`** | `4.08 ms` | 1,000 条对话历史的重复布局耗时 |
| **连续 100 次单行增量更新** | — | **`5.49 KB`** | 30 行终端画面内单行刷新的累计输出字节 |

---

## 架构全景

<p align="center">
  <img src="./docs/readme/architecture.svg" alt="Dimo Code 架构全景" width="100%" />
</p>

---

## 主要功能

### 1. 面向省 Token 的编辑与上下文设计
- **Hashline 行哈希精确编辑**：`read` 返回 `<line>#<hash>| <content>` 行锚点（默认单次读取 600 行，减少大文件分页重读），`edit` 基于锚点精确修改并兼容 `old_str` / `new_str`，降低因缩进偏差导致的返工。
- **终端与模型视图分离**：大段改动在终端侧保留完整彩色 Diff，返回给模型的 `tool_result` 在超过 28 行时自动转为精简统计，避免重复消耗输入 Token。
- **自动滚动压缩与提示词增强**：支持 `/compact`（可选辅助模型）、`/enhance`、JSONL 会话持久化与树状分支（`--continue` / `--resume` / `--fork`）。

### 2. 四协议 BYOK 与共享用量统计
- 原生支持 `openai_responses`（含 `prompt_cache_key`、`reasoning.effort`）、`openai_compatible`、`anthropic`（含多断点 `cache_control` 与 Extended Thinking）及 `gemini_ai_studio`。
- 自动记录用量至 `~/.dimo-code/usage.jsonl`，可与 VS Code Dimo Code 面板共享「数据概览」与「调用详细」。

### 3. 本地离线代码检索与内置工具链
- **本地离线索引（`codebase_search`）**：基于 `camelCase` / `snake_case` 分词、符号抽取与 BM25 排序，增量缓存至 `~/.dimo-code/indexes/`。
- **并发调度**：同轮连续只读工具（`read` / `grep` / `find` / `codebase_search`）并发执行（默认 4，可在配置中调至 1–32），写操作按序串行并在前序失败时自动熔断后续命令。

### 4. OS 内核级沙箱与安全审批
- 默认启用 `workspace-write` 内核隔离（macOS 原生 `sandbox-exec` Seatbelt，Linux 自动适配 `bwrap`），支持 `--sandbox read-only | workspace-write | danger-full-access`、`--add-dir`、`--sandbox-network` 与会话内 `/sandbox` 切换。
- 修改文件与执行 Shell 命令默认逐次确认，支持 `-y` / `--auto` 与 `/confirm` 灵活切换。

### 5. 双 TUI 界面、文件快照与多协议扩展
- **双 TUI 选择**：默认 `--tui native`（零依赖全屏交互、精确中文双宽光标、鼠标与 `/` 实时补全）；也提供实验性 `--tui ink`（React + Ink、原生终端滚动历史、`/ask` & `/plan` 只读白名单、`Ctrl+G` / `Ctrl+O` 检视）。
- **文件快照与回滚**：支持 `/checkpoints`、`/undo`、`/redo` 与 `/rewind yes`（覆盖内置 `write` / `edit` / `delete_file`，设 `DIMO_CODE_CHECKPOINTS=1` 可跨重启保存至 `~/.dimo-code/checkpoints`，权限 `0600`）。
- **开放生态**：后台自动发现 `.mcp.json`（stdio & Streamable HTTP/SSE）、加载 `AGENTS.md` / `CLAUDE.md` / `SKILL.md`，支持 `-p` 无头模式、`--mode json`、`--mode rpc` 与 `--mode acp`。

---

## 快速开始

### 1. 安装与构建（需要 Node.js 20+）

```bash
npm ci
npm run build
npm link
dimo-code doctor
```

### 2. 初始化配置（三选一）

```bash
# 1）交互式配置向导
dimo-code config init

# 2）导入 VS Code Dimo Code 导出的配置 JSON
dimo-code config import dimo-code-config.json

# 3）环境变量直连（也支持 OPENAI_API_KEY / ANTHROPIC_API_KEY / GEMINI_API_KEY）
DIMO_CODE_API_KEY=... DIMO_CODE_BASE_URL=... DIMO_CODE_MODEL=... dimo-code
```

### 3. 常用命令示例

```bash
# 启动交互模式（默认 workspace-write 内核沙箱 + 操作确认）
dimo-code

# 试用 React + Ink 界面
dimo-code --tui ink

# 只读沙箱模式审查代码
dimo-code --sandbox read-only

# 无头单次任务（仍受工作区沙箱保护）
dimo-code -y -p "运行测试并修复失败用例"

# JSON 事件流 / ACP 协议服务（对接外部 IDE）
dimo-code -y --mode json "分析项目架构"
dimo-code --mode acp

# 续聊、分支与本地代码索引
dimo-code --continue
dimo-code --fork <session-id>
dimo-code index rebuild && dimo-code index search "PermissionGate"
```

---

## 当前边界与演进方向

为了避免误解，以下边界提前说明：

- 文件快照仅覆盖内置 `write` / `edit` / `delete_file` 对普通文件的修改（单文件上限 8 MiB），不会回滚 Shell 命令或外部 MCP 产生的副作用；
- Rust 原生引擎（`crates/dimo-core`、`crates/dimo-cli`）目前处于渐进预览阶段，当前日常完整功能仍以 Node.js `v1.2.0` 实现为主，详情见 [`docs/FEATURE_PARITY.md`](./docs/FEATURE_PARITY.md)。

---

## 本地验证与文档导航

```bash
npm run typecheck   # TypeScript 类型检查
npm test            # 构建并运行回归测试
npm run bench       # 本地离线性能基准
npm run ink         # 构建并启动 React + Ink 界面
```

- 原生架构说明：[**`docs/ARCHITECTURE.md`**](./docs/ARCHITECTURE.md)
- Rust 迁移计划与功能对照：[**`docs/RUST_MIGRATION.md`**](./docs/RUST_MIGRATION.md) · [**`docs/FEATURE_PARITY.md`**](./docs/FEATURE_PARITY.md)
- 仓库文档与 PR 规范：[**`docs/REPO_DOCS_STANDARD.md`**](./docs/REPO_DOCS_STANDARD.md) · [**`docs/PR_AND_COMMIT_STANDARD.md`**](./docs/PR_AND_COMMIT_STANDARD.md)

---

<div align="center">
  <p>Maintained by <a href="https://github.com/DorJay007"><strong>DorJay007</strong></a> · Welcome issues, benchmarks, and PRs</p>
</div>
