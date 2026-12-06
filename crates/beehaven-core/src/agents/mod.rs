use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Semaphore};

use crate::error::AppResult;
use crate::git::safety::run_git;
use crate::models::{AgentInfo, Task, TaskState};
use crate::session::CommandSpec;
use crate::sync_util::lock_unpoisoned;

const MAX_HOOK_LINE_BYTES: u64 = 4096;
const HOOK_READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONCURRENT_HOOK_CONNECTIONS: usize = 32;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookMessage {
    pub token: String,
    pub task_id: String,
    pub event: String,
    #[serde(default)]
    pub detail: serde_json::Value,
}

#[derive(Debug, Clone)]
pub enum AgentSignal {
    HookEvent(String),
    SilenceTimeout,
    Exited(Option<i32>),
}

/// Generates a true 256-bit cryptographically random hex token from the OS CSPRNG (Audit 4.2.2).
pub fn generate_task_token() -> String {
    let mut bytes = [0u8; 32];
    if getrandom::fill(&mut bytes).is_err() {
        // Fallback only if OS entropy unexpectedly fails
        let u1 = uuid::Uuid::new_v4();
        let u2 = uuid::Uuid::new_v4();
        return format!("{}{}", u1.simple(), u2.simple());
    }
    let mut hex = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Per-task hook token registry (Audit 4.2.2): each task receives its own 256-bit secret so
/// Agent A can NEVER forge a hook event for Agent B.
#[derive(Clone, Default)]
pub struct HookTokenRegistry {
    tokens: Arc<Mutex<HashMap<String, String>>>,
}

impl HookTokenRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue_token(&self, task_id: &str) -> String {
        let token = generate_task_token();
        lock_unpoisoned(&self.tokens).insert(task_id.to_string(), token.clone());
        token
    }

    pub fn revoke_token(&self, task_id: &str) {
        lock_unpoisoned(&self.tokens).remove(task_id);
    }

    pub fn verify(&self, task_id: &str, provided_token: &str) -> bool {
        let guard = lock_unpoisoned(&self.tokens);
        match guard.get(task_id) {
            Some(expected) => constant_time_eq(expected, provided_token),
            None => false,
        }
    }
}

/// Config-driven agent definition loadable from `<data_dir>/agents.json` (Section 5.3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomAgentConfig {
    pub id: String,
    pub name: String,
    pub program: String,
    #[serde(default)]
    pub version_arg: Option<String>,
    #[serde(default)]
    pub args_prefix: Vec<String>,
    #[serde(default)]
    pub pass_prompt_as_arg: bool,
}

/// Unified interface hiding CLI differences behind one adapter per agent.
pub trait AgentAdapter: Send + Sync {
    fn id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn supports_hooks(&self) -> bool;
    fn detect(&self) -> Option<String>;
    fn command(&self, task: &Task, hook_port: u16, task_token: &str) -> CommandSpec;
    fn prepare(&self, worktree: &Path, task: &Task, hook_port: u16) -> AppResult<()>;
    fn interpret(&self, signal: &AgentSignal) -> Option<TaskState>;
}

fn detect_cli_version(program: &str, version_arg: &str) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.arg(version_arg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if out.status.success() {
        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !raw.is_empty() {
            Some(raw)
        } else {
            Some("installed".to_string())
        }
    } else {
        None
    }
}

pub struct ClaudeCodeAdapter;

impl AgentAdapter for ClaudeCodeAdapter {
    fn id(&self) -> &str {
        "claude"
    }

    fn display_name(&self) -> &str {
        "Claude Code"
    }

    fn supports_hooks(&self) -> bool {
        true
    }

    fn detect(&self) -> Option<String> {
        detect_cli_version("claude", "--version")
    }

