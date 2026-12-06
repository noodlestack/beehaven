<p align="center">
  <img src="design/app-icon.svg" width="108" height="108" alt="Beehaven Honeycomb Logo" />
</p>

<h1 align="center">Beehaven</h1>

<p align="center">
  <strong>The Verification Layer for Parallel AI-Written Code.</strong><br/>
  <em>Catches changes that pass alone but fail together — via CLI, MCP server, and a native desktop cockpit.</em>
</p>

<p align="center">
  <a href="https://github.com/noodlestack/beehaven/releases/latest"><img src="https://img.shields.io/badge/Download-v0.2.0_CLI_%2B_Windows_Installer-FBBF24?style=for-the-badge&logo=windows&logoColor=black" alt="Download Beehaven v0.2.0" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-4ADE80?style=for-the-badge" alt="MIT License" /></a>
  <img src="https://img.shields.io/badge/Rust_Core-CLI_%2B_MCP_%2B_Tauri_2-38BDF8?style=for-the-badge&logo=rust" alt="Rust + MCP + Tauri 2" />
</p>

---

![Beehaven Cockpit Screenshot](docs/assets/beehaven-cockpit.png)

## The Problem Nobody Talks About: “Passes Alone, Fails Together”

Running multiple AI coding agents in parallel worktrees is easy now—**Conductor**, **Emdash**, **Claude Code `--worktree`**, and others all let you spin up parallel sessions.

**The hard part starts when five agents finish at once:**
1. **Silent Semantic Collisions:** Agent A refactors a function signature and updates its tests (✔ passes alone). Agent B adds a new caller using the old signature in a different file (✔ passes alone). `git merge` succeeds with **zero textual conflicts** — and **`main` breaks immediately**.
2. **Sneaky Test Tampering:** An agent under pressure adds `#[ignore]`, `.skip()`, or `assert!(true)` so its tests turn green.
3. **Blind Merge Chaos:** Rebasing five branches by hand and re-running tests after every merge eats the entire time savings of running agents in parallel.

**Beehaven solves the integration problem.** Use it as a **standalone CLI**, plug it into **Claude Code / Cursor / Antigravity / Codex as an MCP server**, or run the **native Tauri 2 desktop cockpit** on top.

---

## Five Core Capabilities (In Plain English)

| Capability | What Beehaven Does | Why It Matters |
| :--- | :--- | :--- |
| **1. Speculative Semantic Merge Testing (`verify`)** | Uses `git merge-tree --write-tree -z` + `git commit-tree` to build real speculative merge commits in clean scratch worktrees, runs tests at base, each branch, and each combined pair (cached by commit SHA), and preflights the full merge order. | Catches **“Passes Alone, Fails Together”** bugs *before* anything touches `main`, while subtracting pre-existing base failures. |
| **2. Test-Tampering & Scope Guard (`guard`)** | Audits every branch diff for deleted test files, added `#[ignore]` / `.skip()` / `xit()` / `@pytest.mark.skip`, tautological assertions (`assert!(true)`), dropped assertion counts, and out-of-scope file edits. | Stops AI agents from gaming your test suite to fake a green build. |
| **3. Abstaining Conflict Resolver (`resolve`)** | Materializes conflicts in an isolated scratch worktree with base + both diffs as context, invokes your own headless agent CLI, and **abstains cleanly** unless zero conflict markers remain, diff size is bounded, Tamper Guard is clean, and all tests pass. | Never forces a broken resolution — every accepted output is a verified, reviewable `.patch` proposal. |
| **4. Conflict-Aware Task Planner (`plan`)** | Analyzes predicted file footprints across upcoming tasks and schedules colliding tasks into conflict-free parallel waves before agents start writing code. | Prevents avoidable merge collisions before burning tokens. |
| **5. Test-Gated Merge Queue & Cockpit** | Rebases approved branches one by one (saving `refs/beehaven/backup/...` first), auto-retries if `main` advances mid-test, runs tests in a clean worktree with `.worktreeinclude` + shared `CARGO_TARGET_DIR`, and fast-forwards only when green. | Works standalone in the native desktop app (~4 MB installer) or alongside any existing agent workflow. |

---

## Quickstart: CLI, MCP Server, or Desktop App

### 1. Plug Beehaven into Any Agent via MCP (`beehaven-cli mcp`)

Add Beehaven to **Claude Code**, **Cursor**, **Antigravity**, or **Codex** so your agents can verify branches, guard against test tampering, and plan conflict-free waves directly:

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

Exposes 5 MCP tools: `beehaven_forecast`, `beehaven_verify`, `beehaven_guard`, `beehaven_resolve`, and `beehaven_plan`.

### 2. Run From Your Terminal or CI (`beehaven-cli`)

```bash
# Forecast pairwise textual conflicts across active branches (JSON)
beehaven-cli forecast . feat/auth feat/checkout feat/docs

# Run Speculative Semantic Merge Testing + Tamper Guard + Full-Queue Preflight (PR-ready Markdown!)
beehaven-cli verify . feat/auth feat/checkout feat/docs \
  --base main \
  --test-cmd "pnpm test" \
  --setup-cmd "pnpm install --frozen-lockfile" \
  --format markdown

# Check a branch for skipped/weakened/deleted tests
beehaven-cli guard . feat/auth --base main --allow src/auth/

# Attempt a verified, abstaining conflict resolution proposal using your own CLI
beehaven-cli resolve . feat/auth feat/checkout --test-cmd "pnpm test" --agent-cmd "claude -p 'Resolve conflicts using .beehaven-conflict-context.md'"
```

### 3. Install the Native Desktop Cockpit (Windows x64)

1. Download **`Beehaven_0.2.0_x64-setup.exe`** (or `.msi` / `beehaven-cli.exe`) from **[Beehaven Releases](https://github.com/noodlestack/beehaven/releases/latest)**.
2. Make sure **Git 2.38+** is installed (`git --version`).
3. Open **Beehaven** and click **`✓ Create Practice Sandbox`** to spin up a real 4-branch local Git repo in 1 click, or **`Open repo…`** to connect your own project.

---

## Hardened Security & Reliability Guarantees

- **Strict Git Subcommand & Flag Guard:** Blocks `git clean`, `git reset --hard`, `git push --force`, `git config`, `git rebase --exec`/`-x`, `git diff --output`/`--ext-diff`, `git checkout -f`/`-m`, and leading-dash ref injection (`validate_ref_name`).
- **Pre-Rebase Backup Refs + `.patch` Snapshots:** Saves `refs/beehaven/backup/<task>/<timestamp>` before every rebase and full tracked+untracked `.patch` backups before any discard.
- **Per-Task 256-Bit CSPRNG Hook Tokens:** Each agent gets its own OS-random token passed via environment variable (never plaintext CLI args), behind a 4 KiB / 2 s capped local listener.
- **Scrubbed Test Environments & Full Process-Tree Kill:** Sensitive host secrets are scrubbed before test runs, non-UTF-8 byte streams never stall the runner, and timeouts kill the entire grandchild process tree.
- **Zero Accounts, Zero Telemetry:** 100% local. All LLM calls use your own local agent CLI or API key.

---

## Build & Test From Source

```bash
git clone https://github.com/noodlestack/beehaven.git
cd beehaven

pnpm install
pnpm contrast && pnpm lint && pnpm typecheck && pnpm test

# Run all 40+ workspace unit, integration, security, and seeded semantic-conflict benchmark tests
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Build standalone CLI + MCP server
cargo build --release -p beehaven-cli

# Build native desktop installers
pnpm tauri build
```

## License

MIT © [noodlestack](https://github.com/noodlestack)
