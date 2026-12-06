use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};

use crate::error::{AppError, AppResult};

/// Strict allowlist of git subcommands Beehaven is permitted to run (Audit 4.2.1).
/// Note: `clean`, `reset`, `push`, and `config` are intentionally excluded here.
const ALLOWED_SUBCOMMANDS: &[&str] = &[
    "--version",
    "version",
    "init",
    "rev-parse",
    "status",
    "branch",
    "symbolic-ref",
    "worktree",
    "diff",
    "ls-files",
    "show",
    "log",
    "merge-base",
    "merge-tree",
    "commit-tree",
    "merge",
    "rebase",
    "checkout",
    "switch",
    "update-ref",
    "commit",
    "add",
    "check-ref-format",
];

/// Sensitive environment variable name patterns scrubbed from test runners and generic commands (Audit 4.2.3).
const SENSITIVE_ENV_PATTERNS: &[&str] = &[
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PRIVATE_KEY",
    "CREDENTIAL",
    "AWS_SECRET",
    "AWS_SESSION_TOKEN",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "NPM_TOKEN",
    "PYPI_TOKEN",
    "DOCKER_PASSWORD",
    "DATABASE_URL",
];

/// Returns a scrubbed copy of the current process environment, keeping safe runtime vars
/// plus any explicitly allowlisted keys (e.g. an adapter's own API key).
pub fn scrubbed_env(allow_keys: &[&str]) -> Vec<(String, String)> {
    std::env::vars()
        .filter(|(k, _)| {
            let upper = k.to_ascii_uppercase();
            if allow_keys
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(k))
            {
                return true;
            }
            if upper.starts_with("BEEHAVEN_") {
                return false;
            }
            !SENSITIVE_ENV_PATTERNS.iter().any(|pat| upper.contains(pat))
        })
        .collect()
}

/// Strips Windows `\\?\` extended-length prefix produced by `std::fs::canonicalize`
/// so external CLI tools (`git`, shells, Node, Claude Code) receive standard paths.
pub fn strip_windows_unc(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(stripped) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(stripped);
            }
        }
    }
    path
}

/// Canonicalizes an existing path on disk and strips `\\?\` on Windows.
pub fn normalize_existing_path(path: &Path) -> AppResult<PathBuf> {
    let canon = std::fs::canonicalize(path).map_err(|e| {
        AppError::with_details(
            "INVALID_PATH",
            format!(
                "Path does not exist or cannot be accessed: {}",
                path.display()
            ),
            e.to_string(),
        )
    })?;
    Ok(strip_windows_unc(canon))
}

/// Validates that `candidate` resolves inside `allowed_root`, even if the leaf segment(s)
/// of `candidate` have not been created yet. Rejects `..` parent traversal and root escapes.
pub fn validate_child_path(allowed_root: &Path, candidate: &Path) -> AppResult<PathBuf> {
    let canon_root = normalize_existing_path(allowed_root)?;

    for comp in candidate.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(AppError::user(
                "PATH_TRAVERSAL",
                "Path cannot contain parent directory ('..') segments.",
            ));
        }
    }

    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canon_root.join(candidate)
    };

    let mut existing = joined.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        if let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) {
            tail.push(name.to_os_string());
            existing = parent;
        } else {
            return Err(AppError::user(
                "INVALID_PATH",
                format!("Cannot resolve ancestor for {}", joined.display()),
            ));
        }
    }

    let mut resolved = normalize_existing_path(existing)?;
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }

    if !resolved.starts_with(&canon_root) {
        return Err(AppError::with_details(
            "PATH_OUTSIDE_ROOT",
            "Refused access to a path outside the repository or worktree root.",
            format!(
                "Resolved '{}' is outside '{}'",
                resolved.display(),
                canon_root.display()
            ),
        ));
    }

    Ok(resolved)
}

/// Converts a task title into a safe lowercase ASCII slug for folder and branch names.
pub fn slugify(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 36 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "task".to_string()
    } else {
        trimmed
    }
}

/// Validates a git branch / ref name against leading-dash flag injection and `git check-ref-format` (Audit 4.2.1).
pub fn validate_ref_name(repo_path: &Path, ref_name: &str) -> AppResult<()> {
    let trimmed = ref_name.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || trimmed.contains("@{")
        || trimmed.contains('\0')
        || trimmed.chars().any(|c| c.is_whitespace())
    {
        return Err(AppError::user(
            "INVALID_REF_NAME",
            format!("Invalid or unsafe Git ref name: '{ref_name}'."),
        ));
    }
    let out = run_git(
        repo_path,
        &["check-ref-format", "--allow-onelevel", trimmed],
    )?;
    if !out.status.success() {
        return Err(AppError::user(
            "INVALID_REF_NAME",
            format!("Git rejected ref name '{ref_name}' as invalid."),
        ));
    }
    Ok(())
}

