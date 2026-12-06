use std::collections::{HashMap, HashSet};

use crate::models::{ConflictAwarePlan, PlannedCollision, PlannedTaskInput};

/// **Conflict-Aware Task Planner** (Section 7.2.3):
/// Inspects predicted file footprints across candidate tasks, detects colliding file pairs
/// BEFORE agents start editing, and computes a greedy graph-coloring wave schedule so
/// colliding tasks run sequentially in separate waves instead of racing on the same files!
pub fn plan_conflict_aware_waves(tasks: &[PlannedTaskInput]) -> ConflictAwarePlan {
    if tasks.is_empty() {
        return ConflictAwarePlan {
            parallel_waves: vec![],
            collisions: vec![],
            summary: "No tasks provided to plan.".to_string(),
        };
    }

    let mut collisions: Vec<PlannedCollision> = Vec::new();
    let mut neighbors: HashMap<String, HashSet<String>> = tasks
        .iter()
        .map(|t| (t.id.clone(), HashSet::new()))
        .collect();

    for i in 0..tasks.len() {
        for j in (i + 1)..tasks.len() {
            let a = &tasks[i];
            let b = &tasks[j];
            let set_a: HashSet<String> =
                a.predicted_files.iter().map(|p| normalize_rel(p)).collect();
            let shared: Vec<String> = b
                .predicted_files
                .iter()
                .map(|p| normalize_rel(p))
                .filter(|p| set_a.contains(p))
                .collect();

            if !shared.is_empty() {
                neighbors
                    .entry(a.id.clone())
                    .or_default()
                    .insert(b.id.clone());
                neighbors
                    .entry(b.id.clone())
                    .or_default()
                    .insert(a.id.clone());
                collisions.push(PlannedCollision {
                    task_a_id: a.id.clone(),
                    task_b_id: b.id.clone(),
                    shared_files: shared.clone(),
                    recommendation: format!(
                        "Run '{}' and '{}' in separate waves (or split shared file edits in {}).",
                        a.title,
                        b.title,
                        shared.join(", ")
                    ),
                });
            }
        }
    }

    // Greedy graph coloring (largest collision degree first) -> minimum conflict-free parallel waves!
    let mut order: Vec<&PlannedTaskInput> = tasks.iter().collect();
    order.sort_by(|a, b| {
        let da = neighbors.get(&a.id).map(|s| s.len()).unwrap_or(0);
        let db = neighbors.get(&b.id).map(|s| s.len()).unwrap_or(0);
        db.cmp(&da).then_with(|| a.id.cmp(&b.id))
    });

    let mut waves: Vec<Vec<String>> = Vec::new();
    for task in order {
        let nbs = neighbors.get(&task.id).cloned().unwrap_or_default();
        let mut placed = false;
        for wave in &mut waves {
            if !wave.iter().any(|existing| nbs.contains(existing)) {
                wave.push(task.id.clone());
                placed = true;
                break;
            }
        }
        if !placed {
            waves.push(vec![task.id.clone()]);
        }
    }

    let summary = if collisions.is_empty() {
        format!(
            "All {} tasks have disjoint predicted file footprints — safe to run together in 1 parallel wave.",
            tasks.len()
        )
    } else {
        format!(
            "Detected {} predicted file collision(s) across {} tasks; scheduled into {} conflict-free parallel wave(s).",
            collisions.len(),
            tasks.len(),
            waves.len()
        )
    };

    ConflictAwarePlan {
        parallel_waves: waves,
        collisions,
        summary,
    }
}

fn normalize_rel(p: &str) -> String {
    p.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedules_colliding_tasks_into_separate_waves() {
        let tasks = vec![
            PlannedTaskInput {
                id: "t1".into(),
                title: "Refactor auth".into(),
                predicted_files: vec!["src/auth.rs".into(), "src/routes.rs".into()],
            },
            PlannedTaskInput {
                id: "t2".into(),
                title: "Add login validation".into(),
                predicted_files: vec!["src/auth.rs".into()],
            },
            PlannedTaskInput {
                id: "t3".into(),
                title: "Update docs".into(),
                predicted_files: vec!["README.md".into()],
            },
        ];

        let plan = plan_conflict_aware_waves(&tasks);
        assert_eq!(plan.collisions.len(), 1);
        assert_eq!(plan.parallel_waves.len(), 2);
        // t1 and t2 must NEVER be in the same wave!
        for wave in &plan.parallel_waves {
            assert!(!(wave.contains(&"t1".to_string()) && wave.contains(&"t2".to_string())));
        }
    }
}
