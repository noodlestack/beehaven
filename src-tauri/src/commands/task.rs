use std::path::Path;
use std::sync::Arc;

use beehaven_core::error::AppError;
use beehaven_core::git::safety::run_git;
use beehaven_core::git::worktree::{create_worktree, remove_worktree, save_backup_patch};
use beehaven_core::models::{Task, TaskState, TaskStatePayload};
use beehaven_core::time_util::now_rfc3339;
use tauri::{AppHandle, Emitter, State};

use crate::state::{map_err, AppCore, CmdResult};

#[tauri::command]
pub fn task_list(state: State<'_, Arc<AppCore>>, repo_id: String) -> CmdResult<Vec<Task>> {
    state.store.list_tasks(&repo_id).map_err(map_err)
}

#[tauri::command]
pub fn task_create(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    title: String,
    prompt: String,
    agent: Option<String>,
    auto_start: Option<bool>,
) -> CmdResult<Task> {
    if title.trim().is_empty() {
        return Err(
            AppError::user("EMPTY_TITLE", "Enter a short title for the task.").to_payload(),
        );
    }
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    let settings = state.store.get_settings().map_err(map_err)?;
    let chosen_agent = agent
        .filter(|a| !a.trim().is_empty())
        .unwrap_or(settings.default_agent);

    let task_id = uuid::Uuid::new_v4().to_string();
    let (branch, wt_path) = create_worktree(
        Path::new(&repo.path),
        Path::new(&repo.worktree_root),
        &repo.base_branch,
        &task_id,
        &title,
    )
    .map_err(map_err)?;

    let now = now_rfc3339();
    let task = Task {
        id: task_id.clone(),
        repo_id: repo.id.clone(),
        title: title.trim().to_string(),
        prompt,
        branch,
        worktree_path: wt_path.to_string_lossy().to_string(),
        agent: chosen_agent,
        state: TaskState::Queued,
        backup_patch_path: None,
        last_error: None,
        created_at: now.clone(),
        updated_at: now,
    };
    state.store.insert_task(&task).map_err(map_err)?;
    let _ = app.emit(
        "task:state",
        TaskStatePayload {
            task: task.clone(),
            reason: "Task created".to_string(),
        },
    );

    if auto_start.unwrap_or(true) {
        state.schedule_queued_tasks(&app, &repo_id);
    }

    state.store.get_task(&task_id).map_err(map_err)
}

#[tauri::command]
pub fn task_start(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    task_id: String,
) -> CmdResult<Task> {
    state
        .launch_task_internal(&app, &task_id, None)
        .map_err(map_err)
}

#[tauri::command]
pub fn task_set_manual_state(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    task_id: String,
    target_state: TaskState,
) -> CmdResult<Task> {
    let updated = state
        .store
        .transition_task_state(
            &task_id,
            target_state,
            "Updated manually by user",
            None,
            None,
        )
        .map_err(map_err)?;
    let _ = app.emit(
        "task:state",
        TaskStatePayload {
            task: updated.clone(),
            reason: "Updated manually by user".to_string(),
        },
    );
    state.schedule_queued_tasks(&app, &updated.repo_id);
    Ok(updated)
}

#[tauri::command]
pub fn task_approve(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    task_id: String,
) -> CmdResult<Task> {
    let updated = state
        .store
        .transition_task_state(
            &task_id,
            TaskState::Approved,
            "Approved for merge queue",
            None,
            None,
        )
        .map_err(map_err)?;
    let _ = app.emit(
        "task:state",
        TaskStatePayload {
            task: updated.clone(),
            reason: "Approved for merge queue".to_string(),
        },
    );
    Ok(updated)
}

