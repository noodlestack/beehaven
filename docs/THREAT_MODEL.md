# Beehaven Threat Model

## Trust Boundaries

1. **Untrusted Repository Content**: Branch names, commit messages, diffs, CI files, and agent prompts in target repositories are untrusted inputs.
2. **Git Execution Boundary**: All git invocations pass through `crates/beehaven-core/src/git/safety.rs` (command allowlist, leading-dash ref rejection, path canonicalization).
3. **Localhost Control Plane**: Guacamole WebSocket tunnels and agent hook endpoints bind to `127.0.0.1` only and authenticate with 256-bit OS CSPRNG tokens.
4. **Verification vs. Tampering**: Agent branches cannot self-approve; CI workflow modifications (`continue-on-error: true`, removed test steps) and test deletions are flagged as `Critical`/`High`.

## Mitigations

| Threat | Mitigation |
| :--- | :--- |
| Git flag injection via branch name | `validate_ref_name` blocks `-` prefixes and control chars |
| Agent disables tests or CI checks | `check_patch_tampering` flags skipped tests, tautologies, CI bypasses |
| Secret committed in AI patch | `SECRET_IN_DIFF` scans diff additions for keys/PEMs |
| Cross-task hook token spoofing | Constant-time 256-bit per-task token check |
