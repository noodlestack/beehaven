pub mod commands;
pub mod state;

use std::sync::{Arc, Mutex};

use beehaven_core::agents::{
    get_adapter_with_dir, start_hook_listener, AgentSignal, HookMessage, HookTokenRegistry,
};
use beehaven_core::diagnostics::init_logging;
use beehaven_core::guac::GuacTunnelManager;
use beehaven_core::models::{SessionOutputPayload, TaskState, TaskStatePayload};
use beehaven_core::queue::MergeQueueController;
use beehaven_core::session::{SessionCallbackEvent, SessionManager};
use beehaven_core::store::Store;
use tauri::{Emitter, Manager};
use tokio::sync::mpsc;

use crate::state::AppCore;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("beehaven-data"));
            std::fs::create_dir_all(&data_dir)?;
            let logs_dir = data_dir.join("logs");
            let backups_dir = data_dir.join("backups");
            let recordings_dir = data_dir.join("recordings");
            std::fs::create_dir_all(&logs_dir)?;
            std::fs::create_dir_all(&backups_dir)?;
            std::fs::create_dir_all(&recordings_dir)?;

            let log_guard = init_logging(&logs_dir);
            let db_path = data_dir.join("beehaven.sqlite3");

            // Audit 4.1.6: Avoid silent `.expect(...)` crash; return graceful setup error with context
            let store = Arc::new(Store::open(&db_path).map_err(|e| {
                tracing::error!("Failed to open Beehaven database at {:?}: {}", db_path, e);
                std::io::Error::other(format!(
                    "Could not open Beehaven local database at {}: {}",
                    db_path.display(),
                    e
                ))
            })?);

            let mut startup_warnings = Vec::new();
            match store.reconcile_on_startup() {
                Ok((recovered, warnings)) => {
                    if !recovered.is_empty() {
                        tracing::info!("Recovered {} tasks on startup", recovered.len());
                    }
                    startup_warnings.extend(warnings);
                }
                Err(e) => {
                    let msg = format!("Startup crash recovery reported an error: {e}");
                    tracing::warn!("{msg}");
                    startup_warnings.push(msg);
                }
            }

            let hook_tokens = HookTokenRegistry::new();
            let (hook_tx, mut hook_rx) = mpsc::unbounded_channel::<HookMessage>();
            let hook_port = tauri::async_runtime::block_on(start_hook_listener(
                hook_tokens.clone(),
                hook_tx,
            ))
            .unwrap_or(0);

            let (pty_tx, mut pty_rx) = mpsc::unbounded_channel::<SessionCallbackEvent>();
            let sessions = SessionManager::new(logs_dir.clone());
            let queue = MergeQueueController::new();
            let guac = tauri::async_runtime::block_on(GuacTunnelManager::start()).ok();

            let core = Arc::new(AppCore {
                store: store.clone(),
                sessions,
                queue,
                data_dir,
                logs_dir,
                backups_dir,
                recordings_dir,
                guac,
                hook_port,
                hook_tokens,
                pty_event_tx: pty_tx,
                startup_warnings,
                _log_guard: Mutex::new(log_guard),
            });

            // Background pump for PTY output, exits, and silence detection
            let app_for_pty = app.handle().clone();
            let core_for_pty = core.clone();
            tauri::async_runtime::spawn(async move {
                while let Some(ev) = pty_rx.recv().await {
                    match ev {
                        SessionCallbackEvent::Output { task_id, chunk } => {
                            let _ = app_for_pty.emit(
                                "session:output",
                                SessionOutputPayload { task_id, chunk },
                            );
                        }
                        SessionCallbackEvent::SilenceTimeout { task_id } => {
                            if let Ok(task) = core_for_pty.store.get_task(&task_id) {
                                if task.state == TaskState::Running {
                                    let adapter = get_adapter_with_dir(
                                        &task.agent,
                                        Some(&core_for_pty.data_dir),
                                    );
                                    if let Some(next) =
                                        adapter.interpret(&AgentSignal::SilenceTimeout)
                                    {
                                        if let Ok(updated) =
                                            core_for_pty.store.transition_task_state(
                                                &task_id,
                                                next,
                                                "No terminal output recently — agent may be waiting for input",
                                                None,
                                                None,
                                            )
                                        {
                                            let _ = app_for_pty.emit(
                                                "task:state",
                                                TaskStatePayload {
                                                    task: updated,
                                                    reason: "Agent may be waiting for input"
                                                        .to_string(),
                                                },
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        SessionCallbackEvent::Exited {
                            task_id,
                            session_id,
                            exit_code,
                        } => {
                            let _ = core_for_pty.store.record_session_end(&session_id, exit_code);
                            core_for_pty.hook_tokens.revoke_token(&task_id);
                            if let Ok(task) = core_for_pty.store.get_task(&task_id) {
                                if matches!(
                                    task.state,
                                    TaskState::Running | TaskState::WaitingForYou
                                ) {
                                    let adapter = get_adapter_with_dir(
                                        &task.agent,
                                        Some(&core_for_pty.data_dir),
                                    );
                                    let target = adapter
                                        .interpret(&AgentSignal::Exited(exit_code))
                                        .unwrap_or(TaskState::NeedsReview);
                                    let err_msg = if target == TaskState::Failed {
                                        Some(format!(
                                            "Agent process exited with non-zero code {:?}",
                                            exit_code
                                        ))
                                    } else {
                                        None
                                    };
                                    if let Ok(updated) = core_for_pty.store.transition_task_state(
                                        &task_id,
                                        target,
                                        "Agent process finished",
                                        err_msg,
                                        None,
                                    ) {
                                        let repo_id = updated.repo_id.clone();
                                        let _ = app_for_pty.emit(
                                            "task:state",
                                            TaskStatePayload {
                                                task: updated,
                                                reason: "Agent process finished".to_string(),
                                            },
                                        );
                                        core_for_pty
                                            .schedule_queued_tasks(&app_for_pty, &repo_id);
                                    }
                                }
                            }
                        }
                    }
                }
            });

            // Background pump for per-task authenticated local hook socket events
            let app_for_hooks = app.handle().clone();
            let core_for_hooks = core.clone();
            tauri::async_runtime::spawn(async move {
                while let Some(msg) = hook_rx.recv().await {
                    if let Ok(task) = core_for_hooks.store.get_task(&msg.task_id) {
                        let adapter =
                            get_adapter_with_dir(&task.agent, Some(&core_for_hooks.data_dir));
                        if let Some(next_state) =
                            adapter.interpret(&AgentSignal::HookEvent(msg.event.clone()))
                        {
                            if task.state != next_state
                                && task.state.can_transition_to(next_state)
                            {
                                let reason = format!("Agent hook '{}' received", msg.event);
                                if let Ok(updated) = core_for_hooks.store.transition_task_state(
                                    &task.id,
                                    next_state,
                                    &reason,
                                    None,
                                    None,
                                ) {
                                    let repo_id = updated.repo_id.clone();
                                    let _ = app_for_hooks.emit(
                                        "task:state",
                                        TaskStatePayload {
                                            task: updated,
                                            reason,
                                        },
                                    );
                                    if next_state == TaskState::NeedsReview {
                                        core_for_hooks
                                            .schedule_queued_tasks(&app_for_hooks, &repo_id);
                                    }
                                }
                            }
                        }
                    }
                }
            });

            app.manage(core);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::repo::repo_check,
            commands::repo::repo_open,
            commands::repo::repo_list,
            commands::repo::repo_create_demo,
            commands::repo::worktree_list,
            commands::repo::agents_list,
            commands::repo::branch_safe_push,
            commands::task::task_list,
            commands::task::task_create,
            commands::task::task_start,
            commands::task::task_set_manual_state,
            commands::task::task_approve,
            commands::task::task_revise,
            commands::task::task_discard,
            commands::task::task_commit_all,
            commands::task::backup_save_manual,
            commands::session::session_replay,
            commands::session::session_write,
            commands::session::session_resize,
            commands::session::session_kill,
            commands::review::diff_summary_get,
            commands::review::diff_file_get,
            commands::review::tests_run,
            commands::review::tests_list,
            commands::verify::conflicts_compute,
            commands::verify::verify_speculative,
            commands::verify::tamper_check,
            commands::verify::resolve_conflict,
            commands::verify::plan_waves,
            commands::queue::queue_status,
            commands::queue::queue_start,
            commands::queue::queue_pause,
            commands::queue::queue_stop,
            commands::settings::settings_get,
            commands::settings::settings_save,
            commands::settings::events_list,
            commands::settings::diagnostics_export,
            commands::learning::memory_get,
            commands::learning::memory_save,
            commands::learning::trajectories_search,
            commands::learning::playbooks_list,
            commands::learning::playbook_distill,
            commands::learning::playbook_read,
            commands::learning::curator_run,
            commands::guac::guac_status,
            commands::guac::guac_connect,
            commands::guac::guac_recordings_list,
            commands::guac::guac_recording_read,
            commands::guac::guac_demo_recording,
        ])
        .run(tauri::generate_context!())
        .expect("error while running Beehaven Tauri application");
}