    fn command(&self, task: &Task, hook_port: u16, task_token: &str) -> CommandSpec {
        let mut args = Vec::new();
        let trimmed = task.prompt.trim();
        if !trimmed.is_empty() {
            // Audit 4.2.4: guard prompts starting with '-' so they are never parsed as CLI flags!
            if trimmed.starts_with('-') {
                args.push("--".to_string());
            }
            args.push(trimmed.to_string());
        }
        CommandSpec {
            program: "claude".to_string(),
            args,
            env: vec![
                ("BEEHAVEN_TASK_ID".into(), task.id.clone()),
                ("BEEHAVEN_HOOK_PORT".into(), hook_port.to_string()),
                ("BEEHAVEN_HOOK_TOKEN".into(), task_token.to_string()),
            ],
            cwd: Path::new(&task.worktree_path).to_path_buf(),
        }
    }

    /// Writes `.claude/settings.local.json` with `Notification` and `Stop` hooks pointing to
    /// `beehaven --beehaven-hook <port> <task_id> <event>` — NO plaintext token on CLI or in JSON!
    /// The per-task token is read from `BEEHAVEN_HOOK_TOKEN` in the process environment (Audit 4.2.2).
    fn prepare(&self, worktree: &Path, task: &Task, hook_port: u16) -> AppResult<()> {
        let claude_dir = worktree.join(".claude");
        std::fs::create_dir_all(&claude_dir)?;

        let exe_path = std::env::current_exe()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| "beehaven".to_string());

        let notify_cmd = format!(
            "\"{exe_path}\" --beehaven-hook {hook_port} {} Notification",
            task.id
        );
        let stop_cmd = format!(
            "\"{exe_path}\" --beehaven-hook {hook_port} {} Stop",
            task.id
        );

        let settings = serde_json::json!({
            "hooks": {
                "Notification": [
                    {
                        "matcher": "",
                        "hooks": [
                            { "type": "command", "command": notify_cmd }
                        ]
                    }
                ],
                "Stop": [
                    {
                        "matcher": "",
                        "hooks": [
                            { "type": "command", "command": stop_cmd }
                        ]
                    }
                ]
            }
        });

        std::fs::write(
            claude_dir.join("settings.local.json"),
            serde_json::to_string_pretty(&settings)?,
        )?;

        if let Ok(out) = run_git(worktree, &["rev-parse", "--git-path", "info/exclude"]) {
            if out.status.success() {
                let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
                let exclude_path = if Path::new(&raw).is_absolute() {
                    Path::new(&raw).to_path_buf()
                } else {
                    worktree.join(raw)
                };
                if let Some(parent) = exclude_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let existing = std::fs::read_to_string(&exclude_path).unwrap_or_default();
                if !existing.contains(".claude/settings.local.json") {
                    let mut updated = existing;
                    if !updated.ends_with('\n') && !updated.is_empty() {
                        updated.push('\n');
                    }
                    updated.push_str(".claude/settings.local.json\n");
                    let _ = std::fs::write(&exclude_path, updated);
                }
            }
        }

        Ok(())
    }

    fn interpret(&self, signal: &AgentSignal) -> Option<TaskState> {
        match signal {
            AgentSignal::HookEvent(ev) if ev.eq_ignore_ascii_case("Notification") => {
                Some(TaskState::WaitingForYou)
            }
            AgentSignal::HookEvent(ev) if ev.eq_ignore_ascii_case("Stop") => {
                Some(TaskState::NeedsReview)
            }
            AgentSignal::HookEvent(_) => None,
            AgentSignal::Exited(Some(0)) => Some(TaskState::NeedsReview),
            AgentSignal::Exited(Some(_)) => Some(TaskState::Failed),
            AgentSignal::Exited(None) => Some(TaskState::NeedsReview),
            AgentSignal::SilenceTimeout => None,
        }
    }
}

/// Config-driven CLI adapter supporting Codex, Gemini CLI, OpenCode, and user `agents.json` entries (Section 5.3).
pub struct ConfigurableCliAdapter {
    pub config: CustomAgentConfig,
}

