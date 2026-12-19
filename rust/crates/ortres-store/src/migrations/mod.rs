#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations.ts` lines 1-412: the migration manifest,
//! V2-preview history checks, and the pending-migration probe.
//!
//! `makeMigrationLoader`, the `Migrator` runner (`run`), and `runMigrations` are not ported:
//! they need the Effect SQL `Migrator` and the 144 `Migrations/NNN_*.ts` migration modules,
//! none of which exist in Rust yet.

use std::collections::HashMap;

use rusqlite::Connection;

use crate::reconcile_v2_preview_migration::MigrationRow;

/// `migrationEntries`: id and name of every migration; the per-file migration effect is not
/// generated in Rust yet, so the third tuple element is omitted.
pub const MIGRATION_ENTRIES: &[(i64, &str)] = &[
    (1, "OrchestrationEvents"),
    (2, "OrchestrationCommandReceipts"),
    (3, "CheckpointDiffBlobs"),
    (4, "ProviderSessionRuntime"),
    (5, "Projections"),
    (6, "ProjectionThreadSessionRuntimeModeColumns"),
    (7, "ProjectionThreadMessageAttachments"),
    (8, "ProjectionThreadActivitySequence"),
    (9, "ProviderSessionRuntimeMode"),
    (10, "ProjectionThreadsRuntimeMode"),
    (11, "OrchestrationThreadCreatedRuntimeMode"),
    (12, "ProjectionThreadsInteractionMode"),
    (13, "ProjectionThreadProposedPlans"),
    (14, "ProjectionThreadProposedPlanImplementation"),
    (15, "ProjectionTurnsSourceProposedPlan"),
    (16, "CanonicalizeModelSelections"),
    (17, "ProjectionThreadsArchivedAt"),
    (18, "ProjectionThreadsArchivedAtIndex"),
    (19, "ProjectionSnapshotLookupIndexes"),
    (20, "AuthAccessManagement"),
    (21, "AuthSessionClientMetadata"),
    (22, "AuthSessionLastConnectedAt"),
    (23, "ProjectionThreadShellSummary"),
    (24, "BackfillProjectionThreadShellSummary"),
    (25, "CleanupInvalidProjectionPendingApprovals"),
    (26, "CanonicalizeModelSelectionOptions"),
    (27, "ProviderSessionRuntimeInstanceId"),
    (28, "ProjectionThreadSessionInstanceId"),
    (29, "ProjectionThreadDetailOrderingIndexes"),
    (30, "ProjectionThreadShellArchiveIndexes"),
    (31, "AuthAuthorizationScopes"),
    (32, "AuthPairingProofKeyThumbprint"),
    (33, "ProjectionThreadsSettled"),
    (34, "ProjectionThreadsSnoozed"),
    (35, "ProjectionThreadTitleRegeneration"),
    (36, "ProjectionThreadsPinned"),
    (37, "ProjectionTurnsKeysetIndex"),
    (38, "ProjectionThreadsPinOrderKey"),
    (39, "ProjectionProjectsDefaultThreadEnvMode"),
    (40, "ProjectionProjectFaviconPath"),
    (41, "AuthSessionClientConnection"),
    (42, "ProjectionThreadLinkedPullRequest"),
    (43, "ProjectionThreadsUnsettledAt"),
    (44, "ClearAutomaticProjectModelDefaults"),
    (45, "ProjectionProjectsAutoPull"),
    (46, "RepairAutomaticSettlementTimestamps"),
    (47, "ProjectionProjectIcon"),
    (48, "ProjectionThreadBranchPullRequest"),
    (49, "ProjectionThreadsActiveOrderKey"),
    (50, "ProjectionThreadPullRequests"),
    (51, "ProjectionThreadMessageContext"),
    (52, "ProjectionThreadTitleState"),
    (53, "PullRequestFilesViewed"),
    (54, "ProjectionThreadsAutoSettleDisabledAt"),
    (55, "OrchestrationV2"),
    (56, "RemoveRedundantProjectionIndexes"),
    (57, "ScheduledTaskWebhooks"),
    (58, "WebhookRelayDeliveries"),
    (59, "McpAppModelContext"),
    (60, "ThreadSnapshotWindowIndexes"),
    (61, "PullRequestReviewGuides"),
    (62, "ThreadFailureLookupIndex"),
    (63, "DropUnusedV1Projections"),
    (64, "CanonicalizeThreadPullRequestLinks"),
    (65, "CodexUsageNativeTurnIndex"),
    (66, "RepairClientSettlementTimestamps"),
    (67, "WebhookDedupe"),
    (68, "ShellStopRequestIndex"),
    (69, "ThreadMessageSearch"),
    (70, "PeerLinks"),
    (71, "PeerLinkFence"),
    (72, "WaitingLinkRequestIndex"),
    (73, "ActiveTurnItemIndexes"),
    (74, "ExcludeAttachmentPlaceholdersFromSearch"),
    (75, "SubagentDeliveryState"),
    (76, "ProjectionProjectsPinArchive"),
    (77, "RepairBooleanSettledOverride"),
    (78, "DropOrchestrationEventCorrelationIndex"),
    (79, "DelegatedRecoveryIndexes"),
    (80, "ScheduledTaskThreadMode"),
    (81, "InferenceRequests"),
    (82, "InferenceRequestRouting"),
    (103, "ProjectionMessageSearchText"),
    (104, "TurnItemConversationIndex"),
    (105, "CommandReadIndexes"),
    (106, "LastExecutedRunIndex"),
    (107, "TurnItemCounts"),
    (108, "QueuedTurnInputIndex"),
    (109, "ProjectionProjectsCustomTitle"),
    (110, "TurnItemTypeStatusIndex"),
    (111, "ShellThreadReadIndexes"),
    (112, "AuthConnectDevices"),
    (113, "AuthConnectDeniedRequests"),
    (114, "QueuedTurnInputIndexJsonValid"),
    (115, "ProviderTurnAttemptIndex"),
    (116, "TurnItemMessageOrdinalIndex"),
    (117, "TurnItemInlineWorkOutput"),
    (118, "RepairStaleTitleRegeneration"),
    (119, "IssueTrackerBindings"),
    (120, "ActiveShellIndexIndexes"),
    (121, "BackgroundRecoveryIndexes"),
    (122, "TurnStartReadIndexes"),
    (123, "DelegatedTaskReadIndexes"),
    (124, "ThreadItemCounts"),
    (125, "InferenceDiagnostics"),
    (126, "IssueTrackerAdditionalScopes"),
    (127, "ProjectionProjectsTrackedFolders"),
    (128, "TaskFolders"),
    (129, "WorktreePathKeyIndex"),
    (130, "DeferredSlashCommandIndex"),
    (132, "IssueTrackerAccounts"),
    (133, "Workflows"),
    (134, "SupersededRunAttemptIndex"),
    (135, "LayoutCommandApprovals"),
    (136, "WorkflowSkippedRuns"),
    (137, "WorkflowRunIndexes"),
    (138, "WorkflowRunTags"),
    (139, "AgentTaskList"),
    (140, "AgentTaskScheduling"),
    (141, "AgentTaskStatuses"),
    (142, "AgentTaskOwnership"),
    (143, "TeamWorkspaces"),
    (144, "TeamWorkspaceLeases"),
];

