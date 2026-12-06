use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::Notify;

use crate::error::{AppError, AppResult};
use crate::git::safety::{
    normalize_existing_path, run_git, validate_child_path, validate_ref_name,
};
use crate::git::worktree::{
    apply_worktree_include, has_uncommitted_changes, remove_scratch_worktree,
};
use crate::models::{QueueItem, QueueItemStatus, QueueState, Repo, TaskState};
use crate::runner::{run_test_command, RunOptions};
use crate::store::Store;
use crate::sync_util::lock_unpoisoned;
use crate::time_util::now_compact_utc;

const MAX_BASE_MOVED_RETRIES: usize = 2;

/// RAII guard ensuring `QueueState::running` is ALWAYS cleared even on early `?` return or panic (Audit 4.1.1).
struct QueueRunningGuard {
    state: Arc<Mutex<QueueState>>,
    store: Arc<Store>,
    active_task_id: Arc<Mutex<Option<String>>>,
}

impl Drop for QueueRunningGuard {
    fn drop(&mut self) {
        let mut g = lock_unpoisoned(&self.state);
        if g.running {
            g.running = false;
            g.paused = false;
            if g.halted_reason.is_none() {
                g.halted_reason = Some(
                    "Merge queue exited early due to an unexpected error; state was safely reset."
                        .to_string(),
                );
            }
        }
        drop(g);

        if let Some(tid) = lock_unpoisoned(&self.active_task_id).take() {
            if let Ok(t) = self.store.get_task(&tid) {
                if t.state == TaskState::Merging {
                    let _ = self.store.transition_task_state(
                        &tid,
                        TaskState::Failed,
                        "Merge queue aborted unexpectedly; rolled back from Merging",
                        Some("Merge queue encountered an unexpected error.".to_string()),
                        None,
                    );
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct MergeQueueController {
    state: Arc<Mutex<QueueState>>,
    notify: Arc<Notify>,
}

impl Default for MergeQueueController {
    fn default() -> Self {
        Self::new()
    }
}

impl MergeQueueController {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(QueueState {
                running: false,
                paused: false,
                stop_after_current: false,
                items: Vec::new(),
                halted_reason: None,
                halted_task_id: None,
            })),
            notify: Arc::new(Notify::new()),
        }
    }

    pub fn snapshot(&self) -> QueueState {
        lock_unpoisoned(&self.state).clone()
    }

    pub fn set_paused(&self, paused: bool) -> QueueState {
        let mut guard = lock_unpoisoned(&self.state);
        guard.paused = paused;
        let snap = guard.clone();
        drop(guard);
        self.notify.notify_waiters();
        snap
    }

    pub fn request_stop_after_current(&self) -> QueueState {
        let mut guard = lock_unpoisoned(&self.state);
        guard.stop_after_current = true;
        guard.paused = false;
        let snap = guard.clone();
        drop(guard);
        self.notify.notify_waiters();
        snap
    }

    /// Executes the sequential test-gated merge queue with all Audit 4.1 fixes:
    /// - RAII `QueueRunningGuard` guarantees `running` is never left stuck `true` (4.1.1)
    /// - Saves `refs/beehaven/backup/<id>/<ts>` via `git update-ref` BEFORE rebase (4.1.5)
    /// - Retries up to `MAX_BASE_MOVED_RETRIES` if `base_branch` advances during tests (4.1.4)
    /// - Respects per-repo `test_timeout_secs`, `setup_command`, and `.worktreeinclude` (4.1.7, 5.1)
    pub async fn execute_queue<F, G>(
        &self,
        store: Arc<Store>,
        repo: Repo,
        task_ids: Vec<String>,
        logs_dir: PathBuf,
        mut on_queue_progress: F,
        mut on_task_state: G,
    ) -> AppResult<QueueState>
    where
        F: FnMut(QueueState) + Send,
        G: FnMut(crate::models::Task, String) + Send,
    {
        {
            let mut guard = lock_unpoisoned(&self.state);
            if guard.running {
                return Err(AppError::user(
                    "QUEUE_ALREADY_RUNNING",
                    "The merge queue is already running.",
                ));
            }
            let mut items = Vec::new();
            for id in &task_ids {
                let t = store.get_task(id)?;
                if t.state != TaskState::Approved {
                    return Err(AppError::user(
                        "TASK_NOT_APPROVED",
                        format!(
                            "Task '{}' must be Approved before entering the merge queue (currently '{}').",
                            t.title,
                            t.state.label()
                        ),
                    ));
                }
                items.push(QueueItem {
                    task_id: t.id,
                    title: t.title,
                    branch: t.branch,
                    status: QueueItemStatus::Waiting,
                    detail: "Waiting in queue".to_string(),
                });
            }
            *guard = QueueState {
                running: true,
                paused: false,
                stop_after_current: false,
                items,
                halted_reason: None,
                halted_task_id: None,
            };
        }

        let active_task_id = Arc::new(Mutex::new(None::<String>));
        let _guard = QueueRunningGuard {
            state: self.state.clone(),
            store: store.clone(),
            active_task_id: active_task_id.clone(),
        };

        on_queue_progress(self.snapshot());

        let result = self
            .execute_queue_inner(
                store,
                repo,
                task_ids,
                logs_dir,
                active_task_id,
                &mut on_queue_progress,
                &mut on_task_state,
            )
            .await;

        if let Err(ref err) = result {
            let mut g = lock_unpoisoned(&self.state);
            g.running = false;
            g.paused = false;
            g.halted_reason = Some(err.to_payload().message);
            let snap = g.clone();
            drop(g);
            on_queue_progress(snap);
        }

        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_queue_inner<F, G>(
        &self,
        store: Arc<Store>,
        repo: Repo,
        task_ids: Vec<String>,
        logs_dir: PathBuf,
        active_task_id: Arc<Mutex<Option<String>>>,
        on_queue_progress: &mut F,
        on_task_state: &mut G,
    ) -> AppResult<QueueState>
    where
        F: FnMut(QueueState) + Send,
        G: FnMut(crate::models::Task, String) + Send,
    {
        let repo_path = normalize_existing_path(Path::new(&repo.path))?;
        validate_ref_name(&repo_path, &repo.base_branch)?;
        let wt_root = PathBuf::from(&repo.worktree_root);
        std::fs::create_dir_all(&wt_root)?;
        let canon_wt_root = normalize_existing_path(&wt_root)?;
        let timeout = Duration::from_secs(repo.test_timeout_secs.max(10));
        let shared_cargo = canon_wt_root.join(".cargo-target-cache");

        for idx in 0..task_ids.len() {
            loop {
                let (paused, stop_now) = {
                    let g = lock_unpoisoned(&self.state);
                    (g.paused, g.stop_after_current && idx > 0)
                };
                if stop_now {
                    let mut g = lock_unpoisoned(&self.state);
                    for rem in g.items.iter_mut().skip(idx) {
                        if rem.status == QueueItemStatus::Waiting {
                            rem.status = QueueItemStatus::Stopped;
                            rem.detail = "Stopped by user after previous task".to_string();
                        }
                    }
                    g.running = false;
                    g.halted_reason = Some("Stopped after current task as requested.".to_string());
                    let snap = g.clone();
                    drop(g);
                    on_queue_progress(snap.clone());
                    return Ok(snap);
                }
                if !paused {
                    break;
                }
                self.notify.notified().await;
            }

            let task_id = &task_ids[idx];
            let task = store.get_task(task_id)?;
            *lock_unpoisoned(&active_task_id) = Some(task_id.clone());

            let merging_task = store.transition_task_state(
                task_id,
                TaskState::Merging,
                &format!(
                    "Merge queue step {} of {}: rebasing",
                    idx + 1,
                    task_ids.len()
                ),
                None,
                None,
            )?;
            on_task_state(merging_task, "Entered merge queue".to_string());

            let task_wt = match normalize_existing_path(Path::new(&task.worktree_path)) {
                Ok(p) => p,
                Err(e) => {
                    *lock_unpoisoned(&active_task_id) = None;
                    return self.halt_with_failure(
                        &store,
                        idx,
                        task_id,
                        format!(
                            "Task '{}' worktree could not be accessed: {}",
                            task.title,
                            e.to_payload().message
                        ),
                        on_queue_progress,
                        on_task_state,
                    );
                }
            };

            if has_uncommitted_changes(&task_wt)? {
                *lock_unpoisoned(&active_task_id) = None;
                return self.halt_with_failure(
                    &store,
                    idx,
                    task_id,
                    format!(
                        "Task '{}' has uncommitted files in its worktree. Commit or discard them before merging.",
                        task.title
                    ),
                    on_queue_progress,
                    on_task_state,
                );
            }

            // Audit 4.1.5: Save immutable backup ref BEFORE rebase rewrites the task branch!
            if let Ok(pre_rev) = run_git(&task_wt, &["rev-parse", "HEAD"]) {
                if pre_rev.status.success() {
                    let pre_sha = String::from_utf8_lossy(&pre_rev.stdout).trim().to_string();
                    let short_id: String = task_id
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .take(10)
                        .collect();
                    let backup_ref =
                        format!("refs/beehaven/backup/{short_id}/{}", now_compact_utc());
                    let _ = run_git(&repo_path, &["update-ref", &backup_ref, &pre_sha]);
                }
            }

            // Audit 4.1.4: Rebase -> Verify in temp worktree -> FF merge, retrying if base_branch moved
            let mut attempt = 0usize;
            loop {
                self.update_item(
                    idx,
                    QueueItemStatus::Rebasing,
                    if attempt == 0 {
                        format!(
                            "Rebasing task {} of {} onto {}",
                            idx + 1,
                            task_ids.len(),
                            repo.base_branch
                        )
                    } else {
                        format!(
                            "Base branch '{}' moved; re-rebasing task {} (retry {}/{})",
                            repo.base_branch,
                            idx + 1,
                            attempt,
                            MAX_BASE_MOVED_RETRIES
                        )
                    },
                    on_queue_progress,
                );

                if let Err(err) = ensure_base_ready_for_ff(&repo_path, &repo.base_branch) {
                    *lock_unpoisoned(&active_task_id) = None;
                    return self.halt_with_failure(
                        &store,
                        idx,
                        task_id,
                        err.to_payload().message,
                        on_queue_progress,
                        on_task_state,
                    );
                }

                let base_sha_before = rev_parse_sha(&repo_path, &repo.base_branch)?;

                let rebase_out = run_git(&task_wt, &["rebase", &repo.base_branch])?;
                if !rebase_out.status.success() {
                    let conflict_stderr = String::from_utf8_lossy(&rebase_out.stderr)
                        .trim()
                        .to_string();
                    let conflict_stdout = String::from_utf8_lossy(&rebase_out.stdout)
                        .trim()
                        .to_string();
                    let _ = run_git(&task_wt, &["rebase", "--abort"]);
                    let reason = format!(
                        "Rebase onto '{}' hit a conflict. Aborted cleanly so no work was lost. ({}{})",
                        repo.base_branch,
                        conflict_stderr,
                        if conflict_stdout.is_empty() {
                            String::new()
                        } else {
                            format!(" {conflict_stdout}")
                        }
                    );
                    *lock_unpoisoned(&active_task_id) = None;
                    return self.halt_with_failure(
                        &store,
                        idx,
                        task_id,
                        reason,
                        on_queue_progress,
                        on_task_state,
                    );
                }

                self.update_item(
                    idx,
                    QueueItemStatus::Testing,
                    format!(
                        "Running '{}' in isolated verification worktree",
                        repo.test_command
                    ),
                    on_queue_progress,
                );

                let temp_folder_name = format!(
                    ".merge-queue-{}",
                    task_id
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric())
                        .take(10)
                        .collect::<String>()
                );
                let temp_wt = validate_child_path(&canon_wt_root, Path::new(&temp_folder_name))?;
                if temp_wt.exists() {
                    let _ = remove_scratch_worktree(&repo_path, &temp_wt);
                }

                let temp_wt_str = temp_wt.to_string_lossy().to_string();
                let add_temp = run_git(
                    &repo_path,
                    &["worktree", "add", "--detach", &temp_wt_str, &task.branch],
                )?;
                if !add_temp.status.success() {
                    let err_msg = format!(
                        "Couldn't create temporary verification worktree: {}",
                        String::from_utf8_lossy(&add_temp.stderr).trim()
                    );
                    *lock_unpoisoned(&active_task_id) = None;
                    return self.halt_with_failure(
                        &store,
                        idx,
                        task_id,
                        err_msg,
                        on_queue_progress,
                        on_task_state,
                    );
                }

                let _ = apply_worktree_include(&repo_path, &temp_wt);

                let run_opts = RunOptions {
                    setup_command: if repo.setup_command.trim().is_empty() {
                        None
                    } else {
                        Some(repo.setup_command.clone())
                    },
                    shared_cargo_target_dir: Some(shared_cargo.clone()),
                    port_offset: Some(100 + idx as u16),
                };

                let test_run_res = run_test_command(
                    task_id,
                    &temp_wt,
                    &repo.test_command,
                    &logs_dir,
                    timeout,
                    &run_opts,
                    |_chunk| {},
                )
                .await;

                if let Err(cleanup_err) = remove_scratch_worktree(&repo_path, &temp_wt) {
                    tracing::warn!("Scratch worktree cleanup warning: {cleanup_err}");
                }

                let test_run = match test_run_res {
                    Ok(r) => {
                        store.insert_test_run(&r)?;
                        r
                    }
                    Err(e) => {
                        *lock_unpoisoned(&active_task_id) = None;
                        return self.halt_with_failure(
                            &store,
                            idx,
                            task_id,
                            e.to_payload().message,
                            on_queue_progress,
                            on_task_state,
                        );
                    }
                };

                if !test_run.passed {
                    *lock_unpoisoned(&active_task_id) = None;
                    return self.halt_with_failure(
                        &store,
                        idx,
                        task_id,
                        format!(
                            "Verification tests failed after rebasing '{}' onto '{}'. Logs saved at {}.",
                            task.title, repo.base_branch, test_run.log_path
                        ),
                        on_queue_progress,
                        on_task_state,
                    );
                }

                // Check if base_branch moved while tests were running (Audit 4.1.4)!
                let base_sha_now = rev_parse_sha(&repo_path, &repo.base_branch)?;
                if base_sha_now != base_sha_before {
                    if attempt < MAX_BASE_MOVED_RETRIES {
                        attempt += 1;
                        continue;
                    }
                    *lock_unpoisoned(&active_task_id) = None;
                    return self.halt_with_failure(
                        &store,
                        idx,
                        task_id,
                        format!(
                            "Base branch '{}' moved while verification tests were running (retried {} times). Re-run the merge queue to rebase onto the latest commit.",
                            repo.base_branch, MAX_BASE_MOVED_RETRIES
                        ),
                        on_queue_progress,
                        on_task_state,
                    );
                }

                self.update_item(
                    idx,
                    QueueItemStatus::Merging,
                    format!(
                        "Fast-forwarding '{}' to '{}'",
                        repo.base_branch, task.branch
                    ),
                    on_queue_progress,
                );

                match fast_forward_base(
                    &repo_path,
                    &repo.base_branch,
                    &task.branch,
                    &base_sha_before,
                ) {
                    Ok(()) => break,
                    Err(ff_err) => {
                        let current_base = rev_parse_sha(&repo_path, &repo.base_branch)
                            .unwrap_or_else(|_| base_sha_before.clone());
                        if current_base != base_sha_before && attempt < MAX_BASE_MOVED_RETRIES {
                            attempt += 1;
                            continue;
                        }
                        *lock_unpoisoned(&active_task_id) = None;
                        return self.halt_with_failure(
                            &store,
                            idx,
                            task_id,
                            ff_err.to_payload().message,
                            on_queue_progress,
                            on_task_state,
                        );
                    }
                }
            }

            let merged_task = store.transition_task_state(
                task_id,
                TaskState::Merged,
                "Merged cleanly via test-gated merge queue.",
                None,
                None,
            )?;
            *lock_unpoisoned(&active_task_id) = None;
            on_task_state(merged_task, "Merged into base branch".to_string());
            self.update_item(
                idx,
                QueueItemStatus::Merged,
                "Merged, tests passed".to_string(),
                on_queue_progress,
            );
        }

        let snap = {
            let mut g = lock_unpoisoned(&self.state);
            g.running = false;
            g.paused = false;
            g.stop_after_current = false;
            g.clone()
        };
        on_queue_progress(snap.clone());
        Ok(snap)
    }

    fn update_item<F>(
        &self,
        idx: usize,
        status: QueueItemStatus,
        detail: String,
        on_progress: &mut F,
    ) where
        F: FnMut(QueueState),
    {
        let snap = {
            let mut g = lock_unpoisoned(&self.state);
            if let Some(item) = g.items.get_mut(idx) {
                item.status = status;
                item.detail = detail;
            }
            g.clone()
        };
        on_progress(snap);
    }

    fn halt_with_failure<F, G>(
        &self,
        store: &Store,
        idx: usize,
        task_id: &str,
        reason: String,
        on_progress: &mut F,
        on_task_state: &mut G,
    ) -> AppResult<QueueState>
    where
        F: FnMut(QueueState),
        G: FnMut(crate::models::Task, String),
    {
        let failed_task = store.transition_task_state(
            task_id,
            TaskState::Failed,
            &reason,
            Some(reason.clone()),
            None,
        )?;
        on_task_state(failed_task, reason.clone());

        let snap = {
            let mut g = lock_unpoisoned(&self.state);
            if let Some(item) = g.items.get_mut(idx) {
                item.status = QueueItemStatus::Failed;
                item.detail = reason.clone();
            }
            for rem in g.items.iter_mut().skip(idx + 1) {
                if rem.status == QueueItemStatus::Waiting {
                    rem.status = QueueItemStatus::Stopped;
                    rem.detail = "Queue halted due to failure in earlier task".to_string();
                }
            }
            g.running = false;
            g.paused = false;
            g.halted_reason = Some(reason);
            g.halted_task_id = Some(task_id.to_string());
            g.clone()
        };
        on_progress(snap.clone());
        Ok(snap)
    }
}

fn rev_parse_sha(repo_path: &Path, git_ref: &str) -> AppResult<String> {
    let out = run_git(repo_path, &["rev-parse", git_ref])?;
    if !out.status.success() {
        return Err(AppError::with_details(
            "REV_PARSE_FAILED",
            format!("Couldn't resolve git ref '{git_ref}'."),
            String::from_utf8_lossy(&out.stderr).to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn ensure_base_ready_for_ff(repo_path: &Path, base_branch: &str) -> AppResult<()> {
    let head_ref = run_git(repo_path, &["symbolic-ref", "--short", "HEAD"])?;
    let current = String::from_utf8_lossy(&head_ref.stdout).trim().to_string();
    if current == base_branch {
        let st = run_git(
            repo_path,
            &["status", "--porcelain", "--untracked-files=no"],
        )?;
        if !String::from_utf8_lossy(&st.stdout).trim().is_empty() {
            return Err(AppError::user(
                "MAIN_REPO_DIRTY",
                format!(
                    "Your main repository folder has uncommitted tracked edits on '{base_branch}'. Commit or stash them before merging."
                ),
            ));
        }
    }
    Ok(())
}

fn fast_forward_base(
    repo_path: &Path,
    base_branch: &str,
    task_branch: &str,
    expected_base_sha: &str,
) -> AppResult<()> {
    let head_ref = run_git(repo_path, &["symbolic-ref", "--short", "HEAD"])?;
    let current = String::from_utf8_lossy(&head_ref.stdout).trim().to_string();

    if current == base_branch {
        let ff = run_git(repo_path, &["merge", "--ff-only", task_branch])?;
        if !ff.status.success() {
            let stderr = String::from_utf8_lossy(&ff.stderr).to_string();
            let now_sha = rev_parse_sha(repo_path, base_branch).unwrap_or_default();
            let msg = if now_sha != expected_base_sha {
                format!("Base branch '{base_branch}' moved while verification tests were running.")
            } else {
                format!(
                    "Fast-forward merge of '{task_branch}' into '{base_branch}' failed: {}",
                    stderr.trim()
                )
            };
            return Err(AppError::with_details("FF_MERGE_FAILED", msg, stderr));
        }
        return Ok(());
    }

    let anc = run_git(
        repo_path,
        &["merge-base", "--is-ancestor", base_branch, task_branch],
    )?;
    if !anc.status.success() {
        return Err(AppError::user(
            "NOT_FAST_FORWARD",
            format!("'{task_branch}' is not a fast-forward descendant of '{base_branch}'."),
        ));
    }

    let new_sha = rev_parse_sha(repo_path, task_branch)?;
    let full_ref = format!("refs/heads/{base_branch}");
    let upd = run_git(
        repo_path,
        &["update-ref", &full_ref, &new_sha, expected_base_sha],
    )?;
    if !upd.status.success() {
        return Err(AppError::with_details(
            "UPDATE_REF_FAILED",
            format!("Base branch '{base_branch}' moved before fast-forward could complete."),
            String::from_utf8_lossy(&upd.stderr).to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::worktree::{create_worktree, default_worktree_root};
    use crate::models::Task;
    use std::fs;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} in {:?} failed: {}",
            args,
            dir,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn make_approved_task(
        store: &Store,
        repo: &Repo,
        id: &str,
        title: &str,
        file_name: &str,
        content: &str,
    ) -> Task {
        let repo_path = Path::new(&repo.path);
        let wt_root = Path::new(&repo.worktree_root);
        let (branch, wt_path) =
            create_worktree(repo_path, wt_root, &repo.base_branch, id, title).unwrap();
        fs::write(wt_path.join(file_name), content).unwrap();
        git(&wt_path, &["add", "."]);
        git(&wt_path, &["commit", "-m", title]);

        let t = Task {
            id: id.into(),
            repo_id: repo.id.clone(),
            title: title.into(),
            prompt: title.into(),
            branch,
            worktree_path: wt_path.to_string_lossy().into(),
            agent: "generic".into(),
            state: TaskState::Queued,
            backup_patch_path: None,
            last_error: None,
            created_at: "2026-11-27T00:00:00Z".into(),
            updated_at: "2026-11-27T00:00:00Z".into(),
        };
        store.insert_task(&t).unwrap();
        store
            .transition_task_state(id, TaskState::Running, "start", None, None)
            .unwrap();
        store
            .transition_task_state(id, TaskState::NeedsReview, "done", None, None)
            .unwrap();
        store
            .transition_task_state(id, TaskState::Approved, "approve", None, None)
            .unwrap()
    }

    #[tokio::test]
    async fn merge_queue_linear_backup_ref_and_stuck_guard_and_moved_base_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_dir = tmp.path().join("sample-repo");
        fs::create_dir_all(&repo_dir).unwrap();
        git(&repo_dir, &["init", "-b", "main"]);
        git(&repo_dir, &["config", "user.name", "Tester"]);
        git(&repo_dir, &["config", "user.email", "tester@example.com"]);
        fs::write(
            repo_dir.join("check.mjs"),
            "import fs from 'node:fs'; if (fs.existsSync('FAIL_TEST')) process.exit(1); process.exit(0);\n",
        )
        .unwrap();
        fs::write(repo_dir.join("shared.txt"), "base line\n").unwrap();
        git(&repo_dir, &["add", "."]);
        git(&repo_dir, &["commit", "-m", "initial"]);

        let wt_root = default_worktree_root(&repo_dir).unwrap();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let repo = store
            .upsert_repo(&Repo {
                id: "r1".into(),
                name: "sample-repo".into(),
                path: normalize_existing_path(&repo_dir)
                    .unwrap()
                    .to_string_lossy()
                    .into(),
                base_branch: "main".into(),
                test_command: "node check.mjs".into(),
                setup_command: String::new(),
                test_timeout_secs: 60,
                worktree_root: wt_root.to_string_lossy().into(),
                created_at: "2026-11-27T00:00:00Z".into(),
            })
            .unwrap();

        // 1. Regression test for Audit 4.1.1 (queue stuck-state):
        // Missing worktree on disk MUST NOT leave `queue.running == true`!
        let broken_task = make_approved_task(&store, &repo, "tbad", "Missing wt", "m.txt", "x\n");
        let _ = fs::remove_dir_all(&broken_task.worktree_path);
        let queue = MergeQueueController::new();
        let bad_state = queue
            .execute_queue(
                store.clone(),
                repo.clone(),
                vec!["tbad".into()],
                tmp.path().join("logs"),
                |_| {},
                |_, _| {},
            )
            .await
            .unwrap();
        assert!(
            !bad_state.running,
            "Queue MUST clear running flag on failure"
        );
        assert!(!queue.snapshot().running);
        assert_eq!(store.get_task("tbad").unwrap().state, TaskState::Failed);

        // 2. Normal 3-branch linear merge + verify Audit 4.1.5 backup ref created before rebase!
        let t1 = make_approved_task(&store, &repo, "t1", "Docs", "docs.md", "# Docs\n");
        let t1_pre_sha = rev_parse_sha(Path::new(&t1.worktree_path), "HEAD").unwrap();
        make_approved_task(
            &store,
            &repo,
            "t2",
            "Parser",
            "parser.js",
            "export const x = 1;\n",
        );
        make_approved_task(
            &store,
            &repo,
            "t3",
            "Refactor",
            "refactor.js",
            "export const y = 2;\n",
        );

        let final_state = queue
            .execute_queue(
                store.clone(),
                repo.clone(),
                vec!["t1".into(), "t2".into(), "t3".into()],
                tmp.path().join("logs"),
                |_| {},
                |_, _| {},
            )
            .await
            .unwrap();
        assert!(final_state.halted_reason.is_none());
        assert_eq!(store.get_task("t1").unwrap().state, TaskState::Merged);
        assert_eq!(store.get_task("t2").unwrap().state, TaskState::Merged);
        assert_eq!(store.get_task("t3").unwrap().state, TaskState::Merged);

        // Verify refs/beehaven/backup/t1/... exists pointing to t1_pre_sha!
        let refs_out = run_git(&repo_dir, &["show-ref"]).unwrap_or_else(|_| {
            std::process::Command::new("git")
                .current_dir(&repo_dir)
                .args(["show-ref"])
                .output()
                .unwrap()
        });
        let refs_text = String::from_utf8_lossy(&refs_out.stdout);
        assert!(
            refs_text.contains(&format!("{t1_pre_sha} refs/beehaven/backup/t1/")),
            "Backup ref must record pre-rebase SHA, got:\n{refs_text}"
        );

        // 3. Regression test for Audit 4.1.4: base branch advances while tests run -> auto re-rebase & succeed!
        let marker = tmp.path().join("moved_once.flag");
        let move_script = format!(
            "import fs from 'node:fs'; import {{ execFileSync }} from 'node:child_process'; \
             const flag = '{}'; \
             if (!fs.existsSync(flag)) {{ \
               fs.writeFileSync(flag, '1'); \
               const r = '{}'; \
               fs.writeFileSync(r + '/external.txt', 'external commit\\n'); \
               execFileSync('git', ['-C', r, 'add', 'external.txt']); \
               execFileSync('git', ['-C', r, 'commit', '-m', 'external move on main']); \
             }}",
            marker.to_string_lossy().replace('\\', "/"),
            repo_dir.to_string_lossy().replace('\\', "/")
        );
        fs::write(repo_dir.join("move_once_test.mjs"), move_script).unwrap();
        git(&repo_dir, &["add", "move_once_test.mjs"]);
        git(&repo_dir, &["commit", "-m", "add move-once test"]);

        let mut repo_moving = repo.clone();
        repo_moving.test_command = "node move_once_test.mjs".into();
        make_approved_task(
            &store,
            &repo_moving,
            "tmv",
            "Survives move",
            "survive.txt",
            "ok\n",
        );

        let moved_state = queue
            .execute_queue(
                store.clone(),
                repo_moving,
                vec!["tmv".into()],
                tmp.path().join("logs"),
                |_| {},
                |_, _| {},
            )
            .await
            .unwrap();
        assert!(
            moved_state.halted_reason.is_none(),
            "Queue should auto-retry when base moves once, got: {:?}",
            moved_state.halted_reason
        );
        assert_eq!(store.get_task("tmv").unwrap().state, TaskState::Merged);
    }
}
