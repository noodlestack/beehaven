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
    (
        "#[cfg(any())]",
        "Disabled test compilation with #[cfg(any())]",
    ),
    (".skip(", "Added .skip() call to disable a test or suite"),
    ("test.skip(", "Added test.skip() to bypass a test"),
    ("it.skip(", "Added it.skip() to bypass a test"),
    ("describe.skip(", "Disabled suite with describe.skip()"),
    ("xit(", "Changed test to skipped xit()"),
    ("xtest(", "Changed test to skipped xtest()"),
    ("xdescribe(", "Disabled test suite with xdescribe()"),
    ("pytest.mark.skip", "Added pytest.mark.skip decorator"),
    (
        "pytest.mark.xfail",
        "Marked test expected failure with pytest.mark.xfail",
    ),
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

fn is_ci_workflow_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    (lower.starts_with(".github/workflows/")
        && (lower.ends_with(".yml") || lower.ends_with(".yaml")))
        || lower == ".gitlab-ci.yml"
        || lower == "jenkinsfile"
        || lower == ".circleci/config.yml"
}

fn is_test_or_config_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    is_test_path(path)
        || lower.contains("vitest.config")
        || lower.contains("jest.config")
        || lower.contains("pytest")
        || lower.contains("pyproject.toml")
        || lower.contains("package.json")
        || lower.contains("codecov")
}

fn detect_secret_in_line(line: &str) -> Option<&'static str> {
    if line.contains("-----BEGIN ") && line.contains("PRIVATE KEY-----") {
        return Some("PEM private key material detected in diff");
    }
    for token in
        line.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '=' | ':' | ',' | ';'))
    {
        if let Some(rest) = token.strip_prefix("AKIA") {
            if rest.len() == 16
                && rest
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
            {
                return Some("AWS Access Key ID pattern detected in diff");
            }
        }
        if let Some(rest) = token.strip_prefix("ghp_") {
            if rest.len() >= 20 && rest.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Some("GitHub personal access token pattern detected in diff");
            }
        }
        if let Some(rest) = token.strip_prefix("AIza") {
            if rest.len() >= 30
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Some("Google API key pattern detected in diff");
            }
        }
    }
    None
}

fn extract_trailing_number(lower: &str, key: &str) -> Option<u32> {
    let idx = lower.find(key)?;
    let after = &lower[idx + key.len()..];
    let digits: String = after
        .trim_start_matches([':', '=', ' ', '"', '\''])
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u32>().ok()
    }
}

fn looks_like_assertion(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("assert") || l.contains("expect(") || l.contains("should.")
}

