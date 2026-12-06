mod mcp;

use std::path::PathBuf;
use std::process::ExitCode;

use beehaven_core::git::conflict::{forecast_pair, MergeTreeOutcome};
use beehaven_core::guac::probe_guacd;
use beehaven_core::learning::{distill_playbook, run_curator};
use beehaven_core::models::PlannedTaskInput;
use beehaven_core::planner::plan_conflict_aware_waves;
use beehaven_core::resolver::{resolve_conflict_proposal, ResolveOptions};
use beehaven_core::store::Store;
use beehaven_core::tamper::check_branch_tampering;
use beehaven_core::verify::{render_verify_markdown, verify_branches, VerifyOptions};

fn open_cli_store() -> Option<Store> {
    let base = std::env::var_os("BEEHAVEN_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("beehaven-cli-data"));
    let _ = std::fs::create_dir_all(&base);
    Store::open(&base.join("beehaven.sqlite3")).ok()
}

fn print_usage() {
    eprintln!(
        "Beehaven CLI v{} — Verified Integration Engine for AI-Written Code\n\n\
         USAGE:\n\
           beehaven-cli forecast <repo> <branchA> <branchB> [...]\n\
           beehaven-cli verify   <repo> <branchA> <branchB> [...] --test-cmd <cmd> [--base main] [--setup-cmd <cmd>] [--timeout 300] [--all-pairs] [--format json|markdown]\n\
           beehaven-cli guard    <repo> <branch> [--base main] [--allow <prefix>]\n\
           beehaven-cli resolve  <repo> <branchA> <branchB> --test-cmd <cmd> [--base main] [--agent-cmd <cmd>] [--max-diff-lines 500]\n\
           beehaven-cli plan     --tasks-json '<json-array>'\n\
           beehaven-cli recall   <query> [--repo <path>] [--limit 10]\n\
           beehaven-cli playbooks <list|distill|curate> <repo> [...]\n\
           beehaven-cli guac-check [--host 127.0.0.1] [--port 4822]\n\
           beehaven-cli mcp      (starts stdio JSON-RPC 2.0 MCP server — 9 tools)\n",
        env!("CARGO_PKG_VERSION")
    );
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(sub) = args.first().map(String::as_str) else {
        print_usage();
        return ExitCode::from(2);
    };

    match sub {
        "-h" | "--help" | "help" => {
            print_usage();
            ExitCode::SUCCESS
        }
        "-V" | "--version" => {
            println!("beehaven-cli {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "mcp" => {
            mcp::run_mcp_stdio_server().await;
            ExitCode::SUCCESS
        }
        "forecast" => cmd_forecast(&args[1..]),
        "verify" => cmd_verify(&args[1..]).await,
        "guard" => cmd_guard(&args[1..]),
        "resolve" => cmd_resolve(&args[1..]).await,
        "plan" => cmd_plan(&args[1..]),
        "recall" => cmd_recall(&args[1..]),
        "playbooks" => cmd_playbooks(&args[1..]),
        "guac-check" => cmd_guac_check(&args[1..]).await,
        other => {
            eprintln!("Unknown subcommand: '{other}'");
            print_usage();
            ExitCode::from(2)
        }
    }
}

fn cmd_forecast(args: &[String]) -> ExitCode {
    if args.len() < 3 {
        eprintln!("Usage: beehaven-cli forecast <repo> <branchA> <branchB> [...]");
        return ExitCode::from(2);
    }
    let repo = PathBuf::from(&args[0]);
    let branches = &args[1..];
    let mut pairs = Vec::new();
    let mut any_conflict = false;

    for i in 0..branches.len() {
        for j in (i + 1)..branches.len() {
            let a = &branches[i];
            let b = &branches[j];
            match forecast_pair(&repo, a, b) {
                MergeTreeOutcome::Clean { tree_oid } => pairs.push(serde_json::json!({
                    "branch_a": a, "branch_b": b, "status": "Clean", "tree_oid": tree_oid
                })),
                MergeTreeOutcome::Conflicted { files } => {
                    any_conflict = true;
                    pairs.push(serde_json::json!({
                        "branch_a": a, "branch_b": b, "status": "Conflicted", "files": files
                    }));
                }
                MergeTreeOutcome::Error { message } => {
                    any_conflict = true;
                    pairs.push(serde_json::json!({
                        "branch_a": a, "branch_b": b, "status": "Error", "error": message
                    }));
                }
            }
        }
    }

    println!(
        "{}",
        serde_json::to_string_pretty(&pairs).unwrap_or_else(|_| "[]".into())
    );
    if any_conflict {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

async fn cmd_verify(args: &[String]) -> ExitCode {
    let mut positional = Vec::new();
    let mut base_branch = "main".to_string();
    let mut test_command = String::new();
    let mut setup_command: Option<String> = None;
    let mut timeout_secs: u64 = 300;
    let mut gate_on_overlap = true;
    let mut run_preflight = true;
    let mut format = "json".to_string();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base" if i + 1 < args.len() => {
                base_branch = args[i + 1].clone();
                i += 2;
            }
            "--test-cmd" if i + 1 < args.len() => {
                test_command = args[i + 1].clone();
                i += 2;
            }
            "--setup-cmd" if i + 1 < args.len() => {
                setup_command = Some(args[i + 1].clone());
                i += 2;
            }
            "--timeout" if i + 1 < args.len() => {
                timeout_secs = args[i + 1].parse().unwrap_or(300);
                i += 2;
            }
            "--all-pairs" => {
                gate_on_overlap = false;
                i += 1;
            }
            "--no-preflight" => {
                run_preflight = false;
                i += 1;
            }
            "--format" if i + 1 < args.len() => {
                format = args[i + 1].clone();
                i += 2;
            }
            val => {
                positional.push(val.to_string());
                i += 1;
            }
        }
    }

    if positional.len() < 3 || test_command.trim().is_empty() {
        eprintln!("Usage: beehaven-cli verify <repo> <branchA> <branchB> [...] --test-cmd <cmd>");
        return ExitCode::from(2);
    }

    let repo = PathBuf::from(&positional[0]);
    let branches = &positional[1..];
    let opts = VerifyOptions {
        base_branch,
        test_command,
        setup_command,
        timeout_secs,
        gate_on_overlap,
        run_preflight,
        logs_dir: std::env::temp_dir().join("beehaven-cli-logs"),
    };

    match verify_branches(&repo, branches, &opts, None).await {
        Ok(report) => {
            if format == "markdown" {
                println!("{}", render_verify_markdown(&report));
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
            }
            let has_issues = report.pairs.iter().any(|p| {
                matches!(
                    p.outcome,
                    beehaven_core::models::SemanticOutcome::SemanticConflict
                        | beehaven_core::models::SemanticOutcome::TextualConflict
                        | beehaven_core::models::SemanticOutcome::Error
                )
            }) || report.branches.iter().any(|b| !b.tamper.clean);
            if has_issues {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => {
            eprintln!("Verify error: {e}");
            ExitCode::from(1)
        }
    }
}

fn cmd_guard(args: &[String]) -> ExitCode {
    let mut positional = Vec::new();
    let mut base_branch = "main".to_string();
    let mut allowed = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base" if i + 1 < args.len() => {
                base_branch = args[i + 1].clone();
                i += 2;
            }
            "--allow" if i + 1 < args.len() => {
                allowed.push(args[i + 1].clone());
                i += 2;
            }
            val => {
                positional.push(val.to_string());
                i += 1;
            }
        }
    }

    if positional.len() < 2 {
        eprintln!("Usage: beehaven-cli guard <repo> <branch> [--base main] [--allow <prefix>]");
        return ExitCode::from(2);
    }

    match check_branch_tampering(
        &PathBuf::from(&positional[0]),
        &base_branch,
        &positional[1],
        &allowed,
    ) {
        Ok(report) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_default()
            );
            if report.clean {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(e) => {
            eprintln!("Guard error: {e}");
            ExitCode::from(1)
        }
    }
}

