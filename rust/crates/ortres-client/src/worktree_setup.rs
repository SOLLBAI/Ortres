#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeSetupStageId {
    Fetch,
    Checkout,
    Submodules,
    SetupScript,
    Agent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeSetupStageStatus {
    Pending,
    Running,
    Done,
    Skipped,
    Warning,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeSetupPhase {
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeSetupStage {
    pub id: WorktreeSetupStageId,
    pub status: WorktreeSetupStageStatus,
}

/// The fields of `WorktreeSetupSnapshot` this module reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeSetupSnapshot {
    pub phase: WorktreeSetupPhase,
    pub stages: Vec<WorktreeSetupStage>,
    pub sequence: u64,
}

/// `Pick<OrchestrationV2Run, "startedAt">`; `started_at` is `None` when the run has not started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeSetupRun {
    /// `startedAt`
    pub started_at: Option<String>,
}

/// Returns `live` or `recorded` itself (a reference), or `None`.
pub fn resolve_visible_worktree_setup<'a>(
    live: Option<&'a WorktreeSetupSnapshot>,
    recorded: Option<&'a WorktreeSetupSnapshot>,
    runs: &[WorktreeSetupRun],
    follow_up_sent: bool,
) -> Option<&'a WorktreeSetupSnapshot> {
    let snapshot = match (live, recorded) {
        (Some(live), Some(recorded)) => {
            if live.sequence >= recorded.sequence {
                live
            } else {
                recorded
            }
        }
        (Some(live), None) => live,
        (None, recorded) => recorded?,
    };
    if snapshot.phase == WorktreeSetupPhase::Running {
        return Some(snapshot);
    }
    if follow_up_sent {
        return None;
    }
    if snapshot.phase != WorktreeSetupPhase::Done {
        return Some(snapshot);
    }
    if !runs.iter().any(|run| run.started_at.is_some()) {
        return Some(snapshot);
    }
    if snapshot
        .stages
        .iter()
        .any(|stage| stage.status == WorktreeSetupStageStatus::Failed)
    {
        Some(snapshot)
    } else {
        None
    }
}

pub fn worktree_setup_agent_started(snapshot: &WorktreeSetupSnapshot) -> bool {
    snapshot.stages.iter().any(|stage| {
        stage.id == WorktreeSetupStageId::Agent && stage.status == WorktreeSetupStageStatus::Done
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn snap(
        sequence: u64,
        phase: WorktreeSetupPhase,
        stages: &[(WorktreeSetupStageId, WorktreeSetupStageStatus)],
    ) -> WorktreeSetupSnapshot {
        WorktreeSetupSnapshot {
            phase,
            stages: stages
                .iter()
                .map(|(id, status)| WorktreeSetupStage {
                    id: *id,
                    status: *status,
                })
                .collect(),
            sequence,
        }
    }

    fn started() -> WorktreeSetupRun {
        WorktreeSetupRun {
            started_at: Some("y".to_owned()),
        }
    }

    fn not_started() -> WorktreeSetupRun {
        WorktreeSetupRun { started_at: None }
    }

    fn sequence<'a>(
        live: Option<&'a WorktreeSetupSnapshot>,
        recorded: Option<&'a WorktreeSetupSnapshot>,
        runs: &[WorktreeSetupRun],
        follow_up_sent: bool,
    ) -> Option<u64> {
        resolve_visible_worktree_setup(live, recorded, runs, follow_up_sent).map(|s| s.sequence)
    }

    #[test]
    fn picks_the_newer_snapshot_and_lets_live_win_a_tie() {
        let live5 = snap(5, WorktreeSetupPhase::Running, &[]);
        let recorded7 = snap(7, WorktreeSetupPhase::Running, &[]);
        assert_eq!(
            sequence(Some(&live5), Some(&recorded7), &[], false),
            Some(7)
        );

        let live7 = snap(7, WorktreeSetupPhase::Running, &[]);
        let recorded7_done = snap(7, WorktreeSetupPhase::Done, &[]);
        let visible =
            resolve_visible_worktree_setup(Some(&live7), Some(&recorded7_done), &[], false)
                .unwrap();
        assert_eq!(visible.sequence, 7);
        assert_eq!(visible.phase, WorktreeSetupPhase::Running);

        assert_eq!(sequence(None, None, &[], false), None);

        let live2 = snap(2, WorktreeSetupPhase::Cancelled, &[]);
        let recorded9 = snap(9, WorktreeSetupPhase::Running, &[]);
        assert_eq!(
            sequence(Some(&live2), Some(&recorded9), &[], false),
            Some(9)
        );
    }

    #[test]
    fn keeps_a_running_snapshot_even_after_a_follow_up() {
        let live3 = snap(3, WorktreeSetupPhase::Running, &[]);
        assert_eq!(sequence(Some(&live3), None, &[], true), Some(3));
    }

    #[test]
    fn hides_settled_snapshots_once_a_follow_up_is_sent_or_a_run_started() {
        let failed = snap(3, WorktreeSetupPhase::Failed, &[]);
        assert_eq!(sequence(None, Some(&failed), &[], true), None);
        assert_eq!(
            sequence(None, Some(&failed), std::slice::from_ref(&started()), false),
            Some(3)
        );

        let done = snap(3, WorktreeSetupPhase::Done, &[]);
        assert_eq!(
            sequence(
                None,
                Some(&done),
                std::slice::from_ref(&not_started()),
                false
            ),
            Some(3)
        );
        let no_failure = snap(
            3,
            WorktreeSetupPhase::Done,
            &[(WorktreeSetupStageId::Fetch, WorktreeSetupStageStatus::Done)],
        );
        assert_eq!(
            sequence(None, Some(&no_failure), &[not_started(), started()], false),
            None
        );

        let with_failure = snap(
            3,
            WorktreeSetupPhase::Done,
            &[
                (WorktreeSetupStageId::Fetch, WorktreeSetupStageStatus::Done),
                (
                    WorktreeSetupStageId::SetupScript,
                    WorktreeSetupStageStatus::Failed,
                ),
            ],
        );
        assert_eq!(
            sequence(
                None,
                Some(&with_failure),
                std::slice::from_ref(&started()),
                false
            ),
            Some(3)
        );
    }

    #[test]
    fn reports_whether_the_agent_stage_finished() {
        let agent_done = snap(
            1,
            WorktreeSetupPhase::Done,
            &[(WorktreeSetupStageId::Agent, WorktreeSetupStageStatus::Done)],
        );
        assert!(worktree_setup_agent_started(&agent_done));

        let agent_running = snap(
            1,
            WorktreeSetupPhase::Running,
            &[
                (
                    WorktreeSetupStageId::Agent,
                    WorktreeSetupStageStatus::Running,
                ),
                (WorktreeSetupStageId::Fetch, WorktreeSetupStageStatus::Done),
            ],
        );
        assert!(!worktree_setup_agent_started(&agent_running));

        let empty = snap(1, WorktreeSetupPhase::Running, &[]);
        assert!(!worktree_setup_agent_started(&empty));
    }
}