impl AgentAdapter for ConfigurableCliAdapter {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn display_name(&self) -> &str {
        &self.config.name
    }

    fn supports_hooks(&self) -> bool {
        false
    }

    fn detect(&self) -> Option<String> {
        detect_cli_version(
            &self.config.program,
            self.config.version_arg.as_deref().unwrap_or("--version"),
        )
    }

    fn command(&self, task: &Task, hook_port: u16, task_token: &str) -> CommandSpec {
        let mut args = self.config.args_prefix.clone();
        let trimmed = task.prompt.trim();
        if self.config.pass_prompt_as_arg && !trimmed.is_empty() {
            if trimmed.starts_with('-') {
                args.push("--".to_string());
            }
            args.push(trimmed.to_string());
        }
        CommandSpec {
            program: self.config.program.clone(),
            args,
            env: vec![
                ("BEEHAVEN_TASK_ID".into(), task.id.clone()),
                ("BEEHAVEN_PROMPT".into(), task.prompt.clone()),
                ("BEEHAVEN_HOOK_PORT".into(), hook_port.to_string()),
                ("BEEHAVEN_HOOK_TOKEN".into(), task_token.to_string()),
            ],
            cwd: Path::new(&task.worktree_path).to_path_buf(),
        }
    }

    fn prepare(&self, _worktree: &Path, _task: &Task, _hook_port: u16) -> AppResult<()> {
        Ok(())
    }

    fn interpret(&self, signal: &AgentSignal) -> Option<TaskState> {
        match signal {
            AgentSignal::HookEvent(ev) if ev.eq_ignore_ascii_case("Notification") => {
                Some(TaskState::WaitingForYou)
            }
            AgentSignal::HookEvent(ev) if ev.eq_ignore_ascii_case("Stop") => {
                Some(TaskState::NeedsReview)
            }
            AgentSignal::HookEvent(_) => None,
            AgentSignal::SilenceTimeout => Some(TaskState::WaitingForYou),
            AgentSignal::Exited(Some(0)) => Some(TaskState::NeedsReview),
            AgentSignal::Exited(Some(_)) => Some(TaskState::Failed),
            AgentSignal::Exited(None) => Some(TaskState::NeedsReview),
        }
    }
}

pub struct GenericShellAdapter;

impl AgentAdapter for GenericShellAdapter {
    fn id(&self) -> &str {
        "generic"
    }

    fn display_name(&self) -> &str {
        "Interactive Shell / Custom CLI"
    }

    fn supports_hooks(&self) -> bool {
        false
    }

