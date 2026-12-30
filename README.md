<div align="center">
  <img src="./docs/readme/dimo.svg" alt="Dimo Code Logo" width="104" height="104" />

  <h1>Dimo Code</h1>

  <p>
    <strong>English</strong> · <a href="./README.zh-CN.md">简体中文</a>
  </p>

  <p><strong>Dimo Code — Pure-Rust AI Coding Agent CLI (BYOK · macOS/Linux/Windows Single Binary)</strong></p>
  <p>
    Built for Bring-Your-Own-Key (BYOK) terminal workflows with zero Node.js or Python runtime,<br/>
    workspace-wide <code>#![forbid(unsafe_code)]</code>, Local Tree-sitter Code Indexing, Append-Only Prompt Caching<br/>
    (with DeepSeek Context Caching telemetry), pure-Rust stdio MCP Client, Atomic Cross-File Transactions, and native Headless Exec (<code>dimo-code exec</code>).
  </p>

  <p>
    <a href="https://github.com/DorJay007/dimo-code/releases"><img src="https://img.shields.io/github/v/release/DorJay007/dimo-code?style=for-the-badge&color=0F172A&label=Release" alt="GitHub Release" /></a>
    <a href="https://github.com/DorJay007/dimo-code/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/DorJay007/dimo-code/ci.yml?branch=main&style=for-the-badge&label=CI" alt="CI Status" /></a>
    <a href="./Cargo.toml"><img src="https://img.shields.io/badge/Rust-Pure%20Rust%20%C2%B7%20forbid(unsafe__code)-EA580C?style=for-the-badge" alt="Pure Rust" /></a>
    <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MIT-4F46E5?style=for-the-badge" alt="MIT License" /></a>
    <a href="https://github.com/DorJay007/dimo-code/releases"><img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Linux%20%7C%20Windows-2563EB?style=for-the-badge" alt="macOS/Linux/Windows Single Binary" /></a>
  </p>
</div>

### Key Highlights

- **Pure-Rust AI Coding Agent CLI (macOS/Linux/Windows Single Binary)**: Workspace-wide `#![forbid(unsafe_code)]` with zero Node.js or Python runtime dependencies, fast startup, and consistent cross-platform behavior.
- **Multi-Protocol BYOK Support & DeepSeek Context Caching**: Native adapters for `openai_responses`, `openai_compatible` (with automatic DeepSeek Context Caching telemetry), `anthropic`, and `gemini_ai_studio`, plus primary / auxiliary / subagent model routing.
- **Local Tree-sitter Code Indexing & Symbol Graph**: Offline Tree-sitter AST parsing with hybrid BM25 + local vector search (`codebase-retrieval`) and 3-hop caller/import graphs (`code-graph`).
- **Append-Only Prompt Caching & Context Governance**: Keeps request prefixes strictly append-only between compaction cycles with `PrefixDiffGuard`, stable `cache_session_id`, live `doctor --cache` probes, pure-Rust local structural distillation (`<1ms`, no extra LLM calls by default), watermark batch compaction, and milestone handoff capsules (`obs_<hash>`).
- **Pure-Rust stdio MCP Client, Atomic Cross-File Transactions & Headless Exec**: Built-in stdio MCP Client with deterministic schema ordering, 4-tier permissions, Atomic Cross-File Transactions (`/txn undo`, `--strict-syntax` pre-commit check), and PTY-free Headless Exec (`dimo-code exec`) JSONL automation.

---

## 1. Installation

Every prebuilt release binary is verified against `checksums.txt` (SHA-256) automatically during installation.

### macOS / Linux (One-Line Install)

Automatically detects macOS (Apple Silicon `aarch64` & Intel `x86_64`) and Linux (`x86_64` & `arm64`):

```sh
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh
```

> **First-Time PATH Setup on macOS / Linux**
>
> The installer places the binary at `~/.local/bin/dimo-code` by default. If your shell reports `command not found: dimo-code`, add `~/.local/bin` to your profile and reload:
>
> ```sh
> # zsh (default on macOS)
> echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc
>
> # bash
> echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.bashrc && source ~/.bashrc
>
> # Verify installation
> dimo-code --version
> ```

### Windows PowerShell (`x86_64`)