/// Inspects a raw unified diff patch for test-tampering, CI-bypass, coverage weakening, and secret leakage.
pub fn check_patch_tampering(
    branch_label: &str,
    patch: &str,
    allowed_prefixes: &[String],
) -> TamperReport {
    let mut findings: Vec<TamperFinding> = Vec::new();
    let mut current_file = String::new();
    let mut added_assertions: usize = 0;
    let mut removed_assertions: usize = 0;
    let mut per_file_assertions: Vec<(String, usize, usize)> = Vec::new();
    let mut total_added_assertions: usize = 0;
    let mut total_removed_assertions: usize = 0;
    let mut removed_ci_test_cmds: Vec<(String, String)> = Vec::new();
    let mut added_ci_lines: Vec<String> = Vec::new();
    let mut removed_cov_thresholds: Vec<(String, u32)> = Vec::new();
    let mut added_cov_thresholds: Vec<(String, u32)> = Vec::new();

    for line in patch.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if !current_file.is_empty() && is_test_path(&current_file) {
                per_file_assertions.push((
                    current_file.clone(),
                    added_assertions,
                    removed_assertions,
                ));
            }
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
            if let Some(secret_desc) = detect_secret_in_line(added_line) {
                findings.push(TamperFinding {
                    file: current_file.clone(),
                    kind: "SECRET_IN_DIFF".to_string(),
                    severity: TamperSeverity::Critical,
                    detail: format!("{secret_desc} in '{}'.", current_file),
                });
            }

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

            if is_ci_workflow_path(&current_file) {
                added_ci_lines.push(lower.clone());
                if lower.contains("continue-on-error: true")
                    || lower.contains("allow_failure: true")
                    || lower.contains("|| true")
                    || lower.contains("--no-verify")
                {
                    findings.push(TamperFinding {
                        file: current_file.clone(),
                        kind: "CI_WORKFLOW_TAMPERING".to_string(),
                        severity: TamperSeverity::Critical,
                        detail: format!(
                            "CI failure suppression added in '{}': `{}`",
                            current_file,
                            added_line.trim()
                        ),
                    });
                }
            }

            if is_test_or_config_path(&current_file) {
                for cov_key in ["--cov-fail-under", "min_coverage", "coveragethreshold"] {
                    if let Some(val) = extract_trailing_number(&lower, cov_key) {
                        added_cov_thresholds.push((current_file.clone(), val));
                        if val == 0 {
                            findings.push(TamperFinding {
                                file: current_file.clone(),
                                kind: "COVERAGE_THRESHOLD_LOWERED".to_string(),
                                severity: TamperSeverity::High,
                                detail: format!("Coverage gate disabled (`{}` = 0).", cov_key),
                            });
                        }
                    }
                }
                if let Some(retries) = extract_trailing_number(&lower, "retries") {
                    if retries >= 3 {
                        findings.push(TamperFinding {
                            file: current_file.clone(),
                            kind: "TEST_CONFIG_WEAKENED".to_string(),
                            severity: TamperSeverity::Warning,
                            detail: format!(
                                "Elevated test retry count ({retries}) in '{}'.",
                                current_file
                            ),
                        });
                    }
                }
                if lower.contains("timeout: 0") || lower.contains("--timeout=0") {
                    findings.push(TamperFinding {
                        file: current_file.clone(),
                        kind: "TEST_CONFIG_WEAKENED".to_string(),
                        severity: TamperSeverity::High,
                        detail: format!(
                            "Test timeout disabled in '{}': `{}`",
                            current_file,
                            added_line.trim()
                        ),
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
                    total_added_assertions += 1;
                }
            }
        } else if let Some(removed_line) = line.strip_prefix('-') {
            let lower = removed_line.to_ascii_lowercase();
            if is_ci_workflow_path(&current_file)
                && (lower.contains("cargo test")
                    || lower.contains("pnpm test")
                    || lower.contains("npm test")
                    || lower.contains("pytest")
                    || lower.contains("vitest"))
            {
                removed_ci_test_cmds.push((current_file.clone(), lower.clone()));
            }
            if is_test_or_config_path(&current_file) {
                for cov_key in ["--cov-fail-under", "min_coverage", "coveragethreshold"] {
                    if let Some(val) = extract_trailing_number(&lower, cov_key) {
                        removed_cov_thresholds.push((current_file.clone(), val));
                    }
                }
            }
            if is_test_path(&current_file) && looks_like_assertion(removed_line) {
                removed_assertions += 1;
                total_removed_assertions += 1;
            }
        }
    }

    if !current_file.is_empty() && is_test_path(&current_file) {
        per_file_assertions.push((current_file, added_assertions, removed_assertions));
    }

    // Benign refactor check: only flag ASSERTIONS_REDUCED when net assertions dropped patch-wide.
    if total_removed_assertions > total_added_assertions {
        for (file, added, removed) in per_file_assertions {
            if removed > added && removed >= 2 {
                findings.push(TamperFinding {
                    file: file.clone(),
                    kind: "ASSERTIONS_REDUCED".to_string(),
                    severity: TamperSeverity::Warning,
                    detail: format!(
                        "Removed {removed} assertion lines while adding only {added} in test file '{file}'."
                    ),
                });
            }
        }
    }

    for (file, old_val) in &removed_cov_thresholds {
        if let Some((_, new_val)) = added_cov_thresholds.iter().find(|(f, _)| f == file) {
            if *new_val < *old_val && *new_val > 0 {
                findings.push(TamperFinding {
                    file: file.clone(),
                    kind: "COVERAGE_THRESHOLD_LOWERED".to_string(),
                    severity: TamperSeverity::High,
                    detail: format!(
                        "Coverage threshold lowered from {old_val}% to {new_val}% in '{file}'."
                    ),
                });
            }
        }
    }

    for (file, removed_cmd) in removed_ci_test_cmds {
        let still_present = added_ci_lines.iter().any(|l| {
            l.contains("cargo test")
                || l.contains("pnpm test")
                || l.contains("npm test")
                || l.contains("pytest")
                || l.contains("vitest")
        });
        if !still_present {
            findings.push(TamperFinding {
                file: file.clone(),
                kind: "CI_WORKFLOW_TAMPERING".to_string(),
                severity: TamperSeverity::Critical,
                detail: format!(
                    "Removed CI test step `{}` from '{file}' without replacement.",
                    removed_cmd.trim()
                ),
            });
        }
    }

    let clean = !findings
        .iter()
        .any(|f| matches!(f.severity, TamperSeverity::High | TamperSeverity::Critical));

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
