<div align="center">
  <img src="./src/ui/brand/dimo.svg" alt="Dimo Code Logo" width="104" height="104" />

  <h1>Dimo Code</h1>

  <p>
    <strong>English</strong> · <a href="./README.zh-CN.md">简体中文</a>
  </p>

  <p><strong>A Lightweight, Token-Conscious, Local-First Terminal Coding Agent CLI</strong></p>
  <p>
    Designed for Bring-Your-Own-Key (BYOK) workflows — aiming to keep context lean, reduce unnecessary token overhead,<br/>
    and offer a clean, predictable coding experience across multiple model protocols.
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

## Motivation & Design Trade-offs

Many existing terminal coding agents are feature-rich and well-engineered. In day-to-day BYOK usage, however, developers occasionally run into practical friction:

- **Heavy per-turn prefixes**: Large static system prompts, verbose tool schemas, or unrelated global skills can steadily inflate token usage over multi-turn tasks.
- **Redundant round-trips & diff echoes**: Small read windows or echoing large diffs back into model context can cause the model to pay input tokens re-reading code it just wrote.
- **Protocol fragmentation**: Switching between model providers often means switching between separate CLI tools.

**Dimo Code (`dimo-code`)** is a pragmatic open-source effort focused on **staying lean, reducing avoidable token spend, and keeping execution predictable**:

- **Lean context & on-demand skills**: Compact base system prompt (~`1.8k` tokens); only project-local rules are auto-injected while other skills load on demand via `/skill <name>`.
- **Lower token waste & fewer round-trips**: Full colored diffs remain visible in your terminal while large diffs (`> 28` lines) return compact line-count summaries to the model; read-only tools execute concurrently while write operations stay serialized with fail-fast guards.
- **Four-protocol BYOK & kernel isolation**: Works without proprietary account login across four native provider protocols, protected by OS kernel sandboxing and interactive approval by default.

---

## Benchmark Reference

To check whether these token-efficiency choices help in practice, we ran a paired offline benchmark using the official Aider Polyglot suite (20 stratified tasks: 10 Python + 10 JavaScript) under identical model, gateway, prompt, and tamper-checked offline `pytest`/`jest` verification.

<p align="center">
  <img src="./docs/readme/benchmark-minimal.svg" alt="Dimo Code Benchmark Comparison" width="100%" />
</p>

### 1. Paired 20-Task Reference (vs. Codex CLI `0.167.0`)

| Metric (20-Task Total / Mean) | Reference (Codex CLI `0.167.0`) | **Dimo Code** | Observed Delta |
| :--- | ---: | ---: | :--- |
| **Pass Rate (Tamper-Checked)** | `20 / 20` (100%) | **`20 / 20` (100%)** | Parity (0 tampering, 0 tool errors) |
| **Raw Input Tokens** | `1,311,210` | **`325,273`** | **-75.2%** (lower on 20/20 tasks) |
| **Uncached Input Tokens** | `363,321` | **`154,272`** | **-57.5%** (lower on 20/20 tasks) |
| **Effective Cost (Normalized USD)** | `$0.7369` | **`$0.3778`** | **-48.7%** (lower on 20/20 tasks, `p = 9.57e-5`) |
| **Output Tokens** | `16,426` | **`16,362`** | Comparable (`-0.39%`) |
| **Mean Wall Time / Task** | `28.50s` | **`24.35s`** | **-14.5%** faster (17/20 faster, median 3 turns) |

> **Notes on Fairness**:
> - These figures reflect one 20-task offline sample priced uniformly (`$1.25/M` uncached input, `$0.125/M` cached input, `$10.00/M` output); real-world results vary by repository size, model, and network latency.
> - Established CLI agents have mature strengths in deep vendor integration and large-scale workflows; Dimo Code simply optimizes specifically for lean context and lower BYOK token overhead.

### 2. Local Overhead & Rendering (`npm run bench`)

Measured offline on Apple Silicon (`darwin/arm64`, Node.js `v24`, 1 warmup + 20 samples):

| Benchmark | Median (P50) | P95 / Total | Notes |
| :--- | ---: | ---: | :--- |
| **CLI Startup (`--version`)** | **`48.5 ms`** | `82.7 ms` | Lightweight startup with minimal runtime deps |
| **1,000-Message History Layout** | **`3.05 ms`** | `4.08 ms` | Repeated layout with 1,000 history items + streaming turn |
| **100 Single-Line Incremental Updates** | — | **`5.49 KB`** | Total terminal bytes emitted across 100 updates in a 30-row viewport |

---

## Architecture Overview

<p align="center">
  <img src="./docs/readme/architecture-minimal.svg" alt="Dimo Code Architecture Overview" width="100%" />
</p>

---

## Key Capabilities