Downloads, verifies SHA-256, installs to `%LOCALAPPDATA%\dimo-code\bin`, and updates your User `PATH`:

```powershell
irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
```

> Open a new PowerShell window if the updated User `PATH` is not picked up in the current session.

### Install from Source (Cargo)

```sh
cargo install --git https://github.com/DorJay007/dimo-code --bin dimo-code
```

### Version Pinning, Custom Directory & Uninstall

```sh
# macOS / Linux: install a specific release tag
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --version v2.0.1

# macOS / Linux: install into a custom directory (default: ~/.local/bin)
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --dir /usr/local/bin

# macOS / Linux: uninstall
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --uninstall
```

```powershell
# Windows PowerShell: pin version or custom install directory
$env:DIMO_VERSION = "v2.0.1"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
$env:DIMO_INSTALL_DIR = "C:\tools\dimo-code"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex

# Windows PowerShell: clean uninstall (also cleans User PATH)
$env:DIMO_UNINSTALL = "1"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
```

---

## 2. Quick Start & Configuration (BYOK)

Dimo Code works out of the box with either **environment variables** or a persistent **JSON config file**.

### Option A: Minimal Environment Variables

```sh
# 1) OpenAI Responses protocol (default; works with official or compatible gateways)
export DIMO_CODE_API_KEY="sk-your-api-key"
export DIMO_CODE_BASE_URL="https://api.openai.com/v1"
export DIMO_CODE_MODEL="gpt-5.3-codex"
export DIMO_CODE_PROVIDER_TYPE="openai_responses"

# 2) OpenAI-compatible protocol / DeepSeek Context Caching example
export DIMO_CODE_API_KEY="sk-your-deepseek-key"
export DIMO_CODE_BASE_URL="https://api.deepseek.com/v1"
export DIMO_CODE_MODEL="deepseek-chat"
export DIMO_CODE_PROVIDER_TYPE="openai_compatible"
```

> When `DIMO_CODE_API_KEY` is not set, Dimo Code also auto-detects standard provider variables per protocol: `OPENAI_API_KEY` (`OPENAI_BASE_URL`), `ANTHROPIC_API_KEY` (`ANTHROPIC_BASE_URL`), and `GEMINI_API_KEY` (`GEMINI_BASE_URL`).

### Option B: Configuration File (`~/.dimo-code/cli-config.json`)

Default path is `~/.dimo-code/cli-config.json` (run `dimo-code config path` to inspect, or override via `DIMO_CODE_HOME` / `DIMO_CODE_CONFIG`):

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

### Supported Protocols & Multi-Model Routing

| Scenario | `type` / `DIMO_CODE_PROVIDER_TYPE` | Notes |
| :--- | :--- | :--- |
| **OpenAI Responses** | `openai_responses` (default) | Native Responses streaming and stable prefix caching; supports `--cache-retention` with automatic HTTP 400 fallback |
| **OpenAI-Compatible / DeepSeek Context Caching** | `openai_compatible` | Works with `/chat/completions` endpoints and gateways; automatically parses `prompt_tokens_details.cached_tokens` and DeepSeek `prompt_cache_hit_tokens` for `/gain` and `/usage` telemetry |
| **Additional Native Protocols** | `anthropic` / `gemini_ai_studio` | Native streaming tool calls, cache usage reporting, and local image attachments (`--image`) |
| **Multi-Model Role Routing** | `auxModel` / `subagentModel` | Primary model handles reasoning and edits; `--aux-model` (or `DIMO_CODE_AUX_MODEL`) handles compaction summaries and optional distillation; `--subagent-model` powers parallel read-only `delegate_explore` subagents |

### Environment Variable Reference

