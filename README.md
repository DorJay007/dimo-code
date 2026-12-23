<div align="center">
  <img src="./src/ui/brand/dimo.svg" alt="Dimo Code Logo" width="104" height="104" />

  <h1>Dimo Code</h1>

  <p>
    <strong>English</strong> · <a href="./README.zh-CN.md">简体中文</a>
  </p>

  <p><strong>Local-First, Zero-Login Terminal Coding Agent CLI</strong></p>
  <p>
    Four-protocol BYOK engine, Hashline exact-anchor editing, OS kernel-level sandbox, offline BM25 codebase search,<br/>
    dual TUI (zero-dependency Native &amp; React + Ink), file checkpoints &amp; rewind, MCP, Rules/Skills, RPC &amp; ACP.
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

## Why Dimo Code?

Terminal coding agents are often locked behind proprietary logins, prone to fuzzy-patch edit errors, or run shell commands without kernel isolation.

**Dimo Code (`dimo-code`)** brings engineering discipline to local terminal coding:

- **Zero-Login Four-Protocol BYOK**: Connect directly to `openai_responses` (with `prompt_cache_key` & `reasoning.effort`), `openai_compatible`, `anthropic` (multi-breakpoint `cache_control` & Extended Thinking), and `gemini_ai_studio`.
- **Precision & Reversibility**: `Hashline` anchor edits (`<line>#<hash>|`) eliminate indentation drift, backed by `/checkpoints`, `/undo`, `/redo`, and full-turn `/rewind`.
- **Kernel-Enforced Safety**: Runs inside native macOS `sandbox-exec` (Seatbelt) or Linux `bwrap` by default (`workspace-write`), paired with interactive approval prompts and read-only `/ask` & `/plan` modes.

---

## Core Capabilities

### 1. Four-Protocol BYOK Model Engine
Native adapters for **OpenAI Responses**, **OpenAI Compatible** (DeepSeek, local & third-party endpoints), **Anthropic Claude**, and **Gemini AI Studio**. Supports prompt caching, reasoning effort controls, streaming tool calls, and shared usage logging to `~/.dimo-code/usage.jsonl` (visible in the VS Code Dimo Code dashboard).

### 2. Hashline Exact Editing & Offline Codebase Index
- **Hashline Edits**: `read` annotates lines with `<line>#<hash>| <content>`; `edit` applies `replace`, `insert_after`, `insert_before`, or `delete` against exact anchors while remaining compatible with `old_str`/`new_str`.
- **Offline `codebase_search`**: Local BM25 ranking with `camelCase`/`snake_case` tokenization and symbol extraction, incrementally cached in `~/.dimo-code/indexes/`.

### 3. OS Kernel Sandbox & Interactive Approval Gate
- Default `workspace-write` kernel sandbox blocks out-of-workspace writes and external network access (`--sandbox workspace-write | read-only | danger-full-access`, `--add-dir`, `--sandbox-network`, live `/sandbox` switch).
- Interactive confirmation before file writes or shell commands (Allow once / Allow tool for session / Auto / Deny), plus `-y` / `--auto` and `/confirm`.

### 4. Dual TUI, Checkpoints & Mode Controls
- **Native Full-Screen TUI (`--tui native`, default)**: Zero-dependency renderer with accurate CJK double-width cursor handling, multiline paste guard, slash completion, and mouse support.
- **React + Ink TUI (`--tui ink`)**: Native terminal scrollback, Markdown formatting, `/ask` & `/plan` read-only whitelist modes, and `Ctrl+G` / `Ctrl+O` diff & tool inspection.
- **File Snapshots**: `/checkpoints`, `/undo`, `/redo`, and `/rewind yes` for built-in `write`/`edit`/`delete_file` operations (optional cross-restart persistence via `DIMO_CODE_CHECKPOINTS=1`).

### 5. MCP, Rules / Skills & Multi-Protocol Integration
- Auto-discovers `.mcp.json` / `.dimo-code/mcp.json` (stdio & Streamable HTTP/SSE) in the background, plus `AGENTS.md`, `CLAUDE.md`, `.dimo-code/rules/*.md`, and `SKILL.md`.
- Supports interactive TUI, `-p` headless mode, `--mode json` NDJSON stream, `--mode rpc` bidirectional control, and `--mode acp` (Agent Client Protocol).

---

## Architecture Overview

<p align="center">
  <img src="./docs/readme/architecture.svg" alt="Dimo Code Architecture Overview" width="100%" />
</p>

| Dimension | Generic CLI Agents | Vendor-Locked Coding CLIs | **Dimo Code (`dimo-code`)** |
| :--- | :--- | :--- | :--- |
| **Model Access** | Single protocol / wrapper | Fixed vendor login | **4 native BYOK protocols, zero account lock-in** |
| **File Editing** | Fuzzy search/replace | Whole-file rewrite risk | **Hashline `<line>#<hash>` exact anchors + `/undo` & `/rewind`** |
| **Execution Safety** | Unsandboxed shell | Prompt-only guardrails | **OS kernel sandbox (Seatbelt / bwrap) + approval gate** |
| **Code Search** | Grep-only or cloud index | Cloud-dependent index | **Local offline BM25 index + `rg`/Node streaming fallback** |
| **Extensibility** | Custom scripts | Closed toolset | **MCP (stdio/HTTP) + Rules/Skills + JSON / RPC / ACP** |

---

## Quick Start

### 1. Install & Link (Node.js >= 20)

```bash
npm ci
npm run build
npm link
dimo-code doctor
```

### 2. Configure Provider (Choose One)

```bash
# 1) Interactive setup wizard
dimo-code config init

# 2) Import exported VS Code Dimo Code JSON
dimo-code config import dimo-code-config.json

# 3) Environment variables
DIMO_CODE_API_KEY=... DIMO_CODE_BASE_URL=... DIMO_CODE_MODEL=... dimo-code
```

### 3. Common Commands

```bash
# Interactive mode (default workspace-write kernel sandbox + approval)
dimo-code

# Try the React + Ink terminal UI
dimo-code --tui ink

# Kernel-enforced read-only code review
dimo-code --sandbox read-only

# Headless autonomous run (still protected by workspace-write sandbox)
dimo-code -y -p "Run tests and fix failing cases"

# NDJSON event stream / ACP server for IDE integration
dimo-code -y --mode json "Analyze project architecture"
dimo-code --mode acp

# Resume / fork sessions & offline codebase search
dimo-code --continue
dimo-code --fork <session-id>
dimo-code index rebuild && dimo-code index search "PermissionGate"
```

---

## Development, Benchmarks & Docs

```bash
npm run typecheck   # TypeScript typecheck
npm test            # Build and run regression test suite
npm run bench       # Local offline CLI startup, layout & incremental render benchmarks
npm run ink         # Build and launch React + Ink TUI
```

- Architecture Overview: [`docs/ARCHITECTURE.md`](./docs/ARCHITECTURE.md)
- Rust Migration & Feature Parity: [`docs/RUST_MIGRATION.md`](./docs/RUST_MIGRATION.md) · [`docs/FEATURE_PARITY.md`](./docs/FEATURE_PARITY.md)
- Repo Docs & PR Standards: [`docs/REPO_DOCS_STANDARD.md`](./docs/REPO_DOCS_STANDARD.md) · [`docs/PR_AND_COMMIT_STANDARD.md`](./docs/PR_AND_COMMIT_STANDARD.md)