/// Validates git arguments against Beehaven's subcommand allowlist and per-subcommand flag blocklist (Audit 4.2.1).
pub fn validate_git_args(args: &[&str]) -> AppResult<()> {
    let Some(&sub) = args.first() else {
        return Err(AppError::user("GIT_ARGS_EMPTY", "Empty git command."));
    };

    if !ALLOWED_SUBCOMMANDS.contains(&sub) {
        return Err(AppError::with_details(
            "GIT_FORBIDDEN_SUBCOMMAND",
            format!("Git subcommand '{sub}' is not permitted by Beehaven safety guards."),
            format!("Args: {args:?}"),
        ));
    }

    let rest = &args[1..];

    // Block dangerous flags on allowlisted subcommands that can execute arbitrary commands or write arbitrary files
    match sub {
        "rebase" => {
            for arg in rest {
                if *arg == "--exec"
                    || *arg == "-x"
                    || arg.starts_with("--exec=")
                    || arg.starts_with("-x")
                {
                    return Err(AppError::user(
                        "GIT_FORBIDDEN_REBASE_EXEC",
                        "git rebase --exec / -x is forbidden by Beehaven safety guards.",
                    ));
                }
            }
        }
        "diff" | "show" | "log" => {
            for arg in rest {
                if *arg == "--output"
                    || arg.starts_with("--output=")
                    || *arg == "--ext-diff"
                    || *arg == "--textconv"
                    || *arg == "--no-index"
                {
                    return Err(AppError::user(
                        "GIT_FORBIDDEN_DIFF_FLAG",
                        format!(
                            "Flag '{arg}' is forbidden on 'git {sub}' by Beehaven safety guards."
                        ),
                    ));
                }
            }
        }
        "checkout" | "switch" => {
            for arg in rest {
                if *arg == "-f" || *arg == "--force" || *arg == "-m" || *arg == "--merge" {
                    return Err(AppError::user(
                        "GIT_FORBIDDEN_FORCE_CHECKOUT",
                        format!(
                            "Flag '{arg}' is forbidden on 'git {sub}' by Beehaven safety guards."
                        ),
                    ));
                }
            }
        }
        _ => {}
    }

    Ok(())
}

/// Runs `git` inside `cwd` with safety validation, non-interactive env, and UTF-8 paths.
pub fn run_git(cwd: &Path, args: &[&str]) -> AppResult<Output> {
    validate_git_args(args)?;
    let safe_cwd = normalize_existing_path(cwd)?;

    let mut cmd = Command::new("git");
    cmd.current_dir(&safe_cwd)
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C.UTF-8");

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    cmd.output().map_err(|e| {
        AppError::with_details(
            "GIT_EXEC_FAILED",
            "Couldn't run git. Make sure Git 2.38 or newer is installed and on your PATH.",
            e.to_string(),
        )
    })
}

/// Scoped helper strictly for setting `user.name` and `user.email` inside a newly initialized
/// local practice sandbox repo, keeping general `git config` out of `ALLOWED_SUBCOMMANDS`.
pub fn set_sandbox_git_identity(repo_dir: &Path, name: &str, email: &str) -> AppResult<()> {
    let safe_cwd = normalize_existing_path(repo_dir)?;
    for (key, val) in [("user.name", name), ("user.email", email)] {
        let mut cmd = Command::new("git");
        cmd.current_dir(&safe_cwd)
            .args(["config", "--local", key, val])
            .env("GIT_TERMINAL_PROMPT", "0");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let out = cmd.output()?;
        if !out.status.success() {
            return Err(AppError::with_details(
                "GIT_IDENTITY_FAILED",
                format!("Failed to set local sandbox {key}."),
                String::from_utf8_lossy(&out.stderr).to_string(),
            ));
        }
    }
    Ok(())
}