#[tauri::command]
pub fn task_revise(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    task_id: String,
    message: String,
) -> CmdResult<Task> {
    let task = state.store.get_task(&task_id).map_err(map_err)?;
    if state.sessions.is_active(&task_id) {
        state
            .sessions
            .write_input(&task_id, &format!("{message}\r\n"))
            .map_err(map_err)?;
        let updated = state
            .store
            .transition_task_state(
                &task_id,
                TaskState::Running,
                "Sent revision prompt to active terminal",
                None,
                None,
            )
            .map_err(map_err)?;
        let _ = app.emit(
            "task:state",
            TaskStatePayload {
                task: updated.clone(),
                reason: "Revision prompt sent".to_string(),
            },
        );
        return Ok(updated);
    }

    state
        .launch_task_internal(&app, &task.id, Some(message))
        .map_err(map_err)
}

#[tauri::command]
pub fn task_discard(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    task_id: String,
    force: bool,
) -> CmdResult<Task> {
    let task = state.store.get_task(&task_id).map_err(map_err)?;
    let repo = state.store.get_repo(&task.repo_id).map_err(map_err)?;

    let _ = state.sessions.kill_session(&task_id);
    state.hook_tokens.revoke_token(&task_id);

    let repo_backup_dir = state.backups_dir.join(&repo.id);
    let saved_patch = remove_worktree(
        Path::new(&repo.path),
        Path::new(&repo.worktree_root),
        Path::new(&task.worktree_path),
        Some(&task.branch),
        Some(&repo.base_branch),
        force,
        &repo_backup_dir,
    )
    .map_err(map_err)?;

    let patch_str = saved_patch.map(|p| p.to_string_lossy().to_string());
    let updated = state
        .store
        .transition_task_state(
            &task_id,
            TaskState::Discarded,
            "Task discarded and backup patch saved",
            None,
            patch_str,
        )
        .map_err(map_err)?;

    let _ = app.emit(
        "task:state",
        TaskStatePayload {
            task: updated.clone(),
            reason: "Task discarded (backup patch saved)".to_string(),
        },
    );
    state.schedule_queued_tasks(&app, &repo.id);
    Ok(updated)
}

#[tauri::command]
pub fn task_commit_all(
    state: State<'_, Arc<AppCore>>,
    task_id: String,
    message: String,
) -> CmdResult<String> {
    let task = state.store.get_task(&task_id).map_err(map_err)?;
    let wt = Path::new(&task.worktree_path);
    let add_out = run_git(wt, &["add", "."]).map_err(map_err)?;
    if !add_out.status.success() {
        return Err(AppError::with_details(
            "GIT_ADD_FAILED",
            "Couldn't stage files in the task worktree.",
            String::from_utf8_lossy(&add_out.stderr).to_string(),
        )
        .to_payload());
    }
    let commit_msg = if message.trim().is_empty() {
        task.title.clone()
    } else {
        message
    };
    let commit_out = run_git(wt, &["commit", "-m", &commit_msg]).map_err(map_err)?;
    if !commit_out.status.success() {
        let stderr = String::from_utf8_lossy(&commit_out.stderr).to_string();
        let stdout = String::from_utf8_lossy(&commit_out.stdout).to_string();
        return Err(AppError::with_details(
            "GIT_COMMIT_FAILED",
            "Nothing to commit or git commit failed.",
            format!("{stdout} {stderr}"),
        )
        .to_payload());
    }
    let sha_out = run_git(wt, &["rev-parse", "HEAD"]).map_err(map_err)?;
    Ok(String::from_utf8_lossy(&sha_out.stdout).trim().to_string())
}

#[tauri::command]
pub fn backup_save_manual(state: State<'_, Arc<AppCore>>, task_id: String) -> CmdResult<String> {
    let task = state.store.get_task(&task_id).map_err(map_err)?;
    let repo = state.store.get_repo(&task.repo_id).map_err(map_err)?;
    let patch = save_backup_patch(
        Path::new(&task.worktree_path),
        Some(&repo.base_branch),
        &state.backups_dir.join(&repo.id),
        &task.branch,
    )
    .map_err(map_err)?;
    Ok(patch.to_string_lossy().to_string())
}
