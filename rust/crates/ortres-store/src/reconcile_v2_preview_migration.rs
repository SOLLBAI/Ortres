#![allow(dead_code)]

use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::migrations::{
    ApplyMigration, MigrationError, RunMigrationsError, apply_migration, has_ledger,
};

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

/// `reconcileV2PreviewMigration`: moves a preview's ledger rows to the ids main uses and runs the
/// migrations main put at 53 and 54. Returns those it ran.
pub fn reconcile_v2_preview_migration(
    conn: &Connection,
    apply: ApplyMigration<'_>,
) -> Result<Vec<(i64, String)>, RunMigrationsError> {
    let transaction = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if !has_ledger(&transaction)? {
        return Ok(Vec::new());
    }
    let history = transaction
        .prepare("SELECT migration_id, name FROM effect_sql_migrations WHERE migration_id >= 53")?
        .query_map([], |row| {
            Ok(MigrationRow {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let preview_id = match v2_preview_id(&history) {
        None => return Ok(Vec::new()),
        Some(PreviewId::Invalid) => {
            return Err(MigrationError {
                kind: "BadState",
                message: "Cannot upgrade V2 preview with unexpected later migrations.".to_owned(),
            }
            .into());
        }
        Some(PreviewId::Id(id)) => id,
    };
    let mut executed = Vec::new();
    if preview_id == 53 {
        apply_migration(&transaction, apply, 53, "PullRequestFilesViewed")?;
        executed.push((53, "PullRequestFilesViewed".to_owned()));
    }
    apply_migration(
        &transaction,
        apply,
        54,
        "ProjectionThreadsAutoSettleDisabledAt",
    )?;
    executed.push((54, "ProjectionThreadsAutoSettleDisabledAt".to_owned()));
    // Move the later entry first to avoid a primary-key collision.
    transaction.execute(
        "UPDATE effect_sql_migrations SET migration_id = 56 WHERE migration_id = 55 AND name = 'RemoveRedundantProjectionIndexes'",
        [],
    )?;
    transaction.execute(
        "UPDATE effect_sql_migrations SET migration_id = 55 WHERE migration_id = ?1 AND name = 'OrchestrationV2'",
        [preview_id],
    )?;
    if preview_id == 53 {
        transaction.execute(
            "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (53, 'PullRequestFilesViewed')",
            [],
        )?;
    }
    transaction.execute(
        "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (54, 'ProjectionThreadsAutoSettleDisabledAt')",
        [],
    )?;
    transaction.commit()?;
    Ok(executed)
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
