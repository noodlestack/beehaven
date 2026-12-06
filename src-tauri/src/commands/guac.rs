use std::sync::Arc;

use beehaven_core::error::AppError;
use beehaven_core::guac::{generate_sample_demo_recording, list_recordings, probe_guacd};
use beehaven_core::models::{
    GuacConnectRequest, GuacDaemonStatus, GuacRecordingInfo, GuacSessionInfo,
};
use tauri::State;

use crate::state::{map_err, AppCore, CmdResult};

#[tauri::command]
pub async fn guac_status(
    state: State<'_, Arc<AppCore>>,
    host: Option<String>,
    port: Option<u16>,
) -> CmdResult<GuacDaemonStatus> {
    let h = host.unwrap_or_else(|| "127.0.0.1".to_string());
    let p = port.unwrap_or(4822);
    let (active, ws_base) = match &state.guac {
        Some(mgr) => (mgr.active_sessions(), mgr.ws_base_url()),
        None => (0, String::new()),
    };
    Ok(probe_guacd(&h, p, active, ws_base).await)
}

#[tauri::command]
pub fn guac_connect(
    state: State<'_, Arc<AppCore>>,
    req: GuacConnectRequest,
) -> CmdResult<GuacSessionInfo> {
    let mgr = state.guac.as_ref().ok_or_else(|| {
        map_err(AppError::user(
            "GUAC_TUNNEL_UNAVAILABLE",
            "Local Guacamole WebSocket tunnel failed to initialize on startup.",
        ))
    })?;
    mgr.create_session(req, &state.recordings_dir)
        .map_err(map_err)
}

#[tauri::command]
pub fn guac_recordings_list(state: State<'_, Arc<AppCore>>) -> CmdResult<Vec<GuacRecordingInfo>> {
    list_recordings(&state.recordings_dir).map_err(map_err)
}

#[tauri::command]
pub fn guac_recording_read(
    state: State<'_, Arc<AppCore>>,
    recording_id: String,
) -> CmdResult<String> {
    // Strict single-segment validation (prevents path traversal)
    if recording_id.is_empty()
        || recording_id.contains('/')
        || recording_id.contains('\\')
        || recording_id.contains("..")
    {
        return Err(map_err(AppError::user(
            "GUAC_INVALID_RECORDING_ID",
            "Invalid recording identifier.",
        )));
    }
    let path = state.recordings_dir.join(format!("{recording_id}.guac"));
    if !path.exists() {
        return Err(map_err(AppError::user(
            "GUAC_RECORDING_NOT_FOUND",
            format!("Recording '{recording_id}' was not found."),
        )));
    }
    std::fs::read_to_string(&path).map_err(|e| map_err(AppError::Io(e)))
}

#[tauri::command]
pub fn guac_demo_recording() -> CmdResult<String> {
    Ok(generate_sample_demo_recording())
}
