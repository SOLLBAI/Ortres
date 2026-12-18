#![allow(dead_code)]

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRollup {
    pub parts_total: usize,
    pub parts_done: usize,
    pub needs_decision: bool,
    pub awaiting_confirmation: bool,
}

/// `RollupSource`: the `Task` fields the rollup reads, plus the derived `rollup` set by `withTaskRollups`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollupSource {
    pub id: String,
    pub parent_task_id: Option<String>,
    pub status: String,
    pub needs_user: Option<bool>,
    pub requires_confirmation: Option<bool>,
    pub confirmed_at: Option<String>,
    pub rollup: Option<TaskRollup>,
}

/// `FINISHED_FOR_DECISION`: statuses where a part no longer needs the user's decision.
pub const FINISHED_FOR_DECISION: [&str; 3] = ["done", "cancelled", "failed"];

/// Parts roll up to the backlog item without the board listing agents. A part
/// that needs the user keeps the parent flagged until it finishes.
pub fn build_task_rollups(tasks: &[RollupSource]) -> HashMap<String, TaskRollup> {
    let by_id: HashMap<&str, &RollupSource> =
        tasks.iter().map(|task| (task.id.as_str(), task)).collect();
    let mut children_by_parent: HashMap<&str, Vec<&RollupSource>> = HashMap::new();
    for task in tasks {
        let Some(parent_task_id) = task.parent_task_id.as_deref() else {
            continue;
        };
        children_by_parent
            .entry(parent_task_id)
            .or_default()
            .push(task);
    }

    let mut rollups = HashMap::new();
    for parent in by_id.values() {
        let children = children_by_parent
            .get(parent.id.as_str())
            .map(Vec::as_slice)
            .unwrap_or_default();
        if children.is_empty() && parent.requires_confirmation != Some(true) {
            continue;
        }
        let parts_total = children.len();
        let parts_done = children
            .iter()
            .filter(|child| child.status == "done")
            .count();
        let parts_cancelled = children
            .iter()
            .filter(|child| child.status == "cancelled")
            .count();
        let needs_decision = children.iter().any(|child| {
            child.needs_user == Some(true)
                && !FINISHED_FOR_DECISION.contains(&child.status.as_str())
        });
        let awaiting_confirmation = parent.requires_confirmation == Some(true)
            && parent.confirmed_at.is_none()
            && parent.status != "done"
            && parent.status != "cancelled"
            && parts_done + parts_cancelled == parts_total;
        rollups.insert(
            parent.id.clone(),
            TaskRollup {
                parts_total,
                parts_done,
                needs_decision,
                awaiting_confirmation,
            },
        );
    }
    rollups
}

