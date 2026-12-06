use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::error::{AppError, AppResult};
use crate::git::conflict::{forecast_pair, MergeTreeOutcome};
use crate::git::diff::changed_files_between;
use crate::git::safety::{
    normalize_existing_path, run_git, validate_child_path, validate_ref_name,
};
use crate::git::worktree::{
    apply_worktree_include, default_worktree_root, remove_scratch_worktree,
};
use crate::models::{
    BranchCheckResult, ConflictClass, FindingSeverity, PairVerification, PreflightResult,
    ReproducibilityStage, SemanticOutcome, TamperSeverity, VerificationFinding, VerifyReport,
};
use crate::runner::{run_test_command, RunOptions};
use crate::store::Store;
use crate::tamper::check_branch_tampering;
use crate::time_util::now_rfc3339;

#[derive(Debug, Clone)]
pub struct VerifyOptions {
    pub base_branch: String,
    pub test_command: String,
    pub setup_command: Option<String>,
    pub timeout_secs: u64,
    /// When true, only runs speculative merge tests when two branches share overlapping files
    /// or directories (cost control from Section 7.1 & 10). Set false to test every clean pair!
    pub gate_on_overlap: bool,
    pub run_preflight: bool,
    pub logs_dir: PathBuf,
}

fn rev_sha(repo_path: &Path, git_ref: &str) -> AppResult<String> {
    validate_ref_name(repo_path, git_ref)?;
    let out = run_git(repo_path, &["rev-parse", git_ref])?;
    if !out.status.success() {
        return Err(AppError::with_details(
            "REV_PARSE_FAILED",
            format!("Couldn't resolve branch or ref '{git_ref}'."),
            String::from_utf8_lossy(&out.stderr).to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn create_speculative_commit(
    repo_path: &Path,
    tree_oid: &str,
    parent_a: &str,
    parent_b: &str,
) -> AppResult<String> {
    let out = run_git(
        repo_path,
        &[
            "commit-tree",
            tree_oid,
            "-p",
            parent_a,
            "-p",
            parent_b,
            "-m",
            "beehaven speculative semantic merge",
        ],
    )?;
    if !out.status.success() {
        return Err(AppError::with_details(
            "COMMIT_TREE_FAILED",
            "Couldn't build speculative merge commit with git commit-tree.",
            String::from_utf8_lossy(&out.stderr).to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn run_cached_test_at_commit(
    repo_path: &Path,
    scratch_root: &Path,
    commit_sha: &str,
    label: &str,
    opts: &VerifyOptions,
    store: Option<&Store>,
) -> AppResult<(bool, i64, String)> {
    if let Some(st) = store {
        if let Ok(Some(cached)) = st.get_cached_verification_test(commit_sha, &opts.test_command) {
            return Ok((cached.passed, cached.duration_ms, cached.log_tail));
        }
    }

    std::fs::create_dir_all(scratch_root)?;
    let canon_scratch_root = normalize_existing_path(scratch_root)?;
    let folder_name = format!(
        ".verify-{}-{}",
        &commit_sha[..commit_sha.len().min(8)],
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    );
    let scratch_wt = validate_child_path(&canon_scratch_root, Path::new(&folder_name))?;
    let wt_str = scratch_wt.to_string_lossy().to_string();

    let add_out = run_git(
        repo_path,
        &["worktree", "add", "--detach", &wt_str, commit_sha],
    )?;
    if !add_out.status.success() {
        return Err(AppError::with_details(
            "VERIFY_WORKTREE_FAILED",
            format!("Couldn't create scratch verification worktree for '{label}'."),
            String::from_utf8_lossy(&add_out.stderr).to_string(),
        ));
    }

    let _ = apply_worktree_include(repo_path, &scratch_wt);

    let run_opts = RunOptions {
        setup_command: opts.setup_command.clone(),
        shared_cargo_target_dir: Some(canon_scratch_root.join(".cargo-target-cache")),
        port_offset: Some(200),
    };

    let run_res = run_test_command(
        label,
        &scratch_wt,
        &opts.test_command,
        &opts.logs_dir,
        Duration::from_secs(opts.timeout_secs.max(10)),
        &run_opts,
        |_| {},
    )
    .await;

    let _ = remove_scratch_worktree(repo_path, &scratch_wt);

    let run = run_res?;
    let tail = last_n_lines(&run.output_preview, 40);

    if let Some(st) = store {
        let _ = st.save_cached_verification_test(
            commit_sha,
            &opts.test_command,
            run.passed,
            run.duration_ms,
            &tail,
        );
    }

    Ok((run.passed, run.duration_ms, tail))
}

fn last_n_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// Computes direct file overlap AND shared-directory overlap between two changed file sets.
fn compute_overlap(files_a: &[String], files_b: &[String]) -> (Vec<String>, bool) {
    let set_a: HashSet<&str> = files_a.iter().map(|s| s.as_str()).collect();
    let direct: Vec<String> = files_b
        .iter()
        .filter(|f| set_a.contains(f.as_str()))
        .cloned()
        .collect();
    if !direct.is_empty() {
        return (direct, true);
    }
    let dirs_a: HashSet<String> = files_a
        .iter()
        .filter_map(|f| {
            Path::new(f)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
        })
        .collect();
    let shared_dir = files_b.iter().any(|f| {
        Path::new(f)
            .parent()
            .map(|p| dirs_a.contains(&p.to_string_lossy().to_string()))
            .unwrap_or(false)
    });
    (Vec::new(), shared_dir)
}

/// Runs **Speculative Semantic Merge Testing** across `branches` (Pivot Section 7.2.1 & Week 2):
/// 1. Tests `base_branch` and each branch individually (cached by commit SHA) + runs Tamper Guard.
/// 2. Computes pairwise `git merge-tree --write-tree -z`.
/// 3. For clean pairs (gated on footprint overlap when configured), builds a real merge commit
///    via `git commit-tree`, runs tests in a scratch worktree, and distinguishes:
///    `CleanVerified` vs `SemanticConflict` ("Passes Alone, Fails Together!") vs `PreExistingFailure`.
/// 4. Optionally preflights the entire suggested merge order in one combined speculative tree!
pub async fn verify_branches(
    repo_path: &Path,
    branches: &[String],
    opts: &VerifyOptions,
    store: Option<&Store>,
) -> AppResult<VerifyReport> {
    let canon_repo = normalize_existing_path(repo_path)?;
    let scratch_root = default_worktree_root(&canon_repo)?;
    let base_sha = rev_sha(&canon_repo, &opts.base_branch)?;

    let (base_tests_passed, _base_ms, _base_log) =
        run_cached_test_at_commit(&canon_repo, &scratch_root, &base_sha, "base", opts, store)
            .await?;

    let mut branch_results: Vec<BranchCheckResult> = Vec::new();
    let mut branch_map: HashMap<String, BranchCheckResult> = HashMap::new();

    for br in branches {
        let sha = rev_sha(&canon_repo, br)?;
        let changed_files = changed_files_between(&canon_repo, &opts.base_branch, br)?;
        let tamper = check_branch_tampering(&canon_repo, &opts.base_branch, br, &[])?;
        let (passed, duration_ms, log_tail) =
            run_cached_test_at_commit(&canon_repo, &scratch_root, &sha, br, opts, store).await?;

        let res = BranchCheckResult {
            branch: br.clone(),
            sha,
            tests_passed: passed,
            changed_files,
            tamper,
            duration_ms,
            log_tail: if passed { None } else { Some(log_tail) },
        };
        branch_map.insert(br.clone(), res.clone());
        branch_results.push(res);
    }

    let mut pairs: Vec<PairVerification> = Vec::new();
    let mut conflict_counts: HashMap<String, usize> =
        branches.iter().map(|b| (b.clone(), 0)).collect();

    for i in 0..branches.len() {
        for j in (i + 1)..branches.len() {
            let a = &branches[i];
            let b = &branches[j];
            let info_a = &branch_map[a];
            let info_b = &branch_map[b];
            let timer = Instant::now();

            match forecast_pair(&canon_repo, a, b) {
                MergeTreeOutcome::Error { message } => {
                    *conflict_counts.entry(a.clone()).or_default() += 1;
                    *conflict_counts.entry(b.clone()).or_default() += 1;
                    pairs.push(PairVerification {
                        branch_a: a.clone(),
                        branch_b: b.clone(),
                        sha_a: info_a.sha.clone(),
                        sha_b: info_b.sha.clone(),
                        outcome: SemanticOutcome::Error,
                        overlapping_files: vec![],
                        conflicting_files: vec![],
                        merge_tree_oid: None,
                        summary: message,
                        log_tail: None,
                        duration_ms: timer.elapsed().as_millis() as i64,
                    });
                }
                MergeTreeOutcome::Conflicted { files } => {
                    *conflict_counts.entry(a.clone()).or_default() += 1;
                    *conflict_counts.entry(b.clone()).or_default() += 1;
                    pairs.push(PairVerification {
                        branch_a: a.clone(),
                        branch_b: b.clone(),
                        sha_a: info_a.sha.clone(),
                        sha_b: info_b.sha.clone(),
                        outcome: SemanticOutcome::TextualConflict,
                        overlapping_files: files.clone(),
                        conflicting_files: files.clone(),
                        merge_tree_oid: None,
                        summary: format!(
                            "Textual merge conflict in {} file(s): {}",
                            files.len(),
                            files.join(", ")
                        ),
                        log_tail: None,
                        duration_ms: timer.elapsed().as_millis() as i64,
                    });
                }
                MergeTreeOutcome::Clean { tree_oid } => {
                    let (direct_overlap, has_footprint_overlap) =
                        compute_overlap(&info_a.changed_files, &info_b.changed_files);

                    if opts.gate_on_overlap && !has_footprint_overlap {
                        pairs.push(PairVerification {
                            branch_a: a.clone(),
                            branch_b: b.clone(),
                            sha_a: info_a.sha.clone(),
                            sha_b: info_b.sha.clone(),
                            outcome: SemanticOutcome::CleanSkippedNoOverlap,
                            overlapping_files: vec![],
                            conflicting_files: vec![],
                            merge_tree_oid: Some(tree_oid),
                            summary: "Clean textual merge; skipped speculative test (disjoint directories)."
                                .to_string(),
                            log_tail: None,
                            duration_ms: timer.elapsed().as_millis() as i64,
                        });
                        continue;
                    }

                    let merge_commit = create_speculative_commit(
                        &canon_repo,
                        &tree_oid,
                        &info_a.sha,
                        &info_b.sha,
                    )?;
                    let (merge_passed, _ms, log_tail) = run_cached_test_at_commit(
                        &canon_repo,
                        &scratch_root,
                        &merge_commit,
                        "speculative-pair",
                        opts,
                        store,
                    )
                    .await?;

                    let (outcome, summary) = if merge_passed {
                        (
                            SemanticOutcome::CleanVerified,
                            "Clean textual merge AND verification tests passed together."
                                .to_string(),
                        )
                    } else if !base_tests_passed && !info_a.tests_passed && !info_b.tests_passed {
                        (
                            SemanticOutcome::PreExistingFailure,
                            "Tests failed on the merged commit, but base and both branches already failed (pre-existing)."
                                .to_string(),
                        )
                    } else if !info_a.tests_passed && !info_b.tests_passed {
                        (
                            SemanticOutcome::BranchFailure,
                            "Both branches already fail tests individually.".to_string(),
                        )
                    } else if (info_a.tests_passed && info_b.tests_passed)
                        || (!base_tests_passed && (info_a.tests_passed || info_b.tests_passed))
                    {
                        *conflict_counts.entry(a.clone()).or_default() += 1;
                        *conflict_counts.entry(b.clone()).or_default() += 1;
                        (
                            SemanticOutcome::SemanticConflict,
                            "SEMANTIC CONFLICT: Git merged cleanly, tests passed alone, but FAILED when combined!"
                                .to_string(),
                        )
                    } else {
                        (
                            SemanticOutcome::BranchFailure,
                            "One of the branches already fails tests on its own.".to_string(),
                        )
                    };

                    pairs.push(PairVerification {
                        branch_a: a.clone(),
                        branch_b: b.clone(),
                        sha_a: info_a.sha.clone(),
                        sha_b: info_b.sha.clone(),
                        outcome,
                        overlapping_files: direct_overlap,
                        conflicting_files: vec![],
                        merge_tree_oid: Some(tree_oid),
                        summary,
                        log_tail: if merge_passed { None } else { Some(log_tail) },
                        duration_ms: timer.elapsed().as_millis() as i64,
                    });
                }
            }
        }
    }

    // Suggest merge order: fewest textual + semantic conflicts first, then fewer changed files
    let mut suggested_order = branches.to_vec();
    suggested_order.sort_by(|a, b| {
        let ca = conflict_counts.get(a).copied().unwrap_or(0);
        let cb = conflict_counts.get(b).copied().unwrap_or(0);
        let fa = branch_map
            .get(a)
            .map(|r| r.changed_files.len())
            .unwrap_or(0);
        let fb = branch_map
            .get(b)
            .map(|r| r.changed_files.len())
            .unwrap_or(0);
        ca.cmp(&cb).then_with(|| fa.cmp(&fb)).then_with(|| a.cmp(b))
    });

    // Optional full-queue preflight in suggested order (Section 8 Week 2 step 5)
    let preflight = if opts.run_preflight && suggested_order.len() >= 2 {
        Some(
            run_queue_preflight(
                &canon_repo,
                &scratch_root,
                &base_sha,
                &suggested_order,
                &branch_map,
                opts,
                store,
            )
            .await?,
        )
    } else {
        None
    };

    let provenance_hash = compute_provenance_hash(
        &opts.base_branch,
        &base_sha,
        &branch_results,
        &opts.test_command,
    );
    let findings = build_verification_findings(
        &branch_results,
        &pairs,
        &opts.test_command,
        &provenance_hash,
    );

    Ok(VerifyReport {
        repo_path: canon_repo.to_string_lossy().to_string(),
        base_branch: opts.base_branch.clone(),
        base_sha,
        base_tests_passed,
        branches: branch_results,
        pairs,
        preflight,
        suggested_order,
        computed_at: now_rfc3339(),
        findings,
        provenance_hash,
    })
}

async fn run_queue_preflight(
    repo_path: &Path,
    scratch_root: &Path,
    base_sha: &str,
    ordered_branches: &[String],
    branch_map: &HashMap<String, BranchCheckResult>,
    opts: &VerifyOptions,
    store: Option<&Store>,
) -> AppResult<PreflightResult> {
    let mut current_tip = base_sha.to_string();

    for br in ordered_branches {
        let br_sha = &branch_map[br].sha;
        match forecast_pair(repo_path, &current_tip, br_sha) {
            MergeTreeOutcome::Clean { tree_oid } => {
                current_tip =
                    create_speculative_commit(repo_path, &tree_oid, &current_tip, br_sha)?;
            }
            MergeTreeOutcome::Conflicted { files } => {
                return Ok(PreflightResult {
                    ordered_branches: ordered_branches.to_vec(),
                    passed: false,
                    failed_at_branch: Some(br.clone()),
                    summary: format!(
                        "Queue preflight stopped at '{br}' due to textual conflict in: {}",
                        files.join(", ")
                    ),
                    log_tail: None,
                });
            }
            MergeTreeOutcome::Error { message } => {
                return Ok(PreflightResult {
                    ordered_branches: ordered_branches.to_vec(),
                    passed: false,
                    failed_at_branch: Some(br.clone()),
                    summary: format!("Queue preflight error at '{br}': {message}"),
                    log_tail: None,
                });
            }
        }
    }

    let (passed, _ms, log_tail) = run_cached_test_at_commit(
        repo_path,
        scratch_root,
        &current_tip,
        "queue-preflight",
        opts,
        store,
    )
    .await?;

    Ok(PreflightResult {
        ordered_branches: ordered_branches.to_vec(),
        passed,
        failed_at_branch: if passed {
            None
        } else {
            ordered_branches.last().cloned()
        },
        summary: if passed {
            format!(
                "✔ Full-queue preflight PASSED for all {} branches combined.",
                ordered_branches.len()
            )
        } else {
            "✗ Full-queue preflight FAILED when all branches were combined together.".to_string()
        },
        log_tail: if passed { None } else { Some(log_tail) },
    })
}

/// Pure-Rust FIPS 180-4 SHA-256 digest for deterministic verification provenance hashes.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        hex.push_str(&format!("{word:08x}"));
    }
    hex
}

pub fn compute_provenance_hash(
    base_branch: &str,
    base_sha: &str,
    branches: &[BranchCheckResult],
    test_command: &str,
) -> String {
    let mut entries: Vec<String> = branches
        .iter()
        .map(|b| format!("{}:{}", b.branch, b.sha))
        .collect();
    entries.sort();
    let canonical = format!(
        "base={base_branch}@{base_sha}\ncmd={test_command}\nbranches={}",
        entries.join(",")
    );
    sha256_hex(canonical.as_bytes())
}

fn build_verification_findings(
    branches: &[BranchCheckResult],
    pairs: &[PairVerification],
    test_command: &str,
    provenance_hash: &str,
) -> Vec<VerificationFinding> {
    let mut out = Vec::new();
    let mut seq = 0usize;

    for b in branches {
        for tf in &b.tamper.findings {
            seq += 1;
            let (conflict_class, requires_intent_review) = match tf.kind.as_str() {
                "CI_WORKFLOW_TAMPERING" => (ConflictClass::CiBypass, false),
                "COVERAGE_THRESHOLD_LOWERED" => (ConflictClass::CoverageRemoval, false),
                "SECRET_IN_DIFF" => (ConflictClass::SecretLeak, false),
                "TEST_CONFIG_WEAKENED" => (ConflictClass::ConfigDisagreement, true),
                "ASSERTIONS_REDUCED" | "OUT_OF_SCOPE_EDIT" => (ConflictClass::TestTampering, true),
                _ => (ConflictClass::TestTampering, false),
            };
            let severity = match tf.severity {
                TamperSeverity::Critical => FindingSeverity::Critical,
                TamperSeverity::High => FindingSeverity::High,
                TamperSeverity::Warning => FindingSeverity::Medium,
            };
            out.push(VerificationFinding {
                id: format!("F-{seq:03}"),
                conflict_class,
                severity,
                confidence: if requires_intent_review { 0.78 } else { 0.96 },
                reproducibility_stage: ReproducibilityStage::Detected,
                evidence: tf.detail.clone(),
                affected_files: vec![tf.file.clone()],
                affected_branches: vec![b.branch.clone()],
                minimal_reproducer: Some(format!("beehaven-cli guard . {}", b.branch)),
                suggested_fix: Some("Restore original test/CI invariants before merging.".into()),
                provenance_hash: provenance_hash.to_string(),
                suppression_scope: None,
                requires_intent_review,
            });
        }

        if !b.tests_passed {
            seq += 1;
            out.push(VerificationFinding {
                id: format!("F-{seq:03}"),
                conflict_class: ConflictClass::BehavioralConflict,
                severity: FindingSeverity::High,
                confidence: 0.99,
                reproducibility_stage: ReproducibilityStage::Reproduced,
                evidence: format!("Branch '{}' failed isolated test run.", b.branch),
                affected_files: b.changed_files.clone(),
                affected_branches: vec![b.branch.clone()],
                minimal_reproducer: Some(test_command.to_string()),
                suggested_fix: Some(
                    "Fix failing tests on the isolated branch before queuing.".into(),
                ),
                provenance_hash: provenance_hash.to_string(),
                suppression_scope: None,
                requires_intent_review: false,
            });
        }
    }

    for p in pairs {
        match p.outcome {
            SemanticOutcome::SemanticConflict => {
                seq += 1;
                out.push(VerificationFinding {
                    id: format!("F-{seq:03}"),
                    conflict_class: ConflictClass::BehavioralConflict,
                    severity: FindingSeverity::High,
                    confidence: 0.99,
                    reproducibility_stage: ReproducibilityStage::Reproduced,
                    evidence: p.summary.clone(),
                    affected_files: p.overlapping_files.clone(),
                    affected_branches: vec![p.branch_a.clone(), p.branch_b.clone()],
                    minimal_reproducer: Some(format!(
                        "beehaven-cli verify . {} {} --test-cmd \"{}\"",
                        p.branch_a, p.branch_b, test_command
                    )),
                    suggested_fix: Some(
                        "Serialize tasks touching shared contracts or align API signatures.".into(),
                    ),
                    provenance_hash: provenance_hash.to_string(),
                    suppression_scope: None,
                    requires_intent_review: false,
                });
            }
            SemanticOutcome::TextualConflict => {
                seq += 1;
                out.push(VerificationFinding {
                    id: format!("F-{seq:03}"),
                    conflict_class: ConflictClass::ApiContractMismatch,
                    severity: FindingSeverity::Medium,
                    confidence: 1.0,
                    reproducibility_stage: ReproducibilityStage::Reproduced,
                    evidence: p.summary.clone(),
                    affected_files: p.conflicting_files.clone(),
                    affected_branches: vec![p.branch_a.clone(), p.branch_b.clone()],
                    minimal_reproducer: Some(format!(
                        "git merge-tree --write-tree {} {}",
                        p.branch_a, p.branch_b
                    )),
                    suggested_fix: Some(
                        "Rebase or resolve conflicting hunks with `beehaven-cli resolve`.".into(),
                    ),
                    provenance_hash: provenance_hash.to_string(),
                    suppression_scope: None,
                    requires_intent_review: false,
                });
            }
            SemanticOutcome::Error => {
                seq += 1;
                out.push(VerificationFinding {
                    id: format!("F-{seq:03}"),
                    conflict_class: ConflictClass::Other,
                    severity: FindingSeverity::High,
                    confidence: 0.9,
                    reproducibility_stage: ReproducibilityStage::Unresolved,
                    evidence: p.summary.clone(),
                    affected_files: vec![],
                    affected_branches: vec![p.branch_a.clone(), p.branch_b.clone()],
                    minimal_reproducer: None,
                    suggested_fix: None,
                    provenance_hash: provenance_hash.to_string(),
                    suppression_scope: None,
                    requires_intent_review: false,
                });
            }
            _ => {}
        }
    }

    out
}

/// Renders a PR-comment-ready Markdown summary of a `VerifyReport` (Section 7.3 & 8).
pub fn render_verify_markdown(report: &VerifyReport) -> String {
    let mut md = String::new();
    md.push_str("## Beehaven Verified Integration Report\n\n");
    md.push_str(&format!(
        "- **Base:** `{}` (`{}`) — Tests: {}\n",
        report.base_branch,
        &report.base_sha[..report.base_sha.len().min(8)],
        if report.base_tests_passed {
            "✔ Passed"
        } else {
            "✗ Pre-existing failure"
        }
    ));
    if !report.provenance_hash.is_empty() {
        md.push_str(&format!(
            "- **Provenance hash:** `{}`\n",
            &report.provenance_hash[..report.provenance_hash.len().min(16)]
        ));
    }
    md.push_str(&format!(
        "- **Suggested merge order:** {}\n\n",
        report
            .suggested_order
            .iter()
            .map(|b| format!("`{b}`"))
            .collect::<Vec<_>>()
            .join(" → ")
    ));

    md.push_str("### Branch Checks & Test-Tampering Guard\n\n");
    md.push_str("| Branch | Tests | Tamper Guard | Changed Files |\n| --- | --- | --- | --- |\n");
    for b in &report.branches {
        let t_lbl = if b.tests_passed {
            "✔ Pass"
        } else {
            "✗ Fail"
        };
        let g_lbl = if b.tamper.clean {
            "✓ Clean".to_string()
        } else {
            format!("▲ {} alert(s)", b.tamper.findings.len())
        };
        md.push_str(&format!(
            "| `{}` | {} | {} | {} |\n",
            b.branch,
            t_lbl,
            g_lbl,
            b.changed_files.len()
        ));
    }

    md.push_str("\n### Pairwise Speculative Merge Matrix\n\n");
    md.push_str("| Branch A | Branch B | Outcome | Details |\n| --- | --- | --- | --- |\n");
    for p in &report.pairs {
        let badge = match p.outcome {
            SemanticOutcome::CleanVerified => "✔ Clean & Verified",
            SemanticOutcome::CleanSkippedNoOverlap => "✓ Clean (disjoint)",
            SemanticOutcome::TextualConflict => "✗ Textual Conflict",
            SemanticOutcome::SemanticConflict => {
                "▲ Semantic Conflict (Passes Alone, Fails Together)"
            }
            SemanticOutcome::PreExistingFailure => "○ Pre-existing Base Failure",
            SemanticOutcome::BranchFailure => "✗ Branch Fails Alone",
            SemanticOutcome::Error => "✗ Error",
        };
        md.push_str(&format!(
            "| `{}` | `{}` | {} | {} |\n",
            p.branch_a, p.branch_b, badge, p.summary
        ));
    }

    if !report.findings.is_empty() {
        md.push_str("\n### Typed Verification Findings\n\n");
        md.push_str("| ID | Class | Severity | Stage | Branches | Evidence |\n| --- | --- | --- | --- | --- | --- |\n");
        for f in &report.findings {
            md.push_str(&format!(
                "| `{}` | {:?} | {:?} | {:?} | {} | {} |\n",
                f.id,
                f.conflict_class,
                f.severity,
                f.reproducibility_stage,
                f.affected_branches
                    .iter()
                    .map(|b| format!("`{b}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
                f.evidence
            ));
        }
    }

    if let Some(pf) = &report.preflight {
        md.push_str(&format!("\n### Full-Queue Preflight\n\n{}\n", pf.summary));
    }

    md
}