    fn detect(&self) -> Option<String> {
        #[cfg(windows)]
        {
            Some("PowerShell (Built-in)".to_string())
        }
        #[cfg(not(windows))]
        {
            Some(std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string()))
        }
    }

    fn command(&self, task: &Task, hook_port: u16, task_token: &str) -> CommandSpec {
        if let Some(custom_cmd) = task.agent.strip_prefix("custom:") {
            #[cfg(windows)]
            let (prog, args) = (
                "powershell.exe".to_string(),
                vec![
                    "-NoLogo".to_string(),
                    "-Command".to_string(),
                    custom_cmd.to_string(),
                ],
            );
            #[cfg(not(windows))]
            let (prog, args) = (
                "/bin/sh".to_string(),
                vec!["-c".to_string(), custom_cmd.to_string()],
            );
            return CommandSpec {
                program: prog,
                args,
                env: vec![
                    ("BEEHAVEN_TASK_ID".into(), task.id.clone()),
                    ("BEEHAVEN_PROMPT".into(), task.prompt.clone()),
                    ("BEEHAVEN_HOOK_PORT".into(), hook_port.to_string()),
                    ("BEEHAVEN_HOOK_TOKEN".into(), task_token.to_string()),
                ],
                cwd: Path::new(&task.worktree_path).to_path_buf(),
            };
        }

        #[cfg(windows)]
        let (program, args) = ("powershell.exe".to_string(), vec!["-NoLogo".to_string()]);
        #[cfg(not(windows))]
        let (program, args) = (
            std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string()),
            vec![],
        );

        CommandSpec {
            program,
            args,
            env: vec![
                ("BEEHAVEN_TASK_ID".into(), task.id.clone()),
                ("BEEHAVEN_PROMPT".into(), task.prompt.clone()),
                ("BEEHAVEN_HOOK_PORT".into(), hook_port.to_string()),
                ("BEEHAVEN_HOOK_TOKEN".into(), task_token.to_string()),
            ],
            cwd: Path::new(&task.worktree_path).to_path_buf(),
        }
    }

    fn prepare(&self, _worktree: &Path, _task: &Task, _hook_port: u16) -> AppResult<()> {
        Ok(())
    }

    fn interpret(&self, signal: &AgentSignal) -> Option<TaskState> {
        match signal {
            AgentSignal::HookEvent(ev) if ev.eq_ignore_ascii_case("Notification") => {
                Some(TaskState::WaitingForYou)
            }
            AgentSignal::HookEvent(ev) if ev.eq_ignore_ascii_case("Stop") => {
                Some(TaskState::NeedsReview)
            }
            AgentSignal::HookEvent(_) => None,
            AgentSignal::SilenceTimeout => Some(TaskState::WaitingForYou),
            AgentSignal::Exited(Some(0)) => Some(TaskState::NeedsReview),
            AgentSignal::Exited(Some(_)) => Some(TaskState::Failed),
            AgentSignal::Exited(None) => Some(TaskState::NeedsReview),
        }
    }
}

fn builtin_cli_configs() -> Vec<CustomAgentConfig> {
    vec![
        CustomAgentConfig {
            id: "codex".into(),
            name: "OpenAI Codex CLI".into(),
            program: "codex".into(),
            version_arg: Some("--version".into()),
            args_prefix: vec![],
            pass_prompt_as_arg: true,
        },
        CustomAgentConfig {
            id: "gemini".into(),
            name: "Gemini CLI".into(),
            program: "gemini".into(),
            version_arg: Some("--version".into()),
            args_prefix: vec![],
            pass_prompt_as_arg: true,
        },
        CustomAgentConfig {
            id: "opencode".into(),
            name: "OpenCode".into(),
            program: "opencode".into(),
            version_arg: Some("--version".into()),
            args_prefix: vec![],
            pass_prompt_as_arg: false,
        },
    ]
}

pub fn load_extra_agent_configs(data_dir: Option<&Path>) -> Vec<CustomAgentConfig> {
    let mut configs = builtin_cli_configs();
    if let Some(dir) = data_dir {
        let path = dir.join("agents.json");
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(user_configs) = serde_json::from_str::<Vec<CustomAgentConfig>>(&text) {
                for cfg in user_configs {
                    if let Some(existing) = configs.iter_mut().find(|c| c.id == cfg.id) {
                        *existing = cfg;
                    } else {
                        configs.push(cfg);
                    }
                }
            }
        }
    }
    configs
}

pub fn get_adapter(agent_id: &str) -> Box<dyn AgentAdapter> {
    get_adapter_with_dir(agent_id, None)
}

pub fn get_adapter_with_dir(agent_id: &str, data_dir: Option<&Path>) -> Box<dyn AgentAdapter> {
    if agent_id == "claude" {
        return Box::new(ClaudeCodeAdapter);
    }
    for cfg in load_extra_agent_configs(data_dir) {
        if cfg.id == agent_id {
            return Box::new(ConfigurableCliAdapter { config: cfg });
        }
    }
    Box::new(GenericShellAdapter)
}

pub fn detect_all_agents() -> Vec<AgentInfo> {
    detect_all_agents_with_dir(None)
}

