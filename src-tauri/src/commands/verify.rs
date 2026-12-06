use std::path::{Path, PathBuf};
use std::sync::Arc;

use beehaven_core::git::conflict::{
    forecast_pair, suggest_merge_order, CandidateBranchMetric, MergeTreeOutcome,
};
use beehaven_core::git::diff::diff_summary;
use beehaven_core::git::safety::run_git;
use beehaven_core::models::{
    ConflictAwarePlan, ConflictCell, ConflictMatrixReport, ConflictStatus, PlannedTaskInput,
    ResolveProposal, TamperReport, Task, TaskState, VerifyReport,
};
use beehaven_core::planner::plan_conflict_aware_waves;
use beehaven_core::resolver::{resolve_conflict_proposal, ResolveOptions};
use beehaven_core::tamper::check_branch_tampering;
use beehaven_core::time_util::now_rfc3339;
use beehaven_core::verify::{verify_branches, VerifyOptions};
use tauri::{AppHandle, Emitter, State};

use crate::state::{map_err, AppCore, CmdResult};

#[tauri::command]
pub async fn conflicts_compute(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
) -> CmdResult<ConflictMatrixReport> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    let all_tasks = state.store.list_tasks(&repo_id).map_err(map_err)?;

    let active: Vec<Task> = all_tasks
        .into_iter()
        .filter(|t| !matches!(t.state, TaskState::Merged | TaskState::Discarded))
        .filter(|t| Path::new(&t.worktree_path).exists())
        .collect();

    let repo_path = PathBuf::from(&repo.path);
    let mut sha_by_task = std::collections::HashMap::<String, String>::new();
    let mut metrics = Vec::<CandidateBranchMetric>::new();

    for (idx, t) in active.iter().enumerate() {
        let rev = run_git(&repo_path, &["rev-parse", &t.branch]).map_err(map_err)?;
        if !rev.status.success() {
            continue;
        }
        let sha = String::from_utf8_lossy(&rev.stdout).trim().to_string();
        sha_by_task.insert(t.id.clone(), sha);

        let lines = diff_summary(&t.id, Path::new(&t.worktree_path), &repo.base_branch)
            .map(|d| d.total_additions + d.total_deletions)
            .unwrap_or(0);
        metrics.push(CandidateBranchMetric {
            task_id: t.id.clone(),
            index_label: format!("{:04}", idx + 1),
            title: t.title.clone(),
            changed_lines: lines,
        });
    }

    let mut pairs_to_compute = Vec::new();
    let mut cells = Vec::<ConflictCell>::new();

    for i in 0..active.len() {
        for j in (i + 1)..active.len() {
            let ta = &active[i];
            let tb = &active[j];
            let (Some(sha_a), Some(sha_b)) = (sha_by_task.get(&ta.id), sha_by_task.get(&tb.id))
            else {
                continue;
            };

            if let Ok(Some(cached)) = state.store.get_cached_conflict(&repo.id, sha_a, sha_b) {
                cells.push(ConflictCell {
                    task_a_id: ta.id.clone(),
                    task_b_id: tb.id.clone(),
                    sha_a: sha_a.clone(),
                    sha_b: sha_b.clone(),
                    status: cached.status,
                    files: cached.files,
                    error_message: cached.error_message,
                    computed_at: cached.computed_at,
                });
            } else {
                pairs_to_compute.push((
                    ta.id.clone(),
                    tb.id.clone(),
                    ta.branch.clone(),
                    tb.branch.clone(),
                    sha_a.clone(),
                    sha_b.clone(),
                ));
            }
        }
    }

    let sem = Arc::new(tokio::sync::Semaphore::new(4));
    let mut handles = Vec::new();
    for (id_a, id_b, br_a, br_b, sha_a, sha_b) in pairs_to_compute {
        let sem_cl = sem.clone();
        let rp = repo_path.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem_cl.acquire().await.ok();
            let outcome = tokio::task::spawn_blocking(move || forecast_pair(&rp, &br_a, &br_b))
                .await
                .unwrap_or(MergeTreeOutcome::Error {
                    message: "merge-tree worker panicked".to_string(),
                });
            let now = now_rfc3339();
            match outcome {
                MergeTreeOutcome::Clean { .. } => ConflictCell {
                    task_a_id: id_a,
                    task_b_id: id_b,
                    sha_a,
                    sha_b,
                    status: ConflictStatus::Clean,
                    files: Vec::new(),
                    error_message: None,
                    computed_at: now,
                },
                MergeTreeOutcome::Conflicted { files } => ConflictCell {
                    task_a_id: id_a,
                    task_b_id: id_b,
                    sha_a,
                    sha_b,
                    status: ConflictStatus::Conflicted,
                    files,
                    error_message: None,
                    computed_at: now,
                },
                MergeTreeOutcome::Error { message } => ConflictCell {
                    task_a_id: id_a,
                    task_b_id: id_b,
                    sha_a,
                    sha_b,
                    status: ConflictStatus::Error,
                    files: Vec::new(),
                    error_message: Some(message),
                    computed_at: now,
                },
            }
        }));
    }

    for h in handles {
        if let Ok(cell) = h.await {
            let _ = state.store.save_cached_conflict(&repo.id, &cell);
            cells.push(cell);
        }
    }

    let suggestion = suggest_merge_order(&metrics, &cells);
    let report = ConflictMatrixReport {
        repo_id,
        cells,
        suggestion,
    };
    let _ = app.emit("conflicts:updated", report.clone());
    Ok(report)
}

