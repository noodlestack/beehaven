use std::sync::Arc;

use beehaven_core::models::{QueueState, TaskStatePayload};
use tauri::{AppHandle, Emitter, State};

use crate::state::{map_err, AppCore, CmdResult};

#[tauri::command]
pub fn queue_status(state: State<'_, Arc<AppCore>>) -> CmdResult<QueueState> {
    Ok(state.queue.snapshot())
}

#[tauri::command]
pub async fn queue_start(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    task_ids: Vec<String>,
) -> CmdResult<QueueState> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    let app_q = app.clone();
    let app_t = app.clone();

    state
        .queue
        .execute_queue(
            state.store.clone(),
            repo,
            task_ids,
            state.logs_dir.clone(),
            move |q_state| {
                let _ = app_q.emit("queue:progress", q_state);
            },
            move |task, reason| {
                let _ = app_t.emit("task:state", TaskStatePayload { task, reason });
            },
        )
        .await
        .map_err(map_err)
}

#[tauri::command]
pub fn queue_pause(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    paused: bool,
) -> CmdResult<QueueState> {
    let snap = state.queue.set_paused(paused);
    let _ = app.emit("queue:progress", snap.clone());
    Ok(snap)
}

#[tauri::command]
pub fn queue_stop(app: AppHandle, state: State<'_, Arc<AppCore>>) -> CmdResult<QueueState> {
    let snap = state.queue.request_stop_after_current();
    let _ = app.emit("queue:progress", snap.clone());
    Ok(snap)
}
