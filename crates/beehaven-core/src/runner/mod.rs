use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::error::{AppError, AppResult};
use crate::git::safety::{normalize_existing_path, run_git, scrubbed_env};
use crate::models::TestRun;
use crate::session::kill_process_tree;
use crate::time_util::now_rfc3339;

const PREVIEW_CAP_BYTES: usize = 16 * 1024;
const MAX_DISK_LOG_BYTES: usize = 4 * 1024 * 1024; // 4 MiB hard cap per run log

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    pub setup_command: Option<String>,
    pub shared_cargo_target_dir: Option<std::path::PathBuf>,
    pub port_offset: Option<u16>,
}

/// Executes a repository's configured `test_command` (plus optional `setup_command`) inside `worktree_path`:
/// - Reads raw bytes (never stalls on invalid UTF-8 — Audit 4.1.3)
/// - Streams directly to disk with bounded 4 MiB log cap and 16 KiB rolling RAM preview
/// - Kills the ENTIRE process tree on timeout (`kill_process_tree` — Audit 4.1.2)
/// - Scrubs sensitive host environment variables (Audit 4.2.3)
pub async fn run_test_command<F>(
    task_id: &str,
    worktree_path: &Path,
    test_command: &str,
    logs_dir: &Path,
    timeout: Duration,
    options: &RunOptions,
    mut on_chunk: F,
) -> AppResult<TestRun>
where
    F: FnMut(String) + Send,
{
    let safe_wt = normalize_existing_path(worktree_path)?;
    std::fs::create_dir_all(logs_dir)?;

    let head_out = run_git(&safe_wt, &["rev-parse", "HEAD"])?;
    let commit_sha = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let run_id = uuid::Uuid::new_v4().to_string();
    let started_at = now_rfc3339();
    let timer = Instant::now();
    let log_path = logs_dir.join(format!("test-{task_id}-{run_id}.log"));

    let mut log_file = std::fs::File::create(&log_path)?;
    let mut disk_written: usize = 0;
    let mut preview_ring: VecDeque<u8> = VecDeque::with_capacity(PREVIEW_CAP_BYTES);

    let combined_cmd = match options
        .setup_command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(setup) => {
            #[cfg(windows)]
            {
                format!(
                    "{setup}; if ($LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}; {test_command}"
                )
            }
            #[cfg(not(windows))]
            {
                format!("{setup} && {test_command}")
            }
        }
        None => test_command.to_string(),
    };

    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-Command", &combined_cmd]);
        c.creation_flags(0x0800_0000);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &combined_cmd]);
        c
    };

    cmd.current_dir(&safe_wt)
        .env_clear()
        .envs(scrubbed_env(&[]))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    if let Some(target_dir) = &options.shared_cargo_target_dir {
        let _ = std::fs::create_dir_all(target_dir);
        cmd.env("CARGO_TARGET_DIR", target_dir);
    }
    if let Some(offset) = options.port_offset {
        cmd.env("BEEHAVEN_PORT_OFFSET", offset.to_string());
    }

    let mut child = cmd.spawn().map_err(|e| {
        AppError::with_details(
            "TEST_SPAWN_FAILED",
            format!("Couldn't start test command '{test_command}'."),
            e.to_string(),
        )
    })?;

    let child_pid = child.id();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();

    let mut out_buf = [0u8; 4096];
    let mut err_buf = [0u8; 4096];
    let mut out_done = false;
    let mut err_done = false;
    let mut timed_out = false;

    let record_bytes = |bytes: &[u8],
                        log_f: &mut std::fs::File,
                        written: &mut usize,
                        ring: &mut VecDeque<u8>,
                        cb: &mut F| {
        if *written < MAX_DISK_LOG_BYTES {
            let remaining = MAX_DISK_LOG_BYTES - *written;
            let to_write = bytes.len().min(remaining);
            let _ = log_f.write_all(&bytes[..to_write]);
            *written += to_write;
        }
        for &b in bytes {
            if ring.len() >= PREVIEW_CAP_BYTES {
                ring.pop_front();
            }
            ring.push_back(b);
        }
        cb(String::from_utf8_lossy(bytes).into_owned());
    };

    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);

    while !(out_done && err_done) {
        tokio::select! {
            _ = &mut sleep => {
                timed_out = true;
                if let Some(pid) = child_pid {
                    kill_process_tree(pid);
                }
                let _ = child.kill().await;
                let msg = format!(
                    "\n[Beehaven] Test command timed out after {}s (process tree terminated).\n",
                    timeout.as_secs()
                );
                record_bytes(msg.as_bytes(), &mut log_file, &mut disk_written, &mut preview_ring, &mut on_chunk);
                break;
            }
            read_res = stdout.read(&mut out_buf), if !out_done => {
                match read_res {
                    Ok(0) | Err(_) => out_done = true,
                    Ok(n) => record_bytes(&out_buf[..n], &mut log_file, &mut disk_written, &mut preview_ring, &mut on_chunk),
                }
            }
            read_res = stderr.read(&mut err_buf), if !err_done => {
                match read_res {
                    Ok(0) | Err(_) => err_done = true,
                    Ok(n) => record_bytes(&err_buf[..n], &mut log_file, &mut disk_written, &mut preview_ring, &mut on_chunk),
                }
            }
        }
    }

    let _ = log_file.flush();
    let status = child.wait().await.ok();
    let passed = !timed_out && status.map(|s| s.success()).unwrap_or(false);
    let duration_ms = timer.elapsed().as_millis() as i64;

    let preview_bytes: Vec<u8> = preview_ring.into_iter().collect();
    let output_preview = String::from_utf8_lossy(&preview_bytes).into_owned();

    Ok(TestRun {
        id: run_id,
        task_id: task_id.to_string(),
        commit_sha,
        passed,
        log_path: log_path.to_string_lossy().to_string(),
        output_preview,
        started_at,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::is_pid_alive;

    fn init_repo(dir: &Path) {
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.name", "Tester"],
            vec!["config", "user.email", "t@example.com"],
        ] {
            std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                .output()
                .unwrap();
        }
        std::fs::write(dir.join("a.txt"), "hi\n").unwrap();
        std::process::Command::new("git")
            .current_dir(dir)
            .args(["add", "."])
            .output()
            .unwrap();
        std::process::Command::new("git")
            .current_dir(dir)
            .args(["commit", "-m", "init"])
            .output()
            .unwrap();
    }

    /// Regression test for Audit 4.1.3: Non-UTF-8 test output must NOT stall or fail the runner!
    #[tokio::test]
    async fn handles_non_utf8_output_without_stalling() {
        let tmp = tempfile::tempdir().unwrap();
        init_repo(tmp.path());

        let cmd =
            "node -e \"process.stdout.write(Buffer.from([0x6f, 0x6b, 0xff, 0xfe, 0x80, 0x0a]))\"";
        let run = run_test_command(
            "t-utf8",
            tmp.path(),
            cmd,
            &tmp.path().join("logs"),
            Duration::from_secs(10),
            &RunOptions::default(),
            |_| {},
        )
        .await
        .unwrap();

        assert!(run.passed, "Non-UTF-8 stdout must not fail or stall runner");
        assert!(run.output_preview.contains("ok"));
    }

    /// Regression test for Audit 4.1.2: Test timeout must terminate the ENTIRE grandchild process tree!
    #[tokio::test]
    async fn timeout_kills_entire_grandchild_process_tree() {
        let tmp = tempfile::tempdir().unwrap();
        init_repo(tmp.path());

        let pid_file = tmp.path().join("grandchild.pid");
        let script = format!(
            "const {{ spawn }} = require('child_process'); const fs = require('fs'); \
             const c = spawn(process.execPath, ['-e', 'setInterval(() => {{}}, 1000)'], {{ stdio: 'ignore' }}); \
             fs.writeFileSync('{}', String(c.pid)); setInterval(() => {{}}, 1000);",
            pid_file.to_string_lossy().replace('\\', "\\\\")
        );
        std::fs::write(tmp.path().join("hang.cjs"), script).unwrap();

        let run = run_test_command(
            "t-timeout",
            tmp.path(),
            "node hang.cjs",
            &tmp.path().join("logs"),
            Duration::from_secs(2),
            &RunOptions::default(),
            |_| {},
        )
        .await
        .unwrap();

        assert!(!run.passed, "Timed-out command must fail");
        assert!(run.output_preview.contains("timed out"));

        if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
            if let Ok(gpid) = pid_str.trim().parse::<u32>() {
                tokio::time::sleep(Duration::from_millis(300)).await;
                assert!(
                    !is_pid_alive(gpid),
                    "Grandchild process {gpid} must be terminated on test timeout"
                );
            }
        }
    }
}