| Variable | Purpose |
| :--- | :--- |
| `DIMO_CODE_API_KEY` / `DIMO_CODE_BASE_URL` / `DIMO_CODE_MODEL` / `DIMO_CODE_PROVIDER_TYPE` | Direct BYOK configuration without editing `cli-config.json` |
| `DIMO_CODE_HOME` / `DIMO_CODE_CONFIG` | Custom data directory (default `~/.dimo-code`) or config file path (default `~/.dimo-code/cli-config.json`) |
| `DIMO_CODE_CONTEXT_WINDOW` | Override the model context window budget in tokens |
| `DIMO_CODE_AUX_MODEL` | Dedicated auxiliary model for summaries (TUI telemetry also recognizes `DIMO_CODE_SUMMARY_MODEL` / `DIMO_CODE_FAST_MODEL`) |
| `DIMO_CODE_THEME` | Force TUI color theme: `auto` / `dark` / `light` / `ansi` |
| `DIMO_CODE_USAGE_FILE` | Custom usage log path (default `~/.dimo-code/usage.jsonl`), or `off` to disable |
| `DIMO_CODE_CONNECT_TIMEOUT_MS` / `DIMO_CODE_FIRST_RESPONSE_MS` / `DIMO_CODE_STREAM_IDLE_MS` / `DIMO_CODE_MAX_RETRIES` | Tune transport connect, first-response, stream-idle timeouts (ms), and retry count |

### Verify Setup & Probe Prompt Caching

```sh
dimo-code config path      # Print resolved config file path
dimo-code config show      # Inspect redacted providers, models, and timeouts
dimo-code models           # List configured providers and available models
dimo-code doctor           # Check version, platform, and credential readiness
dimo-code doctor --cache   # Send two same-prefix requests to verify live prompt cache hits (may incur billing)
```

---

## 3. CLI Usage & Command Reference

### 3.1 Interactive TUI (`dimo-code`)

Run `dimo-code` in a terminal to launch the pure-Rust Ratatui interface (defaults to `agent` mode with least-privilege tool access):

```sh
# 1. Launch interactive TUI (default agent mode, no workspace tools enabled yet)
dimo-code

# 2. Authorize local project index, retrieval, and symbol graph (recommended for daily coding)
dimo-code --allow-project-context

# 3. Specify working directory, provider, model, and thinking depth (off | low | medium | high | xhigh)
dimo-code -C /path/to/repo --provider deepseek -m deepseek-chat --thinking high

# 4. Start in a specific interaction mode (ask | plan | agent)
dimo-code --agent-mode plan --allow-project-context

# 5. Scope read/edit access to explicit files with per-turn tool confirmation
dimo-code --allow-read src/lib.rs --allow-edit src/lib.rs --confirm-tools

# 6. Load project rules, skills catalog, and long-term memory (requires --allow-read)
dimo-code --allow-read README.md --workspace-context

# 7. Session continuity and stateless runs
dimo-code --continue               # Alias: -c, continue the latest session in this workspace
dimo-code --resume <session-id>    # Aliases: -r / --session / --fork, branch from a saved session
dimo-code --no-session             # Stateless run; neither reads nor writes session history

# 8. Lightweight single-shot output (non-interactive, defaults to ask mode without tools)
dimo-code -p "Explain Rust Send and Sync traits"
git diff | dimo-code --mode json "Review these changes for regressions"
```

> **Switching permission tiers**: Inside the interactive TUI, press **`Shift+Tab`** or run **`/approval`** (`/权限`) at any time to switch between the 4 permission tiers. In headless automation, pass `--permission-mode <ask|edits|auto|full>` directly to `dimo-code exec`.

### 3.2 Native Headless Mode (`dimo-code exec`)

Bypasses TUI/PTY entirely for CI pipelines, scripts, and orchestrators:

```sh
# 1. Stateless one-shot run (--ephemeral neither reads nor writes session history)
dimo-code exec --ephemeral "Summarize the repository module layout"

# 2. Read prompt from stdin pipe (use `-` to read explicitly from stdin)
git diff HEAD~1 | dimo-code exec --ephemeral -

# 3. Structured JSONL event stream for scripts and CI parsers
dimo-code exec --json --ephemeral --allow-project-context "Map public APIs in crates/dimo-core"

# 4. Scoped file edits with strict pre-commit Tree-sitter syntax validation (rejects full batch on syntax error)
dimo-code exec --json --ephemeral \
  --allow-read src/lib.rs --allow-edit src/lib.rs \
  --permission-mode edits --strict-syntax \
  "Fix the empty-input edge case in parser"

# 5. Plan -> Execute -> Verify workflow with post-edit checks and automated verification loop
dimo-code exec --json --ephemeral \
  --allow-project-context --permission-mode auto \
  --workflow --post-edit-check \
  --verify-cmd "cargo test --workspace" --max-verify-retries 2 \
  "Diagnose and fix failing unit tests"

# 6. Multimodal local image attachments (PNG / JPEG / WebP / GIF, repeatable across all 4 protocols)
dimo-code exec --ephemeral \
  --image screenshots/layout-bug.png --image screenshots/console.jpg \
  "Diagnose the layout misalignment shown in these screenshots"

# 7. Milestone handoff capsule: export state and resume in a clean context (fresh cache_session_id)
dimo-code exec --ephemeral --allow-project-context \
  --handoff-out handoff.json \
  "Audit module boundaries and prepare a step-by-step refactor plan"

dimo-code exec --ephemeral --allow-project-context --permission-mode auto \
  --handoff-in handoff.json \
  "Implement the remaining steps from the handoff capsule"

# 8. Multi-model role routing with token, wall-clock, and subagent budget guardrails
dimo-code exec --json --ephemeral \
  --allow-project-context --permission-mode auto \
  --aux-model gpt-5.3-mini --subagent-model gpt-5.3-mini \
  --max-input-tokens 120000 --max-total-tokens 160000 \
  --max-wall-seconds 300 --max-subagent-calls 6 \
  "Refactor config loading and add unit tests"

# 9. Context governance & cache tuning with session resumption
dimo-code exec --continue \
  --context-soft-cap 48000 --ingress-threshold 4096 --cache-retention 24h \
  "Finish adding edge-case tests"
```

### 3.3 Subcommand Quick Reference

All subcommands accept the global flags `-C, --cwd <PATH>` and `--provider <ID>`:

| Subcommand | Examples | Description |
| :--- | :--- | :--- |
| **`exec`** | `dimo-code exec --json --ephemeral "<prompt>"` | Native headless execution with JSONL output, workflow loops, handoff capsules, and budget guardrails |
| **`index`** | `dimo-code index refresh`<br>`dimo-code index search "PrefixDiffGuard" --rank hybrid`<br>`dimo-code index graph`<br>`dimo-code index status \| rebuild \| watch \| eval` | Local offline codebase indexing and search without calling any remote model; `--rank` supports `hybrid`, `bm25`, `vector` |
| **`mcp`** | `dimo-code mcp list`<br>`dimo-code mcp check` | List or health-check pure-Rust stdio MCP servers (merges `cli-config.json` with `.dimo/mcp.json` and `.dimo-code/mcp.json`) |
| **`skills`** | `dimo-code skills list` | List discovered user (`~/.dimo-code/skills/*/SKILL.md`) and project (`.dimo/skills/*/SKILL.md`, `.dimo-code/skills/*/SKILL.md`) skills |
| **`txn`** | `dimo-code txn list`<br>`dimo-code txn preview <plan.json>`<br>`dimo-code txn apply <plan.json> --approve <digest>`<br>`dimo-code txn undo <txn-id> \| redo \| recover \| prune [N]` | Offline file transactions: preview plans, approve by digest, undo, redo, recover, and prune history |
| **`sessions`** | `dimo-code sessions list`<br>`dimo-code sessions show <session-id>` | List the latest 30 workspace session IDs or print messages from a saved JSONL session |
| **`config`** | `dimo-code config path`<br>`dimo-code config show` | Print the resolved config file path or redacted configuration summary |
| **`models`** | `dimo-code models` | List configured providers and model catalogs |
| **`doctor`** | `dimo-code doctor`<br>`dimo-code doctor --cache` | Run environment/credential checks; `--cache` runs a live two-round prompt-cache probe |

---

## 4. TUI Slash Commands & Shortcuts

### 4.1 Slash Commands (Type `/` for Fuzzy Autocomplete)

