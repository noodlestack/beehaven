//! Hermes-inspired self-improving integration memory, progressive-disclosure `SKILL.md`
//! playbooks (`agentskills.io` format), FTS5 trajectory recall, and Curator lifecycle.
//!
//! Architecture adapted from `NousResearch/hermes-agent` for verified parallel code integration:
//! 1. **Bounded Human-Readable Memory**: `.beehaven/MEMORY.md` (repo integration quirks) and
//!    `.beehaven/USER.md` (operator preferences) with strict byte caps and surgical patching.
//! 2. **SQLite FTS5 Trajectory Recall**: Indexes every semantic conflict, tamper alert, and merge
//!    resolution in `trajectories_fts` so agents query past fixes instead of repeating mistakes.
//! 3. **Auto-Distilled `SKILL.md` Playbooks**: Turns hard-won resolutions into modular playbooks
//!    under `.beehaven/skills/<slug>/SKILL.md`, injected via progressive disclosure.
//! 4. **Curator Loop**: Transitions unused playbooks `Active -> Stale -> Archived` into
//!    `.beehaven/skills/.archive/<slug>/` without deleting recoverable user data.

use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::models::{
    CuratorReport, PlaybookRecord, PlaybookStatus, RepoMemoryFiles, SemanticOutcome,
    TrajectoryKind, TrajectoryRecord, VerifyReport,
};
use crate::store::Store;
use crate::time_util::now_rfc3339;

/// Maximum byte size for `MEMORY.md` or `USER.md` (prevents unbounded prompt bloat).
pub const MAX_MEMORY_FILE_BYTES: usize = 16 * 1024;

fn beehaven_dir(repo_path: &Path) -> PathBuf {
    repo_path.join(".beehaven")
}

fn skills_root(repo_path: &Path) -> PathBuf {
    beehaven_dir(repo_path).join("skills")
}

fn archive_root(repo_path: &Path) -> PathBuf {
    skills_root(repo_path).join(".archive")
}

/// Sanitize a title or slug into a safe lowercase path segment (`a-z0-9-`).
pub fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "integration-playbook".to_string()
    } else {
        trimmed
    }
}

/// Read `.beehaven/MEMORY.md` and `.beehaven/USER.md` for a repository.
pub fn read_repo_memory(repo_path: &Path) -> AppResult<RepoMemoryFiles> {
    let dir = beehaven_dir(repo_path);
    let mem_path = dir.join("MEMORY.md");
    let user_path = dir.join("USER.md");

    let memory_md = if mem_path.exists() {
        std::fs::read_to_string(&mem_path)?
    } else {
        "# Repository Integration Memory\n\n- Document recurring semantic conflict hot-spots, flaky tests, and build setup quirks here.\n".to_string()
    };

    let user_md = if user_path.exists() {
        std::fs::read_to_string(&user_path)?
    } else {
        "# Operator Preferences\n\n- Record coding style, review standards, and merge rules that agents should always respect.\n".to_string()
    };

    Ok(RepoMemoryFiles {
        repo_path: repo_path.to_string_lossy().to_string(),
        memory_bytes: memory_md.len(),
        user_bytes: user_md.len(),
        max_bytes: MAX_MEMORY_FILE_BYTES,
        memory_md,
        user_md,
    })
}

/// Save `.beehaven/MEMORY.md` and `.beehaven/USER.md` with bounded size enforcement.
pub fn save_repo_memory(
    repo_path: &Path,
    memory_md: &str,
    user_md: &str,
) -> AppResult<RepoMemoryFiles> {
    if memory_md.len() > MAX_MEMORY_FILE_BYTES {
        return Err(AppError::user(
            "MEMORY_TOO_LARGE",
            format!(
                "MEMORY.md exceeds the {} byte cap ({} bytes). Keep memory surgical and concise.",
                MAX_MEMORY_FILE_BYTES,
                memory_md.len()
            ),
        ));
    }
    if user_md.len() > MAX_MEMORY_FILE_BYTES {
        return Err(AppError::user(
            "USER_MEMORY_TOO_LARGE",
            format!(
                "USER.md exceeds the {} byte cap ({} bytes). Keep preferences surgical and concise.",
                MAX_MEMORY_FILE_BYTES,
                user_md.len()
            ),
        ));
    }

    let dir = beehaven_dir(repo_path);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("MEMORY.md"), memory_md)?;
    std::fs::write(dir.join("USER.md"), user_md)?;

    read_repo_memory(repo_path)
}

