# Beehaven v0.2.0 — Verified Integration Engine Release Notes

**Release Date:** December 6, 2026  
**Repository:** `https://github.com/noodlestack/beehaven`  
**Tag:** `v0.2.0`

## Major Pivot: Verified Integration Engine (`beehaven-core` + CLI + MCP Server)

Beehaven `v0.2.0` extracts the entire Rust core into a standalone workspace crate (`crates/beehaven-core`), ships a standalone **`beehaven-cli` + stdio MCP server** (`crates/beehaven-cli`), and keeps the Tauri 2 desktop cockpit as a thin layer on top:

- **Speculative Semantic Merge Testing (`beehaven-cli verify` / `beehaven_verify` MCP / Desktop UI):** Builds real speculative merge commits with `git merge-tree --write-tree -z` + `git commit-tree`, tests base + branches + combined pairs in clean scratch worktrees (cached by commit SHA in SQLite), subtracts pre-existing base failures, catches **"Passes Alone, Fails Together"** semantic conflicts, preflights the entire merge order, and outputs JSON or PR-comment Markdown.
- **Test-Tampering & Scope Guard (`beehaven-cli guard` / `beehaven_guard` MCP):** Flags deleted test files, added `#[ignore]` / `.skip()` / `xit()` / `@pytest.mark.skip`, tautological assertions (`assert!(true)`), reduced assertion counts, and out-of-scope edits.
- **Abstaining Conflict Resolver (`beehaven-cli resolve` / `beehaven_resolve` MCP):** Materializes conflicts in a scratch worktree with rich context, invokes the user's own headless agent CLI, and **abstains cleanly** unless zero conflict markers remain, diff size stays bounded, Tamper Guard is clean, and tests pass.
- **Conflict-Aware Task Planner (`beehaven-cli plan` / `beehaven_plan` MCP):** Groups planned tasks with predicted file footprints into conflict-free parallel execution waves.
- **Seeded Synthetic Semantic Conflict Benchmark:** Automated integration test (`crates/beehaven-core/tests/semantic_benchmark.rs`) validating semantic conflict detection, 0% false positives on clean pairs, and resolver abstention vs proposal.

## Correctness, Security & Product Hardening (Full Audit Fix Sweep)

- **Queue Stuck-State Fix (RAII Guard):** `QueueRunningGuard` guarantees `running = false` and task rollback on every error or early return.
- **Pre-Rebase Backup Refs:** Writes `refs/beehaven/backup/<task>/<timestamp>` via `git update-ref` before every rebase.
- **Moved Base Branch Auto-Retry:** Automatically re-rebases and re-tests up to 2 times if `main` advances during tests, with accurate diagnostics.
- **Non-UTF-8 & Process-Tree Test Runner:** Raw byte-stream reader (immune to invalid UTF-8 stalls), 4 MiB disk log cap, 16 KiB RAM preview, and full grandchild process-tree termination on configurable per-repo timeouts.
- **Hardened Git Safety & Hook Listener:** Blocks `rebase --exec`/`-x`, `diff --output`/`--ext-diff`, `checkout -f`/`-m`, removes general `config`, enforces `validate_ref_name`, issues per-task 256-bit OS CSPRNG tokens via env var (not CLI args), caps hook reads at 4 KiB / 2 s, and scrubs sensitive host env vars.
- **Worktree Setup, Multi-Agent Adapters & Migrations:** `.worktreeinclude` file copying, per-repo `setup_command` + shared `CARGO_TARGET_DIR` + `BEEHAVEN_PORT_OFFSET`, opt-in non-force `branch_safe_push`, Codex/Gemini/OpenCode + `agents.json` config adapters, `PRAGMA user_version` SQLite migrations, mutex poison recovery, modular `src-tauri/src/commands/`, and automated cross-platform CI + release workflows.