/// Runs Speculative Semantic Merge Testing + Test-Tampering Guard + Queue Preflight
/// across all active branches of a repository (Pivot Section 7.2.1).
#[tauri::command]
pub async fn verify_speculative(
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    gate_on_overlap: Option<bool>,
) -> CmdResult<VerifyReport> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    let tasks = state.store.list_tasks(&repo_id).map_err(map_err)?;
    let branches: Vec<String> = tasks
        .into_iter()
        .filter(|t| !matches!(t.state, TaskState::Merged | TaskState::Discarded))
        .map(|t| t.branch)
        .collect();

    let opts = VerifyOptions {
        base_branch: repo.base_branch.clone(),
        test_command: repo.test_command.clone(),
        setup_command: if repo.setup_command.trim().is_empty() {
            None
        } else {
            Some(repo.setup_command.clone())
        },
        timeout_secs: repo.test_timeout_secs,
        gate_on_overlap: gate_on_overlap.unwrap_or(false),
        run_preflight: true,
        logs_dir: state.logs_dir.clone(),
    };

    let report = verify_branches(Path::new(&repo.path), &branches, &opts, Some(&state.store))
        .await
        .map_err(map_err)?;
    let _ = beehaven_core::learning::learn_from_verify_report(
        &state.store,
        Path::new(&repo.path),
        &report,
    );
    Ok(report)
}

#[tauri::command]
pub fn tamper_check(
    state: State<'_, Arc<AppCore>>,
    task_id: String,
    allowed_prefixes: Option<Vec<String>>,
) -> CmdResult<TamperReport> {
    let task = state.store.get_task(&task_id).map_err(map_err)?;
    let repo = state.store.get_repo(&task.repo_id).map_err(map_err)?;
    check_branch_tampering(
        Path::new(&repo.path),
        &repo.base_branch,
        &task.branch,
        &allowed_prefixes.unwrap_or_default(),
    )
    .map_err(map_err)
}

#[tauri::command]
pub async fn resolve_conflict(
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    branch_a: String,
    branch_b: String,
    agent_command: Option<String>,
) -> CmdResult<ResolveProposal> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    let opts = ResolveOptions {
        base_branch: repo.base_branch.clone(),
        test_command: repo.test_command.clone(),
        setup_command: if repo.setup_command.trim().is_empty() {
            None
        } else {
            Some(repo.setup_command.clone())
        },
        agent_command,
        max_diff_lines: 500,
        timeout_secs: repo.test_timeout_secs,
        logs_dir: state.logs_dir.clone(),
    };
    resolve_conflict_proposal(Path::new(&repo.path), &branch_a, &branch_b, &opts)
        .await
        .map_err(map_err)
}

#[tauri::command]
pub fn plan_waves(tasks: Vec<PlannedTaskInput>) -> CmdResult<ConflictAwarePlan> {
    Ok(plan_conflict_aware_waves(&tasks))
}
