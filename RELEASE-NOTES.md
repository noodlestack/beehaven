# Beehaven v0.3.0 — Self-Improving Memory & Live Apache Guacamole Sandboxes

**Release Date:** December 6, 2026  
**Repository:** `https://github.com/noodlestack/beehaven`  
**Tag:** `v0.3.0`

## Highlights

### 1. Hermes-Inspired Self-Improving Integration Loop (`crates/beehaven-core/src/learning/`)
Adapted from `NousResearch/hermes-agent`'s closed learning loop for parallel AI code integration:
- **SQLite Migration `v2 -> v3` with FTS5:** Full-text ranked trajectory index (`trajectories_fts`) capturing semantic conflicts, textual conflicts, tamper alerts, and merge lessons with **zero new Rust dependencies**.
- **Bounded Human-Readable Memory:** `.beehaven/MEMORY.md` (repo quirks) & `.beehaven/USER.md` (operator rules) capped at 16 KiB with surgical edits.
- **Auto-Distilled `agentskills.io` `SKILL.md` Playbooks:** Automatically created or surgically patched from `VerifyReport` semantic conflicts (or via UI/CLI/MCP) with progressive-disclosure file matching.
- **Background Curator Loop:** Transitions unused playbooks cleanly through `Active -> Stale -> Archived` (moving files to `.beehaven/skills/.archive/<slug>/` without deleting recoverable user data).
- **New `Memory` UI Screen:** Instant FTS5 trajectory search, playbook inspector, `+ Distill Playbook` modal, `✦ Run Curator`, and live `MEMORY.md` / `USER.md` editors.

### 2. Native Rust Apache Guacamole Live Sandboxes & `.guac` Replay (`crates/beehaven-core/src/guac/`)
Zero-Java, zero-Tomcat integration with `apache/guacamole-server` (`guacd`) and `guacamole-common-js`:
- **Pure-Rust Guacamole Wire Protocol Codec:** Encodes and parses Apache Guacamole's length-prefixed UTF-8 instruction format (`LEN.VAL,LEN.VAL;`: `select`, `args`, `size`, `audio`, `video`, `image`, `connect`, `ready`, `disconnect`).
- **CSPRNG-Authenticated Localhost WebSocket Tunnel (`tokio-tungstenite`):** Single-use 256-bit OS CSPRNG tokens (60 s TTL, constant-time verified) over `127.0.0.1`, supporting `VNC`, `RDP`, `SSH`, and `Kubernetes` targets.
- **`.guac` Session Recording & Visual Playback:** Tees incoming Guacamole frames to `.guac` files per session and plays them back with play/pause/restart controls via `Guacamole.SessionRecording` — including a built-in **`▶ Load Sample .guac Demo`** player that works immediately without Docker.
- **1-Command Docker & Python Companion Kit:** `docker/guacamole-sandbox.compose.yml` (`guacamole/guacd` + optional VNC sandbox) and zero-dependency `scripts/guac_sandbox_ctl.py` (`probe`, `up`, `down`, `status`).

### 3. Expanded CLI & 9-Tool MCP Server (`crates/beehaven-cli/`)
- New CLI commands: `beehaven-cli recall`, `beehaven-cli playbooks <list|distill|curate>`, `beehaven-cli guac-check`.
- Expanded stdio JSON-RPC 2.0 MCP server from 5 to **9 tools** (`beehaven_forecast`, `beehaven_verify`, `beehaven_guard`, `beehaven_resolve`, `beehaven_plan`, `beehaven_recall`, `beehaven_playbook_list`, `beehaven_playbook_distill`, `beehaven_guac_status`).
