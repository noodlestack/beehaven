# Contributing to Beehaven

Thank you for helping improve Beehaven!

## Development Setup

Prerequisites: Rust 1.90+, Node.js 22+, pnpm 10+, Git 2.38+.

```bash
pnpm install
pnpm contrast && pnpm lint && pnpm typecheck && pnpm test
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p beehaven-core -p beehaven-cli
```

## Pull Request Expectations

1. Keep git operations strictly inside `crates/beehaven-core/src/git/safety.rs`.
2. Add regression tests for every new tamper pattern, conflict class, or UI contract.
3. Never disable or weaken existing tests (`check_patch_tampering` enforces this in CI).
4. Use Conventional Commits (`feat:`, `fix:`, `docs:`, `test:`, `chore:`).
