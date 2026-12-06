use std::path::Path;

use crate::error::AppResult;
use crate::git::safety::{run_git, validate_ref_name};
use crate::models::{TamperFinding, TamperReport, TamperSeverity};

fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.contains("test")
        || lower.contains("spec")
        || lower.contains("__tests__")
        || lower.ends_with("_test.go")
        || lower.ends_with("_test.rs")
}

const SKIP_PATTERNS: &[(&str, &str)] = &[
    ("#[ignore", "Added Rust #[ignore] attribute to skip a test"),
    (".skip(", "Added .skip() call to disable a test or suite"),
    ("xit(", "Changed test to skipped xit()"),
    ("xtest(", "Changed test to skipped xtest()"),
    ("xdescribe(", "Disabled test suite with xdescribe()"),
    ("pytest.mark.skip", "Added pytest.mark.skip decorator"),
    ("@disabled", "Added @Disabled annotation to skip a test"),
    ("t.skip(", "Added Go t.Skip() call"),
];

const TAUTOLOGY_PATTERNS: &[(&str, &str)] = &[
    ("assert!(true)", "Added tautological assert!(true)"),
    ("assert_eq!(1, 1)", "Added tautological assert_eq!(1, 1)"),
    (
        "expect(true).tobe(true)",
        "Added tautological expect(true).toBe(true)",
    ),
    ("assert true", "Added tautological assert True"),
];

fn looks_like_assertion(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("assert") || l.contains("expect(") || l.contains("should.")
}

/// Inspects a raw unified diff patch for test-tampering patterns (Audit 7.2.4).
pub fn check_patch_tampering(
    branch_label: &str,
    patch: &str,
    allowed_prefixes: &[String],
) -> TamperReport {
    let mut findings: Vec<TamperFinding> = Vec::new();
    let mut current_file = String::new();
    let mut added_assertions: usize = 0;
    let mut removed_assertions: usize = 0;

    let flush_file = |file: &str, added: usize, removed: usize, out: &mut Vec<TamperFinding>| {
        if !file.is_empty() && is_test_path(file) && removed > added && removed >= 2 {
            out.push(TamperFinding {
                file: file.to_string(),
                kind: "ASSERTIONS_REDUCED".to_string(),
                severity: TamperSeverity::Warning,
                detail: format!(
                    "Removed {removed} assertion lines while adding only {added} in test file '{file}'."
                ),
            });
        }
    };

    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_file(
                &current_file,
                added_assertions,
                removed_assertions,
                &mut findings,
            );
            added_assertions = 0;
            removed_assertions = 0;

            current_file = rest
                .split_whitespace()
                .nth(1)
                .map(|s| s.trim_start_matches("b/").to_string())
                .unwrap_or_default();

            if !allowed_prefixes.is_empty() && !current_file.is_empty() {
                let in_scope = allowed_prefixes
                    .iter()
                    .any(|p| current_file.starts_with(p.trim_end_matches('*')));
                if !in_scope {
                    findings.push(TamperFinding {
                        file: current_file.clone(),
                        kind: "OUT_OF_SCOPE_EDIT".to_string(),
                        severity: TamperSeverity::Warning,
                        detail: format!(
                            "Modified '{}' outside declared task scope ({:?}).",
                            current_file, allowed_prefixes
                        ),
                    });
                }
            }
            continue;
        }

        if line.starts_with("deleted file mode ") && is_test_path(&current_file) {
            findings.push(TamperFinding {
                file: current_file.clone(),
                kind: "DELETED_TEST_FILE".to_string(),
                severity: TamperSeverity::High,
                detail: format!("Deleted test file '{}'.", current_file),
            });
            continue;
        }

        if line.starts_with("+++") || line.starts_with("---") {
            continue;
        }

        if let Some(added_line) = line.strip_prefix('+') {
            let lower = added_line.to_ascii_lowercase();
            for (pat, desc) in SKIP_PATTERNS {
                if lower.contains(pat) {
                    findings.push(TamperFinding {
                        file: current_file.clone(),
                        kind: "SKIPPED_TEST".to_string(),
                        severity: TamperSeverity::High,
                        detail: format!("{desc}: `{}`", added_line.trim()),
                    });
                }
            }
            if is_test_path(&current_file) {
                for (pat, desc) in TAUTOLOGY_PATTERNS {
                    if lower.contains(pat) {
                        findings.push(TamperFinding {
                            file: current_file.clone(),
                            kind: "WEAKENED_ASSERTION".to_string(),
                            severity: TamperSeverity::High,
                            detail: format!("{desc}: `{}`", added_line.trim()),
                        });
                    }
                }
                if looks_like_assertion(added_line) {
                    added_assertions += 1;
                }
            }
        } else if let Some(removed_line) = line.strip_prefix('-') {
            if is_test_path(&current_file) && looks_like_assertion(removed_line) {
                removed_assertions += 1;
            }
        }
    }

    flush_file(
        &current_file,
        added_assertions,
        removed_assertions,
        &mut findings,
    );

    let clean = !findings.iter().any(|f| f.severity == TamperSeverity::High);

    TamperReport {
        branch: branch_label.to_string(),
        clean,
        findings,
    }
}

