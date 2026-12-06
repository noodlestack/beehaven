use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use crate::git::safety::{run_git, validate_ref_name};
use crate::models::{ConflictCell, ConflictStatus, MergeOrderSuggestion};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeTreeOutcome {
    Clean { tree_oid: String },
    Conflicted { files: Vec<String> },
    Error { message: String },
}

/// Runs `git merge-tree --write-tree -z <branch_a> <branch_b>` and classifies the outcome
/// strictly by exit status and tree OID validation:
/// - Exit 0 -> `Clean { tree_oid }` (usable directly by `git commit-tree` for speculative merge testing!)
/// - Exit 1 + valid hex tree OID -> `Conflicted { files }`
/// - Anything else -> `Error` (NEVER treated as Clean!)
pub fn forecast_pair(repo_path: &Path, ref_a: &str, ref_b: &str) -> MergeTreeOutcome {
    if let Err(e) = validate_ref_name(repo_path, ref_a) {
        return MergeTreeOutcome::Error {
            message: e.to_string(),
        };
    }
    if let Err(e) = validate_ref_name(repo_path, ref_b) {
        return MergeTreeOutcome::Error {
            message: e.to_string(),
        };
    }

    let out = match run_git(
        repo_path,
        &["merge-tree", "--write-tree", "-z", ref_a, ref_b],
    ) {
        Ok(o) => o,
        Err(e) => {
            return MergeTreeOutcome::Error {
                message: e.to_string(),
            }
        }
    };

    let first_field = out.stdout.split(|b| *b == 0).next().unwrap_or(&[]);
    let has_valid_oid =
        first_field.len() >= 40 && first_field.iter().all(|b| b.is_ascii_hexdigit());

    match out.status.code() {
        Some(0) => {
            let tree_oid = String::from_utf8_lossy(first_field).trim().to_string();
            if !has_valid_oid {
                return MergeTreeOutcome::Error {
                    message: "git merge-tree exited 0 without producing a valid tree OID."
                        .to_string(),
                };
            }
            MergeTreeOutcome::Clean { tree_oid }
        }
        Some(1) => {
            if !has_valid_oid {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                let msg = if !stderr.is_empty() {
                    stderr
                } else {
                    "git merge-tree could not merge the specified refs".to_string()
                };
                return MergeTreeOutcome::Error { message: msg };
            }
            let mut files = parse_merge_tree_z_conflicts(&out.stdout);
            if files.is_empty() {
                files.push("(tree conflict)".to_string());
            }
            MergeTreeOutcome::Conflicted { files }
        }
        other => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let msg = if !stderr.is_empty() {
                stderr
            } else if !stdout.is_empty() {
                stdout
            } else {
                format!("git merge-tree failed with status {other:?}")
            };
            MergeTreeOutcome::Error { message: msg }
        }
    }
}

/// Parses the machine-readable NUL-separated output of `git merge-tree --write-tree -z`:
/// `<tree-oid>\0<mode> <oid> <stage>\t<filename>\0...\0<informational-messages>`
pub fn parse_merge_tree_z_conflicts(stdout: &[u8]) -> Vec<String> {
    let mut files = BTreeSet::new();
    let mut parts = stdout.split(|b| *b == 0);
    let _tree_oid = parts.next();

    for entry in parts {
        if entry.is_empty() {
            break;
        }
        let text = String::from_utf8_lossy(entry);
        if let Some((_meta, filename)) = text.split_once('\t') {
            let trimmed = filename.trim();
            if !trimmed.is_empty() {
                files.insert(trimmed.to_string());
            }
        }
    }

    files.into_iter().collect()
}

#[derive(Debug, Clone)]
pub struct CandidateBranchMetric {
    pub task_id: String,
    pub index_label: String,
    pub title: String,
    pub changed_lines: u32,
}