pub fn detect_all_agents_with_dir(data_dir: Option<&Path>) -> Vec<AgentInfo> {
    let mut adapters: Vec<Box<dyn AgentAdapter>> = vec![Box::new(ClaudeCodeAdapter)];
    for cfg in load_extra_agent_configs(data_dir) {
        adapters.push(Box::new(ConfigurableCliAdapter { config: cfg }));
    }
    adapters.push(Box::new(GenericShellAdapter));

    adapters
        .into_iter()
        .map(|a| {
            let ver = a.detect();
            AgentInfo {
                id: a.id().to_string(),
                name: a.display_name().to_string(),
                installed: ver.is_some(),
                version: ver,
                supports_hooks: a.supports_hooks(),
            }
        })
        .collect()
}

/// Hardened local-only (`127.0.0.1:0`) authenticated TCP hook listener (Audit 4.2.2):
/// - Per-task 256-bit OS CSPRNG tokens via `HookTokenRegistry`
/// - `4 KiB` max payload cap per connection
/// - `2s` read timeout per connection
/// - Bounded concurrency semaphore (`32` max simultaneous connections)
pub async fn start_hook_listener(
    registry: HookTokenRegistry,
    hook_tx: mpsc::UnboundedSender<HookMessage>,
) -> AppResult<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_HOOK_CONNECTIONS));

    tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            let Ok(permit) = sem.clone().try_acquire_owned() else {
                drop(stream);
                continue;
            };
            let reg = registry.clone();
            let tx = hook_tx.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let mut reader = tokio::io::BufReader::new(stream.take(MAX_HOOK_LINE_BYTES + 1));
                let mut line = String::new();
                let read_res =
                    tokio::time::timeout(HOOK_READ_TIMEOUT, reader.read_line(&mut line)).await;
                if let Ok(Ok(n)) = read_res {
                    if n == 0 || (n as u64) > MAX_HOOK_LINE_BYTES {
                        return;
                    }
                    if let Ok(msg) = serde_json::from_str::<HookMessage>(line.trim()) {
                        if reg.verify(&msg.task_id, &msg.token) {
                            let _ = tx.send(msg);
                        }
                    }
                }
            });
        }
    });

    Ok(port)
}

/// Fast non-GUI helper invoked when the binary is launched as:
/// `beehaven --beehaven-hook <port> <task_id> <event>` (reading `BEEHAVEN_HOOK_TOKEN` from env),
/// or legacy 4-arg form `beehaven --beehaven-hook <port> <token> <task_id> <event>`.
pub fn try_handle_cli_hook_from_args() -> bool {
    let args: Vec<String> = std::env::args().collect();
    let Some(pos) = args.iter().position(|a| a == "--beehaven-hook") else {
        return false;
    };
    let remaining = &args[pos + 1..];
    let (port, token, task_id, event) = if remaining.len() >= 4 {
        let Ok(p) = remaining[0].parse::<u16>() else {
            return true;
        };
        (
            p,
            remaining[1].clone(),
            remaining[2].clone(),
            remaining[3].clone(),
        )
    } else if remaining.len() >= 3 {
        let Ok(p) = remaining[0].parse::<u16>() else {
            return true;
        };
        let env_token = std::env::var("BEEHAVEN_HOOK_TOKEN").unwrap_or_default();
        (p, env_token, remaining[1].clone(), remaining[2].clone())
    } else {
        return true;
    };

    if port == 0 || token.is_empty() {
        return true;
    }

    let mut detail = serde_json::Value::Null;
    if !atty_stdin_heuristic() {
        let stdin = std::io::stdin();
        let mut first_line = String::new();
        if BufReader::new(stdin.lock())
            .read_line(&mut first_line)
            .is_ok()
        {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&first_line) {
                detail = parsed;
            }
        }
    }

    let msg = HookMessage {
        token,
        task_id,
        event,
        detail,
    };
    if let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) {
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        if let Ok(serialized) = serde_json::to_string(&msg) {
            let _ = stream.write_all(format!("{serialized}\n").as_bytes());
            let _ = stream.flush();
        }
    }
    true
}

