<div align="center">
  <img src="./src/ui/brand/dimo.svg" alt="Dimo Code Logo" width="104" height="104" />

  <h1>Dimo Code</h1>

  <p>
    <a href="./README.md">English</a> · <strong>简体中文</strong>
  </p>

  <p><strong>纯 Rust 原生、省 Token、本地优先的终端编程助手 CLI</strong></p>
  <p>
    面向自带 API Key（BYOK）开发流打造 —— 单二进制开箱即用，无 Node.js / Python 运行时依赖，<br/>
    全仓 <code>#![forbid(unsafe_code)]</code>，内置本地代码索引、Append-Only 多轮缓存引擎、防降智上下文治理、<br/>
    跨文件原子事务与原生无头 <code>exec</code> 模式。
  </p>

  <p>
    <a href="https://github.com/DorJay007/dimo-code"><img src="https://img.shields.io/badge/Author-DorJay007-2563EB?style=for-the-badge" alt="Author" /></a>
    <a href="https://github.com/DorJay007/dimo-code/releases"><img src="https://img.shields.io/badge/Version-2.0.0-0F172A?style=for-the-badge" alt="Version 2.0.0" /></a>
    <a href="./Cargo.toml"><img src="https://img.shields.io/badge/Pure%20Rust-forbid(unsafe__code)-EA580C?style=for-the-badge" alt="Pure Rust" /></a>
    <a href="https://github.com/DorJay007/dimo-code/releases"><img src="https://img.shields.io/badge/License-MIT-4F46E5?style=for-the-badge" alt="MIT License" /></a>
  </p>
</div>

### 核心亮点

- **纯 Rust 单二进制**：全仓启用 `#![forbid(unsafe_code)]`，无 Node.js / Python 运行时依赖，启动轻量、跨平台一致。
- **BYOK 多协议适配**：原生支持 `openai_responses`、`openai_compatible`（含 DeepSeek Context Caching 遥测）、`anthropic`、`gemini_ai_studio`，支持主模型 / 辅助模型 / 子代理三角色路由。
- **本地代码索引与符号图谱**：离线 Tree-sitter AST + BM25 与本地向量混合检索（`codebase-retrieval`）及三跳调用/导入图谱（`code-graph`）。
- **Append-Only 多轮缓存引擎**：两次冷凝间保持前缀只追加不抖动，内置 `PrefixDiffGuard`、稳定 `cache_session_id` 与 `doctor --cache` 双轮实测探针。
- **防降智上下文治理**：纯 Rust 本地结构蒸馏（`<1ms`，默认不触发额外 LLM 请求）、批量水位冷凝、工具事件确定性派生字段与携带归档指针 `obs_<hash>` 的里程碑交接胶囊。
- **安全落盘与原生无头执行**：四档权限分级、跨文件原子事务（支持 `/txn undo` 与 `--strict-syntax` 预提交校验）、原生无头 `dimo-code exec` JSONL 流水线模式。

---

## 1. 一键安装

所有预编译发行包在安装时自动校验 `checksums.txt`（SHA-256），不依赖任何外部脚本运行时。

### macOS / Linux 一键安装

自动识别 macOS（Apple Silicon `aarch64` / Intel `x86_64`）与 Linux（`x86_64` / `arm64`）：

```sh
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh
```

> **macOS / Linux 首次安装 PATH 生效说明**
>
> 脚本默认安装至 `~/.local/bin/dimo-code`。若终端提示 `command not found: dimo-code`，请将安装目录加入 Shell 配置并刷新：
>
> ```sh
> # zsh（macOS 默认）
> echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc
>
> # bash
> echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc && source ~/.bashrc
>
> # 验证安装
> dimo-code --version
> ```

### Windows PowerShell 一键安装（`x86_64`）

自动下载校验并写入用户级 `PATH`（默认目录 `%LOCALAPPDATA%\dimo-code\bin`）：

```powershell
irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
```

> 首次写入用户级 `PATH` 后，如当前终端未立即生效，重新打开 PowerShell 窗口即可。

