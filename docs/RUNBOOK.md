# Beehaven Operations Runbook

## Diagnostics & Health Checks

- Verify local Guacamole daemon: `beehaven-cli guac-check --host 127.0.0.1 --port 4822`
- Verify repo verification pipeline: `beehaven-cli verify . <branchA> <branchB> --test-cmd "<cmd>" --format markdown`
- Guard a branch before merge: `beehaven-cli guard . <branch> --base main`

## Stuck Worktree / Rebase Recovery

1. Pre-rebase backup refs live under `refs/beehaven/backup/<task>/<timestamp>`.
2. List active worktrees: `git worktree list`.
3. Clean orphaned scratch worktrees safely: `git worktree prune`.

## Incident Response

- If `SECRET_IN_DIFF` triggers, do **not** merge; rotate the exposed credential immediately and rewrite branch history before re-running `beehaven-cli guard`.
- If `CI_WORKFLOW_TAMPERING` triggers, require manual maintainer review on `.github/workflows/*`.