fn atty_stdin_heuristic() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{SessionCallbackEvent, SessionManager};
    use std::path::PathBuf;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn per_task_tokens_block_cross_task_forgery_and_oversized_payloads() {
        let (hook_tx, mut hook_rx) = mpsc::unbounded_channel();
        let registry = HookTokenRegistry::new();
        let token_a = registry.issue_token("t-hook");
        let token_b = registry.issue_token("t-other");
        assert_eq!(token_a.len(), 64); // 256 bits hex
        assert_ne!(token_a, token_b);

        let port = start_hook_listener(registry.clone(), hook_tx)
            .await
            .unwrap();

        // 1. Cross-task forgery: token_b trying to spoof t-hook MUST be rejected!
        {
            let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let forged = format!(
                "{{\"token\":\"{token_b}\",\"task_id\":\"t-hook\",\"event\":\"Notification\"}}\n"
            );
            s.write_all(forged.as_bytes()).await.unwrap();
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(120), hook_rx.recv())
                .await
                .is_err(),
            "Cross-task token forgery must be rejected"
        );

        // 2. Oversized payload (> 4 KiB) MUST be rejected!
        {
            let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let giant = "x".repeat(6000);
            let payload = format!(
                "{{\"token\":\"{token_a}\",\"task_id\":\"t-hook\",\"event\":\"Notification\",\"detail\":\"{giant}\"}}\n"
            );
            let _ = s.write_all(payload.as_bytes()).await;
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(120), hook_rx.recv())
                .await
                .is_err(),
            "Oversized >4KiB hook payload must be rejected"
        );

        // 3. Valid per-task token from fake-agent PTY succeeds!
        let tmp = tempfile::tempdir().unwrap();
        let mgr = SessionManager::new(tmp.path().join("logs"));
        let (pty_tx, mut pty_rx) = mpsc::unbounded_channel();
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("tests")
            .join("fixtures")
            .join("fake-agent.mjs");

        mgr.spawn_session(
            "t-hook".into(),
            "s-hook".into(),
            CommandSpec {
                program: "node".into(),
                args: vec![script.to_string_lossy().into(), "ask-hook".into()],
                env: vec![
                    ("BEEHAVEN_HOOK_PORT".into(), port.to_string()),
                    ("BEEHAVEN_HOOK_TOKEN".into(), token_a.clone()),
                    ("BEEHAVEN_TASK_ID".into(), "t-hook".into()),
                ],
                cwd: tmp.path().to_path_buf(),
            },
            80,
            24,
            None,
            pty_tx,
        )
        .unwrap();

        let msg1 = tokio::time::timeout(Duration::from_secs(5), hook_rx.recv())
            .await
            .expect("timed out waiting for Notification hook")
            .unwrap();
        assert_eq!(msg1.task_id, "t-hook");
        assert_eq!(msg1.event, "Notification");

        mgr.write_input("t-hook", "yes\r\n").unwrap();

        let msg2 = tokio::time::timeout(Duration::from_secs(5), hook_rx.recv())
            .await
            .expect("timed out waiting for Stop hook")
            .unwrap();
        assert_eq!(msg2.event, "Stop");

        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(ev) = pty_rx.recv().await {
                if matches!(ev, SessionCallbackEvent::Exited { .. }) {
                    break;
                }
            }
        })
        .await;
    }

    #[test]
    fn claude_adapter_guards_leading_dash_prompts() {
        let task = Task {
            id: "t1".into(),
            repo_id: "r1".into(),
            title: "Test".into(),
            prompt: "--help do not treat as flag".into(),
            branch: "beehaven/t1".into(),
            worktree_path: ".".into(),
            agent: "claude".into(),
            state: TaskState::Queued,
            backup_patch_path: None,
            last_error: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let spec = ClaudeCodeAdapter.command(&task, 9999, "tok");
        assert_eq!(spec.args[0], "--");
        assert_eq!(spec.args[1], "--help do not treat as flag");
    }
}