/// `migrationManifest`: the `[id, name]` pairs of `migrationEntries`.
pub const MIGRATION_MANIFEST: &[(i64, &str)] = MIGRATION_ENTRIES;

/// `FIRST_V2_MIGRATION_ID`: first id that creates the V2 schema.
pub const FIRST_V2_MIGRATION_ID: i64 = 55;

/// `latestMigrationId`: highest id in `migrationEntries`.
pub const LATEST_MIGRATION_ID: i64 = {
    let mut latest = 0;
    let mut index = 0;
    while index < MIGRATION_ENTRIES.len() {
        if MIGRATION_ENTRIES[index].0 > latest {
            latest = MIGRATION_ENTRIES[index].0;
        }
        index += 1;
    }
    latest
};

/// `skippedV2Migrations`: V2 migration entries up to the highest recorded id (and `through_id`)
/// whose ledger row is missing or has a different name.
pub fn skipped_v2_migrations(recorded: &[MigrationRow], through_id: Option<i64>) -> Vec<String> {
    let latest_recorded_id = recorded.iter().map(|row| row.id).max().unwrap_or(0).max(0);
    let recorded_names: HashMap<i64, &str> = recorded
        .iter()
        .map(|row| (row.id, row.name.as_str()))
        .collect();
    let mut skipped = Vec::new();
    for &(id, name) in MIGRATION_MANIFEST {
        if id < FIRST_V2_MIGRATION_ID || id > latest_recorded_id {
            continue;
        }
        if let Some(through_id) = through_id
            && id > through_id
        {
            continue;
        }
        let recorded_name = recorded_names.get(&id).copied();
        if recorded_name != Some(name) {
            skipped.push(format!(
                "{id}_{name} (recorded: {})",
                recorded_name.unwrap_or("nothing")
            ));
        }
    }
    skipped
}

