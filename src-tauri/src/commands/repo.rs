use std::path::Path;
use std::sync::Arc;

use beehaven_core::agents::detect_all_agents_with_dir;
use beehaven_core::error::AppError;
use beehaven_core::git::safety::{normalize_existing_path, run_git_safe_push};
use beehaven_core::git::worktree::{default_worktree_root, inspect_repo, list_worktrees};
use beehaven_core::models::{AgentInfo, Repo, RepoCheckResult, WorktreeInfo};
use beehaven_core::time_util::now_rfc3339;
use tauri::State;

use crate::state::{map_err, AppCore, CmdResult};

#[tauri::command]
pub fn repo_check(state: State<'_, Arc<AppCore>>, path: String) -> CmdResult<RepoCheckResult> {
    let agents = detect_all_agents_with_dir(Some(&state.data_dir));
    inspect_repo(Path::new(&path), agents).map_err(map_err)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub fn repo_open(
    state: State<'_, Arc<AppCore>>,
    path: String,
    base_branch: Option<String>,
    test_command: Option<String>,
    setup_command: Option<String>,
    test_timeout_secs: Option<u64>,
) -> CmdResult<Repo> {
    let agents = detect_all_agents_with_dir(Some(&state.data_dir));
    let check = inspect_repo(Path::new(&path), agents).map_err(map_err)?;
    if !check.git_version_ok {
        return Err(AppError::user(
            "GIT_TOO_OLD",
            format!(
                "Beehaven requires Git 2.38 or newer for conflict forecasting (found '{}').",
                check.git_version
            ),
        )
        .to_payload());
    }
    if !check.is_git_repo {
        return Err(AppError::user(
            "NOT_A_GIT_REPO",
            "The selected folder is not a Git repository. Run `git init` and make an initial commit first.",
        )
        .to_payload());
    }

    let canon = normalize_existing_path(Path::new(&check.path)).map_err(map_err)?;
    let wt_root = default_worktree_root(&canon).map_err(map_err)?;
    let name = canon
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repository")
        .to_string();

    let repo = Repo {
        id: uuid::Uuid::new_v4().to_string(),
        name,
        path: canon.to_string_lossy().to_string(),
        base_branch: base_branch
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(check.detected_base_branch),
        test_command: test_command
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(check.suggested_test_command),
        setup_command: setup_command.unwrap_or(check.suggested_setup_command),
        test_timeout_secs: test_timeout_secs.unwrap_or(300).max(10),
        worktree_root: wt_root.to_string_lossy().to_string(),
        created_at: now_rfc3339(),
    };
    state.store.upsert_repo(&repo).map_err(map_err)
}

#[tauri::command]
pub fn repo_list(state: State<'_, Arc<AppCore>>) -> CmdResult<Vec<Repo>> {
    state.store.list_repos().map_err(map_err)
}

#[tauri::command]
pub async fn repo_create_demo(state: State<'_, Arc<AppCore>>) -> CmdResult<Repo> {
    beehaven_core::demo::create_demo_sandbox(&state.data_dir, &state.logs_dir, &state.store)
        .await
        .map_err(map_err)
}

#[tauri::command]
pub fn worktree_list(
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
) -> CmdResult<Vec<WorktreeInfo>> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    list_worktrees(Path::new(&repo.path)).map_err(map_err)
}

#[tauri::command]
pub fn agents_list(state: State<'_, Arc<AppCore>>) -> CmdResult<Vec<AgentInfo>> {
    Ok(detect_all_agents_with_dir(Some(&state.data_dir)))
}

/// Explicit opt-in non-force branch push (Audit Section 5.2).
#[tauri::command]
pub fn branch_safe_push(
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    remote: String,
    branch: String,
) -> CmdResult<String> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    run_git_safe_push(Path::new(&repo.path), &remote, &branch).map_err(map_err)
}
