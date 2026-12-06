use std::io::{self, BufRead, Write};

use beehaven_core::git::conflict::{forecast_pair, MergeTreeOutcome};
use beehaven_core::guac::probe_guacd;
use beehaven_core::learning::distill_playbook;
use beehaven_core::models::PlannedTaskInput;
use beehaven_core::planner::plan_conflict_aware_waves;
use beehaven_core::resolver::{resolve_conflict_proposal, ResolveOptions};
use beehaven_core::store::Store;
use beehaven_core::tamper::check_branch_tampering;
use beehaven_core::verify::{render_verify_markdown, verify_branches, VerifyOptions};
use serde_json::{json, Value};

/// Runs a standards-compliant stdio JSON-RPC 2.0 **Model Context Protocol (MCP)** server
/// exposing Beehaven's Verified Integration Engine tools to Claude Code, Cursor, Antigravity,
/// Codex, and any MCP client (Section 7.3).
pub async fn run_mcp_stdio_server() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or(Value::Null);

        // Notifications have no `id` and expect no response
        let Some(req_id) = id else {
            continue;
        };

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "beehaven",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "tools": tool_definitions()
                }
            }),
            "tools/call" => {
                let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let tool_res = dispatch_tool(tool_name, args).await;
                match tool_res {
                    Ok(text) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{ "type": "text", "text": text }]
                        }
                    }),
                    Err(err_msg) => json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "isError": true,
                            "content": [{ "type": "text", "text": err_msg }]
                        }
                    }),
                }
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            }),
        };

        if let Ok(serialized) = serde_json::to_string(&response) {
            let _ = writeln!(stdout, "{serialized}");
            let _ = stdout.flush();
        }
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "beehaven_forecast",
            "description": "Simulate pairwise three-way merges across Git branches using `git merge-tree --write-tree -z` without modifying working files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string", "description": "Path to local Git repository" },
                    "branches": { "type": "array", "items": { "type": "string" }, "description": "List of branch names to forecast" }
                },
                "required": ["repo_path", "branches"]
            }
        },
        {
            "name": "beehaven_verify",
            "description": "Run speculative semantic merge testing ('Passes Alone, Fails Together'), Test-Tampering Guard, and full-queue preflight across parallel branches.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "base_branch": { "type": "string", "default": "main" },
                    "branches": { "type": "array", "items": { "type": "string" } },
                    "test_command": { "type": "string" },
                    "setup_command": { "type": "string" },
                    "gate_on_overlap": { "type": "boolean", "default": true },
                    "format": { "type": "string", "enum": ["json", "markdown"], "default": "json" }
                },
                "required": ["repo_path", "branches", "test_command"]
            }
        },
        {
            "name": "beehaven_guard",
            "description": "Run Beehaven's Test-Tampering & Scope Guard on a branch diff to detect skipped tests, deleted test files, tautological assertions, or out-of-scope edits.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "base_branch": { "type": "string", "default": "main" },
                    "branch": { "type": "string" },
                    "allowed_prefixes": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["repo_path", "branch"]
            }
        },
        {
            "name": "beehaven_resolve",
            "description": "Attempt conflict resolution in an isolated scratch worktree using a configured headless agent command, abstaining cleanly if tests or tampering checks fail.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "base_branch": { "type": "string", "default": "main" },
                    "branch_a": { "type": "string" },
                    "branch_b": { "type": "string" },
                    "test_command": { "type": "string" },
                    "agent_command": { "type": "string" },
                    "max_diff_lines": { "type": "integer", "default": 500 }
                },
                "required": ["repo_path", "branch_a", "branch_b", "test_command"]
            }
        },
        {
            "name": "beehaven_plan",
            "description": "Conflict-aware task planner: analyzes predicted file footprints across tasks and groups them into conflict-free parallel execution waves.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": { "type": "string" },
                                "title": { "type": "string" },
                                "predicted_files": { "type": "array", "items": { "type": "string" } }
                            },
                            "required": ["id", "title", "predicted_files"]
                        }
                    }
                },
                "required": ["tasks"]
            }
        },
        {
            "name": "beehaven_recall",
            "description": "Search Beehaven's Hermes-style SQLite FTS5 trajectory memory for past semantic conflicts, tamper alerts, and verified merge fixes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Full-text search query (leave empty for recent incidents)" },
                    "repo_path": { "type": "string" },
                    "limit": { "type": "integer", "default": 10 }
                },
                "required": ["query"]
            }
        },
        {
            "name": "beehaven_playbook_list",
            "description": "List active agentskills.io-compatible SKILL.md integration playbooks (progressive disclosure index).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "include_archived": { "type": "boolean", "default": false }
                },
                "required": ["repo_path"]
            }
        },
        {
            "name": "beehaven_playbook_distill",
            "description": "Create or surgically patch a reusable SKILL.md integration playbook under .beehaven/skills/<slug>/SKILL.md.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo_path": { "type": "string" },
                    "title": { "type": "string" },
                    "summary": { "type": "string" },
                    "file_patterns": { "type": "array", "items": { "type": "string" } },
                    "steps_markdown": { "type": "string" }
                },
                "required": ["repo_path", "title", "summary", "steps_markdown"]
            }
        },
        {
            "name": "beehaven_guac_status",
            "description": "Probe whether an Apache Guacamole guacd daemon is reachable for live VNC/RDP/SSH/Kubernetes agent sandboxes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "host": { "type": "string", "default": "127.0.0.1" },
                    "port": { "type": "integer", "default": 4822 }
                }
            }
        }
    ])
}