/// Surgically append a single dated bullet to `.beehaven/MEMORY.md` without rewriting existing notes.
pub fn append_memory_note(repo_path: &Path, note: &str) -> AppResult<RepoMemoryFiles> {
    let current = read_repo_memory(repo_path)?;
    let line = format!("\n- [{}] {}\n", &now_rfc3339()[..10], note.trim());
    if current.memory_md.contains(note.trim()) {
        return Ok(current);
    }
    let next = format!("{}{}", current.memory_md.trim_end(), line);
    if next.len() > MAX_MEMORY_FILE_BYTES {
        return Err(AppError::user(
            "MEMORY_TOO_LARGE",
            "Appending note would exceed the 16 KiB MEMORY.md cap. Please prune stale entries first.",
        ));
    }
    save_repo_memory(repo_path, &next, &current.user_md)
}

/// Create or surgically patch an `agentskills.io`-compatible `SKILL.md` playbook under
/// `.beehaven/skills/<slug>/SKILL.md` and register it in SQLite.
pub fn distill_playbook(
    store: &Store,
    repo_path: &Path,
    title: &str,
    summary: &str,
    file_patterns: Vec<String>,
    steps_markdown: &str,
) -> AppResult<PlaybookRecord> {
    let slug = sanitize_slug(title);
    let skill_dir = skills_root(repo_path).join(&slug);
    std::fs::create_dir_all(&skill_dir)?;
    let skill_file = skill_dir.join("SKILL.md");

    let now = now_rfc3339();
    let patterns_yaml = if file_patterns.is_empty() {
        "  - \"*\"".to_string()
    } else {
        file_patterns
            .iter()
            .map(|p| format!("  - \"{}\"", p.replace('"', "")))
            .collect::<Vec<_>>()
            .join("\n")
    };

    if skill_file.exists() {
        // Hermes principle: prefer surgical append/patch over destructive full overwrite
        let existing = std::fs::read_to_string(&skill_file)?;
        if !existing.contains(steps_markdown.trim()) {
            let patched = format!(
                "{}\n\n## Refined Lesson ({})\n{}\n",
                existing.trim_end(),
                &now[..10],
                steps_markdown.trim()
            );
            std::fs::write(&skill_file, patched)?;
        }
    } else {
        let content = format!(
            "---\nname: {slug}\ndescription: {desc}\nfile_patterns:\n{patterns_yaml}\n---\n\n# {title}\n\n{summary}\n\n## Verified Procedure\n\n{steps}\n",
            desc = summary.replace('\n', " "),
            steps = steps_markdown.trim()
        );
        std::fs::write(&skill_file, content)?;
    }

    let existing_pb = store
        .list_playbooks(Some(&repo_path.to_string_lossy()), true)?
        .into_iter()
        .find(|p| p.slug == slug);

    let pb = PlaybookRecord {
        repo_path: repo_path.to_string_lossy().to_string(),
        slug,
        title: title.trim().to_string(),
        summary: summary.trim().to_string(),
        file_patterns,
        status: PlaybookStatus::Active,
        hits: existing_pb.as_ref().map(|p| p.hits + 1).unwrap_or(1),
        skill_path: skill_file.to_string_lossy().to_string(),
        created_at: existing_pb
            .as_ref()
            .map(|p| p.created_at.clone())
            .unwrap_or_else(|| now.clone()),
        last_used_at: now,
    };

    store.upsert_playbook(&pb)?;
    Ok(pb)
}

/// Read the full `SKILL.md` contents for a playbook (on-demand progressive disclosure).
pub fn read_playbook_body(skill_path: &Path) -> AppResult<String> {
    if !skill_path.exists() {
        return Err(AppError::user(
            "PLAYBOOK_NOT_FOUND",
            format!("Playbook file '{}' does not exist.", skill_path.display()),
        ));
    }
    Ok(std::fs::read_to_string(skill_path)?)
}