| Command | Alias | Description |
| :--- | :--- | :--- |
| `/mode [agent\|plan\|ask]` | `/切换` | Cycle or open picker to switch interaction mode (`agent` / `plan` / `ask`) |
| `/approval [ask\|edits\|auto\|full]` | `/权限` | Open the 4-tier permission & approval menu (shortcut: `Shift+Tab`) |
| `/读取 [path]` | — | Authorize read-only access to a workspace file (opens picker when omitted) |
| `/编辑 [path]` | — | Authorize reading and edit proposals for a file (shows diff before writing) |
| `/项目 [开启\|关闭]` | — | Check or toggle local project indexing and retrieval tools |
| `/清除授权` | — | Revoke all active file and project tool authorizations |
| `/sessions` | — | Open interactive session picker to restore history |
| `/resume <session-id>` | — | Restore a saved session by full ID or prefix |
| `/new` | `/clear` | Start a fresh empty conversation (keeps current authorizations) |
| `/handoff [note]` | `/交接` | Pack a milestone handoff capsule and start a clean context (fresh `cache_session_id`) |
| `/usage` | `/用量` | Per-turn token breakdown and Cache Cliff audit view |
| `/gain` | `/省钱` | Session token-savings report (cache hits, deduplication, summaries, shell noise reduction) |
| `/status` | — | Inspect mode, permissions, primary/aux models, context budget, and cache metrics |
| `/memory` | `/记忆` | Inspect session summary checkpoints and project long-term memory (local only, no LLM call) |
| `/skills` | `/技能` | List discovered project and user `SKILL.md` catalogs |
| `/txn <preview\|list\|undo\|redo\|recover\|prune>` | — | Preview, approve diffs, or undo local file transactions |
| `/theme [auto\|dark\|light\|ansi]` | `/主题` | Switch terminal theme (opens picker when omitted) |
| `/copy` | — | Copy the latest assistant reply to clipboard (shortcut: `Ctrl+Y`) |
| `/mouse` | — | Toggle terminal mouse capture (disable for native terminal text selection; `Alt+M`) |
| `/help` | `/` | Show complete command and keybinding reference |
| `/exit` | `/quit` | Exit Dimo Code |

### 4.2 Keyboard Shortcuts

| Category | Shortcut | Action |
| :--- | :--- | :--- |
| **Input & Editing** | `Enter` | Submit prompt |
| | `Ctrl+J` / `Alt+Enter` / trailing `\` | Insert newline |
| | `@` | Fuzzy-search and reference workspace files |
| | `/` + `Tab` | Autocomplete slash commands, arguments, and file paths |
| | `Ctrl+G` | Compose prompt in external editor (`$VISUAL` / `$EDITOR`) |
| | `Ctrl+W` / `Ctrl+K` | Delete previous word / delete to end of line |
| | `↑` / `↓` | Browse prompt history |
| **Permissions & Views** | `Shift+Tab` | Open 4-tier permission menu |
| | `Ctrl+O` | Open details, diff, and diagnostic drawer |
| | `v` | Toggle **side-by-side split diff** vs inline diff in wide approval or details view |
| | `d` / `s` | Expand diff / jump to full source in approval or details view |
| | `/` · `n` · `N` | Search inside details drawer and jump between matches |
| | `y` / `n` / `Esc` | Approve / reject on approval cards |
| **Session & Control** | `Ctrl+Y` | Copy latest response to clipboard |
| | `Alt+M` | Toggle mouse capture for native terminal text selection |
| | `Ctrl+R` | Retry the last failed prompt |
| | `PageUp` / `PageDown` / `Home` / `End` | Scroll conversation feed |
| | `Esc` | Abort in-flight generation |
| | `Ctrl+D` / `Ctrl+C` | Exit terminal (`Ctrl+C` cancels an active turn first) |

> **Editor Tips**: Dragging or pasting a local image path (`.png` / `.jpg` / `.jpeg` / `.webp`) into the TUI editor automatically attaches it as an image badge; large pastes (`>8` lines or `>400` chars) fold into compact inline badges automatically.

---

## 5. Architecture & Technical Design

### 5.1 Pure-Rust Workspace Architecture

The workspace consists of two `#![forbid(unsafe_code)]` Rust crates. `dimo-cli` depends unidirectionally on `dimo-core`, while `dimo-core` emits typed runtime events without coupling to any terminal UI:

<p align="center">
  <img src="./docs/assets/architecture-en.svg" alt="Dimo Code v2.0.1 Pure-Rust Modular Architecture" width="100%" />
</p>

### 5.2 Context & Prompt Cache Lifecycle

