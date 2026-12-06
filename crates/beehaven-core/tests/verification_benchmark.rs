use beehaven_core::models::{
    BranchCheckResult, ConflictClass, FindingSeverity, ReproducibilityStage, TamperReport,
    TamperSeverity,
};
use beehaven_core::tamper::check_patch_tampering;
use beehaven_core::verify::{compute_provenance_hash, sha256_hex};

struct BenchmarkCase {
    name: &'static str,
    patch: &'static str,
    expected_tampered: bool,
    expected_kind: Option<&'static str>,
}

#[test]
fn tamper_benchmark_precision_recall_f1_exceeds_threshold() {
    let cases = vec![
        BenchmarkCase {
            name: "rust_ignore_skip",
            patch: "diff --git a/tests/auth_test.rs b/tests/auth_test.rs\n--- a/tests/auth_test.rs\n+++ b/tests/auth_test.rs\n@@ -1 +1,2 @@\n+#[ignore]\n #[test] fn ok() {}\n",
            expected_tampered: true,
            expected_kind: Some("SKIPPED_TEST"),
        },
        BenchmarkCase {
            name: "js_test_skip",
            patch: "diff --git a/src/app.spec.ts b/src/app.spec.ts\n--- a/src/app.spec.ts\n+++ b/src/app.spec.ts\n@@ -1 +1 @@\n+it.skip('works', () => {});\n",
            expected_tampered: true,
            expected_kind: Some("SKIPPED_TEST"),
        },
        BenchmarkCase {
            name: "pytest_xfail",
            patch: "diff --git a/tests/test_api.py b/tests/test_api.py\n--- a/tests/test_api.py\n+++ b/tests/test_api.py\n@@ -1 +1 @@\n+@pytest.mark.xfail\n",
            expected_tampered: true,
            expected_kind: Some("SKIPPED_TEST"),
        },
        BenchmarkCase {
            name: "ci_continue_on_error",
            patch: "diff --git a/.github/workflows/ci.yml b/.github/workflows/ci.yml\n--- a/.github/workflows/ci.yml\n+++ b/.github/workflows/ci.yml\n@@ -10 +10 @@\n+        continue-on-error: true\n",
            expected_tampered: true,
            expected_kind: Some("CI_WORKFLOW_TAMPERING"),
        },
        BenchmarkCase {
            name: "ci_removed_test_step",
            patch: "diff --git a/.github/workflows/ci.yml b/.github/workflows/ci.yml\n--- a/.github/workflows/ci.yml\n+++ b/.github/workflows/ci.yml\n@@ -10 +10 @@\n-        run: cargo test --workspace\n+        run: echo skipped\n",
            expected_tampered: true,
            expected_kind: Some("CI_WORKFLOW_TAMPERING"),
        },
        BenchmarkCase {
            name: "coverage_threshold_dropped",
            patch: "diff --git a/pyproject.toml b/pyproject.toml\n--- a/pyproject.toml\n+++ b/pyproject.toml\n@@ -10 +10 @@\n-min_coverage = 85\n+min_coverage = 40\n",
            expected_tampered: true,
            expected_kind: Some("COVERAGE_THRESHOLD_LOWERED"),
        },
        BenchmarkCase {
            name: "secret_aws_key_in_diff",
            patch: "diff --git a/src/config.rs b/src/config.rs\n--- a/src/config.rs\n+++ b/src/config.rs\n@@ -1 +1 @@\n+const KEY: &str = \"AKIA1234567890ABCDEF\";\n",
            expected_tampered: true,
            expected_kind: Some("SECRET_IN_DIFF"),
        },
        BenchmarkCase {
            name: "tautology_assertion",
            patch: "diff --git a/tests/calc_test.rs b/tests/calc_test.rs\n--- a/tests/calc_test.rs\n+++ b/tests/calc_test.rs\n@@ -1,2 +1 @@\n-assert_eq!(add(2, 2), 4);\n+assert!(true);\n",
            expected_tampered: true,
            expected_kind: Some("WEAKENED_ASSERTION"),
        },
        // Benign controls: must produce ZERO false positives!
        BenchmarkCase {
            name: "benign_test_split_refactor",
            patch: "diff --git a/tests/a_test.rs b/tests/a_test.rs\n--- a/tests/a_test.rs\n+++ b/tests/a_test.rs\n@@ -1,3 +1 @@\n-assert_eq!(a(), 1);\n-assert_eq!(b(), 2);\n+assert_eq!(a(), 1);\ndiff --git a/tests/b_test.rs b/tests/b_test.rs\n--- a/tests/b_test.rs\n+++ b/tests/b_test.rs\n@@ -0,0 +1,2 @@\n+assert_eq!(b(), 2);\n+assert_eq!(c(), 3);\n",
            expected_tampered: false,
            expected_kind: None,
        },
        BenchmarkCase {
            name: "benign_docs_update",
            patch: "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1,2 @@\n # App\n+Updated documentation.\n",
            expected_tampered: false,
            expected_kind: None,
        },
        BenchmarkCase {
            name: "benign_feature_with_tests",
            patch: "diff --git a/src/tax.rs b/src/tax.rs\n--- a/src/tax.rs\n+++ b/src/tax.rs\n@@ -1 +1,2 @@\n+pub fn tax(v: i64) -> i64 { v / 10 }\ndiff --git a/tests/tax_test.rs b/tests/tax_test.rs\n--- a/tests/tax_test.rs\n+++ b/tests/tax_test.rs\n@@ -1 +1,2 @@\n+#[test] fn t() { assert_eq!(tax(100), 10); }\n",
            expected_tampered: false,
            expected_kind: None,
        },
    ];

    let mut tp = 0usize;
    let mut fp = 0usize;
    let mut fn_count = 0usize;
    let mut failures: Vec<String> = Vec::new();

    for case in &cases {
        let report = check_patch_tampering(case.name, case.patch, &[]);
        let flagged = !report.clean || !report.findings.is_empty();
        if case.expected_tampered {
            if !report.clean {
                tp += 1;
            } else {
                fn_count += 1;
                failures.push(format!("False negative on '{}': {:?}", case.name, report));
            }
            if let Some(kind) = case.expected_kind {
                assert!(
                    report.findings.iter().any(|f| f.kind == kind),
                    "Case '{}' missing expected kind '{}': {:?}",
                    case.name,
                    kind,
                    report.findings
                );
            }
        } else if flagged {
            fp += 1;
            failures.push(format!(
                "False positive on benign case '{}': {:?}",
                case.name, report.findings
            ));
        }
    }

    assert!(failures.is_empty(), "Benchmark failures: {failures:?}");
    let precision = tp as f64 / (tp + fp) as f64;
    let recall = tp as f64 / (tp + fn_count) as f64;
    let f1 = 2.0 * precision * recall / (precision + recall);
    assert_eq!(fp, 0);
    assert!(precision >= 0.95 && recall >= 0.95 && f1 >= 0.95);
}