/// Automatically record trajectories AND distill playbooks from a completed `VerifyReport`.
pub fn learn_from_verify_report(
    store: &Store,
    repo_path: &Path,
    report: &VerifyReport,
) -> AppResult<(usize, Vec<PlaybookRecord>)> {
    let mut recorded = 0usize;
    let mut distilled = Vec::new();
    let repo_str = repo_path.to_string_lossy().to_string();

    for pair in &report.pairs {
        match pair.outcome {
            SemanticOutcome::SemanticConflict => {
                let rec = TrajectoryRecord {
                    id: Uuid::new_v4().to_string(),
                    repo_path: repo_str.clone(),
                    kind: TrajectoryKind::SemanticConflict,
                    title: format!("Semantic conflict: {} + {}", pair.branch_a, pair.branch_b),
                    summary: pair.summary.clone(),
                    branches: vec![pair.branch_a.clone(), pair.branch_b.clone()],
                    files: pair.overlapping_files.clone(),
                    resolution: "Run speculative merge verification before merging these modules concurrently; serialize tasks touching shared contracts.".to_string(),
                    created_at: now_rfc3339(),
                };
                store.record_trajectory(&rec)?;
                recorded += 1;

                let pb = distill_playbook(
                    store,
                    repo_path,
                    &format!("guard-{}", pair.branch_a),
                    &format!(
                        "Prevent semantic integration conflict between {} and {}",
                        pair.branch_a, pair.branch_b
                    ),
                    pair.overlapping_files.clone(),
                    &format!(
                        "1. Branches `{}` and `{}` merged cleanly textually but failed tests together.\n2. Summary: {}\n3. Run `beehaven-cli verify` before queuing changes touching these files.",
                        pair.branch_a, pair.branch_b, pair.summary
                    ),
                )?;
                distilled.push(pb);
            }
            SemanticOutcome::TextualConflict => {
                let rec = TrajectoryRecord {
                    id: Uuid::new_v4().to_string(),
                    repo_path: repo_str.clone(),
                    kind: TrajectoryKind::TextualConflict,
                    title: format!("Textual conflict: {} + {}", pair.branch_a, pair.branch_b),
                    summary: pair.summary.clone(),
                    branches: vec![pair.branch_a.clone(), pair.branch_b.clone()],
                    files: pair.conflicting_files.clone(),
                    resolution: "Schedule tasks touching these files in separate Conflict-Aware Planner waves.".to_string(),
                    created_at: now_rfc3339(),
                };
                store.record_trajectory(&rec)?;
                recorded += 1;
            }
            _ => {}
        }
    }

    for br in &report.branches {
        if !br.tamper.clean {
            let findings_desc = br
                .tamper
                .findings
                .iter()
                .map(|f| format!("[{}] {}: {}", f.kind, f.file, f.detail))
                .collect::<Vec<_>>()
                .join("; ");
            let rec = TrajectoryRecord {
                id: Uuid::new_v4().to_string(),
                repo_path: repo_str.clone(),
                kind: TrajectoryKind::TamperAlert,
                title: format!("Tamper alert on {}", br.branch),
                summary: findings_desc.clone(),
                branches: vec![br.branch.clone()],
                files: br.changed_files.clone(),
                resolution: "Reject weakened/skipped tests and re-run the unmodified test suite."
                    .to_string(),
                created_at: now_rfc3339(),
            };
            store.record_trajectory(&rec)?;
            recorded += 1;
        }
    }

    Ok((recorded, distilled))
}

/// Progressive disclosure matcher: returns only active playbooks whose file patterns match
/// the target files (or wildcard `*`), updating hit telemetry on matches.
pub fn match_playbooks_for_files(
    store: &Store,
    repo_path: &Path,
    target_files: &[String],
) -> AppResult<Vec<PlaybookRecord>> {
    let repo_str = repo_path.to_string_lossy().to_string();
    let all = store.list_playbooks(Some(&repo_str), false)?;
    let mut matched = Vec::new();

    for pb in all {
        if pb.status != PlaybookStatus::Active {
            continue;
        }
        let is_match = pb.file_patterns.is_empty()
            || pb.file_patterns.iter().any(|pat| {
                pat == "*"
                    || target_files
                        .iter()
                        .any(|f| f.contains(pat.trim_matches('*')) || f == pat)
            });
        if is_match {
            let _ = store.touch_playbook_hit(&repo_str, &pb.slug);
            matched.push(pb);
        }
    }
    Ok(matched)
}

