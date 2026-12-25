<div align="center">
  <img src="./src/ui/brand/dimo.svg" alt="Dimo Code Logo" width="104" height="104" />

  <h1>Dimo Code</h1>

  <p>
    <strong>English</strong> · <a href="./README.zh-CN.md">简体中文</a>
  </p>

  <p><strong>A Pure-Rust, Token-Conscious, Local-First Terminal Coding Agent CLI</strong></p>
  <p>
    Built for Bring-Your-Own-Key (BYOK) workflows — featuring append-only prompt caching,<br/>
    anti-degradation context management, native headless execution, and zero runtime dependencies.
  </p>

  <p>
    <a href="https://github.com/DorJay007/dimo-code"><img src="https://img.shields.io/badge/Author-DorJay007-2563EB?style=for-the-badge" alt="Author" /></a>
    <a href="https://github.com/DorJay007/dimo-code/releases"><img src="https://img.shields.io/badge/Version-2.0.0-0F172A?style=for-the-badge" alt="Version 2.0.0" /></a>
    <a href="./Cargo.toml"><img src="https://img.shields.io/badge/Pure-Rust-EA580C?style=for-the-badge" alt="Pure Rust" /></a>
    <a href="https://github.com/DorJay007/dimo-code/releases"><img src="https://img.shields.io/badge/License-MIT-4F46E5?style=for-the-badge" alt="MIT License" /></a>
  </p>
</div>

---

## Installation

Single standalone binary with automatic SHA-256 checksum verification. No Node.js or Python runtime required.

### macOS / Linux (One-Line Install)

Supports macOS (Apple Silicon & Intel) and Linux (`x86_64` & `arm64`):

```sh
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh
```

### Windows (PowerShell, `x86_64`)

```powershell
irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
```

### Install from Source (Cargo)

```sh
cargo install --git https://github.com/DorJay007/dimo-code --bin dimo-code
```

### Version Pinning, Custom Directory & Uninstall

```sh
# Install a specific release version (macOS / Linux)
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --version v2.0.0

# Install to a custom directory (default: ~/.local/bin)
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --dir /usr/local/bin

# Uninstall (macOS / Linux)
curl -fsSL https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.sh | sh -s -- --uninstall
```

```powershell
# Pin version or custom directory on Windows PowerShell
$env:DIMO_VERSION = "v2.0.0"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex

# Uninstall on Windows PowerShell
$env:DIMO_UNINSTALL = "1"; irm https://raw.githubusercontent.com/DorJay007/dimo-code/main/install.ps1 | iex
```

---

## Quick Configuration & Usage

### 1. Configure Your Model Provider (BYOK)

Dimo Code reads `~/.dimo-code/cli-config.json` (run `dimo-code config path` to inspect) and environment variables:

```sh
# Option A: Generic BYOK environment variables (supports any compatible gateway)
export DIMO_CODE_API_KEY="your-api-key"
export DIMO_CODE_BASE_URL="https://api.openai.com/v1"
export DIMO_CODE_MODEL="gpt-5.3-codex"
# Optional protocol: openai_responses | openai_compatible | anthropic | gemini_ai_studio
export DIMO_CODE_PROVIDER_TYPE="openai_responses"

# Option B: Standard provider keys (auto-detected)
export OPENAI_API_KEY="your-key"      # or ANTHROPIC_API_KEY / GEMINI_API_KEY

# Verify configuration, models & optional prompt-cache probe
dimo-code config show
dimo-code models
dimo-code doctor
dimo-code doctor --cache
```

### 2. Interactive Terminal UI (TUI)

```sh
# Launch interactive Ratatui terminal UI (default agent mode)
dimo-code

# Enable local project index & file context in interactive sessions
dimo-code --allow-project-context

# Choose mode explicitly: ask | plan | agent
dimo-code --agent-mode plan

# Resume latest session or branch from a previous session
dimo-code --continue
dimo-code --resume <session-id>
```

### 3. Native Headless Automation (`dimo-code exec`)

Skip TUI/PTY completely for CI pipelines, scripts, and orchestrators:

```sh
# Ephemeral JSONL event stream (stateless, does not read/write session history)
dimo-code exec --json --ephemeral "Summarize the repository architecture"

# Scoped file reading/editing with strict Tree-sitter pre-commit syntax check
dimo-code exec --json --ephemeral \
  --allow-read src/lib.rs --allow-edit src/lib.rs \
  --permission-mode edits --strict-syntax \
  "Fix the edge case in parser"

# Plan -> Execute -> Verify workflow with automated verification command
dimo-code exec --json --ephemeral \
  --allow-project-context --permission-mode auto \
  --workflow --verify-cmd "cargo test --workspace" \
  "Fix failing unit tests"

# Export / resume a lossless milestone handoff capsule across clean contexts
dimo-code exec --ephemeral --handoff-out handoff.json "Audit module boundaries"
dimo-code exec --ephemeral --handoff-in handoff.json "Implement the refactor plan"
```

### 4. Local Engine, MCP, Skills & Offline File Transactions

```sh
# Local offline codebase index (Tree-sitter + hybrid BM25 & local vector search)
dimo-code index refresh
dimo-code index search "PrefixDiffGuard" --rank hybrid
dimo-code index graph

# Inspect pure-Rust stdio MCP servers & discovered SKILL.md catalogs
dimo-code mcp list
dimo-code mcp check
dimo-code skills list

# Offline atomic file transactions (macOS / Linux)
dimo-code txn list
dimo-code txn undo <txn-id>
```

---

## Pure-Rust v2 Architecture Highlights

<p align="center">
  <img src="./docs/readme/architecture-minimal.svg" alt="Dimo Code Architecture Overview" width="100%" />
</p>

### 1. Append-Only Prompt Cache & Prefix Stability
- Deterministic append-only request prefix with `PrefixDiffGuard` and stable `cache_session_id` to maximize KV prompt cache hits across multi-turn coding sessions.
- Built-in transport first-response timeout and bounded retries for half-open streams, EOF, and `502`/`503`/`504` gateway errors.

### 2. Anti-Degradation Context Engine
- **3-Tier Ingress Funnel**: Large tool outputs are archived zero-latency into an `ObservationStore` with structured distilled previews so raw noise never floods the active window.
- **Watermark Batch Compaction & AST Masking**: Protects recent turns and compacts older history in batches without thrashing the prompt cache prefix.
- **Ground-Truth Ledger, Causal Failure Spans & Handoff Capsules**: Preserves exact verified facts and enables lossless clean-context handoffs (`--handoff-out` / `--handoff-in`).

### 3. Multi-Agent Exploration, Workflow & Guardrails
- **Parallel Read-Only Subagents (`delegate_explore`)**: Fan out read-only codebase exploration concurrently with optional dedicated `--subagent-model` and `--aux-model` routing.
- **Plan-Execute-Verify Workflow**: Built-in `--workflow`, `--verify-cmd`, `--post-edit-check`, and `--strict-syntax` (Tree-sitter pre-commit check) plus token/wall-clock budget guardrails.

### 4. Four-Protocol BYOK, Multimodal & Pure-Rust Ecosystem
- Native support for `openai_responses`, `openai_compatible`, `anthropic`, and `gemini_ai_studio`, including local image attachments (`--image`) across all four protocols.
- Pure-Rust stdio MCP client, project memory & `SKILL.md` discovery, native Git tools, local Tree-sitter + hybrid BM25/vector index, and atomic multi-file transactions (`dimo-code txn`).

---

## Development & Documentation

```sh
# Run the full Rust workspace test suite
cargo test --workspace

# Build an optimized release binary
cargo build --release --bin dimo-code
```

- Architecture: [`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md)
- Context Management: [`docs/AUGMENT_CONTEXT_MANAGEMENT.md`](./docs/AUGMENT_CONTEXT_MANAGEMENT.md)
- Local Engine & Transactions: [`docs/LOCAL_ENGINE.md`](./docs/LOCAL_ENGINE.md) · [`docs/TRANSACTIONS.md`](./docs/TRANSACTIONS.md)
- Core Events & Migration Notes: [`docs/CORE_EVENTS.md`](./docs/CORE_EVENTS.md) · [`docs/RUST_MIGRATION.md`](./docs/RUST_MIGRATION.md)

---

<div align="center">
  <p>Maintained by <a href="https://github.com/DorJay007"><strong>DorJay007</strong></a> · Issues, feedback, and PRs are always welcome</p>
</div>