/// Explicit opt-in non-force push helper (Section 5.2).
/// Strictly forbids `--force`, `-f`, `--force-with-lease`, and `+refspec` prefixes.
pub fn run_git_safe_push(repo_path: &Path, remote: &str, branch: &str) -> AppResult<String> {
    if remote.trim().is_empty() || remote.starts_with('-') || remote.contains(char::is_whitespace) {
        return Err(AppError::user(
            "INVALID_REMOTE",
            format!("Invalid remote name '{remote}'."),
        ));
    }
    if branch.starts_with('+') || branch.contains(':') {
        return Err(AppError::user(
            "FORBIDDEN_FORCE_REFSPEC",
            "Force refspecs ('+' or ':') are forbidden by Beehaven safety guards.",
        ));
    }
    validate_ref_name(repo_path, branch)?;

    let safe_cwd = normalize_existing_path(repo_path)?;
    let mut cmd = Command::new("git");
    cmd.current_dir(&safe_cwd)
        .args(["push", "--set-upstream", remote, "--", branch])
        .env("GIT_TERMINAL_PROMPT", "0");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(AppError::with_details(
            "GIT_PUSH_FAILED",
            format!("Non-force push of '{branch}' to '{remote}' failed."),
            String::from_utf8_lossy(&out.stderr).to_string(),
        ));
    }
    Ok(format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

/// Parses `git --version` and verifies `major > 2 || (major == 2 && minor >= 38)`.
pub fn check_git_version() -> AppResult<(String, bool)> {
    let mut cmd = Command::new("git");
    cmd.arg("--version");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| {
        AppError::with_details(
            "GIT_MISSING",
            "Git is not installed or not on your PATH. Install Git 2.38 or newer.",
            e.to_string(),
        )
    })?;
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let ok = parse_git_version_at_least_2_38(&raw);
    Ok((raw, ok))
}

pub fn parse_git_version_at_least_2_38(version_output: &str) -> bool {
    for token in version_output.split_whitespace() {
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() >= 2 {
            if let (Ok(major), Ok(minor)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) {
                return major > 2 || (major == 2 && minor >= 38);
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_git_versions_accurately() {
        assert!(parse_git_version_at_least_2_38(
            "git version 2.50.1.windows.1"
        ));
        assert!(parse_git_version_at_least_2_38("git version 2.38.0"));
        assert!(parse_git_version_at_least_2_38("git version 3.0.0"));
        assert!(!parse_git_version_at_least_2_38("git version 2.37.4"));
        assert!(!parse_git_version_at_least_2_38("git version 1.9.5"));
    }

    #[test]
    fn blocks_forbidden_subcommands_and_dangerous_flags_on_allowlisted_commands() {
        // Disallowed subcommands
        assert!(validate_git_args(&["clean", "-fd"]).is_err());
        assert!(validate_git_args(&["push", "--force"]).is_err());
        assert!(validate_git_args(&["reset", "--hard", "HEAD"]).is_err());
        assert!(validate_git_args(&["config", "core.sshCommand", "evil"]).is_err());

        // Dangerous flags on allowlisted subcommands (Audit 4.2.1)
        assert!(validate_git_args(&["rebase", "--exec", "whoami", "main"]).is_err());
        assert!(validate_git_args(&["rebase", "-x", "whoami", "main"]).is_err());
        assert!(validate_git_args(&["diff", "--output=/tmp/pwn", "HEAD"]).is_err());
        assert!(validate_git_args(&["diff", "--ext-diff", "HEAD"]).is_err());
        assert!(validate_git_args(&["checkout", "-f", "main"]).is_err());
        assert!(validate_git_args(&["switch", "--force", "main"]).is_err());

        // Safe allowlisted operations
        assert!(validate_git_args(&["worktree", "list", "--porcelain"]).is_ok());
        assert!(validate_git_args(&["merge-tree", "--write-tree", "-z", "a", "b"]).is_ok());
        assert!(validate_git_args(&["commit-tree", "abc123", "-p", "a", "-p", "b"]).is_ok());
    }

    #[test]
    fn validates_ref_names_against_flag_injection() {
        let tmp = tempfile::tempdir().unwrap();
        let _ = run_git(tmp.path(), &["init", "-b", "main"]).unwrap();
        assert!(validate_ref_name(tmp.path(), "main").is_ok());
        assert!(validate_ref_name(tmp.path(), "beehaven/t1-login").is_ok());
        assert!(validate_ref_name(tmp.path(), "--orphan").is_err());
        assert!(validate_ref_name(tmp.path(), "-f").is_err());
        assert!(validate_ref_name(tmp.path(), "a..b").is_err());
        assert!(validate_ref_name(tmp.path(), "bad ref").is_err());
    }

    #[test]
    fn blocks_path_traversal_outside_root() {
        let tmp = tempfile::tempdir().unwrap();
        let inside = validate_child_path(tmp.path(), Path::new("task-1")).unwrap();
        assert!(inside.starts_with(normalize_existing_path(tmp.path()).unwrap()));
        assert!(validate_child_path(tmp.path(), Path::new("../escape")).is_err());
    }
}