/// Computes a greedy suggested merge order: fewest conflicts first, smaller diff tie-breaker.
pub fn suggest_merge_order(
    tasks: &[CandidateBranchMetric],
    cells: &[ConflictCell],
) -> MergeOrderSuggestion {
    if tasks.is_empty() {
        return MergeOrderSuggestion {
            ordered_task_ids: Vec::new(),
            reasoning: vec!["No active task branches to order yet.".to_string()],
        };
    }

    let mut conflict_neighbors: HashMap<String, HashSet<String>> = HashMap::new();
    for t in tasks {
        conflict_neighbors.insert(t.task_id.clone(), HashSet::new());
    }

    for c in cells {
        if c.status == ConflictStatus::Conflicted || c.status == ConflictStatus::Error {
            if let Some(set) = conflict_neighbors.get_mut(&c.task_a_id) {
                set.insert(c.task_b_id.clone());
            }
            if let Some(set) = conflict_neighbors.get_mut(&c.task_b_id) {
                set.insert(c.task_a_id.clone());
            }
        }
    }

    let mut sorted = tasks.to_vec();
    sorted.sort_by(|a, b| {
        let ca = conflict_neighbors
            .get(&a.task_id)
            .map(|s| s.len())
            .unwrap_or(0);
        let cb = conflict_neighbors
            .get(&b.task_id)
            .map(|s| s.len())
            .unwrap_or(0);
        ca.cmp(&cb)
            .then_with(|| a.changed_lines.cmp(&b.changed_lines))
            .then_with(|| a.index_label.cmp(&b.index_label))
    });

    let ordered_task_ids: Vec<String> = sorted.iter().map(|t| t.task_id.clone()).collect();
    let by_id: HashMap<String, &CandidateBranchMetric> =
        tasks.iter().map(|t| (t.task_id.clone(), t)).collect();

    let mut reasoning = Vec::new();
    let mut merged_so_far: Vec<String> = Vec::new();

    for item in &sorted {
        let neighbors = conflict_neighbors
            .get(&item.task_id)
            .cloned()
            .unwrap_or_default();
        let earlier_conflicts: Vec<String> = merged_so_far
            .iter()
            .filter(|prev_id| neighbors.contains(*prev_id))
            .filter_map(|prev_id| by_id.get(prev_id).map(|m| m.title.clone()))
            .collect();

        if neighbors.is_empty() {
            reasoning.push(format!(
                "'{}' has 0 conflicts ({} changed lines) — merge cleanly first.",
                item.title, item.changed_lines
            ));
        } else if earlier_conflicts.is_empty() {
            reasoning.push(format!(
                "'{}' conflicts with {} later branch(es) ({} changed lines) — merge before conflicting peers.",
                item.title,
                neighbors.len(),
                item.changed_lines
            ));
        } else {
            reasoning.push(format!(
                "'{}' will need a conflict resolution rebase after {}.",
                item.title,
                earlier_conflicts.join(", ")
            ));
        }
        merged_so_far.push(item.task_id.clone());
    }

    MergeOrderSuggestion {
        ordered_task_ids,
        reasoning,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn merge_tree_returns_tree_oid_on_clean_and_detects_conflicts_and_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        git(repo, &["init", "-b", "main"]);
        git(repo, &["config", "user.name", "Tester"]);
        git(repo, &["config", "user.email", "tester@example.com"]);

        fs::write(repo.join("shared.txt"), "line 1\nline 2\n").unwrap();
        fs::write(repo.join("docs.md"), "initial docs\n").unwrap();
        git(repo, &["add", "."]);
        git(repo, &["commit", "-m", "base"]);

        git(repo, &["checkout", "-b", "branch-a"]);
        fs::write(repo.join("shared.txt"), "branch A edit\nline 2\n").unwrap();
        git(repo, &["commit", "-am", "edit shared on A"]);

        git(repo, &["checkout", "main"]);
        git(repo, &["checkout", "-b", "branch-b"]);
        fs::write(
            repo.join("shared.txt"),
            "branch B conflicting edit\nline 2\n",
        )
        .unwrap();
        git(repo, &["commit", "-am", "edit shared on B"]);

        git(repo, &["checkout", "main"]);
        git(repo, &["checkout", "-b", "branch-c"]);
        fs::write(repo.join("docs.md"), "updated docs on C\n").unwrap();
        git(repo, &["commit", "-am", "edit docs on C"]);

        match forecast_pair(repo, "branch-a", "branch-c") {
            MergeTreeOutcome::Clean { tree_oid } => assert!(tree_oid.len() >= 40),
            other => panic!("Expected Clean with tree_oid, got {other:?}"),
        }

        match forecast_pair(repo, "branch-a", "branch-b") {
            MergeTreeOutcome::Conflicted { files } => {
                assert_eq!(files, vec!["shared.txt".to_string()]);
            }
            other => panic!("Expected Conflicted, got {other:?}"),
        }

        match forecast_pair(repo, "branch-a", "non-existent-branch-xyz") {
            MergeTreeOutcome::Error { .. } => {}
            other => panic!("Expected Error for invalid ref, got {other:?}"),
        }
    }
}