### Cargo 源码安装

```sh
cargo install --git https://github.com/DorJay007/dimo-code --bin dimo-code
```

### 指定版本、自定义安装目录与卸载

```sh
# macOS / Linux：指定版本安装
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --version v2.0.0

# macOS / Linux：自定义安装目录（默认 ~/.local/bin）
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --dir /usr/local/bin

# macOS / Linux：卸载
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --uninstall
```

```powershell
# Windows PowerShell：指定版本或自定义目录安装
$env:DIMO_VERSION = "v2.0.0"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
$env:DIMO_INSTALL_DIR = "C:\tools\dimo-code"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex

# Windows PowerShell：干净卸载（自动清理用户级 PATH）
$env:DIMO_UNINSTALL = "1"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
```

---

## 2. 快速开始与配置（BYOK）

Dimo Code 支持**零配置文件环境变量直启**与**持久化 JSON 配置文件**两种方式。

### 方式一：最简环境变量启动

```sh
# 1) OpenAI Responses 协议（默认协议，兼容支持 Responses API 的官方或中转端点）
export DIMO_CODE_API_KEY="sk-your-api-key"
export DIMO_CODE_BASE_URL="https://api.openai.com/v1"
export DIMO_CODE_MODEL="gpt-5.3-codex"
export DIMO_CODE_PROVIDER_TYPE="openai_responses"

# 2) OpenAI 兼容协议 / DeepSeek Context Caching 示例
export DIMO_CODE_API_KEY="sk-your-deepseek-key"
export DIMO_CODE_BASE_URL="https://api.deepseek.com/v1"
export DIMO_CODE_MODEL="deepseek-chat"
export DIMO_CODE_PROVIDER_TYPE="openai_compatible"
```

> 若未设置 `DIMO_CODE_API_KEY`，Dimo Code 也会按协议自动识别标准环境变量 `OPENAI_API_KEY`（配合 `OPENAI_BASE_URL`）、`ANTHROPIC_API_KEY`（`ANTHROPIC_BASE_URL`）、`GEMINI_API_KEY`（`GEMINI_BASE_URL`）。

### 方式二：配置文件 `~/.dimo-code/cli-config.json`

默认路径为 `~/.dimo-code/cli-config.json`（可通过 `dimo-code config path` 查看，或由 `DIMO_CODE_HOME` / `DIMO_CODE_CONFIG` 覆盖）：

```json
{
  "version": 1,
  "defaultProviderId": "primary",
  "defaultModel": "gpt-5.3-codex",
  "auxModel": "gpt-5.3-mini",
  "subagentModel": "gpt-5.3-mini",
  "thinking": "medium",
  "timeoutMs": 180000,
  "maxTurns": 40,
  "contextSoftCap": 48000,
  "cacheRetention": "24h",
  "providers": [
    {
      "id": "primary",
      "type": "openai_responses",
      "baseUrl": "https://api.openai.com/v1",
      "apiKey": "sk-your-key",
      "defaultModel": "gpt-5.3-codex",
      "models": ["gpt-5.3-codex", "gpt-5.3-mini"],
      "contextWindow": 200000,
      "cacheRetention": "24h"
    },
    {
      "id": "deepseek",
      "type": "openai_compatible",
      "baseUrl": "https://api.deepseek.com/v1",
      "apiKey": "sk-your-deepseek-key",
      "defaultModel": "deepseek-chat",
      "models": ["deepseek-chat", "deepseek-reasoner"]
    }
  ],
  "mcpServers": {
    "filesystem": {
      "command": "mcp-server-example",
      "args": ["--root", "."],
      "readOnly": true,
      "timeoutMs": 15000
    }
  }
}
```

### 常见协议接入与多模型主辅路由

