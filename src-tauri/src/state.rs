use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use beehaven_core::agents::{get_adapter_with_dir, HookTokenRegistry};
use beehaven_core::error::{AppError, AppErrorPayload};
use beehaven_core::guac::GuacTunnelManager;
use beehaven_core::models::{SessionRecord, Task, TaskState, TaskStatePayload};
use beehaven_core::queue::MergeQueueController;
use beehaven_core::session::{SessionCallbackEvent, SessionManager};
use beehaven_core::store::Store;
use beehaven_core::time_util::now_rfc3339;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

pub type CmdResult<T> = Result<T, AppErrorPayload>;

pub fn map_err(e: AppError) -> AppErrorPayload {
    tracing::warn!(code = %e.to_payload().code, "Command error: {}", e);
    e.to_payload()
}

pub struct AppCore {
    pub store: Arc<Store>,
    pub sessions: SessionManager,
    pub queue: MergeQueueController,
    pub data_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub recordings_dir: PathBuf,
    pub guac: Option<GuacTunnelManager>,
    pub hook_port: u16,
    pub hook_tokens: HookTokenRegistry,
    pub pty_event_tx: mpsc::UnboundedSender<SessionCallbackEvent>,
    pub startup_warnings: Vec<String>,
    pub _log_guard: Mutex<Option<tracing_appender::non_blocking::WorkerGuard>>,
}

impl AppCore {
    /// Checks concurrency slots and starts queued tasks up to `max_concurrent_agents`.
    pub fn schedule_queued_tasks(&self, app: &AppHandle, repo_id: &str) {
        let settings = self.store.get_settings().unwrap_or_default();
        let max_slots = settings.max_concurrent_agents.max(1);
        let Ok(tasks) = self.store.list_tasks(repo_id) else {
            return;
        };

        let mut running_count = tasks
            .iter()
            .filter(|t| matches!(t.state, TaskState::Running | TaskState::WaitingForYou))
            .count();

        for task in tasks.into_iter().filter(|t| t.state == TaskState::Queued) {
            if running_count >= max_slots {
                break;
            }
            if self.launch_task_internal(app, &task.id, None).is_ok() {
                running_count += 1;
            }
        }
    }

    pub fn launch_task_internal(
        &self,
        app: &AppHandle,
        task_id: &str,
        revision_prompt: Option<String>,
    ) -> Result<Task, AppError> {
        let mut task = self.store.get_task(task_id)?;
        if let Some(extra) = revision_prompt.as_ref().filter(|s| !s.trim().is_empty()) {
            task.prompt = extra.clone();
        }

        let adapter = get_adapter_with_dir(&task.agent, Some(&self.data_dir));
        let wt_path = Path::new(&task.worktree_path);
        adapter.prepare(wt_path, &task, self.hook_port)?;

        // Audit 4.2.2: Issue a unique 256-bit OS-CSPRNG token per task!
        let task_token = self.hook_tokens.issue_token(&task.id);
        let spec = adapter.command(&task, self.hook_port, &task_token);
        let settings = self.store.get_settings()?;
        let silence_opt = if adapter.supports_hooks() {
            None
        } else {
            Some(settings.silence_timeout_secs)
        };

        let session_id = uuid::Uuid::new_v4().to_string();
        let pid = self.sessions.spawn_session(
            task.id.clone(),
            session_id.clone(),
            spec,
            110,
            32,
            silence_opt,
            self.pty_event_tx.clone(),
        )?;

        self.store.record_session_start(&SessionRecord {
            id: session_id,
            task_id: task.id.clone(),
            pid,
            started_at: now_rfc3339(),
            ended_at: None,
            exit_code: None,
        })?;

        if task.agent == "generic" && !task.prompt.trim().is_empty() {
            let safe_banner = task.prompt.replace(['\r', '\n'], " ").replace('"', "'");
            let _ = self.sessions.write_input(
                &task.id,
                &format!("echo \"[Beehaven Task] {safe_banner}\"\r\n"),
            );
        }

        let updated = self.store.transition_task_state(
            &task.id,
            TaskState::Running,
            "Agent session started",
            None,
            None,
        )?;
        let _ = app.emit(
            "task:state",
            TaskStatePayload {
                task: updated.clone(),
                reason: "Agent session started".to_string(),
            },
        );
        Ok(updated)
    }
}