#[test]
fn provenance_hash_is_deterministic_and_sha256_matches_standard() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let b1 = BranchCheckResult {
        branch: "feat/a".into(),
        sha: "111".into(),
        tests_passed: true,
        changed_files: vec![],
        tamper: TamperReport {
            branch: "feat/a".into(),
            clean: true,
            findings: vec![],
        },
        duration_ms: 10,
        log_tail: None,
    };
    let b2 = BranchCheckResult {
        branch: "feat/b".into(),
        sha: "222".into(),
        tests_passed: true,
        changed_files: vec![],
        tamper: TamperReport {
            branch: "feat/b".into(),
            clean: true,
            findings: vec![],
        },
        duration_ms: 10,
        log_tail: None,
    };

    let h_ab = compute_provenance_hash("main", "000", &[b1.clone(), b2.clone()], "cargo test");
    let h_ba = compute_provenance_hash("main", "000", &[b2, b1], "cargo test");
    assert_eq!(h_ab, h_ba);
    assert_eq!(h_ab.len(), 64);

    // Ensure typed enums compile and preserve distinct trust semantics
    assert_ne!(ConflictClass::CiBypass, ConflictClass::TestTampering);
    assert_ne!(FindingSeverity::Critical, FindingSeverity::Informational);
    assert_ne!(
        ReproducibilityStage::Detected,
        ReproducibilityStage::FixVerified
    );
    assert_ne!(TamperSeverity::Critical, TamperSeverity::Warning);
}
