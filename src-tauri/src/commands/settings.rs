use std::path::PathBuf;
use std::sync::Arc;

use beehaven_core::diagnostics::export_diagnostics_bundle;
use beehaven_core::models::{AppSettings, TaskEvent};
use beehaven_core::time_util::now_compact_utc;
use tauri::{AppHandle, State};

use crate::state::{map_err, AppCore, CmdResult};

#[tauri::command]
pub fn settings_get(state: State<'_, Arc<AppCore>>) -> CmdResult<AppSettings> {
    state.store.get_settings().map_err(map_err)
}

#[tauri::command]
pub fn settings_save(
    app: AppHandle,
    state: State<'_, Arc<AppCore>>,
    settings: AppSettings,
) -> CmdResult<AppSettings> {
    state.store.save_settings(&settings).map_err(map_err)?;
    if let Ok(repos) = state.store.list_repos() {
        for r in repos {
            state.schedule_queued_tasks(&app, &r.id);
        }
    }
    state.store.get_settings().map_err(map_err)
}

#[tauri::command]
pub fn events_list(
    state: State<'_, Arc<AppCore>>,
    limit: Option<usize>,
) -> CmdResult<Vec<TaskEvent>> {
    state
        .store
        .list_recent_events(limit.unwrap_or(100))
        .map_err(map_err)
}

#[tauri::command]
pub fn diagnostics_export(
    state: State<'_, Arc<AppCore>>,
    destination_path: Option<String>,
) -> CmdResult<String> {
    let dest = destination_path
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let ts = now_compact_utc();
            state
                .data_dir
                .join(format!("beehaven-diagnostics-{ts}.json"))
        });
    let written =
        export_diagnostics_bundle(&state.store, &state.logs_dir, &dest).map_err(map_err)?;
    Ok(written.to_string_lossy().to_string())
}