async fn dispatch_tool(name: &str, args: Value) -> Result<String, String> {
    match name {
        "beehaven_forecast" => {
            let repo = args
                .get("repo_path")
                .and_then(Value::as_str)
                .ok_or("Missing repo_path")?;
            let branches: Vec<String> = args
                .get("branches")
                .and_then(Value::as_array)
                .ok_or("Missing branches array")?
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            let mut results = Vec::new();
            for i in 0..branches.len() {
                for j in (i + 1)..branches.len() {
                    let a = &branches[i];
                    let b = &branches[j];
                    let outcome = forecast_pair(std::path::Path::new(repo), a, b);
                    let entry = match outcome {
                        MergeTreeOutcome::Clean { tree_oid } => json!({
                            "branch_a": a, "branch_b": b, "status": "Clean", "tree_oid": tree_oid
                        }),
                        MergeTreeOutcome::Conflicted { files } => json!({
                            "branch_a": a, "branch_b": b, "status": "Conflicted", "files": files
                        }),
                        MergeTreeOutcome::Error { message } => json!({
                            "branch_a": a, "branch_b": b, "status": "Error", "error": message
                        }),
                    };
                    results.push(entry);
                }
            }
            serde_json::to_string_pretty(&results).map_err(|e| e.to_string())
        }
        "beehaven_verify" => {
            let repo = args
                .get("repo_path")
                .and_then(Value::as_str)
                .ok_or("Missing repo_path")?;
            let base = args
                .get("base_branch")
                .and_then(Value::as_str)
                .unwrap_or("main");
            let test_cmd = args
                .get("test_command")
                .and_then(Value::as_str)
                .ok_or("Missing test_command")?;
            let setup_cmd = args
                .get("setup_command")
                .and_then(Value::as_str)
                .map(String::from);
            let gate = args
                .get("gate_on_overlap")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let fmt = args.get("format").and_then(Value::as_str).unwrap_or("json");
            let branches: Vec<String> = args
                .get("branches")
                .and_then(Value::as_array)
                .ok_or("Missing branches array")?
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();

            let opts = VerifyOptions {
                base_branch: base.to_string(),
                test_command: test_cmd.to_string(),
                setup_command: setup_cmd,
                timeout_secs: 300,
                gate_on_overlap: gate,
                run_preflight: true,
                logs_dir: std::env::temp_dir().join("beehaven-mcp-logs"),
            };

            let report = verify_branches(std::path::Path::new(repo), &branches, &opts, None)
                .await
                .map_err(|e| e.to_string())?;
            if fmt == "markdown" {
                Ok(render_verify_markdown(&report))
            } else {
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
            }
        }
        "beehaven_guard" => {
            let repo = args
                .get("repo_path")
                .and_then(Value::as_str)
                .ok_or("Missing repo_path")?;
            let base = args
                .get("base_branch")
                .and_then(Value::as_str)
                .unwrap_or("main");
            let branch = args
                .get("branch")
                .and_then(Value::as_str)
                .ok_or("Missing branch")?;
            let allowed: Vec<String> = args
                .get("allowed_prefixes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let report = check_branch_tampering(std::path::Path::new(repo), base, branch, &allowed)
                .map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
        }
        "beehaven_resolve" => {
            let repo = args
                .get("repo_path")
                .and_then(Value::as_str)
                .ok_or("Missing repo_path")?;
            let base = args
                .get("base_branch")
                .and_then(Value::as_str)
                .unwrap_or("main");
            let a = args
                .get("branch_a")
                .and_then(Value::as_str)
                .ok_or("Missing branch_a")?;
            let b = args
                .get("branch_b")
                .and_then(Value::as_str)
                .ok_or("Missing branch_b")?;
            let test_cmd = args
                .get("test_command")
                .and_then(Value::as_str)
                .ok_or("Missing test_command")?;
            let agent_cmd = args
                .get("agent_command")
                .and_then(Value::as_str)
                .map(String::from);
            let max_diff = args
                .get("max_diff_lines")
                .and_then(Value::as_u64)
                .unwrap_or(500) as usize;

            let opts = ResolveOptions {
                base_branch: base.to_string(),
                test_command: test_cmd.to_string(),
                setup_command: None,
                agent_command: agent_cmd,
                max_diff_lines: max_diff,
                timeout_secs: 180,
                logs_dir: std::env::temp_dir().join("beehaven-resolve-logs"),
            };
            let proposal = resolve_conflict_proposal(std::path::Path::new(repo), a, b, &opts)
                .await
                .map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&proposal).map_err(|e| e.to_string())
        }
        "beehaven_plan" => {
            let tasks_val = args.get("tasks").cloned().ok_or("Missing tasks array")?;
            let tasks: Vec<PlannedTaskInput> =
                serde_json::from_value(tasks_val).map_err(|e| e.to_string())?;
            let plan = plan_conflict_aware_waves(&tasks);
            serde_json::to_string_pretty(&plan).map_err(|e| e.to_string())
        }
        "beehaven_recall" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let repo = args.get("repo_path").and_then(Value::as_str);
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
            let store = open_mcp_store()?;
            let hits = store
                .search_trajectories(repo, query, limit)
                .map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&hits).map_err(|e| e.to_string())
        }
        "beehaven_playbook_list" => {
            let repo = args
                .get("repo_path")
                .and_then(Value::as_str)
                .ok_or("Missing repo_path")?;
            let include_archived = args
                .get("include_archived")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let store = open_mcp_store()?;
            let pbs = store
                .list_playbooks(Some(repo), include_archived)
                .map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&pbs).map_err(|e| e.to_string())
        }
        "beehaven_playbook_distill" => {
            let repo = args
                .get("repo_path")
                .and_then(Value::as_str)
                .ok_or("Missing repo_path")?;
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .ok_or("Missing title")?;
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .ok_or("Missing summary")?;
            let steps = args
                .get("steps_markdown")
                .and_then(Value::as_str)
                .ok_or("Missing steps_markdown")?;
            let patterns: Vec<String> = args
                .get("file_patterns")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let store = open_mcp_store()?;
            let pb = distill_playbook(
                &store,
                std::path::Path::new(repo),
                title,
                summary,
                patterns,
                steps,
            )
            .map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&pb).map_err(|e| e.to_string())
        }
        "beehaven_guac_status" => {
            let host = args
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("127.0.0.1");
            let port = args.get("port").and_then(Value::as_u64).unwrap_or(4822) as u16;
            let status = probe_guacd(host, port, 0, String::new()).await;
            serde_json::to_string_pretty(&status).map_err(|e| e.to_string())
        }
        _ => Err(format!("Unknown Beehaven MCP tool: {name}")),
    }
}

fn open_mcp_store() -> Result<Store, String> {
    let base = std::env::var_os("BEEHAVEN_DATA_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("beehaven-cli-data"));
    let _ = std::fs::create_dir_all(&base);
    Store::open(&base.join("beehaven.sqlite3")).map_err(|e| e.to_string())
}
