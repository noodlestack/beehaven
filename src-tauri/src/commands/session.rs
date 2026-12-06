use std::sync::Arc;

use beehaven_core::models::{Task, TaskState, TaskStatePayload};
use tauri::{AppHandle, Emitter, State};

use crate::state::{map_err, AppCore, CmdResult};

#[tauri::command]
pub fn session_replay(state: State<'_, Arc<AppCore>>, task_id: String) -> CmdResult<String> {
    Ok(state.sessions.replay_output(&task_id))
}

#[tauri::command]
pub fn session_write(
    state: State<'_, Arc<AppCore>>,
    task_id: String,
    data: String,
) -> CmdResult<()> {
    state.sessions.write_input(&task_id, &data).map_err(map_err)
}

#[tauri::command]
pub fn session_resize(
    state: State<'_, Arc<AppCore>>,
    task_id: String,
    cols: u16,
    rows: u16,
) -> CmdResult<()> {
    state.sessions.resize(&task_id, cols, rows).map_err(map_err)
}

#[tauri::command]
pub fn session_kill(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    task_id: String,
) -> CmdResult<Task> {
    state.sessions.kill_session(&task_id).map_err(map_err)?;
    state.hook_tokens.revoke_token(&task_id);
    let current = state.store.get_task(&task_id).map_err(map_err)?;
    let updated = if matches!(current.state, TaskState::Running | TaskState::WaitingForYou) {
        let u = state
            .store
            .transition_task_state(
                &task_id,
                TaskState::NeedsReview,
                "Terminal session stopped by user",
                None,
                None,
            )
            .map_err(map_err)?;
        let _ = app.emit(
            "task:state",
            TaskStatePayload {
                task: u.clone(),
                reason: "Session stopped".to_string(),
            },
        );
        u
    } else {
        current
    };
    state.schedule_queued_tasks(&app, &updated.repo_id);
    Ok(updated)
}