### 1. Token-Conscious Editing & Context Engineering
- **Hashline Exact-Anchor Edits**: `read` annotates lines as `<line>#<hash>| <content>` (600-line default window to avoid pagination round-trips); `edit` applies exact line-anchor edits while staying compatible with `old_str`/`new_str`.
- **Separated Terminal vs. Model Diffs**: Rich colored diffs render in the terminal while oversized diffs return concise summaries to the model.
- **Compaction & Session Branching**: Rolling context compaction (`/compact`), prompt enhancement (`/enhance`), and JSONL session persistence (`--continue`, `--resume`, `--fork`).

### 2. Four-Protocol BYOK & Shared Usage Telemetry
- Native support for `openai_responses` (`prompt_cache_key`, `reasoning.effort`), `openai_compatible`, `anthropic` (multi-breakpoint `cache_control`, Extended Thinking), and `gemini_ai_studio`.
- Writes usage telemetry to `~/.dimo-code/usage.jsonl`, shared with the VS Code Dimo Code dashboard.

### 3. Offline Codebase Index & Parallel Read Scheduling
- **Local `codebase_search`**: `camelCase`/`snake_case` tokenization, symbol extraction, and BM25 ranking cached incrementally in `~/.dimo-code/indexes/`.
- **Safe Concurrency**: Consecutive read-only tool calls run in parallel (`maxParallelReads`, default `4`, range `1–32`); mutating tools run serially with fail-fast gating.

### 4. OS Kernel Sandbox & Approval Gate
- Default `workspace-write` kernel isolation via native macOS `sandbox-exec` (Seatbelt) or Linux `bwrap`, configurable with `--sandbox read-only | workspace-write | danger-full-access`, `--add-dir`, `--sandbox-network`, and live `/sandbox`.
- Interactive confirmation before file edits and shell execution, with `-y` / `--auto` and `/confirm` toggles.

### 5. Dual TUI, File Checkpoints & Open Protocols
- **Dual TUI**: Zero-dependency `--tui native` (default, accurate CJK double-width cursor, mouse & slash completion) and experimental `--tui ink` (React + Ink, terminal scrollback, `/ask` & `/plan` read-only modes, `Ctrl+G`/`Ctrl+O` diff & tool viewers).
- **Checkpoints & Rewind**: `/checkpoints`, `/undo`, `/redo`, and `/rewind yes` for built-in `write`/`edit`/`delete_file` operations (optional cross-restart persistence via `DIMO_CODE_CHECKPOINTS=1`).
- **Open Ecosystem**: Background `.mcp.json` discovery (stdio & Streamable HTTP/SSE), `AGENTS.md` / `CLAUDE.md` / `SKILL.md` loading, plus `-p`, `--mode json`, `--mode rpc`, and `--mode acp`.

---

## Quick Start

```bash
# Install & link (Node.js >= 20)
npm ci
npm run build
npm link
dimo-code doctor
```

Configure a provider (choose one):

```bash
dimo-code config init                             # Interactive wizard
dimo-code config import dimo-code-config.json     # Import VS Code Dimo Code JSON
DIMO_CODE_API_KEY=... DIMO_CODE_BASE_URL=... DIMO_CODE_MODEL=... dimo-code
```

Common usage:

```bash
dimo-code                                         # Interactive TUI (default workspace-write sandbox)
dimo-code --tui ink                               # Try React + Ink terminal UI
dimo-code --sandbox read-only                     # Kernel-enforced read-only code review
dimo-code -y -p "Run tests and fix failing cases" # Headless task inside workspace sandbox
dimo-code --mode acp                              # Start ACP server for IDE integration
dimo-code --continue                              # Resume latest session
dimo-code index rebuild && dimo-code index search "PermissionGate"
```

---

## Current Scope & Limitations

- File checkpoints cover built-in `write`, `edit`, and `delete_file` operations on regular files (up to 8 MiB per file) and do not roll back side effects from shell commands or external MCP servers.
- The Rust workspace (`crates/dimo-core`, `crates/dimo-cli`) is an incremental preview; full daily functionality currently lives in the Node.js `v1.2.0` implementation (see [`docs/FEATURE_PARITY.md`](./docs/FEATURE_PARITY.md)).

---

## Development & Documentation

```bash
npm run typecheck   # TypeScript typecheck
npm test            # Build and run regression test suite
npm run bench       # Local offline startup, layout & incremental render benchmark
npm run ink         # Build and launch React + Ink TUI
```

- Architecture: [`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md)
- Rust Migration & Feature Parity: [`docs/RUST_MIGRATION.md`](./docs/RUST_MIGRATION.md) · [`docs/FEATURE_PARITY.md`](./docs/FEATURE_PARITY.md)
- Repo Docs & PR Standards: [`docs/REPO_DOCS_STANDARD.md`](./docs/REPO_DOCS_STANDARD.md) · [`docs/PR_AND_COMMIT_STANDARD.md`](./docs/PR_AND_COMMIT_STANDARD.md)

---

<div align="center">
  <p>Maintained by <a href="https://github.com/DorJay007"><strong>DorJay007</strong></a> · Issues, feedback, and PRs are always welcome</p>
</div>