| 接入场景 | `type` / `DIMO_CODE_PROVIDER_TYPE` | 关键特性说明 |
| :--- | :--- | :--- |
| **OpenAI Responses** | `openai_responses`（默认） | 原生 Responses 流式协议、稳定前缀缓存，支持 `--cache-retention`（不支持时 HTTP 400 自动降级） |
| **OpenAI 兼容 / DeepSeek Context Caching** | `openai_compatible` | 适配各类兼容 `/chat/completions` 的官方与自建网关；自动解析 `prompt_tokens_details.cached_tokens` 与 DeepSeek `prompt_cache_hit_tokens` 并纳入 `/gain` 与 `/usage` 缓存统计 |
| **其他原生协议** | `anthropic` / `gemini_ai_studio` | 原生支持对应流式工具调用、缓存计数上报与全协议本地图片输入（`--image`） |
| **多模型主辅路由** | `auxModel` / `subagentModel` | 主模型负责核心推理与修改；`--aux-model`（或 `DIMO_CODE_AUX_MODEL`）负责历史摘要与可选辅助蒸馏；`--subagent-model` 负责并行只读探索子代理（`delegate_explore`），显著降低高价主模型消耗 |

### 常用环境变量速查

| 环境变量 | 说明 |
| :--- | :--- |
| `DIMO_CODE_API_KEY` / `DIMO_CODE_BASE_URL` / `DIMO_CODE_MODEL` / `DIMO_CODE_PROVIDER_TYPE` | 通用 BYOK 临时直连配置（优先级高于默认内置 provider 列表） |
| `DIMO_CODE_HOME` / `DIMO_CODE_CONFIG` | 自定义数据目录（默认 `~/.dimo-code`）或配置文件路径（默认 `~/.dimo-code/cli-config.json`） |
| `DIMO_CODE_CONTEXT_WINDOW` | 覆盖模型上下文窗口 Token 数预算 |
| `DIMO_CODE_AUX_MODEL` | 指定辅助摘要/轻量模型（TUI 遥测同时识别 `DIMO_CODE_SUMMARY_MODEL` / `DIMO_CODE_FAST_MODEL`） |
| `DIMO_CODE_THEME` | 强制 TUI 配色主题：`auto` / `dark` / `light` / `ansi` |
| `DIMO_CODE_USAGE_FILE` | 自定义本地用量日志路径（默认 `~/.dimo-code/usage.jsonl`），设为 `off` 关闭落盘 |
| `DIMO_CODE_CONNECT_TIMEOUT_MS` / `DIMO_CODE_FIRST_RESPONSE_MS` / `DIMO_CODE_STREAM_IDLE_MS` / `DIMO_CODE_MAX_RETRIES` | 覆盖网络建连、首包等待、流空闲超时（毫秒）与最大重试次数 |

### 验证配置与实测缓存命中

```sh
dimo-code config path      # 查看实际读取的配置文件路径
dimo-code config show      # 查看脱敏后的当前供应商、主辅模型与超时配置
dimo-code models           # 列出已配置供应商及其模型清单
dimo-code doctor           # 检查版本、平台与凭据就绪状态
dimo-code doctor --cache   # 连发两次同前缀合成请求，实测当前端点是否命中 Prompt Cache（可能计费）
```

---

## 3. 常用启动命令大全

### 3.1 交互式终端启动（`dimo-code`）

直接在终端运行进入纯 Rust Ratatui 交互界面（交互模式默认 `agent`，不自动开放项目写入，按需授权）：

```sh
# 1. 启动交互式 TUI（默认 agent 模式，无工具授权）
dimo-code

# 2. 授权本地项目索引、代码检索与符号图谱（日常开发最常用）
dimo-code --allow-project-context

# 3. 指定工作目录、供应商、模型与思考深度（off | low | medium | high | xhigh）
dimo-code -C /path/to/repo --provider deepseek -m deepseek-chat --thinking high

# 4. 指定交互模式（ask | plan | agent）
dimo-code --agent-mode plan --allow-project-context

# 5. 仅精确授权指定文件的只读与提议修改，并开启每轮工具前手动确认（macOS / Linux）
dimo-code --allow-read src/lib.rs --allow-edit src/lib.rs --confirm-tools

# 6. 加载项目规则、技能目录与长期记忆（需配合 --allow-read）
dimo-code --allow-read README.md --workspace-context

# 7. 会话续聊与无状态运行
dimo-code --continue               # 等价 -c，继续当前工作区最近一次会话
dimo-code --resume <session-id>    # 等价 -r / --session / --fork，基于历史会话创建新分支
dimo-code --no-session             # 无状态交互，不读取也不保存磁盘会话

# 8. 轻量单次问答（非交互，默认 ask 模式、无工具，支持管道输入）
dimo-code -p "解释 Rust 的 Send 与 Sync trait"
git diff | dimo-code --mode json "总结本次变更风险"
```