/// `Migrator.MigrationError` with `kind: "BadState"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationError {
    pub kind: &'static str,
    pub message: String,
}

impl std::fmt::Display for MigrationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for MigrationError {}

/// `assertV2MigrationsCanRun`: reject a ledger whose highest recorded id would skip V2 schema.
pub fn assert_v2_migrations_can_run(
    conn: &Connection,
    through_id: Option<i64>,
) -> Result<(), String> {
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'effect_sql_migrations'",
            [],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    if tables == 0 {
        return Ok(());
    }
    let recorded = read_recorded(conn).map_err(|error| error.to_string())?;
    let skipped = skipped_v2_migrations(&recorded, through_id);
    if skipped.is_empty() {
        return Ok(());
    }
    let latest_recorded_id = recorded.iter().map(|row| row.id).max().unwrap_or(0).max(0);
    let message = format!(
        "This database's migration history would skip required schema migrations: {}. The migrator skips every id up to the highest recorded id ({}), regardless of name. It was probably written by a different build. Start the build that wrote it, or report this migration history so an upgrade path can be added.",
        skipped.join(", "),
        latest_recorded_id
    );
    Err(message)
}

/// `hasPendingMigrations`: true when there is no ledger yet, the highest recorded id is below the
/// latest migration, or a V2 preview row (ids 53/54 named `OrchestrationV2`) remains.
pub fn has_pending_migrations(conn: &Connection) -> Result<bool, rusqlite::Error> {
    let tables: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'effect_sql_migrations'",
        [],
        |row| row.get(0),
    )?;
    if tables == 0 {
        return Ok(true);
    }
    let (latest_id, preview_rows): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT MAX(migration_id) AS latestId, SUM(name = 'OrchestrationV2' AND migration_id IN (53, 54)) AS previewRows FROM effect_sql_migrations",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(latest_id.unwrap_or(0) < LATEST_MIGRATION_ID || preview_rows.unwrap_or(0) > 0)
}

/// `RunMigrationsOptions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunMigrationsOptions {
    pub to_migration_inclusive: Option<i64>,
}