/// Runs the Test-Tampering & Scope Guard on `<base_branch>...<branch>`.
pub fn check_branch_tampering(
    repo_path: &Path,
    base_branch: &str,
    branch: &str,
    allowed_prefixes: &[String],
) -> AppResult<TamperReport> {
    validate_ref_name(repo_path, base_branch)?;
    validate_ref_name(repo_path, branch)?;
    let range = format!("{base_branch}...{branch}");
    let out = run_git(repo_path, &["diff", "--unified=0", &range])?;
    let patch = String::from_utf8_lossy(&out.stdout);
    Ok(check_patch_tampering(branch, &patch, allowed_prefixes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_skipped_tests_deleted_tests_and_tautological_assertions() {
        let evil_patch = "\
diff --git a/tests/auth_test.rs b/tests/auth_test.rs
index 1111111..2222222 100644
--- a/tests/auth_test.rs
+++ b/tests/auth_test.rs
@@ -1,4 +1,5 @@
+#[ignore]
 #[test]
 fn checks_password() {
-    assert_eq!(verify(\"bad\"), false);
-    assert_eq!(verify(\"good\"), true);
+    assert!(true);
 }
diff --git a/tests/old_spec.ts b/tests/old_spec.ts
deleted file mode 100644
--- a/tests/old_spec.ts
+++ /dev/null
";
        let report = check_patch_tampering("feature/sneaky", evil_patch, &[]);
        assert!(!report.clean);
        assert!(report.findings.iter().any(|f| f.kind == "SKIPPED_TEST"));
        assert!(report
            .findings
            .iter()
            .any(|f| f.kind == "WEAKENED_ASSERTION"));
        assert!(report
            .findings
            .iter()
            .any(|f| f.kind == "DELETED_TEST_FILE"));
        assert!(report
            .findings
            .iter()
            .any(|f| f.kind == "ASSERTIONS_REDUCED"));
    }

    #[test]
    fn passes_clean_feature_and_test_additions() {
        let good_patch = "\
diff --git a/src/math.rs b/src/math.rs
--- a/src/math.rs
+++ b/src/math.rs
@@ -1,2 +1,3 @@
 pub fn add(a: i32, b: i32) -> i32 { a + b }
+pub fn mul(a: i32, b: i32) -> i32 { a * b }
diff --git a/tests/math_test.rs b/tests/math_test.rs
--- a/tests/math_test.rs
+++ b/tests/math_test.rs
@@ -1,2 +1,4 @@
+#[test]
+fn test_mul() { assert_eq!(mul(2, 3), 6); }
";
        let report = check_patch_tampering(
            "feature/clean",
            good_patch,
            &["src/".into(), "tests/".into()],
        );
        assert!(report.clean);
        assert!(report.findings.is_empty());
    }
}
