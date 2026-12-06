use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use beehaven_core::git::diff::{diff_summary, file_diff};
use beehaven_core::models::{DiffSummary, FileDiff, TestRun, TestsProgressPayload};
use beehaven_core::runner::{run_test_command, RunOptions};
use tauri::{AppHandle, Emitter, State};

use crate::state::{map_err, AppCore, CmdResult};

#[tauri::command]
pub fn diff_summary_get(state: State<'_, Arc<AppCore>>, task_id: String) -> CmdResult<DiffSummary> {
    let task = state.store.get_task(&task_id).map_err(map_err)?;
    let repo = state.store.get_repo(&task.repo_id).map_err(map_err)?;
    diff_summary(&task.id, Path::new(&task.worktree_path), &repo.base_branch).map_err(map_err)
}

#[tauri::command]
pub fn diff_file_get(
    state: State<'_, Arc<AppCore>>,
    task_id: String,
    file_path: String,
) -> CmdResult<FileDiff> {
    let task = state.store.get_task(&task_id).map_err(map_err)?;
    let repo = state.store.get_repo(&task.repo_id).map_err(map_err)?;
    file_diff(
        Path::new(&task.worktree_path),
        &repo.base_branch,
        &file_path,
    )
    .map_err(map_err)
}

#[tauri::command]
pub async fn tests_run(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    task_id: String,
) -> CmdResult<TestRun> {
    let task = state.store.get_task(&task_id).map_err(map_err)?;
    let repo = state.store.get_repo(&task.repo_id).map_err(map_err)?;
    let app_stream = app.clone();
    let tid_stream = task.id.clone();

    let run_opts = RunOptions {
        setup_command: if repo.setup_command.trim().is_empty() {
            None
        } else {
            Some(repo.setup_command.clone())
        },
        shared_cargo_target_dir: Some(
            PathBuf::from(&repo.worktree_root).join(".cargo-target-cache"),
        ),
        port_offset: None,
    };

    let run = run_test_command(
        &task.id,
        Path::new(&task.worktree_path),
        &repo.test_command,
        &state.logs_dir,
        Duration::from_secs(repo.test_timeout_secs.max(10)),
        &run_opts,
        move |chunk| {
            let _ = app_stream.emit(
                "tests:progress",
                TestsProgressPayload {
                    task_id: tid_stream.clone(),
                    chunk,
                },
            );
        },
    )
    .await
    .map_err(map_err)?;

    state.store.insert_test_run(&run).map_err(map_err)?;
    let _ = app.emit("tests:done", run.clone());
    Ok(run)
}

#[tauri::command]
pub fn tests_list(state: State<'_, Arc<AppCore>>, task_id: String) -> CmdResult<Vec<TestRun>> {
    state.store.list_test_runs(&task_id).map_err(map_err)
}