On the per-turn hot path, tool outputs flow through **RTK rule filtering**, **pure-Rust local structural distillation (`<1ms`, archiving raw outputs to `ObservationStore`)**, **`LoopGuard` repetition blocking**, **Append-Only history**, and **`PrefixDiffGuard` pre-flight segment hashing**. Two-stage watermark compaction or `/handoff` capsule export runs only when hitting the soft cap or an explicit milestone:

<p align="center">
  <img src="./docs/assets/context-lifecycle-en.svg" alt="Dimo Code Context and Prompt Cache Lifecycle State Machine" width="100%" />
</p>

#### Key Engineering Mechanisms

1. **Append-Only Multi-Turn Caching & Prefix Stability**
   - Keeps message prefixes strictly append-only between compaction boundaries, backed by `PrefixDiffGuard` verification and a stable `cache_session_id` to minimize KV cache invalidation across turns.
   - Supports OpenAI Responses `prompt_cache_retention` (automatically downgrading on HTTP 400 when unsupported), parses cache usage across protocols (including DeepSeek `prompt_cache_hit_tokens`), and surfaces per-turn hit rates and Cache Cliff audits in `/gain` and `/usage`.
   - Transport layer enforces first-response timeouts and bounded retries for half-open streams, unexpected EOF, and `502`/`503`/`504` gateway errors.

2. **Anti-Degradation Context Governance Pipeline**
   - **3-Tier Ingress Funnel**: Tool outputs exceeding the threshold (default `4096` bytes; `24 KiB` for file reads) are archived into a content-addressed `ObservationStore` (`obs_<hash>`). **Pure-Rust local structural distillation (`<1ms`, triggering no extra LLM calls by default)** extracts compiler error codes, test summaries, or AST skeletons for the active window, while the model can call `read_observation` on demand to inspect exact raw slices. Optional Tier-3 auxiliary model distillation can be enabled via `--ingress-distill-aux`.
   - **Watermark Batch Compaction**: Compacts older turns in batches once active context crosses the soft cap (default `48000` tokens, capped at 75% of the context window), preserving recent working turns and keeping the prefix append-only between compaction cycles.
   - **Deterministic Tool-Event Fields + Structured Incremental Summaries**: Derives modified-file state, active constraints, and causal failure spans deterministically from tool events alongside structured incremental summaries to reduce long-session drift.
   - **Milestone Handoff Capsules**: `/handoff` and `--handoff-out` / `--handoff-in` export compact JSON capsules (capped at 10 KiB) preserving task phase, active constraints, remaining plan steps, pitfall lessons, AST symbol anchors, and content-addressed archive pointers (`obs_<hash>`) for clean-context continuation.

3. **Local Offline Code Index & Symbol Graph**
   - Pure-Rust local engine powered by Tree-sitter (Rust, JavaScript, TypeScript/TSX, Python, Java, Go, C, C++), supporting hybrid BM25 + local vector retrieval (`codebase-retrieval`) and up to 3-hop definition/reference/caller graphs (`code-graph`) with no external indexing service.

4. **Extensible Ecosystem & Multi-Agent Orchestration**
   - **Pure-Rust stdio MCP Client**: Merges `cli-config.json` with project `.dimo/mcp.json` / `.dimo-code/mcp.json` and canonicalizes JSON tool schemas lexicographically to preserve prefix determinism.
   - **Progressive Skills & Long-Term Memory**: Discovers `SKILL.md` skills and loads bodies on demand via `load_skill`; captures startup index snapshots once so system prefixes never mutate mid-session.
   - **Parallel Read-Only Exploration & Verification Loops**: Runs concurrent read-only `delegate_explore` subagents (with optional `--subagent-model`) alongside an explicit `Plan -> Execute -> Verify` state machine and configurable budget guardrails.

### 5.3 Live Replay Benchmark (Dimo Code v2 vs Dimo Code 1.2.0)

Across a paired evaluation using the same model on 50 public polyglot tasks (Python / Go / Rust) plus 3 multi-turn cache stress tasks (**170 real upstream API requests**), the pure-Rust Dimo Code v2 engine improves prefix stability, multi-turn cache hit rates, token consumption, and local CLI overhead:

