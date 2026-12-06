## Summary
Describe what changed and why.

## Verification Checklist
- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test -p beehaven-core -p beehaven-cli`
- [ ] No tests skipped, weakened, or removed without provenance justification