> **关于权限档位启动**：在交互式 TUI 中，可通过快捷键 **`Shift+Tab`** 或输入 **`/权限`**（`/approval`）实时切换四档权限；在自动化场景下，使用 `dimo-code exec --permission-mode <ask|edits|auto|full>` 直接指定权限档位启动。

### 3.2 原生无头模式（`dimo-code exec`）

完全跳过 TUI / PTY，专为 CI 流水线、脚本编排与多代理调度打造：

```sh
# 1. 单次临时执行（--ephemeral 不读写持久化会话历史）
dimo-code exec --ephemeral "梳理当前仓库的目录职责"

# 2. 从管道或 stdin 读取提示词（传入 `-` 显式读取 stdin）
git diff HEAD~1 | dimo-code exec --ephemeral -

# 3. 结构化 JSONL 事件流输出（便于脚本/CI 解析工具调用、用量与错误码）
dimo-code exec --json --ephemeral --allow-project-context "分析 crates/dimo-core 核心模块边界"

# 4. 精确文件白名单编辑 + Tree-sitter 预提交严格语法校验（任一文件语法报错整组 0 落盘拒绝）
dimo-code exec --json --ephemeral \
  --allow-read src/lib.rs --allow-edit src/lib.rs \
  --permission-mode edits --strict-syntax \
  "修复 parser 中的空输入边界条件"

# 5. Plan -> Execute -> Verify 工作流 + 编辑后静态检查 + 自动验证修复闭环
dimo-code exec --json --ephemeral \
  --allow-project-context --permission-mode auto \
  --workflow --post-edit-check \
  --verify-cmd "cargo test --workspace" --max-verify-retries 2 \
  "排查并修复失败的单元测试"

# 6. 多模态本地图片输入（PNG / JPEG / WebP / GIF，可重复传入多张，四协议通用）
dimo-code exec --ephemeral \
  --image screenshots/layout-bug.png --image screenshots/console.jpg \
  "结合截图定位界面错位原因并给出修复建议"

# 7. 里程碑交接胶囊：导出结构化状态并在全新干净上下文中续跑（新 cache_session_id）
dimo-code exec --ephemeral --allow-project-context \
  --handoff-out handoff.json \
  "完成架构审计并制定分步重构计划"

dimo-code exec --ephemeral --allow-project-context --permission-mode auto \
  --handoff-in handoff.json \
  "按照交接胶囊中的剩余步骤实施重构"

# 8. 多模型主辅路由 + Token / 耗时 / 子代理调用预算护栏
dimo-code exec --json --ephemeral \
  --allow-project-context --permission-mode auto \
  --aux-model gpt-5.3-mini --subagent-model gpt-5.3-mini \
  --max-input-tokens 120000 --max-total-tokens 160000 \
  --max-wall-seconds 300 --max-subagent-calls 6 \
  "重构配置加载模块并补充单元测试"

# 9. 上下文治理与缓存参数微调 + 会话续跑
dimo-code exec --continue \
  --context-soft-cap 48000 --ingress-threshold 4096 --cache-retention 24h \
  "继续补全边界测试"
```

### 3.3 子命令速查表

所有子命令均支持全局参数 `-C, --cwd <PATH>`（指定工作目录）和 `--provider <ID>`（指定供应商）：