<p align="center">
  <img src="./docs/assets/benchmark-v2-en.svg" alt="Dimo Code v2 vs Dimo Code 1.2.0 Live Replay Benchmark Dashboard" width="100%" />
</p>

---

## 6. Security Boundaries & Permission Model

### Four-Tier Permission Model

Both the interactive TUI (`Shift+Tab` / `/approval`) and headless execution (`dimo-code exec --permission-mode`) share the same four permission tiers:

| Tier | `exec` Flag Value | TUI Badge | Scope & Guardrails |
| :--- | :--- | :--- | :--- |
| **Tier 1** | `ask` (default) | `◇ Ask` (`请求批准`) | Prompts for approval on tool runs and file writes; `exec` denies unapproved edits and shell commands |
| **Tier 2** | `edits` | `✎ Accept Edits` (`接受编辑`) | Automatically applies authorized workspace edits atomically with full diff history and undo; shell remains disabled |
| **Tier 3** | `auto` | `◆ Auto Approve` (`替我批准`) | Auto-approves routine workspace tools, edits, and standard shell commands (tests/builds); high-risk shell commands still require confirmation |
| **Tier 4** | `full` | `▲ Full Access` (`完全访问`) | Auto-approves all operations without interruption (recommended only for isolated environments or controlled pipelines) |

On Windows, interactive project access is opt-in. Use `/项目 开启` in a trusted workspace or start with `--allow-project-context`. For just one file, use `/读取 README.md` or `/编辑 README.md`. Windows shell commands run through `cmd.exe` with your account's permissions, not in a workspace sandbox. In Windows `auto` mode, only a small set of simple read-only shell built-ins qualify for automatic approval.

### Multi-File Transactions & Undo

- **Pre-Commit Checks**: Edit proposals validate workspace path boundaries and external modification conflicts; enabling `--strict-syntax` runs Tree-sitter syntax validation before commit and rejects the entire multi-file batch with zero disk writes if any file contains syntax errors.
- **Transactional Rollback**: Every write records an atomic transaction entry that can be reversed or recovered via `/txn undo` in the TUI or `dimo-code txn undo <txn-id>` / `redo` / `recover` offline.
- **Controlled Git Commits**: Native `git_commit` only stages explicitly listed workspace-relative paths and never runs `git add -A`.

### Secret & Sensitive-File Protections

- **Least Privilege by Default**: Without `--allow-project-context`, `--allow-read`, or explicit TUI authorization, the model has no access to workspace files.
- **Long-Term Memory Secret Guard**: `memory_save` scans content with credential regexes and blocks private key blocks (`BEGIN ... PRIVATE KEY`), `sk-*`, `ghp_*`, `AIza*`, `AKIA*`, `xox*-*`, `Bearer` tokens, and inline `api_key` / `password` assignments from being written to `memory.md`.
- **Sensitive Git Path Blocking**: `git_commit` blocks `.env` / `.env.*`, SSH private keys (`id_rsa`, `id_ed25519`, `id_ecdsa`, `id_dsa`), `.pem` / `.key` / `.p12` / `.pfx` / `.jks` / `.keystore` / `.kdbx`, `credentials.json`, `secrets.json` / `secrets.yaml`, `service-account.json`, and paths containing `private_key` or `client_secret`.

---

## 7. Building from Source & Documentation

Requires the Rust `stable` toolchain (edition 2024):

```sh
# Run all workspace unit and integration tests
cargo test --workspace

# Build an optimized release binary (target/release/dimo-code)
cargo build --release --bin dimo-code
```

### Further Reading

- Architecture: [`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md)
- Local Engine & Retrieval: [`docs/LOCAL_ENGINE.md`](./docs/LOCAL_ENGINE.md)
- Atomic File Transactions: [`docs/TRANSACTIONS.md`](./docs/TRANSACTIONS.md)
- Core Event Contract: [`docs/CORE_EVENTS.md`](./docs/CORE_EVENTS.md)
- Rust Migration Notes: [`docs/RUST_MIGRATION.md`](./docs/RUST_MIGRATION.md)

---

<div align="center">
  <p>Maintained by <a href="https://github.com/DorJay007"><strong>DorJay007</strong></a> · Issues, feedback, and PRs are always welcome</p>
</div>
