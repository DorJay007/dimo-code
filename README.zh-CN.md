<div align="center">
  <img src="./src/ui/brand/dimo.svg" alt="Dimo Code Logo" width="104" height="104" />

  <h1>Dimo Code</h1>

  <p>
    <a href="./README.md">English</a> · <strong>简体中文</strong>
  </p>

  <p><strong>本地优先、无需官方登录的终端 Coding Agent CLI</strong></p>
  <p>
    支持四协议 BYOK 引擎、Hashline 行哈希精确编辑、OS 内核级沙箱、本地离线 BM25 代码索引、<br/>
    原生全屏 &amp; React Ink 双 TUI、文件快照与整轮回滚，以及 MCP、Rules/Skills、RPC 与 ACP 协议。
  </p>

  <p>
    <a href="https://github.com/DorJay007/dimo-code"><img src="https://img.shields.io/badge/制作人-DorJay007-2563EB?style=for-the-badge" alt="制作人" /></a>
    <a href="./package.json"><img src="https://img.shields.io/badge/版本-1.2.0-0F172A?style=for-the-badge" alt="版本" /></a>
    <a href="./package.json"><img src="https://img.shields.io/badge/Node.js-%3E%3D20-059669?style=for-the-badge" alt="Node 20+" /></a>
    <a href="./docs/RUST_MIGRATION.md"><img src="https://img.shields.io/badge/Rust-预览演进-EA580C?style=for-the-badge" alt="Rust 预览" /></a>
    <a href="./package.json"><img src="https://img.shields.io/badge/License-MIT-4F46E5?style=for-the-badge" alt="MIT 协议" /></a>
  </p>
</div>

---

## 为什么选择 Dimo Code？

传统终端 Coding Agent 往往绑定特定厂商账号、容易因缩进偏差改坏代码，或者在无隔离环境下直接执行 Shell 命令带来越界风险。

**Dimo Code (`dimo-code`)** 将工程化严谨度带入本地终端开发：

- **零登录四协议 BYOK**：原生直连 `openai_responses`（含 `prompt_cache_key` 与 `reasoning.effort`）、`openai_compatible`、`anthropic`（多断点 `cache_control` 与 Extended Thinking）与 `gemini_ai_studio`。
- **精准可逆的代码修改**：`Hashline` 行哈希锚点（`<line>#<hash>|`）彻底消除缩进偏差与模糊匹配误改，并配套 `/checkpoints`、`/undo`、`/redo` 与整轮 `/rewind`。
- **内核级安全隔离**：默认开启 `workspace-write` 操作系统内核沙箱（macOS `sandbox-exec` / Linux `bwrap`），叠加逐次交互审批与 `/ask`、`/plan` 只读探索模式。

---

## 核心特性

### 1. 四协议 BYOK 模型引擎与用量共享
原生适配 **OpenAI Responses**、**OpenAI Compatible**（DeepSeek / 本地 / 第三方网关）、**Anthropic Claude** 与 **Gemini AI Studio**；命令行调用自动写入 `~/.dimo-code/usage.jsonl`，可直接在 VS Code Dimo Code 的「数据概览」与「调用详细」面板中统一查看。

### 2. Hashline 行哈希精准编辑 & 本地离线代码索引
- **Hashline 精确编辑**：`read` 返回 `<line>#<hash>| <content>` 行哈希锚点，`edit` 基于锚点执行 `replace` / `insert_after` / `insert_before` / `delete`，同时兼容 `old_str` / `new_str`。
- **离线代码检索（`codebase_search`）**：基于 `camelCase` / `snake_case` 分词 + 符号抽取 + BM25 排序，增量缓存至 `~/.dimo-code/indexes/`；内置完整 `read` / `edit` / `write` / `delete_file` / `grep`（优先 `rg`，自动回退纯 Node 流式搜索）/ `find` / `ls` / `bash`（含后台进程管理）/ `web_fetch` / `web_search` / `tasklist` / `remember` 工具链。

### 3. OS 内核级沙箱隔离与默认安全审批
- **内核层越界阻断**：macOS 自动启用原生 `sandbox-exec` (Seatbelt)，Linux 自动适配 `bwrap`，从内核层阻断越界写入与外部网络（支持 `--sandbox workspace-write | read-only | danger-full-access`、`--add-dir`、`--sandbox-network` 与会话内 `/sandbox` 热切换）。
- **逐次安全审批**：默认修改文件和执行 Shell 命令逐次确认（允许一次 / 会话放行此工具 / 切全自动 / 拒绝）；传 `-y` / `--auto` 或输入 `/auto` 可切全自动，`/confirm` 恢复逐次确认。