| 子命令 | 用法示例 | 功能说明 |
| :--- | :--- | :--- |
| **`exec`** | `dimo-code exec --json --ephemeral "<prompt>"` | 原生无头非交互任务执行（完整支持工作流、验证闭环、交接胶囊与预算护栏） |
| **`index`** | `dimo-code index refresh`<br>`dimo-code index search "PrefixDiffGuard" --rank hybrid`<br>`dimo-code index graph`<br>`dimo-code index status \| rebuild \| watch \| eval` | 本地离线扫描工作区并构建/检索代码索引（不调用任何远端模型）；`--rank` 支持 `hybrid` / `bm25` / `vector` |
| **`mcp`** | `dimo-code mcp list`<br>`dimo-code mcp check` | 列出或连通性体检纯 Rust stdio MCP 服务器（自动合并 `cli-config.json` 与 `.dimo/mcp.json` / `.dimo-code/mcp.json`） |
| **`skills`** | `dimo-code skills list` | 列出已发现的用户级（`~/.dimo-code/skills/*/SKILL.md`）与项目级（`.dimo/skills/*/SKILL.md`、`.dimo-code/skills/*/SKILL.md`）技能目录 |
| **`txn`** | `dimo-code txn list`<br>`dimo-code txn preview <plan.json>`<br>`dimo-code txn apply <plan.json> --approve <digest>`<br>`dimo-code txn undo <txn-id> \| redo \| recover \| prune [N]` | 离线原子文件事务管理：预览计划、按摘要批准写入、撤销、重做、崩溃恢复与历史清理（macOS / Linux） |
| **`sessions`** | `dimo-code sessions list`<br>`dimo-code sessions show <session-id>` | 列出当前工作区最近 30 条持久化会话 ID，或打印指定会话 JSONL 记录 |
| **`config`** | `dimo-code config path`<br>`dimo-code config show` | 打印配置文件实际路径或脱敏配置概要 |
| **`models`** | `dimo-code models` | 列出已配置的供应商与可用模型列表 |
| **`doctor`** | `dimo-code doctor`<br>`dimo-code doctor --cache` | 环境/凭据诊断；加 `--cache` 连发两轮同前缀请求实测 Prompt Cache 命中率 |

---

## 4. TUI 交互命令与快捷键速查

### 4.1 斜杠命令（输入框键入 `/` 触发模糊补全）

| 命令 | 别名 | 说明 |
| :--- | :--- | :--- |
| `/切换 [agent\|plan\|ask]` | `/mode` | 轮换或弹窗选择工作模式（`agent` / `plan` / `ask`） |
| `/权限 [请求批准\|接受编辑\|替我批准\|完全访问]` | `/approval` | 打开 4 档权限与批准模式菜单（等价 `Shift+Tab`） |
| `/读取 [相对路径]` | — | 授权模型只读指定工作区文件（无参数打开文件选择器） |
| `/编辑 [相对路径]` | — | 授权读取并允许提议修改指定文件（写入前展示 Diff） |
| `/项目 [开启\|关闭]` | — | 查看或开关本地项目索引与代码检索工具 |
| `/清除授权` | — | 停用全部文件与项目工具授权 |
| `/sessions` | — | 打开交互式历史会话选择器 |
| `/resume <会话ID>` | — | 按会话 ID 或前缀恢复历史对话 |
| `/new` | `/clear` | 开启全新空白对话（保留当前授权设置） |
| `/handoff [说明]` | `/交接` | 打包里程碑交接胶囊并开启干净新上下文（新 `cache_session_id`） |
| `/usage` | `/用量` | 逐轮 Token 用量与缓存悬崖（Cache Cliff）审计视图 |
| `/gain` | `/省钱` | 查看本会话省 Token 战报（缓存命中 / 去重 / 摘要 / Shell 输出降噪） |
| `/status` | — | 查看当前模式、权限、主辅模型、上下文预算与缓存统计 |
| `/记忆` | `/memory` | 查看当前会话摘要检查点与项目长期记忆（仅读本地，不调用模型） |
| `/skills` | `/技能` | 查看已发现的项目与用户级 `SKILL.md` 技能目录 |
| `/txn <preview\|list\|undo\|redo\|recover\|prune>` | — | 离线本地文件事务预览、Diff 审批与撤销（macOS / Linux） |
| `/theme [auto\|dark\|light\|ansi]` | `/主题` | 切换终端配色主题（无参数弹窗选择） |
| `/copy` | — | 复制最近一条 AI 回复到剪贴板（等价 `Ctrl+Y`） |
| `/mouse` | — | 切换终端鼠标捕获（关闭后可原生拖选终端文本，等价 `Alt+M`） |
| `/help` | `/` | 查看完整斜杠命令与快捷键参考 |
| `/exit` | `/quit` | 退出 Dimo Code 终端 |

