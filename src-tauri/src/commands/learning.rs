use std::path::PathBuf;
use std::sync::Arc;

use beehaven_core::error::AppError;
use beehaven_core::learning::{
    distill_playbook, read_playbook_body, read_repo_memory, run_curator, save_repo_memory,
};
use beehaven_core::models::{CuratorReport, PlaybookRecord, RepoMemoryFiles, TrajectoryRecord};
use tauri::State;

use crate::state::{map_err, AppCore, CmdResult};

#[tauri::command]
pub fn memory_get(state: State<'_, Arc<AppCore>>, repo_id: String) -> CmdResult<RepoMemoryFiles> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    read_repo_memory(&PathBuf::from(&repo.path)).map_err(map_err)
}

#[tauri::command]
pub fn memory_save(
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    memory_md: String,
    user_md: String,
) -> CmdResult<RepoMemoryFiles> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    save_repo_memory(&PathBuf::from(&repo.path), &memory_md, &user_md).map_err(map_err)
}

#[tauri::command]
pub fn trajectories_search(
    state: State<'_, Arc<AppCore>>,
    repo_id: Option<String>,
    query: String,
    limit: Option<usize>,
) -> CmdResult<Vec<TrajectoryRecord>> {
    let repo_path = match repo_id {
        Some(id) => Some(state.store.get_repo(&id).map_err(map_err)?.path),
        None => None,
    };
    state
        .store
        .search_trajectories(repo_path.as_deref(), &query, limit.unwrap_or(25))
        .map_err(map_err)
}

#[tauri::command]
pub fn playbooks_list(
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    include_archived: Option<bool>,
) -> CmdResult<Vec<PlaybookRecord>> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    state
        .store
        .list_playbooks(Some(&repo.path), include_archived.unwrap_or(false))
        .map_err(map_err)
}

#[tauri::command]
pub fn playbook_distill(
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    title: String,
    summary: String,
    file_patterns: Vec<String>,
    steps_markdown: String,
) -> CmdResult<PlaybookRecord> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    distill_playbook(
        &state.store,
        &PathBuf::from(&repo.path),
        &title,
        &summary,
        file_patterns,
        &steps_markdown,
    )
    .map_err(map_err)
}

#[tauri::command]
pub fn playbook_read(
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    slug: String,
) -> CmdResult<String> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    let pbs = state
        .store
        .list_playbooks(Some(&repo.path), true)
        .map_err(map_err)?;
    let pb = pbs.into_iter().find(|p| p.slug == slug).ok_or_else(|| {
        map_err(AppError::user(
            "PLAYBOOK_NOT_FOUND",
            format!("Playbook '{slug}' not found."),
        ))
    })?;
    let _ = state.store.touch_playbook_hit(&repo.path, &slug);
    read_playbook_body(&PathBuf::from(&pb.skill_path)).map_err(map_err)
}

#[tauri::command]
pub fn curator_run(
    state: State<'_, Arc<AppCore>>,
    repo_id: String,
    min_hits: Option<i64>,
) -> CmdResult<CuratorReport> {
    let repo = state.store.get_repo(&repo_id).map_err(map_err)?;
    run_curator(
        &state.store,
        &PathBuf::from(&repo.path),
        min_hits.unwrap_or(1),
    )
    .map_err(map_err)
}