/// Hermes-style background Curator loop:
/// - Active playbooks with `hits <= min_hits_to_stay_active` transition to `Stale`.
/// - Stale playbooks transition to `Archived` and their folder is moved safely to
///   `.beehaven/skills/.archive/<slug>/` (never permanently deleted).
pub fn run_curator(
    store: &Store,
    repo_path: &Path,
    min_hits_to_stay_active: i64,
) -> AppResult<CuratorReport> {
    let repo_str = repo_path.to_string_lossy().to_string();
    let playbooks = store.list_playbooks(Some(&repo_str), false)?;

    let mut marked_stale = Vec::new();
    let mut archived = Vec::new();
    let mut kept_active = 0usize;

    for pb in &playbooks {
        match pb.status {
            PlaybookStatus::Active => {
                if pb.hits <= min_hits_to_stay_active {
                    store.update_playbook_status(
                        &repo_str,
                        &pb.slug,
                        PlaybookStatus::Stale,
                        None,
                    )?;
                    marked_stale.push(pb.slug.clone());
                } else {
                    kept_active += 1;
                }
            }
            PlaybookStatus::Stale => {
                let src_dir = skills_root(repo_path).join(&pb.slug);
                let dst_dir = archive_root(repo_path).join(&pb.slug);
                if src_dir.exists() {
                    std::fs::create_dir_all(archive_root(repo_path))?;
                    if dst_dir.exists() {
                        let _ = std::fs::remove_dir_all(&dst_dir);
                    }
                    std::fs::rename(&src_dir, &dst_dir)?;
                }
                let new_skill_path = dst_dir.join("SKILL.md").to_string_lossy().to_string();
                store.update_playbook_status(
                    &repo_str,
                    &pb.slug,
                    PlaybookStatus::Archived,
                    Some(&new_skill_path),
                )?;
                archived.push(pb.slug.clone());
            }
            PlaybookStatus::Archived => {}
        }
    }

    let summary = format!(
        "Curator scanned {} playbook(s): {} kept active, {} marked stale, {} archived to .beehaven/skills/.archive/.",
        playbooks.len(),
        kept_active,
        marked_stale.len(),
        archived.len()
    );

    Ok(CuratorReport {
        scanned: playbooks.len(),
        marked_stale,
        archived,
        kept_active,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fts5_trajectory_recall_distillation_and_curator_lifecycle() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();

        // 1. Bounded MEMORY.md + USER.md surgical append
        let mem = append_memory_note(
            tmp.path(),
            "Always run cargo check after changing auth token signature.",
        )
        .unwrap();
        assert!(mem.memory_md.contains("auth token signature"));
        assert!(mem.memory_bytes < mem.max_bytes);

        // 2. Record FTS5 trajectories and verify ranked search
        store
            .record_trajectory(&TrajectoryRecord {
                id: "traj-1".into(),
                repo_path: tmp.path().to_string_lossy().into(),
                kind: TrajectoryKind::SemanticConflict,
                title: "Pricing tax multiplier semantic conflict".into(),
                summary: "apply_discount and apply_tax both passed alone but failed combined"
                    .into(),
                branches: vec!["feat/discount".into(), "feat/tax".into()],
                files: vec!["src/pricing.rs".into()],
                resolution: "Serialize discount and tax edits into sequential waves".into(),
                created_at: now_rfc3339(),
            })
            .unwrap();

        let hits = store
            .search_trajectories(Some(&tmp.path().to_string_lossy()), "pricing tax", 10)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "traj-1");

        // 3. Distill SKILL.md playbook + surgical patch on second distillation
        let pb = distill_playbook(
            &store,
            tmp.path(),
            "Pricing Contract Verification",
            "Guard shared pricing calculations against semantic conflicts",
            vec!["src/pricing.rs".into()],
            "Run `beehaven-cli verify` whenever pricing.rs changes.",
        )
        .unwrap();
        assert_eq!(pb.slug, "pricing-contract-verification");
        assert!(Path::new(&pb.skill_path).exists());

        // 4. Progressive disclosure matching increments hits
        let matched =
            match_playbooks_for_files(&store, tmp.path(), &["src/pricing.rs".into()]).unwrap();
        assert_eq!(matched.len(), 1);

        // 5. Curator: low-hit playbook moves Active -> Stale -> Archived cleanly
        let unused = distill_playbook(
            &store,
            tmp.path(),
            "One-Off Unused Playbook",
            "Rarely used workaround",
            vec!["legacy/old.rs".into()],
            "Legacy step",
        )
        .unwrap();
        assert_eq!(unused.hits, 1);

        let r1 = run_curator(&store, tmp.path(), 1).unwrap();
        assert!(r1.marked_stale.contains(&unused.slug));
        assert!(r1.kept_active >= 1);

        let r2 = run_curator(&store, tmp.path(), 1).unwrap();
        assert!(r2.archived.contains(&unused.slug));
        assert!(archive_root(tmp.path())
            .join(&unused.slug)
            .join("SKILL.md")
            .exists());
    }
}