### 4.2 快捷键速查

| 类别 | 快捷键 | 功能说明 |
| :--- | :--- | :--- |
| **输入与编辑** | `Enter` | 发送当前输入 |
| | `Ctrl+J` / `Alt+Enter` / 行尾 `\` | 输入框内换行 |
| | `@` | 模糊搜索并引用工作区文件 |
| | `/` + `Tab` | 补全斜杠命令与子参数 / 文件路径 |
| | `Ctrl+G` | 唤起系统外部编辑器（`$VISUAL` / `$EDITOR`）撰写长提示词 |
| | `Ctrl+W` / `Ctrl+K` | 删除前一个词 / 删除至行尾 |
| | `↑` / `↓` | 翻阅本会话历史输入 |
| **权限与视图** | `Shift+Tab` | 打开 4 档权限与批准菜单 |
| | `Ctrl+O` | 打开工具输出、Diff 与诊断详情抽屉 |
| | `v` | 在详情抽屉或宽屏编辑审批中切换**双栏并排 Diff** / 行内 Diff |
| | `d` / `s` | 在审批或详情视图中切换展开 Diff / 跳转查看完整源码 |
| | `/` · `n` · `N` | 详情抽屉页内搜索关键词与上下跳转匹配项 |
| | `y` / `n` / `Esc` | 审批卡片快捷批准 / 拒绝 |
| **会话与控制** | `Ctrl+Y` | 复制最近一条回复到系统剪贴板 |
| | `Alt+M` | 开关鼠标捕获（关闭后支持终端原生划词复制） |
| | `Ctrl+R` | 重试上一条失败的提问 |
| | `PageUp` / `PageDown` / `Home` / `End` | 翻阅对话流与回到顶部/底部 |
| | `Esc` | 中止当前正在生成的请求 |
| | `Ctrl+D` / `Ctrl+C` | 退出终端（生成中按 `Ctrl+C` 优先取消） |

> **输入增强**：直接将本地图片路径（`.png` / `.jpg` / `.jpeg` / `.webp`）拖入或粘贴进 TUI 输入框会自动识别为图片附件徽章；超过 8 行或 400 字符的大段粘贴自动折叠为紧凑占位徽章，保持输入框整洁。

---

## 5. 核心架构与技术特性

### 5.1 纯 Rust Workspace 架构

整个项目由两个零 `unsafe`（`#![forbid(unsafe_code)]`）的 Rust Crate 构成，`dimo-cli` 单向依赖 `dimo-core`，核心引擎通过类型化事件回调输出，与终端界面彻底解耦：

```text
+-----------------------------------------------------------------------------+
|                            crates/dimo-cli                                  |
|  +------------------+   +-----------------------+   +--------------------+  |
|  | Clap CLI & Cmds  |   | Ratatui Native TUI    |   | Headless `exec`    |  |
|  | (config/doctor/  |   | (slash cmds, diff/v,  |   | (JSONL events,     |  |
|  |  index/mcp/txn)  |   |  4-tier approval)     |   |  workflow/budget)  |  |
|  +--------+---------+   +-----------+-----------+   +---------+----------+  |
+-----------|-------------------------|-------------------------|-------------+
            |                         v                         |
+-----------|---------------------------------------------------|-------------+
|           v                 crates/dimo-core                  v             |
|  +-----------------------------------------------------------------------+  |
|  | runtime : Append-Only Cache · PrefixDiffGuard · Transport Retry       |  |
|  |           3-Tier Ingress · ObservationStore · Watermark Compaction    |  |
|  |           HandoffCapsule · ModelRouter · Subagents · Workflow/Budget  |  |
|  +-----------------------------------------------------------------------+  |
|  +------------------+  +-------------------+  +--------------------------+  |
|  | tools            |  | transaction       |  | ecosystem & state        |  |
|  | - Tree-sitter    |  | - Pre-commit AST  |  | - config (4-protocol)    |  |
|  | - BM25 + Vector  |  |   syntax guard    |  | - mcp (pure-Rust stdio)  |  |
|  | - code-graph     |  | - Atomic staging  |  | - skills (SKILL.md)      |  |
|  | - Git / Shell    |  | - undo/redo/recov |  | - memory_store / session |  |
|  +------------------+  +-------------------+  +--------------------------+  |
+-----------------------------------------------------------------------------+
```

