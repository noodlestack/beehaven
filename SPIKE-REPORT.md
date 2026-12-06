# Beehaven Scope S0 & Pivot Research — Spike Report

**Initial Spike:** November 27, 2026  
**Competitive Re-Check & Verified Integration Engine Pivot:** December 6, 2026

---

## A. Competitive Reality Check (Updated December 6, 2026)

An updated December 2026 audit confirmed that **worktree terminal cockpits** and **Best-of-N model bake-offs** are now crowded categories:

| Category | Active Tools (Dec 2026) | Positioning Takeaway |
| --- | --- | --- |
| **Worktree Agent Cockpits** | **Conductor** (macOS parallel Claude Code + diffs/PRs), **Emdash** (open-source, ~22 CLIs, Best-of-N), **Termic** (optional macOS sandbox), **Claude Code `--worktree`**, **Grove**, **cwt**, **workz**, **Polypore**, **Superset**, **Vibe Kanban** | Hosting parallel agent terminals in worktrees is now **table stakes**, not a durable moat. |
| **Best-of-N Model Runners** | **PatchLeague**, **Kaiju**, **thinktank**, **Swarm**, **AgentsRoom**, **VS Code compare-models** | Saturated; competing purely on "run N models and compare" is crowded. |
| **Verified Integration Engine** | **Beehaven (`beehaven-core` + `beehaven-cli` + `beehaven mcp`)** | **The real gap:** catching *semantic* conflicts ("passes alone, fails together") via speculative `git commit-tree` merge testing, guarding against AI test-tampering (`#[ignore]`, `.skip`, weakened assertions), abstaining conflict resolution proposals, and test-gated sequential merging—usable from **any** agent cockpit or CI pipeline via CLI & MCP! |

---

## B. Technical Spikes & Hardening Findings

1. **Windows 11 ConPTY (`portable-pty`):**
   - Dropping `pair.slave` immediately after spawn ensures deterministic EOF.
   - Intercepting Windows 11 ConPTY's startup ANSI DSR query (`\x1b[6n`) and replying `\x1b[1;1R` unlocks headless background agents before `xterm.js` mounts.
   - Retaining `MasterPty` for 180 ms on exit prevents `ClosePseudoConsole` from discarding buffered stdout frames.
2. **`git merge-tree --write-tree -z` + `git commit-tree` Speculative Testing:**
   - Exit `0` returns a clean merged `<tree-oid>` that `git commit-tree <tree-oid> -p <A> -p <B>` turns directly into a real testable commit without modifying any branch ref.
   - Exit `1` must verify a 40+ hex `<tree-oid>` prefix to distinguish real conflicts from invalid-ref failures.
   - On our seeded synthetic semantic conflict benchmark (`crates/beehaven-core/tests/semantic_benchmark.rs`), `git merge-tree` reports **clean**, both branches **pass tests alone**, and Beehaven's speculative verifier catches `SemanticOutcome::SemanticConflict` with **0% false positives** on clean disjoint branches.
3. **Security & Failure-Path Hardening (v0.2.0):**
   - Per-task 256-bit OS CSPRNG tokens (`getrandom`), 4 KiB / 2 s capped hook listener, env-var token transport (no CLI/JSON plaintext tokens).
   - Git subcommand allowlist + per-subcommand flag blocklist (`rebase --exec`/`-x`, `diff --output`/`--ext-diff`, `checkout -f`/`-m`, removed general `config`, enforced `validate_ref_name`).
   - RAII `QueueRunningGuard`, pre-rebase `refs/beehaven/backup/...` refs, base-branch-moved retry loop, non-UTF-8 byte-stream test runner with full process-tree kill on timeout, and `PRAGMA user_version` SQLite migrations.