### 4. 双 TUI 交互界面与文件快照回溯
- **原生全屏 TUI（`--tui native`，默认）**：零依赖渲染，精确支持中文双宽字符光标、`Shift+Enter` / `Ctrl+J` 换行、括号防误触粘贴、`/` 实时补全、方向键菜单（`/model` / `/thinking` / `/sandbox` / `/sessions`）与鼠标交互。
- **React + Ink 终端界面（`--tui ink`）**：使用终端原生滚动历史，支持 Markdown 排版、`/ask` 与 `/plan` 只读白名单模式、`Ctrl+O`（`/tools`）与 `Ctrl+G`（`/diff`）查看最近 50 次调用与拟议差异。
- **文件快照与回滚**：两套界面均支持 `/checkpoints`、`/undo`、`/redo`、`/rewind yes` 与 `/clear yes`（覆盖内置 `write` / `edit` / `delete_file`，单文件上限 8 MiB，设置 `DIMO_CODE_CHECKPOINTS=1` 可跨重启持久化至 `~/.dimo-code/checkpoints`，权限 `0600`）。

### 5. MCP、Rules / Skills 与多协议集成
- **MCP + 规则技能**：交互模式后台加载 `.mcp.json` / `.dimo-code/mcp.json` 与全局 MCP 服务（支持 stdio & Streamable HTTP/SSE），自动注入 `AGENTS.md` / `CLAUDE.md` / `.dimo-code/rules/*.md` 与 `SKILL.md`。
- **上下文工程与多协议模式**：支持自动滚动摘要压缩（`/compact`）、提示词增强（`/enhance` & `--enhance`）、JSONL 会话持久化与分支（`--continue` / `--resume` / `--fork`），以及 `-p` 无头模式、`--mode json`、`--mode rpc` 与 `--mode acp`。

---

## 平台架构与体验对比

<p align="center">
  <img src="./docs/readme/architecture.svg" alt="Dimo Code 终端 Coding Agent 架构全景" width="100%" />
</p>

| 体验维度 | 常规开源 CLI Agent | 厂商绑定商业 CLI | **Dimo Code (`dimo-code`)** |
| :--- | :--- | :--- | :--- |
| **模型接入** | 单协议或简单代理 | 强制官方账号订阅 | **四协议原生 BYOK，零登录自由切换** |
| **代码编辑** | 模糊替换易错位 | 整文件覆盖风险高 | **Hashline `<line>#<hash>` 精确锚点 + `/undo` / `/rewind`** |
| **安全隔离** | 宿主机裸跑 Shell | 仅靠软提示词约束 | **OS 内核级沙箱（Seatbelt / bwrap）+ 逐次审批** |
| **代码检索** | 仅靠 grep 或依赖云端 | 云端索引隐私受限 | **本地离线 BM25 代码索引 + `rg`/Node 自动回退** |
| **扩展与集成** | 胶水脚本拼接 | 封闭工具链 | **MCP (stdio/HTTP) + Rules/Skills + JSON / RPC / ACP** |

---

## 快速开始

### 1. 安装与链接（Node.js 20+）

```bash
npm ci
npm run build
npm link
dimo-code doctor
```

### 2. 快速初始化配置（三选一）

```bash
# 1）交互向导配置
dimo-code config init

# 2）直接导入 VS Code Dimo Code 导出的配置 JSON
dimo-code config import dimo-code-config.json

# 3）环境变量直连（亦支持 OPENAI_API_KEY / ANTHROPIC_API_KEY / GEMINI_API_KEY）
DIMO_CODE_API_KEY=... DIMO_CODE_BASE_URL=... DIMO_CODE_MODEL=... dimo-code
```

### 3. 常用示例

```bash
# 交互模式（默认 workspace-write 内核沙箱 + 危险操作确认）
dimo-code

# 试用 React + Ink 终端界面
dimo-code --tui ink

# 只读沙箱模式审查代码（内核禁止一切写操作）
dimo-code --sandbox read-only

# 全自动执行单次任务（仍受 workspace-write 沙箱保护）
dimo-code -y -p "运行测试并修复失败用例"

# JSON 事件流输出（适合脚本集成）与 ACP 服务端（对接外部 IDE）
dimo-code -y --mode json "分析项目架构"
dimo-code --mode acp

# 续聊 / 分支会话 & 本地离线代码索引
dimo-code --continue
dimo-code --fork <session-id>
dimo-code index rebuild && dimo-code index search "PermissionGate"
```

---

## 本地开发、基准测试与文档导航

```bash
npm run typecheck   # 仅执行 TypeScript 类型检查
npm test            # 构建并运行自动化回归测试（maxParallelReads 默认 4，范围 1–32）
npm run bench       # 本地离线基准：启动耗时、千条消息布局与单行增量渲染字节数
npm run ink         # 构建并启动 React + Ink 界面
```

- 原生架构说明：[**`docs/ARCHITECTURE.md`**](./docs/ARCHITECTURE.md)
- Rust 原生迁移与功能对照：[**`docs/RUST_MIGRATION.md`**](./docs/RUST_MIGRATION.md) · [**`docs/FEATURE_PARITY.md`**](./docs/FEATURE_PARITY.md)
- 仓库文档与 PR 规范：[**`docs/REPO_DOCS_STANDARD.md`**](./docs/REPO_DOCS_STANDARD.md) · [**`docs/PR_AND_COMMIT_STANDARD.md`**](./docs/PR_AND_COMMIT_STANDARD.md)

---

<div align="center">
  <p>Made with engineering discipline by <a href="https://github.com/DorJay007"><strong>DorJay007</strong></a></p>
</div>