### 5.2 关键工程设计

1. **Append-Only 多轮缓存与稳前缀引擎**
   - 两次冷凝之间严格保持消息前缀 Append-Only 追加不改写，配合 `PrefixDiffGuard` 校验前缀一致性与稳定 `cache_session_id`，降低多轮对话中的缓存失效抖动。
   - 支持 OpenAI Responses `prompt_cache_retention`（遇到不支持端点返回 HTTP 400 时自动降级），并解析各协议上报的缓存命中指标（包括 DeepSeek `prompt_cache_hit_tokens`），在 `/gain` 与 `/usage` 中可视化每轮命中率与缓存悬崖。
   - 网络传输层内置首包响应超时与有界重试机制，自动应对半开连接、流中断 EOF 及 `502`/`503`/`504` 网关瞬断。

2. **防降智上下文治理管线**
   - **三层入口蒸馏漏斗**：工具输出超过阈值（默认 `4096` 字节，文件读取 `24 KiB`）时写入内容寻址的 `ObservationStore`（句柄格式 `obs_<hash>`），经由**纯 Rust 本地结构蒸馏（`<1ms`，默认不触发额外 LLM 请求）**提取编译错误码、测试摘要或代码骨架注入活跃窗口；模型需要完整细节时可调用 `read_observation` 按区间精确回读原文。也支持通过 `--ingress-distill-aux` 显式启用辅助模型蒸馏。
   - **批量水位冷凝 + 两次冷凝间前缀稳定**：当活跃上下文触及软上限（默认 `48000` tokens，与窗口 75% 取较小值）时批量冷凝早期历史并保护近期轮次，减少高频小幅改写对缓存前缀的破坏。
   - **工具事件确定性派生字段 + 结构化增量摘要**：从真实工具调用事件确定性维护已改文件、约束账本与因果失败片段，配合结构化增量摘要，避免长程会话中的状态漂移。
   - **里程碑交接胶囊**：`/handoff` 与 `--handoff-out` / `--handoff-in` 生成上限 10 KiB 的紧凑 JSON 胶囊，保留当前阶段、活跃约束、剩余步骤、避坑经验、AST 符号锚点与归档原文指针 `obs_<hash>`，在全新上下文中低成本接续任务。

3. **本地离线代码索引与符号图谱**
   - 纯 Rust 本地引擎内置 Tree-sitter 语法解析（支持 Rust、JavaScript、TypeScript/TSX、Python、Java、Go、C、C++），提供 BM25 与本地向量混合检索（`codebase-retrieval`）及最高三跳的符号定义/引用/调用图谱（`code-graph`），不依赖外部索引服务。

4. **可扩展生态与多代理编排**
   - **纯 Rust stdio MCP 客户端**：自动合并 `cli-config.json` 与项目级 `.dimo/mcp.json` / `.dimo-code/mcp.json`，对工具 JSON Schema 执行确定性字典序键排序以维持请求前缀稳定。
   - **渐进式技能与长期记忆**：按需通过 `load_skill` 加载 `SKILL.md` 技能说明，仅在启动时注入轻量目录索引与记忆快照，避免会话中途改写系统前缀。
   - **并行只读探索与工作流闭环**：支持 `delegate_explore` 并发只读探索（可独立配置 `--subagent-model`），并内置 `Plan -> Execute -> Verify` 状态机与预算护栏。

