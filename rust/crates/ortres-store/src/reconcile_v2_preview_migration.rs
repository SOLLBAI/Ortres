#![allow(dead_code)]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationRow {
    pub id: i64,
    pub name: String,
}

enum PreviewId {
    Id(i64),
    Invalid,
}

// Previews used V2 ids 53/54; preserve their schema and import progress while reserving main's ids.
fn v2_preview_id(history: &[MigrationRow]) -> Option<PreviewId> {
    let later: Vec<&MigrationRow> = history.iter().filter(|row| row.id >= 53).collect();
    let legacy_position = later
        .iter()
        .position(|row| row.name == "OrchestrationV2" && (row.id == 53 || row.id == 54))?;
    let legacy = later[legacy_position];
    let valid = later.iter().enumerate().all(|(position, row)| {
        position == legacy_position
            || (legacy.id == 54
                && ((row.id == 53 && row.name == "PullRequestFilesViewed")
                    || (row.id == 55 && row.name == "RemoveRedundantProjectionIndexes")))
    });
    Some(if valid {
        PreviewId::Id(legacy.id)
    } else {
        PreviewId::Invalid
    })
}

fn migration_row(id: i64, name: &str) -> MigrationRow {
    MigrationRow {
        id,
        name: name.to_owned(),
    }
}

/// The history as startup's preview reconciliation leaves it, or `None` when startup rejects it.
pub fn reconciled_v2_preview_history(history: &[MigrationRow]) -> Option<Vec<MigrationRow>> {
    let preview_id = v2_preview_id(history);
    match preview_id {
        None => Some(history.to_vec()),
        Some(PreviewId::Invalid) => None,
        Some(PreviewId::Id(_)) => {
            let mut reconciled: Vec<MigrationRow> =
                history.iter().filter(|row| row.id < 53).cloned().collect();
            reconciled.push(migration_row(53, "PullRequestFilesViewed"));
            reconciled.push(migration_row(54, "ProjectionThreadsAutoSettleDisabledAt"));
            reconciled.push(migration_row(55, "OrchestrationV2"));
            if history.iter().any(|row| row.id == 55) {
                reconciled.push(migration_row(56, "RemoveRedundantProjectionIndexes"));
            }
            Some(reconciled)
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn row(id: i64, name: &str) -> MigrationRow {
        MigrationRow {
            id,
            name: name.to_owned(),
        }
    }

    #[test]
    fn leaves_history_without_a_preview_migration_untouched() {
        let history = vec![row(1, "Initial"), row(52, "BeforePreview")];
        assert_eq!(
            reconciled_v2_preview_history(&history),
            Some(history.clone())
        );
        assert_eq!(reconciled_v2_preview_history(&[]), Some(Vec::new()));
        let other_53 = vec![row(1, "Initial"), row(53, "SomethingElse")];
        assert_eq!(reconciled_v2_preview_history(&other_53), Some(other_53));
    }

    #[test]
    fn upgrades_preview_53_into_the_canonical_history() {
        let history = vec![
            row(1, "Initial"),
            row(52, "BeforePreview"),
            row(53, "OrchestrationV2"),
        ];
        assert_eq!(
            reconciled_v2_preview_history(&history),
            Some(vec![
                row(1, "Initial"),
                row(52, "BeforePreview"),
                row(53, "PullRequestFilesViewed"),
                row(54, "ProjectionThreadsAutoSettleDisabledAt"),
                row(55, "OrchestrationV2"),
            ])
        );
    }

    #[test]
    fn upgrades_preview_54_with_or_without_the_intermediate_migration() {
        let preview_54 = vec![
            row(1, "Initial"),
            row(53, "PullRequestFilesViewed"),
            row(54, "OrchestrationV2"),
        ];
        assert_eq!(
            reconciled_v2_preview_history(&preview_54),
            Some(vec![
                row(1, "Initial"),
                row(53, "PullRequestFilesViewed"),
                row(54, "ProjectionThreadsAutoSettleDisabledAt"),
                row(55, "OrchestrationV2"),
            ])
        );
        let with_indexes = vec![
            row(1, "Initial"),
            row(53, "PullRequestFilesViewed"),
            row(54, "OrchestrationV2"),
            row(55, "RemoveRedundantProjectionIndexes"),
        ];
        assert_eq!(
            reconciled_v2_preview_history(&with_indexes),
            Some(vec![
                row(1, "Initial"),
                row(53, "PullRequestFilesViewed"),
                row(54, "ProjectionThreadsAutoSettleDisabledAt"),
                row(55, "OrchestrationV2"),
                row(56, "RemoveRedundantProjectionIndexes"),
            ])
        );
    }

    #[test]
    fn rejects_unexpected_later_migrations() {
        let unknown_fork = vec![row(53, "OrchestrationV2"), row(54, "UnknownFork")];
        assert_eq!(reconciled_v2_preview_history(&unknown_fork), None);
        let preview_53_with_indexes = vec![
            row(53, "OrchestrationV2"),
            row(55, "RemoveRedundantProjectionIndexes"),
        ];
        assert_eq!(
            reconciled_v2_preview_history(&preview_53_with_indexes),
            None
        );
        let unexpected_after_54 = vec![
            row(53, "PullRequestFilesViewed"),
            row(54, "OrchestrationV2"),
            row(57, "ScheduledTaskWebhooks"),
        ];
        assert_eq!(reconciled_v2_preview_history(&unexpected_after_54), None);
    }
}
