use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::{AppError, AppResult};
use crate::models::{
    AppSettings, ConflictCell, ConflictStatus, PlaybookRecord, PlaybookStatus, Repo, SessionRecord,
    Task, TaskEvent, TaskState, TestRun, TrajectoryKind, TrajectoryRecord,
};
use crate::sync_util::lock_unpoisoned;
use crate::time_util::now_rfc3339;

const CURRENT_SCHEMA_VERSION: i32 = 3;

pub struct Store {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone)]
pub struct CachedConflict {
    pub status: ConflictStatus,
    pub files: Vec<String>,
    pub error_message: Option<String>,
    pub computed_at: String,
}

#[derive(Debug, Clone)]
pub struct CachedVerificationTest {
    pub passed: bool,
    pub duration_ms: i64,
    pub log_tail: String,
    pub computed_at: String,
}

impl Store {
    pub fn open(db_path: &Path) -> AppResult<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.migrate_schema()?;
        Ok(store)
    }

    pub fn open_in_memory() -> AppResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.migrate_schema()?;
        Ok(store)
    }

    /// Versioned SQLite migrations using `PRAGMA user_version` (Audit 4.1.6).
    /// Upgrades both brand-new databases and legacy v0.1.0 (`user_version = 0`) databases safely.
    fn migrate_schema(&self) -> AppResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;

        if version < 1 {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS repos (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    path TEXT NOT NULL UNIQUE,
                    base_branch TEXT NOT NULL,
                    test_command TEXT NOT NULL,
                    worktree_root TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS tasks (
                    id TEXT PRIMARY KEY,
                    repo_id TEXT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
                    title TEXT NOT NULL,
                    prompt TEXT NOT NULL,
                    branch TEXT NOT NULL,
                    worktree_path TEXT NOT NULL,
                    agent TEXT NOT NULL,
                    state TEXT NOT NULL,
                    backup_patch_path TEXT,
                    last_error TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS sessions (
                    id TEXT PRIMARY KEY,
                    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                    pid INTEGER,
                    started_at TEXT NOT NULL,
                    ended_at TEXT,
                    exit_code INTEGER
                );

                CREATE TABLE IF NOT EXISTS test_runs (
                    id TEXT PRIMARY KEY,
                    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                    commit_sha TEXT NOT NULL,
                    passed INTEGER NOT NULL,
                    log_path TEXT NOT NULL,
                    output_preview TEXT NOT NULL,
                    started_at TEXT NOT NULL,
                    duration_ms INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS conflicts (
                    id TEXT PRIMARY KEY,
                    repo_id TEXT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
                    sha_a TEXT NOT NULL,
                    sha_b TEXT NOT NULL,
                    status TEXT NOT NULL,
                    files_json TEXT NOT NULL,
                    error_message TEXT,
                    computed_at TEXT NOT NULL,
                    UNIQUE(repo_id, sha_a, sha_b)
                );

                CREATE TABLE IF NOT EXISTS events (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    task_id TEXT NOT NULL,
                    at TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    detail_json TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS settings (
                    key TEXT PRIMARY KEY,
                    value_json TEXT NOT NULL
                );

                PRAGMA user_version = 1;",
            )?;
        }

        if version < 2 {
            // Add per-repo setup_command & configurable test_timeout_secs if not already present
            let has_setup: bool = conn
                .prepare("PRAGMA table_info(repos)")?
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(Result::ok)
                .any(|col| col == "setup_command");
            if !has_setup {
                conn.execute(
                    "ALTER TABLE repos ADD COLUMN setup_command TEXT NOT NULL DEFAULT ''",
                    [],
                )?;
            }

            let has_timeout: bool = conn
                .prepare("PRAGMA table_info(repos)")?
                .query_map([], |row| row.get::<_, String>(1))?
                .filter_map(Result::ok)
                .any(|col| col == "test_timeout_secs");
            if !has_timeout {
                conn.execute(
                    "ALTER TABLE repos ADD COLUMN test_timeout_secs INTEGER NOT NULL DEFAULT 300",
                    [],
                )?;
            }

            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS verification_test_cache (
                    commit_sha TEXT NOT NULL,
                    test_command TEXT NOT NULL,
                    passed INTEGER NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    log_tail TEXT NOT NULL,
                    computed_at TEXT NOT NULL,
                    PRIMARY KEY(commit_sha, test_command)
                );
                PRAGMA user_version = 2;",
            )?;
        }

        if version < 3 {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS trajectories (
                    id TEXT PRIMARY KEY,
                    repo_path TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    title TEXT NOT NULL,
                    summary TEXT NOT NULL,
                    branches_json TEXT NOT NULL,
                    files_json TEXT NOT NULL,
                    resolution TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );

                CREATE VIRTUAL TABLE IF NOT EXISTS trajectories_fts USING fts5(
                    trajectory_id UNINDEXED,
                    repo_path UNINDEXED,
                    title,
                    summary,
                    files,
                    resolution
                );

                CREATE TABLE IF NOT EXISTS playbooks (
                    repo_path TEXT NOT NULL,
                    slug TEXT NOT NULL,
                    title TEXT NOT NULL,
                    summary TEXT NOT NULL,
                    file_patterns_json TEXT NOT NULL,
                    status TEXT NOT NULL,
                    hits INTEGER NOT NULL DEFAULT 0,
                    skill_path TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    last_used_at TEXT NOT NULL,
                    PRIMARY KEY(repo_path, slug)
                );

                PRAGMA user_version = 3;",
            )?;
        }

        let final_ver: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if final_ver < CURRENT_SCHEMA_VERSION {
            return Err(AppError::user(
                "DB_MIGRATION_INCOMPLETE",
                format!(
                    "Database schema version {final_ver} is behind expected version {CURRENT_SCHEMA_VERSION}."
                ),
            ));
        }

        Ok(())
    }

    pub fn schema_version(&self) -> AppResult<i32> {
        let conn = lock_unpoisoned(&self.conn);
        Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    pub fn get_cached_verification_test(
        &self,
        commit_sha: &str,
        test_command: &str,
    ) -> AppResult<Option<CachedVerificationTest>> {
        let conn = lock_unpoisoned(&self.conn);
        let res = conn
            .query_row(
                "SELECT passed, duration_ms, log_tail, computed_at
                 FROM verification_test_cache
                 WHERE commit_sha = ?1 AND test_command = ?2",
                params![commit_sha, test_command],
                |row| {
                    let p: i64 = row.get(0)?;
                    Ok(CachedVerificationTest {
                        passed: p != 0,
                        duration_ms: row.get(1)?,
                        log_tail: row.get(2)?,
                        computed_at: row.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(res)
    }

    pub fn save_cached_verification_test(
        &self,
        commit_sha: &str,
        test_command: &str,
        passed: bool,
        duration_ms: i64,
        log_tail: &str,
    ) -> AppResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "INSERT INTO verification_test_cache (commit_sha, test_command, passed, duration_ms, log_tail, computed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(commit_sha, test_command) DO UPDATE SET
                passed = excluded.passed,
                duration_ms = excluded.duration_ms,
                log_tail = excluded.log_tail,
                computed_at = excluded.computed_at",
            params![
                commit_sha,
                test_command,
                if passed { 1 } else { 0 },
                duration_ms,
                log_tail,
                now_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn upsert_repo(&self, repo: &Repo) -> AppResult<Repo> {
        let conn = lock_unpoisoned(&self.conn);
        let existing_id: Option<String> = conn
            .query_row(
                "SELECT id FROM repos WHERE path = ?1",
                params![repo.path],
                |row| row.get(0),
            )
            .optional()?;

        let final_id = existing_id.unwrap_or_else(|| repo.id.clone());
        let timeout = if repo.test_timeout_secs == 0 {
            300
        } else {
            repo.test_timeout_secs
        };
        conn.execute(
            "INSERT INTO repos (id, name, path, base_branch, test_command, setup_command, test_timeout_secs, worktree_root, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(path) DO UPDATE SET
                name = excluded.name,
                base_branch = excluded.base_branch,
                test_command = excluded.test_command,
                setup_command = excluded.setup_command,
                test_timeout_secs = excluded.test_timeout_secs,
                worktree_root = excluded.worktree_root",
            params![
                final_id,
                repo.name,
                repo.path,
                repo.base_branch,
                repo.test_command,
                repo.setup_command,
                timeout as i64,
                repo.worktree_root,
                repo.created_at
            ],
        )?;
        drop(conn);
        self.get_repo(&final_id)
    }

    pub fn get_repo(&self, repo_id: &str) -> AppResult<Repo> {
        let conn = lock_unpoisoned(&self.conn);
        conn.query_row(
            "SELECT id, name, path, base_branch, test_command, setup_command, test_timeout_secs, worktree_root, created_at
             FROM repos WHERE id = ?1",
            params![repo_id],
            |row| {
                let timeout_i64: i64 = row.get(6)?;
                Ok(Repo {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    path: row.get(2)?,
                    base_branch: row.get(3)?,
                    test_command: row.get(4)?,
                    setup_command: row.get(5)?,
                    test_timeout_secs: timeout_i64.max(10) as u64,
                    worktree_root: row.get(7)?,
                    created_at: row.get(8)?,
                })
            },
        )
        .map_err(|e| {
            AppError::with_details(
                "REPO_NOT_FOUND",
                format!("Repository '{repo_id}' was not found in the database."),
                e.to_string(),
            )
        })
    }

    pub fn list_repos(&self) -> AppResult<Vec<Repo>> {
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, name, path, base_branch, test_command, setup_command, test_timeout_secs, worktree_root, created_at
             FROM repos ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let timeout_i64: i64 = row.get(6)?;
            Ok(Repo {
                id: row.get(0)?,
                name: row.get(1)?,
                path: row.get(2)?,
                base_branch: row.get(3)?,
                test_command: row.get(4)?,
                setup_command: row.get(5)?,
                test_timeout_secs: timeout_i64.max(10) as u64,
                worktree_root: row.get(7)?,
                created_at: row.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn insert_task(&self, task: &Task) -> AppResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "INSERT INTO tasks (
                id, repo_id, title, prompt, branch, worktree_path, agent, state,
                backup_patch_path, last_error, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                task.id,
                task.repo_id,
                task.title,
                task.prompt,
                task.branch,
                task.worktree_path,
                task.agent,
                task.state.as_str(),
                task.backup_patch_path,
                task.last_error,
                task.created_at,
                task.updated_at,
            ],
        )?;
        conn.execute(
            "INSERT INTO events (task_id, at, kind, detail_json) VALUES (?1, ?2, ?3, ?4)",
            params![
                task.id,
                task.created_at,
                "task:created",
                serde_json::json!({ "state": task.state.as_str(), "agent": task.agent })
                    .to_string()
            ],
        )?;
        Ok(())
    }

    fn row_to_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
        let raw_state: String = row.get(7)?;
        let state = TaskState::parse(&raw_state).unwrap_or(TaskState::Failed);
        Ok(Task {
            id: row.get(0)?,
            repo_id: row.get(1)?,
            title: row.get(2)?,
            prompt: row.get(3)?,
            branch: row.get(4)?,
            worktree_path: row.get(5)?,
            agent: row.get(6)?,
            state,
            backup_patch_path: row.get(8)?,
            last_error: row.get(9)?,
            created_at: row.get(10)?,
            updated_at: row.get(11)?,
        })
    }

    pub fn get_task(&self, task_id: &str) -> AppResult<Task> {
        let conn = lock_unpoisoned(&self.conn);
        conn.query_row(
            "SELECT id, repo_id, title, prompt, branch, worktree_path, agent, state,
                    backup_patch_path, last_error, created_at, updated_at
             FROM tasks WHERE id = ?1",
            params![task_id],
            Self::row_to_task,
        )
        .map_err(|e| {
            AppError::with_details(
                "TASK_NOT_FOUND",
                format!("Task '{task_id}' was not found."),
                e.to_string(),
            )
        })
    }

    pub fn list_tasks(&self, repo_id: &str) -> AppResult<Vec<Task>> {
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, repo_id, title, prompt, branch, worktree_path, agent, state,
                    backup_patch_path, last_error, created_at, updated_at
             FROM tasks WHERE repo_id = ?1 ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map(params![repo_id], Self::row_to_task)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_all_tasks(&self) -> AppResult<Vec<Task>> {
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, repo_id, title, prompt, branch, worktree_path, agent, state,
                    backup_patch_path, last_error, created_at, updated_at
             FROM tasks ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], Self::row_to_task)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn transition_task_state(
        &self,
        task_id: &str,
        next: TaskState,
        reason: &str,
        last_error: Option<String>,
        backup_patch_path: Option<String>,
    ) -> AppResult<Task> {
        let current = self.get_task(task_id)?;
        if !current.state.can_transition_to(next) {
            return Err(AppError::user(
                "INVALID_STATE_TRANSITION",
                format!(
                    "Cannot move task '{}' from '{}' to '{}'.",
                    current.title,
                    current.state.label(),
                    next.label()
                ),
            ));
        }

        let now = now_rfc3339();
        let merged_patch = backup_patch_path.or(current.backup_patch_path.clone());
        let merged_err = if next == TaskState::Failed {
            last_error.or(current.last_error.clone())
        } else if next == TaskState::Running
            || next == TaskState::Approved
            || next == TaskState::Merged
        {
            None
        } else {
            last_error.or(current.last_error.clone())
        };

        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "UPDATE tasks
             SET state = ?1, last_error = ?2, backup_patch_path = ?3, updated_at = ?4
             WHERE id = ?5",
            params![next.as_str(), merged_err, merged_patch, now, task_id],
        )?;
        conn.execute(
            "INSERT INTO events (task_id, at, kind, detail_json) VALUES (?1, ?2, ?3, ?4)",
            params![
                task_id,
                now,
                "task:state",
                serde_json::json!({
                    "from": current.state.as_str(),
                    "to": next.as_str(),
                    "reason": reason,
                })
                .to_string()
            ],
        )?;
        drop(conn);
        self.get_task(task_id)
    }

    pub fn record_session_start(&self, session: &SessionRecord) -> AppResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "INSERT INTO sessions (id, task_id, pid, started_at, ended_at, exit_code)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session.id,
                session.task_id,
                session.pid,
                session.started_at,
                session.ended_at,
                session.exit_code
            ],
        )?;
        Ok(())
    }

    pub fn record_session_end(&self, session_id: &str, exit_code: Option<i32>) -> AppResult<()> {
        let now = now_rfc3339();
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "UPDATE sessions SET ended_at = ?1, exit_code = ?2 WHERE id = ?3",
            params![now, exit_code, session_id],
        )?;
        Ok(())
    }

    pub fn insert_test_run(&self, run: &TestRun) -> AppResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "INSERT INTO test_runs (
                id, task_id, commit_sha, passed, log_path, output_preview, started_at, duration_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                run.id,
                run.task_id,
                run.commit_sha,
                if run.passed { 1 } else { 0 },
                run.log_path,
                run.output_preview,
                run.started_at,
                run.duration_ms
            ],
        )?;
        Ok(())
    }

    pub fn list_test_runs(&self, task_id: &str) -> AppResult<Vec<TestRun>> {
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, task_id, commit_sha, passed, log_path, output_preview, started_at, duration_ms
             FROM test_runs WHERE task_id = ?1 ORDER BY started_at DESC",
        )?;
        let rows = stmt.query_map(params![task_id], |row| {
            let passed_int: i64 = row.get(3)?;
            Ok(TestRun {
                id: row.get(0)?,
                task_id: row.get(1)?,
                commit_sha: row.get(2)?,
                passed: passed_int != 0,
                log_path: row.get(4)?,
                output_preview: row.get(5)?,
                started_at: row.get(6)?,
                duration_ms: row.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn canonical_sha_pair<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
        if a <= b {
            (a, b)
        } else {
            (b, a)
        }
    }

    pub fn get_cached_conflict(
        &self,
        repo_id: &str,
        sha_a: &str,
        sha_b: &str,
    ) -> AppResult<Option<CachedConflict>> {
        let (s1, s2) = Self::canonical_sha_pair(sha_a, sha_b);
        let conn = lock_unpoisoned(&self.conn);
        let res = conn
            .query_row(
                "SELECT status, files_json, error_message, computed_at
                 FROM conflicts WHERE repo_id = ?1 AND sha_a = ?2 AND sha_b = ?3",
                params![repo_id, s1, s2],
                |row| {
                    let status_raw: String = row.get(0)?;
                    let files_json: String = row.get(1)?;
                    let error_message: Option<String> = row.get(2)?;
                    let computed_at: String = row.get(3)?;
                    let status = match status_raw.as_str() {
                        "Clean" => ConflictStatus::Clean,
                        "Conflicted" => ConflictStatus::Conflicted,
                        _ => ConflictStatus::Error,
                    };
                    let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
                    Ok(CachedConflict {
                        status,
                        files,
                        error_message,
                        computed_at,
                    })
                },
            )
            .optional()?;
        Ok(res)
    }

    pub fn save_cached_conflict(&self, repo_id: &str, cell: &ConflictCell) -> AppResult<()> {
        let (s1, s2) = Self::canonical_sha_pair(&cell.sha_a, &cell.sha_b);
        let status_str = match cell.status {
            ConflictStatus::Clean => "Clean",
            ConflictStatus::Conflicted => "Conflicted",
            ConflictStatus::Error => "Error",
        };
        let files_json = serde_json::to_string(&cell.files)?;
        let id = uuid::Uuid::new_v4().to_string();
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "INSERT INTO conflicts (id, repo_id, sha_a, sha_b, status, files_json, error_message, computed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(repo_id, sha_a, sha_b) DO UPDATE SET
                status = excluded.status,
                files_json = excluded.files_json,
                error_message = excluded.error_message,
                computed_at = excluded.computed_at",
            params![
                id,
                repo_id,
                s1,
                s2,
                status_str,
                files_json,
                cell.error_message,
                cell.computed_at
            ],
        )?;
        Ok(())
    }

    pub fn get_settings(&self) -> AppResult<AppSettings> {
        let conn = lock_unpoisoned(&self.conn);
        let raw: Option<String> = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'app_settings'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(json) = raw {
            Ok(serde_json::from_str(&json).unwrap_or_default())
        } else {
            Ok(AppSettings::default())
        }
    }

    pub fn save_settings(&self, settings: &AppSettings) -> AppResult<()> {
        let json = serde_json::to_string(settings)?;
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "INSERT INTO settings (key, value_json) VALUES ('app_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![json],
        )?;
        Ok(())
    }

    pub fn list_recent_events(&self, limit: usize) -> AppResult<Vec<TaskEvent>> {
        let conn = lock_unpoisoned(&self.conn);
        let mut stmt = conn.prepare(
            "SELECT id, task_id, at, kind, detail_json
             FROM events ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(TaskEvent {
                id: row.get(0)?,
                task_id: row.get(1)?,
                at: row.get(2)?,
                kind: row.get(3)?,
                detail_json: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Startup crash recovery returning both recovered tasks and explicit warnings (Audit 4.1.6).
    pub fn reconcile_on_startup(&self) -> AppResult<(Vec<Task>, Vec<String>)> {
        let mut recovered = Vec::new();
        let mut warnings = Vec::new();

        for repo in self.list_repos()? {
            let wt_root = Path::new(&repo.worktree_root);
            let repo_path = Path::new(&repo.path);
            if wt_root.exists() {
                if let Ok(entries) = std::fs::read_dir(wt_root) {
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.starts_with(".merge-queue-") || name.starts_with(".verify-") {
                            if let Err(e) = crate::git::worktree::remove_scratch_worktree(
                                repo_path,
                                &entry.path(),
                            ) {
                                warnings.push(format!(
                                    "Could not clean leftover scratch worktree '{}': {}",
                                    entry.path().display(),
                                    e
                                ));
                            }
                        }
                    }
                }
            }
        }

        for task in self.list_all_tasks()? {
            let wt = Path::new(&task.worktree_path);
            match task.state {
                TaskState::Running | TaskState::WaitingForYou => {
                    if wt.exists() {
                        match self.transition_task_state(
                            &task.id,
                            TaskState::NeedsReview,
                            "Recovered after app restart; previous PTY session ended.",
                            None,
                            None,
                        ) {
                            Ok(u) => recovered.push(u),
                            Err(e) => {
                                warnings.push(format!("Task {} recovery error: {e}", task.id))
                            }
                        }
                    } else {
                        match self.transition_task_state(
                            &task.id,
                            TaskState::Failed,
                            "Worktree missing on startup crash check.",
                            Some("Worktree directory was missing on startup.".to_string()),
                            None,
                        ) {
                            Ok(u) => recovered.push(u),
                            Err(e) => {
                                warnings.push(format!("Task {} recovery error: {e}", task.id))
                            }
                        }
                    }
                }
                TaskState::Merging => {
                    if wt.exists() && (wt.join(".git").exists() || wt.join("rebase-merge").exists())
                    {
                        let _ = crate::git::safety::run_git(wt, &["rebase", "--abort"]);
                    }
                    let next = if wt.exists() {
                        TaskState::Approved
                    } else {
                        TaskState::Failed
                    };
                    match self.transition_task_state(
                        &task.id,
                        next,
                        "Merge queue interrupted by app restart; safely rolled back.",
                        Some("Merge queue was interrupted by a restart.".to_string()),
                        None,
                    ) {
                        Ok(u) => recovered.push(u),
                        Err(e) => warnings.push(format!("Task {} recovery error: {e}", task.id)),
                    }
                }
                _ => {}
            }
        }
        Ok((recovered, warnings))
    }

    // ---- Hermes-Inspired FTS5 Trajectory & Playbook Store (v0.3.0) ----

    pub fn record_trajectory(&self, rec: &TrajectoryRecord) -> AppResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        let branches_json = serde_json::to_string(&rec.branches)?;
        let files_json = serde_json::to_string(&rec.files)?;
        let files_flat = rec.files.join(" ");

        conn.execute(
            "INSERT OR REPLACE INTO trajectories
             (id, repo_path, kind, title, summary, branches_json, files_json, resolution, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                rec.id,
                rec.repo_path,
                rec.kind.as_str(),
                rec.title,
                rec.summary,
                branches_json,
                files_json,
                rec.resolution,
                rec.created_at,
            ],
        )?;

        conn.execute(
            "DELETE FROM trajectories_fts WHERE trajectory_id = ?1",
            params![rec.id],
        )?;
        conn.execute(
            "INSERT INTO trajectories_fts (trajectory_id, repo_path, title, summary, files, resolution)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                rec.id,
                rec.repo_path,
                rec.title,
                rec.summary,
                files_flat,
                rec.resolution,
            ],
        )?;
        Ok(())
    }

    pub fn search_trajectories(
        &self,
        repo_path: Option<&str>,
        query: &str,
        limit: usize,
    ) -> AppResult<Vec<TrajectoryRecord>> {
        let conn = lock_unpoisoned(&self.conn);
        let lim = limit.clamp(1, 100) as i64;
        let trimmed = query.trim();

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<TrajectoryRecord> {
            let kind_s: String = row.get(2)?;
            let branches_s: String = row.get(5)?;
            let files_s: String = row.get(6)?;
            Ok(TrajectoryRecord {
                id: row.get(0)?,
                repo_path: row.get(1)?,
                kind: TrajectoryKind::from_db(&kind_s),
                title: row.get(3)?,
                summary: row.get(4)?,
                branches: serde_json::from_str(&branches_s).unwrap_or_default(),
                files: serde_json::from_str(&files_s).unwrap_or_default(),
                resolution: row.get(7)?,
                created_at: row.get(8)?,
            })
        };

        if trimmed.is_empty() {
            if let Some(rp) = repo_path {
                let mut stmt = conn.prepare(
                    "SELECT id, repo_path, kind, title, summary, branches_json, files_json, resolution, created_at
                     FROM trajectories WHERE repo_path = ?1 ORDER BY created_at DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![rp, lim], map_row)?;
                return Ok(rows.filter_map(Result::ok).collect());
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, repo_path, kind, title, summary, branches_json, files_json, resolution, created_at
                     FROM trajectories ORDER BY created_at DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![lim], map_row)?;
                return Ok(rows.filter_map(Result::ok).collect());
            }
        }

        // Sanitize user query into safe FTS5 prefix tokens (prevents FTS5 syntax errors on punctuation)
        let fts_query = sanitize_fts_query(trimmed);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }

        if let Some(rp) = repo_path {
            let mut stmt = conn.prepare(
                "SELECT t.id, t.repo_path, t.kind, t.title, t.summary, t.branches_json, t.files_json, t.resolution, t.created_at
                 FROM trajectories_fts f
                 JOIN trajectories t ON t.id = f.trajectory_id
                 WHERE f.trajectories_fts MATCH ?1 AND t.repo_path = ?2
                 ORDER BY bm25(trajectories_fts), t.created_at DESC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![fts_query, rp, lim], map_row)?;
            Ok(rows.filter_map(Result::ok).collect())
        } else {
            let mut stmt = conn.prepare(
                "SELECT t.id, t.repo_path, t.kind, t.title, t.summary, t.branches_json, t.files_json, t.resolution, t.created_at
                 FROM trajectories_fts f
                 JOIN trajectories t ON t.id = f.trajectory_id
                 WHERE f.trajectories_fts MATCH ?1
                 ORDER BY bm25(trajectories_fts), t.created_at DESC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![fts_query, lim], map_row)?;
            Ok(rows.filter_map(Result::ok).collect())
        }
    }

    pub fn upsert_playbook(&self, pb: &PlaybookRecord) -> AppResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        let patterns_json = serde_json::to_string(&pb.file_patterns)?;
        conn.execute(
            "INSERT INTO playbooks
             (repo_path, slug, title, summary, file_patterns_json, status, hits, skill_path, created_at, last_used_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(repo_path, slug) DO UPDATE SET
               title = excluded.title,
               summary = excluded.summary,
               file_patterns_json = excluded.file_patterns_json,
               status = excluded.status,
               hits = excluded.hits,
               skill_path = excluded.skill_path,
               last_used_at = excluded.last_used_at",
            params![
                pb.repo_path,
                pb.slug,
                pb.title,
                pb.summary,
                patterns_json,
                pb.status.as_str(),
                pb.hits,
                pb.skill_path,
                pb.created_at,
                pb.last_used_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_playbooks(
        &self,
        repo_path: Option<&str>,
        include_archived: bool,
    ) -> AppResult<Vec<PlaybookRecord>> {
        let conn = lock_unpoisoned(&self.conn);
        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<PlaybookRecord> {
            let patterns_s: String = row.get(4)?;
            let status_s: String = row.get(5)?;
            Ok(PlaybookRecord {
                repo_path: row.get(0)?,
                slug: row.get(1)?,
                title: row.get(2)?,
                summary: row.get(3)?,
                file_patterns: serde_json::from_str(&patterns_s).unwrap_or_default(),
                status: PlaybookStatus::from_db(&status_s),
                hits: row.get(6)?,
                skill_path: row.get(7)?,
                created_at: row.get(8)?,
                last_used_at: row.get(9)?,
            })
        };

        let mut all: Vec<PlaybookRecord> = if let Some(rp) = repo_path {
            let mut stmt = conn.prepare(
                "SELECT repo_path, slug, title, summary, file_patterns_json, status, hits, skill_path, created_at, last_used_at
                 FROM playbooks WHERE repo_path = ?1 ORDER BY hits DESC, last_used_at DESC",
            )?;
            let rows = stmt.query_map(params![rp], map_row)?;
            rows.filter_map(Result::ok).collect()
        } else {
            let mut stmt = conn.prepare(
                "SELECT repo_path, slug, title, summary, file_patterns_json, status, hits, skill_path, created_at, last_used_at
                 FROM playbooks ORDER BY hits DESC, last_used_at DESC",
            )?;
            let rows = stmt.query_map([], map_row)?;
            rows.filter_map(Result::ok).collect()
        };

        if !include_archived {
            all.retain(|p| p.status != PlaybookStatus::Archived);
        }
        Ok(all)
    }

    pub fn touch_playbook_hit(&self, repo_path: &str, slug: &str) -> AppResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        conn.execute(
            "UPDATE playbooks SET hits = hits + 1, status = 'Active', last_used_at = ?1
             WHERE repo_path = ?2 AND slug = ?3",
            params![now_rfc3339(), repo_path, slug],
        )?;
        Ok(())
    }

    pub fn update_playbook_status(
        &self,
        repo_path: &str,
        slug: &str,
        status: PlaybookStatus,
        new_skill_path: Option<&str>,
    ) -> AppResult<()> {
        let conn = lock_unpoisoned(&self.conn);
        if let Some(p) = new_skill_path {
            conn.execute(
                "UPDATE playbooks SET status = ?1, skill_path = ?2 WHERE repo_path = ?3 AND slug = ?4",
                params![status.as_str(), p, repo_path, slug],
            )?;
        } else {
            conn.execute(
                "UPDATE playbooks SET status = ?1 WHERE repo_path = ?2 AND slug = ?3",
                params![status.as_str(), repo_path, slug],
            )?;
        }
        Ok(())
    }
}

fn sanitize_fts_query(raw: &str) -> String {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"*", t.replace('"', "")))
        .collect();
    tokens.join(" OR ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_v0_1_0_database_cleanly_to_v2() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("legacy.sqlite3");

        // Create a legacy v0.1.0 database (user_version = 0, no setup_command or test_timeout_secs)
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE repos (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    path TEXT NOT NULL UNIQUE,
                    base_branch TEXT NOT NULL,
                    test_command TEXT NOT NULL,
                    worktree_root TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );
                INSERT INTO repos VALUES ('r-old', 'demo', '/tmp/demo', 'main', 'cargo test', '/tmp/demo.worktrees', '2026-11-27T00:00:00Z');",
            )
            .unwrap();
        }

        // Open with new Store -> must migrate cleanly and preserve old rows!
        let store = Store::open(&db_path).unwrap();
        assert_eq!(store.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);
        let r = store.get_repo("r-old").unwrap();
        assert_eq!(r.name, "demo");
        assert_eq!(r.setup_command, "");
        assert_eq!(r.test_timeout_secs, 300);
    }

    #[test]
    fn store_persists_tasks_enforces_transitions_and_recovers_crashes() {
        let tmp = tempfile::tempdir().unwrap();
        let wt_dir = tmp.path().join("wt-1");
        std::fs::create_dir_all(&wt_dir).unwrap();

        let store = Store::open_in_memory().unwrap();
        let repo = store
            .upsert_repo(&Repo {
                id: "r1".into(),
                name: "demo".into(),
                path: tmp.path().to_string_lossy().into(),
                base_branch: "main".into(),
                test_command: "cargo test".into(),
                setup_command: String::new(),
                test_timeout_secs: 300,
                worktree_root: tmp.path().join("wts").to_string_lossy().into(),
                created_at: "2026-11-27T00:00:00Z".into(),
            })
            .unwrap();

        let t = Task {
            id: "t1".into(),
            repo_id: repo.id.clone(),
            title: "Login".into(),
            prompt: "Add validation".into(),
            branch: "beehaven/t1-login".into(),
            worktree_path: wt_dir.to_string_lossy().into(),
            agent: "generic".into(),
            state: TaskState::Queued,
            backup_patch_path: None,
            last_error: None,
            created_at: "2026-11-27T00:00:00Z".into(),
            updated_at: "2026-11-27T00:00:00Z".into(),
        };
        store.insert_task(&t).unwrap();

        assert!(store
            .transition_task_state("t1", TaskState::Merged, "bad", None, None)
            .is_err());

        let running = store
            .transition_task_state("t1", TaskState::Running, "slot free", None, None)
            .unwrap();
        assert_eq!(running.state, TaskState::Running);

        let (recovered, warnings) = store.reconcile_on_startup().unwrap();
        assert!(warnings.is_empty());
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].state, TaskState::NeedsReview);
    }
}