---

## 6. 安全边界与权限模型

### 四档权限模型

交互式 TUI（`Shift+Tab` / `/权限`）与无头模式（`dimo-code exec --permission-mode`）采用一致的四档权限分级：

| 档位 | `exec` 参数值 | TUI 徽章与名称 | 行为边界 |
| :--- | :--- | :--- | :--- |
| **1 档** | `ask`（默认） | `◇ 请求批准` | 工具审批与文件写入均需交互确认；`exec` 下不自动执行未授权写入或 Shell |
| **2 档** | `edits` | `✎ 接受编辑` | 授权范围内的工作区文件编辑自动原子写入，保留统一 Diff 与事务撤销；不开放自动 Shell |
| **3 档** | `auto` | `◆ 替我批准` | 自动批准常规工作区工具、编辑与常规 Shell 命令（如测试/构建），高危 Shell 操作仍拦截提示 |
| **4 档** | `full` | `▲ 完全访问` | 自动批准全部操作不弹窗打断（仅建议在隔离环境或受控流水线开启） |

### 跨文件原子事务与可撤销落盘（macOS / Linux）

- **预检与语法防线**：所有编辑提案均经路径边界与外部修改冲突预检；开启 `--strict-syntax` 时在落盘前执行 Tree-sitter 语法校验，只要任一文件存在语法错误即整组拒绝写入。
- **原子提交与一键回滚**：写入通过原子事务落盘并持久化事务记录，随时可通过 TUI `/txn undo` 或命令行 `dimo-code txn undo <txn-id>` / `redo` / `recover` 回退或恢复。
- **受控 Git 提交**：内置 `git_commit` 工具仅接受显式工作区相对路径列表，禁止 `git add -A`。

### 防密钥泄漏与敏感文件保护

- **默认最小权限**：未显式传入 `--allow-project-context` / `--allow-read` 或在 TUI 内授权前，模型无法读取或修改工作区文件。
- **长期记忆密钥拦截**：`memory_save` 内置高危凭据正则检测，自动拒绝将私钥块（`BEGIN ... PRIVATE KEY`）、`sk-*`、`ghp_*`、`AIza*`、`AKIA*`、`xox*-*`、`Bearer` Token 及明文 `api_key` / `password` 写入 `memory.md`。
- **Git 敏感文件阻断**：`git_commit` 自动拦截 `.env` / `.env.*`、SSH 私钥（`id_rsa`、`id_ed25519`、`id_ecdsa`、`id_dsa`）、`.pem` / `.key` / `.p12` / `.pfx` / `.jks` / `.keystore` / `.kdbx`、`credentials.json`、`secrets.json` / `secrets.yaml`、`service-account.json` 以及包含 `private_key` / `client_secret` 的路径。

---

## 7. 从源码构建与文档导航

需要 Rust `stable` 工具链（edition 2024）：

```sh
# 运行全部 Rust Workspace 单元测试与集成测试
cargo test --workspace

# 编译 Release 优化二进制（输出至 target/release/dimo-code）
cargo build --release --bin dimo-code
```

### 延伸文档

- 架构说明：[**`docs/ARCHITECTURE.md`**](./docs/ARCHITECTURE.md)
- 本地代码引擎与检索：[**`docs/LOCAL_ENGINE.md`**](./docs/LOCAL_ENGINE.md)
- 离线原子文件事务：[**`docs/TRANSACTIONS.md`**](./docs/TRANSACTIONS.md)
- 核心事件契约：[**`docs/CORE_EVENTS.md`**](./docs/CORE_EVENTS.md)
- Rust 迁移与演进记录：[**`docs/RUST_MIGRATION.md`**](./docs/RUST_MIGRATION.md)

---

<div align="center">
  <p>Maintained by <a href="https://github.com/DorJay007"><strong>DorJay007</strong></a> · 欢迎提交 Issue、反馈与 PR</p>
</div>