async fn cmd_resolve(args: &[String]) -> ExitCode {
    let mut positional = Vec::new();
    let mut base_branch = "main".to_string();
    let mut test_command = String::new();
    let mut agent_command: Option<String> = None;
    let mut max_diff_lines: usize = 500;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base" if i + 1 < args.len() => {
                base_branch = args[i + 1].clone();
                i += 2;
            }
            "--test-cmd" if i + 1 < args.len() => {
                test_command = args[i + 1].clone();
                i += 2;
            }
            "--agent-cmd" if i + 1 < args.len() => {
                agent_command = Some(args[i + 1].clone());
                i += 2;
            }
            "--max-diff-lines" if i + 1 < args.len() => {
                max_diff_lines = args[i + 1].parse().unwrap_or(500);
                i += 2;
            }
            val => {
                positional.push(val.to_string());
                i += 1;
            }
        }
    }

    if positional.len() < 3 || test_command.trim().is_empty() {
        eprintln!(
            "Usage: beehaven-cli resolve <repo> <branchA> <branchB> --test-cmd <cmd> [--agent-cmd <cmd>]"
        );
        return ExitCode::from(2);
    }

    let opts = ResolveOptions {
        base_branch,
        test_command,
        setup_command: None,
        agent_command,
        max_diff_lines,
        timeout_secs: 180,
        logs_dir: std::env::temp_dir().join("beehaven-resolve-logs"),
    };

    match resolve_conflict_proposal(
        &PathBuf::from(&positional[0]),
        &positional[1],
        &positional[2],
        &opts,
    )
    .await
    {
        Ok(prop) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&prop).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Resolve error: {e}");
            ExitCode::from(1)
        }
    }
}

