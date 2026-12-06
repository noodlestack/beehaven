# Changelog

All notable changes to Beehaven are documented in this file.

## [0.3.1] - 2026-12-06

### Added
- Typed `VerificationFinding` model (`ConflictClass`, `FindingSeverity`, `ReproducibilityStage`, `provenance_hash`) in `beehaven-core`.
- Pure-Rust SHA-256 `provenance_hash` generation for `VerifyReport` and PR Markdown output.
- Expanded `tamper.rs` checks: `CI_WORKFLOW_TAMPERING`, `COVERAGE_THRESHOLD_LOWERED`, `TEST_CONFIG_WEAKENED`, `SECRET_IN_DIFF`, and benign cross-file test-refactor heuristic.
- Benchmark integrity suite (`crates/beehaven-core/tests/verification_benchmark.rs`) validating Precision, Recall, and F1 >= 0.95 with zero benign false positives.
- Baseline security, threat model, operations runbook, and issue/PR templates.

## [0.3.0] - 2026-12-06

### Added
- Speculative semantic merge verification, Hermes-style FTS5 trajectory memory, and native Apache Guacamole sandbox tunnel.