fn read_recorded(conn: &Connection) -> Result<Vec<MigrationRow>, rusqlite::Error> {
    let mut statement = conn.prepare("SELECT migration_id, name FROM effect_sql_migrations")?;
    let rows = statement.query_map([], |row| {
        Ok(MigrationRow {
            id: row.get(0)?,
            name: row.get(1)?,
        })
    })?;
    rows.collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn row(id: i64, name: &str) -> MigrationRow {
        MigrationRow {
            id,
            name: name.to_owned(),
        }
    }

    fn ledger(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE effect_sql_migrations (migration_id INTEGER NOT NULL PRIMARY KEY, name TEXT NOT NULL)",
        )
        .unwrap();
    }

    #[test]
    fn manifest_lists_every_entry_and_ends_at_team_workspace_leases() {
        assert_eq!(MIGRATION_MANIFEST.len(), 123);
        assert_eq!(
            MIGRATION_MANIFEST.first(),
            Some(&(1, "OrchestrationEvents"))
        );
        assert_eq!(
            MIGRATION_MANIFEST.last(),
            Some(&(144, "TeamWorkspaceLeases"))
        );
        assert_eq!(LATEST_MIGRATION_ID, 144);
        assert_eq!(FIRST_V2_MIGRATION_ID, 55);
        assert!(MIGRATION_MANIFEST.contains(&(55, "OrchestrationV2")));
        assert!(MIGRATION_MANIFEST.contains(&(81, "InferenceRequests")));
        assert!(MIGRATION_MANIFEST.contains(&(82, "InferenceRequestRouting")));
        assert!(MIGRATION_MANIFEST.contains(&(103, "ProjectionMessageSearchText")));
    }

    #[test]
    fn skipped_v2_migrations_only_checks_recorded_v2_entries() {
        assert_eq!(skipped_v2_migrations(&[], None), Vec::<String>::new());
        let early = vec![
            row(1, "OrchestrationEvents"),
            row(54, "ProjectionThreadsAutoSettleDisabledAt"),
        ];
        assert_eq!(skipped_v2_migrations(&early, None), Vec::<String>::new());
        let recorded = vec![
            row(54, "ProjectionThreadsAutoSettleDisabledAt"),
            row(55, "FutureMainMigration"),
            row(56, "RemoveRedundantProjectionIndexes"),
        ];
        assert_eq!(
            skipped_v2_migrations(&recorded, None),
            vec!["55_OrchestrationV2 (recorded: FutureMainMigration)".to_string()]
        );
    }

    #[test]
    fn skipped_v2_migrations_reports_missing_names_through_the_limit() {
        let recorded = vec![
            row(54, "ProjectionThreadsAutoSettleDisabledAt"),
            row(144, "NewerV2Migration"),
        ];
        let all = skipped_v2_migrations(&recorded, None);
        assert!(all.contains(&"55_OrchestrationV2 (recorded: nothing)".to_string()));
        assert!(all.contains(&"144_TeamWorkspaceLeases (recorded: NewerV2Migration)".to_string()));
        let through = skipped_v2_migrations(&recorded, Some(56));
        assert_eq!(
            through,
            vec![
                "55_OrchestrationV2 (recorded: nothing)".to_string(),
                "56_RemoveRedundantProjectionIndexes (recorded: nothing)".to_string(),
            ]
        );
    }

    #[test]
    fn has_pending_migrations_and_assert_checks_follow_the_ledger() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(has_pending_migrations(&conn).unwrap());
        assert_v2_migrations_can_run(&conn, None).unwrap();
        ledger(&conn);
        assert!(has_pending_migrations(&conn).unwrap());
        conn.execute(
            "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (54, 'ProjectionThreadsAutoSettleDisabledAt')",
            [],
        )
        .unwrap();
        assert!(has_pending_migrations(&conn).unwrap());
        assert_v2_migrations_can_run(&conn, None).unwrap();
        conn.execute(
            "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (53, 'OrchestrationV2')",
            [],
        )
        .unwrap();
        assert!(has_pending_migrations(&conn).unwrap());
    }

    #[test]
    fn assert_rejects_collisions_and_missing_v2_rows() {
        let conn = Connection::open_in_memory().unwrap();
        ledger(&conn);
        conn.execute(
            "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (55, 'FutureMainMigration')",
            [],
        )
        .unwrap();
        let error = assert_v2_migrations_can_run(&conn, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("55_OrchestrationV2 (recorded: FutureMainMigration)")
        );
        assert!(error.to_string().contains("highest recorded id (55)"));
        assert_v2_migrations_can_run(&conn, Some(54)).unwrap();
    }
}