/// Attach the derived rollup to every parent; leaves ad-hoc work untouched.
pub fn with_task_rollups(tasks: &[RollupSource]) -> Vec<RollupSource> {
    let rollups = build_task_rollups(tasks);
    tasks
        .iter()
        .map(|task| {
            let mut task = task.clone();
            task.rollup = rollups.get(&task.id).cloned();
            task
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Extra<'a> {
        parent_task_id: Option<&'a str>,
        needs_user: Option<bool>,
        requires_confirmation: Option<bool>,
        confirmed_at: Option<&'a str>,
    }

    impl Default for Extra<'_> {
        fn default() -> Self {
            Self {
                parent_task_id: None,
                needs_user: None,
                requires_confirmation: None,
                confirmed_at: None,
            }
        }
    }

    fn task(id: &str, status: &str, extra: Extra<'_>) -> RollupSource {
        RollupSource {
            id: id.to_owned(),
            parent_task_id: extra.parent_task_id.map(str::to_owned),
            status: status.to_owned(),
            needs_user: extra.needs_user,
            requires_confirmation: extra.requires_confirmation,
            confirmed_at: extra.confirmed_at.map(str::to_owned),
            rollup: None,
        }
    }

    fn rollup(
        parts_total: usize,
        parts_done: usize,
        needs_decision: bool,
        awaiting_confirmation: bool,
    ) -> TaskRollup {
        TaskRollup {
            parts_total,
            parts_done,
            needs_decision,
            awaiting_confirmation,
        }
    }

    #[test]
    fn counts_done_parts_without_listing_the_parts() {
        let rollups = build_task_rollups(&[
            task(
                "backlog",
                "in_progress",
                Extra {
                    requires_confirmation: Some(true),
                    ..Extra::default()
                },
            ),
            task(
                "api",
                "done",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
            task(
                "tests",
                "in_progress",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
            task(
                "review",
                "todo",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
        ]);
        assert_eq!(rollups.get("backlog"), Some(&rollup(3, 1, false, false)));
    }

    #[test]
    fn waits_for_the_user_when_every_part_is_done() {
        let rollups = build_task_rollups(&[
            task(
                "backlog",
                "in_review",
                Extra {
                    requires_confirmation: Some(true),
                    ..Extra::default()
                },
            ),
            task(
                "api",
                "done",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
            task(
                "tests",
                "done",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
        ]);
        assert_eq!(rollups.get("backlog"), Some(&rollup(2, 2, false, true)));
    }

    #[test]
    fn does_not_wait_once_the_parent_is_confirmed_or_needs_no_confirmation() {
        let confirmed = build_task_rollups(&[
            task(
                "backlog",
                "done",
                Extra {
                    requires_confirmation: Some(true),
                    confirmed_at: Some("2026-01-01T00:00:00Z"),
                    ..Extra::default()
                },
            ),
            task(
                "api",
                "done",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
        ]);
        let unowned = build_task_rollups(&[
            task("backlog", "in_review", Extra::default()),
            task(
                "api",
                "done",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
        ]);
        assert_eq!(
            confirmed
                .get("backlog")
                .map(|rollup| rollup.awaiting_confirmation),
            Some(false)
        );
        assert_eq!(
            unowned
                .get("backlog")
                .map(|rollup| rollup.awaiting_confirmation),
            Some(false)
        );
    }

    #[test]
    fn flags_the_parent_while_a_part_needs_the_user() {
        let rollups = build_task_rollups(&[
            task("backlog", "in_progress", Extra::default()),
            task(
                "api",
                "blocked",
                Extra {
                    parent_task_id: Some("backlog"),
                    needs_user: Some(true),
                    ..Extra::default()
                },
            ),
            task(
                "tests",
                "done",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
        ]);
        assert_eq!(rollups.get("backlog"), Some(&rollup(2, 1, true, false)));
    }

    #[test]
    fn clears_the_decision_flag_when_the_part_finishes_or_is_cancelled() {
        let finished = build_task_rollups(&[
            task("backlog", "in_progress", Extra::default()),
            task(
                "api",
                "done",
                Extra {
                    parent_task_id: Some("backlog"),
                    needs_user: Some(true),
                    ..Extra::default()
                },
            ),
            task(
                "tests",
                "cancelled",
                Extra {
                    parent_task_id: Some("backlog"),
                    needs_user: Some(true),
                    ..Extra::default()
                },
            ),
        ]);
        assert_eq!(
            finished.get("backlog").map(|rollup| rollup.needs_decision),
            Some(false)
        );
    }

    #[test]
    fn waits_for_confirmation_when_a_task_has_no_parts() {
        let rollups = build_task_rollups(&[task(
            "backlog",
            "in_review",
            Extra {
                requires_confirmation: Some(true),
                ..Extra::default()
            },
        )]);
        assert_eq!(rollups.get("backlog"), Some(&rollup(0, 0, false, true)));
    }

    #[test]
    fn treats_cancelled_parts_as_not_blocking_confirmation() {
        let rollups = build_task_rollups(&[
            task(
                "backlog",
                "in_progress",
                Extra {
                    requires_confirmation: Some(true),
                    ..Extra::default()
                },
            ),
            task(
                "api",
                "done",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
            task(
                "tests",
                "cancelled",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
        ]);
        assert_eq!(rollups.get("backlog"), Some(&rollup(2, 1, false, true)));
    }

    #[test]
    fn keeps_failed_parts_blocking_confirmation() {
        let rollups = build_task_rollups(&[
            task(
                "backlog",
                "in_progress",
                Extra {
                    requires_confirmation: Some(true),
                    ..Extra::default()
                },
            ),
            task(
                "api",
                "failed",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
        ]);
        assert_eq!(
            rollups
                .get("backlog")
                .map(|rollup| rollup.awaiting_confirmation),
            Some(false)
        );
    }

    #[test]
    fn does_not_roll_up_adhoc_work() {
        let rollups = build_task_rollups(&[task("standalone", "todo", Extra::default())]);
        assert_eq!(rollups.get("standalone"), None);
    }

    #[test]
    fn attaches_rollups_only_to_parents() {
        let tasks = with_task_rollups(&[
            task(
                "backlog",
                "in_progress",
                Extra {
                    requires_confirmation: Some(true),
                    ..Extra::default()
                },
            ),
            task(
                "api",
                "done",
                Extra {
                    parent_task_id: Some("backlog"),
                    ..Extra::default()
                },
            ),
            task("standalone", "todo", Extra::default()),
        ]);
        assert_eq!(tasks[0].rollup, Some(rollup(1, 1, false, true)));
        assert_eq!(tasks[1].rollup, None);
        assert_eq!(tasks[2].rollup, None);
    }
}