fn cmd_plan(args: &[String]) -> ExitCode {
    let mut raw_json = String::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--tasks-json" && i + 1 < args.len() {
            raw_json = args[i + 1].clone();
            i += 2;
        } else {
            i += 1;
        }
    }

    if raw_json.trim().is_empty() {
        eprintln!("Usage: beehaven-cli plan --tasks-json '<json-array>'");
        return ExitCode::from(2);
    }

    match serde_json::from_str::<Vec<PlannedTaskInput>>(&raw_json) {
        Ok(tasks) => {
            let plan = plan_conflict_aware_waves(&tasks);
            println!(
                "{}",
                serde_json::to_string_pretty(&plan).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Invalid JSON: {e}");
            ExitCode::from(2)
        }
    }
}

fn cmd_recall(args: &[String]) -> ExitCode {
    let mut query = String::new();
    let mut repo: Option<String> = None;
    let mut limit: usize = 10;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" if i + 1 < args.len() => {
                repo = Some(args[i + 1].clone());
                i += 2;
            }
            "--limit" if i + 1 < args.len() => {
                limit = args[i + 1].parse().unwrap_or(10);
                i += 2;
            }
            other if query.is_empty() && !other.starts_with("--") => {
                query = other.to_string();
                i += 1;
            }
            _ => i += 1,
        }
    }

    let Some(store) = open_cli_store() else {
        eprintln!("Failed to open Beehaven trajectory store.");
        return ExitCode::from(1);
    };
    match store.search_trajectories(repo.as_deref(), &query, limit) {
        Ok(hits) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&hits).unwrap_or_else(|_| "[]".into())
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("Recall error: {e}");
            ExitCode::from(1)
        }
    }
}

fn cmd_playbooks(args: &[String]) -> ExitCode {
    if args.len() < 2 {
        eprintln!("Usage: beehaven-cli playbooks <list|distill|curate> <repo> [...]");
        return ExitCode::from(2);
    }
    let action = args[0].as_str();
    let repo = PathBuf::from(&args[1]);
    let Some(store) = open_cli_store() else {
        eprintln!("Failed to open Beehaven playbook store.");
        return ExitCode::from(1);
    };

    match action {
        "list" => match store.list_playbooks(Some(&repo.to_string_lossy()), false) {
            Ok(pbs) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&pbs).unwrap_or_else(|_| "[]".into())
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Playbooks list error: {e}");
                ExitCode::from(1)
            }
        },
        "distill" => {
            let mut title = String::new();
            let mut summary = String::new();
            let mut steps = String::new();
            let mut patterns = Vec::new();
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--title" if i + 1 < args.len() => {
                        title = args[i + 1].clone();
                        i += 2;
                    }
                    "--summary" if i + 1 < args.len() => {
                        summary = args[i + 1].clone();
                        i += 2;
                    }
                    "--steps" if i + 1 < args.len() => {
                        steps = args[i + 1].clone();
                        i += 2;
                    }
                    "--pattern" if i + 1 < args.len() => {
                        patterns.push(args[i + 1].clone());
                        i += 2;
                    }
                    _ => i += 1,
                }
            }
            if title.is_empty() || steps.is_empty() {
                eprintln!("Usage: beehaven-cli playbooks distill <repo> --title <t> --summary <s> --steps <md>");
                return ExitCode::from(2);
            }
            match distill_playbook(&store, &repo, &title, &summary, patterns, &steps) {
                Ok(pb) => {
                    println!("{}", serde_json::to_string_pretty(&pb).unwrap_or_default());
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("Distill error: {e}");
                    ExitCode::from(1)
                }
            }
        }
        "curate" => match run_curator(&store, &repo, 1) {
            Ok(rep) => {
                println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("Curator error: {e}");
                ExitCode::from(1)
            }
        },
        other => {
            eprintln!("Unknown playbooks action: '{other}'");
            ExitCode::from(2)
        }
    }
}

async fn cmd_guac_check(args: &[String]) -> ExitCode {
    let mut host = "127.0.0.1".to_string();
    let mut port: u16 = 4822;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--host" if i + 1 < args.len() => {
                host = args[i + 1].clone();
                i += 2;
            }
            "--port" if i + 1 < args.len() => {
                port = args[i + 1].parse().unwrap_or(4822);
                i += 2;
            }
            _ => i += 1,
        }
    }
    let status = probe_guacd(&host, port, 0, String::new()).await;
    println!(
        "{}",
        serde_json::to_string_pretty(&status).unwrap_or_default()
    );
    if status.reachable {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
