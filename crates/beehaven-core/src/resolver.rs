use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::error::AppResult;
use crate::git::conflict::{forecast_pair, MergeTreeOutcome};
use crate::git::safety::{normalize_existing_path, run_git, scrubbed_env, validate_child_path};
use crate::git::worktree::{
    apply_worktree_include, default_worktree_root, remove_scratch_worktree,
};
use crate::models::{ResolveProposal, ResolveStatus};
use crate::runner::{run_test_command, RunOptions};
use crate::session::kill_process_tree;
use crate::tamper::check_patch_tampering;

#[derive(Debug, Clone)]
pub struct ResolveOptions {
    pub base_branch: String,
    pub test_command: String,
    pub setup_command: Option<String>,
    /// Headless agent command template executed inside the conflicted scratch worktree.
    /// e.g. `claude -p` or `custom:node my-resolver.mjs`. If None, abstains with conflict bundle.
    pub agent_command: Option<String>,
    pub max_diff_lines: usize,
    pub timeout_secs: u64,
    pub logs_dir: PathBuf,
}

/// **Abstaining LLM Conflict Resolver** (Section 7.2.2 & Week 3):
/// 1. Materializes the conflicted merge inside an isolated scratch worktree.
/// 2. Writes rich context (`CONFLICT_CONTEXT.md` with base versions, both diffs, and callers).
/// 3. Invokes the user's configured headless agent command inside the scratch worktree.
/// 4. Accepts ONLY if:
///    - Zero conflict markers remain (`<<<<<<<`, `=======`, `>>>>>>>`)
///    - Diff stays bounded (`<= max_diff_lines`)
///    - Test-Tampering Guard is clean
///    - Repository `test_command` passes
///
///    Otherwise **abstains cleanly** without mutating any user branch!
pub async fn resolve_conflict_proposal(
    repo_path: &Path,
    branch_a: &str,
    branch_b: &str,
    opts: &ResolveOptions,
) -> AppResult<ResolveProposal> {
    let canon_repo = normalize_existing_path(repo_path)?;
    let conflicting_files = match forecast_pair(&canon_repo, branch_a, branch_b) {
        MergeTreeOutcome::Clean { .. } => {
            return Ok(ResolveProposal {
                branch_a: branch_a.to_string(),
                branch_b: branch_b.to_string(),
                status: ResolveStatus::AlreadyClean,
                reason: "Branches merge cleanly with no textual conflict.".to_string(),
                conflicting_files: vec![],
                proposal_patch: None,
                tests_passed: true,
                tamper_clean: true,
                diff_lines_changed: 0,
            });
        }
        MergeTreeOutcome::Error { message } => {
            return Ok(ResolveProposal {
                branch_a: branch_a.to_string(),
                branch_b: branch_b.to_string(),
                status: ResolveStatus::Abstained,
                reason: format!("Abstained: merge simulation error: {message}"),
                conflicting_files: vec![],
                proposal_patch: None,
                tests_passed: false,
                tamper_clean: false,
                diff_lines_changed: 0,
            });
        }
        MergeTreeOutcome::Conflicted { files } => files,
    };

    let Some(agent_cmd) = opts
        .agent_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(ResolveProposal {
            branch_a: branch_a.to_string(),
            branch_b: branch_b.to_string(),
            status: ResolveStatus::Abstained,
            reason: "Abstained: no headless resolver agent command configured (--agent-cmd)."
                .to_string(),
            conflicting_files,
            proposal_patch: None,
            tests_passed: false,
            tamper_clean: true,
            diff_lines_changed: 0,
        });
    };

    let scratch_root = default_worktree_root(&canon_repo)?;
    std::fs::create_dir_all(&scratch_root)?;
    let canon_scratch_root = normalize_existing_path(&scratch_root)?;
    let folder_name = format!(
        ".resolve-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let scratch_wt = validate_child_path(&canon_scratch_root, Path::new(&folder_name))?;
    let wt_str = scratch_wt.to_string_lossy().to_string();

    let add_out = run_git(
        &canon_repo,
        &["worktree", "add", "--detach", &wt_str, branch_a],
    )?;
    if !add_out.status.success() {
        return Ok(ResolveProposal {
            branch_a: branch_a.to_string(),
            branch_b: branch_b.to_string(),
            status: ResolveStatus::Abstained,
            reason: "Abstained: could not create scratch worktree for resolution.".to_string(),
            conflicting_files,
            proposal_patch: None,
            tests_passed: false,
            tamper_clean: true,
            diff_lines_changed: 0,
        });
    }

    let _ = apply_worktree_include(&canon_repo, &scratch_wt);

    // Materialize conflict state in scratch worktree (expected to exit 1 with conflict markers)
    let _ = run_git(&scratch_wt, &["merge", "--no-commit", "--no-ff", branch_b]);

    // Build rich context file for the resolver agent (base + both diffs + conflicting paths)
    let diff_a = run_git(
        &canon_repo,
        &["diff", &format!("{}...{}", opts.base_branch, branch_a)],
    )
    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
    .unwrap_or_default();
    let diff_b = run_git(
        &canon_repo,
        &["diff", &format!("{}...{}", opts.base_branch, branch_b)],
    )
    .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
    .unwrap_or_default();

    let context_path = scratch_wt.join(".beehaven-conflict-context.md");
    let context_doc = format!(
        "# Beehaven Conflict Resolution Context\n\n\
         Conflicting files: {}\n\n\
         ## Diff from `{}` to `{}`\n```diff\n{}\n```\n\n\
         ## Diff from `{}` to `{}`\n```diff\n{}\n```\n",
        conflicting_files.join(", "),
        opts.base_branch,
        branch_a,
        &diff_a[..diff_a.len().min(12_000)],
        opts.base_branch,
        branch_b,
        &diff_b[..diff_b.len().min(12_000)],
    );
    let _ = std::fs::write(&context_path, context_doc);

    // Run the user's configured headless resolver command inside scratch_wt
    let agent_ok = run_headless_agent(
        &scratch_wt,
        agent_cmd,
        Duration::from_secs(opts.timeout_secs.max(30)),
    )
    .await;

    // Remove temporary context file before diffing
    let _ = std::fs::remove_file(&context_path);

    if !agent_ok {
        let _ = remove_scratch_worktree(&canon_repo, &scratch_wt);
        return Ok(ResolveProposal {
            branch_a: branch_a.to_string(),
            branch_b: branch_b.to_string(),
            status: ResolveStatus::Abstained,
            reason: "Abstained: headless resolver command exited non-zero or timed out."
                .to_string(),
            conflicting_files,
            proposal_patch: None,
            tests_passed: false,
            tamper_clean: true,
            diff_lines_changed: 0,
        });
    }

    // Gate 1: Verify ZERO conflict markers remain in any conflicting file
    for rel in &conflicting_files {
        if let Ok(full) = validate_child_path(&scratch_wt, Path::new(rel)) {
            if let Ok(text) = std::fs::read_to_string(&full) {
                if text.contains("<<<<<<<") || text.contains(">>>>>>>") {
                    let _ = remove_scratch_worktree(&canon_repo, &scratch_wt);
                    return Ok(ResolveProposal {
                        branch_a: branch_a.to_string(),
                        branch_b: branch_b.to_string(),
                        status: ResolveStatus::Abstained,
                        reason: format!(
                            "Abstained: unresolved Git conflict markers remain in '{rel}'."
                        ),
                        conflicting_files,
                        proposal_patch: None,
                        tests_passed: false,
                        tamper_clean: true,
                        diff_lines_changed: 0,
                    });
                }
            }
        }
    }

    // Gate 2: Capture diff and enforce bounded diff size
    let patch_out = run_git(&scratch_wt, &["diff", "HEAD"])?;
    let patch = String::from_utf8_lossy(&patch_out.stdout).to_string();
    let diff_lines_changed = patch
        .lines()
        .filter(|l| {
            (l.starts_with('+') && !l.starts_with("+++"))
                || (l.starts_with('-') && !l.starts_with("---"))
        })
        .count();

    if opts.max_diff_lines > 0 && diff_lines_changed > opts.max_diff_lines {
        let _ = remove_scratch_worktree(&canon_repo, &scratch_wt);
        return Ok(ResolveProposal {
            branch_a: branch_a.to_string(),
            branch_b: branch_b.to_string(),
            status: ResolveStatus::Abstained,
            reason: format!(
                "Abstained: candidate resolution changed {diff_lines_changed} lines (limit: {}).",
                opts.max_diff_lines
            ),
            conflicting_files,
            proposal_patch: None,
            tests_passed: false,
            tamper_clean: true,
            diff_lines_changed,
        });
    }

    // Gate 3: Test-Tampering Guard must be clean!
    let tamper = check_patch_tampering("resolver-candidate", &patch, &[]);
    if !tamper.clean {
        let _ = remove_scratch_worktree(&canon_repo, &scratch_wt);
        return Ok(ResolveProposal {
            branch_a: branch_a.to_string(),
            branch_b: branch_b.to_string(),
            status: ResolveStatus::Abstained,
            reason: format!(
                "Abstained: candidate resolution triggered Test-Tampering Guard ({} alert(s)).",
                tamper.findings.len()
            ),
            conflicting_files,
            proposal_patch: None,
            tests_passed: false,
            tamper_clean: false,
            diff_lines_changed,
        });
    }

    // Gate 4: Verification tests MUST pass in the scratch worktree!
    let run_opts = RunOptions {
        setup_command: opts.setup_command.clone(),
        shared_cargo_target_dir: Some(canon_scratch_root.join(".cargo-target-cache")),
        port_offset: Some(250),
    };
    let test_run = run_test_command(
        "resolve-verify",
        &scratch_wt,
        &opts.test_command,
        &opts.logs_dir,
        Duration::from_secs(opts.timeout_secs.max(10)),
        &run_opts,
        |_| {},
    )
    .await;

    let _ = remove_scratch_worktree(&canon_repo, &scratch_wt);

    let tests_passed = test_run.map(|r| r.passed).unwrap_or(false);
    if !tests_passed {
        return Ok(ResolveProposal {
            branch_a: branch_a.to_string(),
            branch_b: branch_b.to_string(),
            status: ResolveStatus::Abstained,
            reason: "Abstained: candidate resolution failed verification tests.".to_string(),
            conflicting_files,
            proposal_patch: None,
            tests_passed: false,
            tamper_clean: true,
            diff_lines_changed,
        });
    }

    Ok(ResolveProposal {
        branch_a: branch_a.to_string(),
        branch_b: branch_b.to_string(),
        status: ResolveStatus::Proposed,
        reason: "Verified proposal: zero conflict markers, bounded diff, tamper guard clean, and all tests passed."
            .to_string(),
        conflicting_files,
        proposal_patch: Some(patch),
        tests_passed: true,
        tamper_clean: true,
        diff_lines_changed,
    })
}

async fn run_headless_agent(worktree: &Path, command_line: &str, timeout: Duration) -> bool {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-Command", command_line]);
        c.creation_flags(0x0800_0000);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", command_line]);
        c
    };

    cmd.current_dir(worktree)
        .env_clear()
        .envs(scrubbed_env(&[
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
        ]))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    let pid = child.id();

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => status.success(),
        _ => {
            if let Some(p) = pid {
                kill_process_tree(p);
            }
            let _ = child.kill().await;
            false
        }
    }
}
