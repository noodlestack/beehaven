# 🐝 Beehaven

> **The Self-Improving Verification Layer & Live Sandbox Cockpit for Parallel AI Coding Agents.**
>
> Catch *"passes alone, fails together"* semantic conflicts, remember every integration lesson automatically, and watch isolated VNC / RDP / SSH agent sandboxes live — via **CLI**, **9-tool MCP Server**, or **Native Desktop App**.

[![CI](https://github.com/noodlestack/beehaven/actions/workflows/ci.yml/badge.svg)](https://github.com/noodlestack/beehaven/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/noodlestack/beehaven?color=f59e0b&label=latest)](https://github.com/noodlestack/beehaven/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-22c55e.svg)](LICENSE)

---

## Why Beehaven?

Running 4 AI coding agents in parallel creates **three painful problems** that ordinary worktree managers ignore:

1. **The Silent Merge Trap:** Agent A edits `pricing.rs`. Agent B edits `tax.rs`. Git merges them with **zero textual conflicts**. Both branches pass tests alone — **and `main` still breaks when combined.**
2. **Agent Amnesia:** Every new task forgets yesterday's semantic conflict, flaky setup quirk, or test-tampering incident, forcing you to explain the same repo rules over and over.
3. **Blind Sandboxes:** When an AI agent runs in a Docker container, remote Linux box, or headed browser, a raw terminal isn't enough — and standing up a full Java/Tomcat remote desktop stack is overkill.

**Beehaven `v0.3.0` solves all three in one local-first Rust binary (zero telemetry, zero cloud lock-in, zero Java):**

```mermaid
flowchart LR
    UI["Beehaven Desktop Cockpit (Tauri 2 + React)"]
    CLI["beehaven-cli + 9-Tool MCP Server"]
    CORE["beehaven-core (Rust)"]
    VER["1. Verified Integration Engine\n(Speculative Merge · Tamper Guard · Resolver · Queue)"]
    MEM["2. Hermes Self-Improving Loop\n(SQLite FTS5 Recall · MEMORY.md · SKILL.md · Curator)"]
    GUAC["3. Native Apache Guacamole Tunnel\n(Rust WS + CSPRNG Token -> guacd :4822 -> .guac Replay)"]

    UI --> CORE
    CLI --> CORE
    CORE --> VER
    CORE --> MEM
    CORE --> GUAC
```

---

## What Makes Beehaven Different

| Capability | Plain Git Worktrees | Generic Agent Cockpits | **Beehaven `v0.3.0`** |
| :--- | :---: | :---: | :---: |
| Parallel isolated worktrees + PTY terminals | Manual | Yes | **Yes** (survives UI reloads + `.worktreeinclude`) |
| Pairwise textual conflict forecast (`merge-tree`) | No | Rare | **Yes** (zero working-tree mutation) |
| **Speculative Semantic Merge Testing** (*passes alone, fails together*) | No | No | **Yes** (`commit-tree` + SHA-cached scratch tests + PR Markdown) |
| **Test-Tampering & Scope Guard** (deleted/skipped tests, `assert!(true)`) | No | No | **Yes** (blocks weakened tests automatically) |
| **Abstaining Conflict Resolver** (4 strict gates) | No | No | **Yes** (proposes only when verified; abstains cleanly otherwise) |
| **Hermes-Style Self-Improving Memory & `SKILL.md` Playbooks** | No | No | **Yes** (SQLite FTS5 recall + bounded `MEMORY.md` + Curator) |
| **Apache Guacamole Live Sandboxes & `.guac` Visual Replay** | No | No | **Yes** (zero-Java Rust WebSocket tunnel to `guacd`, VNC/RDP/SSH/K8s) |
| **Standalone CLI + 9-Tool MCP Server** | No | Rare | **Yes** (works inside Claude Code, Hermes Agent, Codex, Gemini CLI, Cursor) |

---

## 30-Second Quickstarts

### 1. Desktop App (Windows x64 — Ready to Install)
Download **`Beehaven_0.3.0_x64-setup.exe`** (or `.msi`) from the **[Latest Release](https://github.com/noodlestack/beehaven/releases/latest)**, launch Beehaven, and click **`✓ Create Practice Sandbox`** to test-drive parallel worktrees, speculative semantic verification, Hermes FTS5 memory, and the built-in Apache Guacamole `.guac` demo player in 10 seconds — **without touching any of your real repos**.

### 2. Standalone CLI (`beehaven-cli`)
Download `beehaven-cli-windows-x64.exe` (or build from source with `cargo build --release -p beehaven-cli`):

```bash
# 1. Catch "passes alone, fails together" semantic conflicts + generate PR Markdown
beehaven-cli verify . feat/discount feat/tax --test-cmd "cargo test" --format markdown

# 2. Catch deleted tests, #[ignore], .skip(), or tautological assertions
beehaven-cli guard . feat/login --base main

# 3. Attempt conflict resolution in a scratch worktree (abstains if tests or guard fail)
beehaven-cli resolve . feat/a feat/b --test-cmd "cargo test" --agent-cmd "claude -p"

# 4. Schedule parallel tasks into conflict-free waves before spawning agents
beehaven-cli plan --tasks-json '[{"id":"t1","title":"Auth","predicted_files":["src/auth.rs"]},{"id":"t2","title":"UI","predicted_files":["src/ui.tsx"]}]'

# 5. Hermes-style FTS5 incident recall & SKILL.md playbook management
beehaven-cli recall "pricing tax"
beehaven-cli playbooks list .
beehaven-cli playbooks curate .

# 6. Probe your local or remote Apache Guacamole daemon (guacd)
beehaven-cli guac-check --host 127.0.0.1 --port 4822
```

### 3. 9-Tool MCP Server (Claude Code, Hermes Agent, Codex, Gemini CLI, Cursor)
Add Beehaven to any MCP client config:

```json
{
  "mcpServers": {
    "beehaven": {
      "command": "beehaven-cli",
      "args": ["mcp"]
    }
  }
}
```

Exposed MCP tools:
- **Verification Engine:** `beehaven_forecast`, `beehaven_verify`, `beehaven_guard`, `beehaven_resolve`, `beehaven_plan`
- **Hermes Learning Loop:** `beehaven_recall`, `beehaven_playbook_list`, `beehaven_playbook_distill`
- **Apache Guacamole Sandbox:** `beehaven_guac_status`

### 4. Live Visual Sandboxes via Apache Guacamole (Zero Java / Zero Tomcat)
Beehaven's Rust backend speaks the official Apache Guacamole wire protocol (`LEN.VAL,LEN.VAL;`) directly to **`guacd`** (`apache/guacamole-server`) over TCP `4822` and bridges it over a **localhost-only, 256-bit CSPRNG-authenticated WebSocket** to `guacamole-common-js`:

```bash
# Start official Apache guacd + an optional isolated VNC desktop sandbox in 1 command:
docker compose -f docker/guacamole-sandbox.compose.yml --profile sandbox up -d

# Or use the zero-dependency Python companion CLI:
python scripts/guac_sandbox_ctl.py up --with-vnc
python scripts/guac_sandbox_ctl.py probe
```

Then open **Sandbox** in Beehaven, connect to `VNC` (`127.0.0.1:5900`), enable **Record `.guac` replay**, or click **`▶ Load Sample .guac Demo`** to preview visual session playback immediately without Docker.

---

## How the Self-Improving Loop Works (Inspired by `NousResearch/hermes-agent`)

Every time Beehaven detects a semantic conflict, catches test tampering, or resolves a merge hazard, it feeds a **4-layer closed learning loop**:

1. **Bounded Repo & Operator Memory (`.beehaven/MEMORY.md` & `USER.md`):** Human-readable, git-friendly Markdown capped at 16 KiB per file and updated via surgical appends.
2. **SQLite FTS5 Trajectory Index:** Full-text ranked recall across past semantic conflicts, tamper findings, and merge resolutions (`beehaven_recall` / **Memory** screen).
3. **Auto-Distilled `SKILL.md` Playbooks (`agentskills.io` format):** Reusable procedural guides under `.beehaven/skills/<slug>/SKILL.md` matched via progressive disclosure so prompts stay lean.
4. **Curator Lifecycle:** Tracks playbook hit telemetry and transitions unused playbooks `Active -> Stale -> .archive/` automatically so knowledge never rots.

---

## Security & Safety Guarantees

- **Strict Git Allowlist:** Every git mutation goes through the validated CLI allowlist (`crates/beehaven-core/src/git/safety.rs`). `git clean`, `git reset --hard`, and force pushes are blocked; dangerous flags on allowlisted commands (`rebase --exec`, `diff --output`, `checkout -f`) and leading-dash ref injection are rejected.
- **Pre-Rebase Backup Refs:** Every merge-queue rebase writes `refs/beehaven/backup/<task>/<timestamp>` first, with RAII stuck-state recovery and moved-base auto-retry.
- **CSPRNG Per-Session Tokens:** Both the agent hook listener and the Apache Guacamole WebSocket tunnel use **256-bit OS CSPRNG tokens** (`getrandom`) verified in constant time over `127.0.0.1` only.
- **Accessible by Design:** WCAG AA contrast enforced in CI (`pnpm contrast`), keyboard-first (`Ctrl+K` Command Palette), and status is never color alone (always shape + text label).

---

## Build from Source

Prerequisites: **Rust 1.90+**, **Node.js 22+**, **pnpm 10+**, **Git 2.38+**.

```bash
pnpm install
pnpm contrast && pnpm lint && pnpm typecheck && pnpm test
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release -p beehaven-cli
cargo tauri build
```

---

## License

MIT — see [LICENSE](LICENSE). Built by **noodlestack**.
