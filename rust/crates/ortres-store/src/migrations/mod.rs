#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations.ts`: the migration manifest, V2-preview history
//! checks, the pending-migration probe and `runMigrations`.
//!
//! `run_migrations` takes what applies one as `ApplyMigration`; `run_migration_module` does so for
//! the ported `Migrations/NNN_*.ts` modules. Node still owns the database's migrations.

#[cfg(test)]
mod fixture_001_065;
#[cfg(test)]
mod golden_rows_tests;
#[cfg(test)]
mod golden_schema_tests;
mod legacy_thread_pull_request_key;
mod m001_orchestration_events;
mod m002_orchestration_command_receipts;
mod m003_checkpoint_diff_blobs;
mod m004_provider_session_runtime;
mod m005_projections;
mod m006_projection_thread_session_runtime_mode_columns;
mod m007_projection_thread_message_attachments;
mod m008_projection_thread_activity_sequence;
mod m009_provider_session_runtime_mode;
mod m010_projection_threads_runtime_mode;
mod m011_orchestration_thread_created_runtime_mode;
mod m012_projection_threads_interaction_mode;
mod m013_projection_thread_proposed_plans;
mod m014_projection_thread_proposed_plan_implementation;
mod m015_projection_turns_source_proposed_plan;
mod m016_canonicalize_model_selections;
mod m017_projection_threads_archived_at;
mod m018_projection_threads_archived_at_index;
mod m019_projection_snapshot_lookup_indexes;
mod m020_auth_access_management;
mod m021_auth_session_client_metadata;
mod m022_auth_session_last_connected_at;
mod m023_projection_thread_shell_summary;
mod m024_backfill_projection_thread_shell_summary;
mod m025_cleanup_invalid_projection_pending_approvals;
mod m026_canonicalize_model_selection_options;
mod m027_provider_session_runtime_instance_id;
mod m028_projection_thread_session_instance_id;
mod m029_projection_thread_detail_ordering_indexes;
mod m030_projection_thread_shell_archive_indexes;
mod m031_auth_authorization_scopes;
mod m032_auth_pairing_proof_key_thumbprint;
mod m033_projection_threads_settled;
mod m034_projection_threads_snoozed;
mod m035_projection_thread_title_regeneration;
mod m036_projection_threads_pinned;
mod m037_projection_turns_keyset_index;
mod m038_projection_threads_pin_order_key;
mod m039_projection_projects_default_thread_env_mode;
mod m040_projection_project_favicon_path;
mod m041_auth_session_client_connection;
mod m042_projection_thread_linked_pull_request;
mod m043_projection_threads_unsettled_at;
mod m044_clear_automatic_project_model_defaults;
mod m045_projection_projects_auto_pull;
mod m046_repair_automatic_settlement_timestamps;
mod m047_projection_project_icon;
mod m048_projection_thread_branch_pull_request;
mod m049_projection_threads_active_order_key;
mod m050_projection_thread_pull_requests;
mod m051_projection_thread_message_context;
mod m052_projection_thread_title_state;
mod m053_pull_request_files_viewed;
mod m054_projection_threads_auto_settle_disabled_at;
mod m055_orchestration_v2;
mod m056_remove_redundant_projection_indexes;
mod m057_scheduled_task_webhooks;
mod m058_webhook_relay_deliveries;
mod m059_mcp_app_model_context;
mod m060_thread_snapshot_window_indexes;
mod m061_pull_request_review_guides;
mod m062_thread_failure_lookup_index;
mod m063_drop_unused_v1_projections;
mod m064_canonicalize_thread_pull_request_links;
mod m065_codex_usage_native_turn_index;
mod m066_repair_client_settlement_timestamps;
#[cfg(test)]
mod m066_to_m144_tests;
mod m067_webhook_dedupe;
mod m068_shell_stop_request_index;
mod m069_thread_message_search;
mod m070_peer_links;
mod m071_peer_link_fence;
mod m072_waiting_link_request_index;
mod m073_active_turn_item_indexes;
mod m074_exclude_attachment_placeholders_from_search;
mod m075_subagent_delivery_state;
mod m076_projection_projects_pin_archive;
mod m077_repair_boolean_settled_override;
mod m078_drop_orchestration_event_correlation_index;
mod m079_delegated_recovery_indexes;
mod m080_scheduled_task_thread_mode;
mod m081_inference_requests;
mod m082_inference_request_routing;
mod m103_projection_message_search_text;
mod m104_turn_item_conversation_index;
mod m105_command_read_indexes;
mod m106_last_executed_run_index;
mod m107_turn_item_counts;
mod m108_queued_turn_input_index;
mod m109_projection_projects_custom_title;
mod m110_turn_item_type_status_index;
mod m111_shell_thread_read_indexes;
mod m112_auth_connect_devices;
mod m113_auth_connect_denied_requests;
mod m114_queued_turn_input_index_json_valid;
mod m115_provider_turn_attempt_index;
mod m116_turn_item_message_ordinal_index;
mod m117_turn_item_inline_work_output;
mod m118_repair_stale_title_regeneration;
mod m119_issue_tracker_bindings;
mod m120_active_shell_index_indexes;
mod m121_background_recovery_indexes;
mod m122_turn_start_read_indexes;
mod m123_delegated_task_read_indexes;
mod m124_thread_item_counts;
mod m125_inference_diagnostics;
mod m126_issue_tracker_additional_scopes;
mod m127_projection_projects_tracked_folders;
mod m128_task_folders;
mod m129_worktree_path_key_index;
mod m130_deferred_slash_command_index;
mod m132_issue_tracker_accounts;
mod m133_workflows;
mod m134_superseded_run_attempt_index;
mod m135_layout_command_approvals;
mod m136_workflow_skipped_runs;
mod m137_workflow_run_indexes;
mod m138_workflow_run_tags;
mod m139_agent_task_list;
mod m140_agent_task_scheduling;
mod m141_agent_task_statuses;
mod m142_agent_task_ownership;
mod m143_team_workspaces;
mod m144_team_workspace_leases;
mod sql_steps;

use std::collections::HashMap;

use ortres_shared::database_migration_log::{
    DATABASE_MIGRATION_PROGRESS_MESSAGE, DATABASE_MIGRATIONS_FINISHED_MESSAGE,
    DATABASE_MIGRATIONS_STARTED_MESSAGE,
};
use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};

pub use self::m069_thread_message_search::rebuild_message_search;
use crate::reconcile_v2_preview_migration::{MigrationRow, reconcile_v2_preview_migration};

/// `migrationEntries`: id and name of every migration; `run_migration_module`
/// holds what each one applies.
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

/// Applies one migration of `MIGRATION_ENTRIES`.
pub fn run_migration_module(id: i64, conn: &Connection) -> Result<(), String> {
    match id {
        1 => m001_orchestration_events::run(conn),
        2 => m002_orchestration_command_receipts::run(conn),
        3 => m003_checkpoint_diff_blobs::run(conn),
        4 => m004_provider_session_runtime::run(conn),
        5 => m005_projections::run(conn),
        6 => m006_projection_thread_session_runtime_mode_columns::run(conn),
        7 => m007_projection_thread_message_attachments::run(conn),
        8 => m008_projection_thread_activity_sequence::run(conn),
        9 => m009_provider_session_runtime_mode::run(conn),
        10 => m010_projection_threads_runtime_mode::run(conn),
        11 => m011_orchestration_thread_created_runtime_mode::run(conn),
        12 => m012_projection_threads_interaction_mode::run(conn),
        13 => m013_projection_thread_proposed_plans::run(conn),
        14 => m014_projection_thread_proposed_plan_implementation::run(conn),
        15 => m015_projection_turns_source_proposed_plan::run(conn),
        16 => m016_canonicalize_model_selections::run(conn),
        17 => m017_projection_threads_archived_at::run(conn),
        18 => m018_projection_threads_archived_at_index::run(conn),
        19 => m019_projection_snapshot_lookup_indexes::run(conn),
        20 => m020_auth_access_management::run(conn),
        21 => m021_auth_session_client_metadata::run(conn),
        22 => m022_auth_session_last_connected_at::run(conn),
        23 => m023_projection_thread_shell_summary::run(conn),
        24 => m024_backfill_projection_thread_shell_summary::run(conn),
        25 => m025_cleanup_invalid_projection_pending_approvals::run(conn),
        26 => m026_canonicalize_model_selection_options::run(conn),
        27 => m027_provider_session_runtime_instance_id::run(conn),
        28 => m028_projection_thread_session_instance_id::run(conn),
        29 => m029_projection_thread_detail_ordering_indexes::run(conn),
        30 => m030_projection_thread_shell_archive_indexes::run(conn),
        31 => m031_auth_authorization_scopes::run(conn),
        32 => m032_auth_pairing_proof_key_thumbprint::run(conn),
        33 => m033_projection_threads_settled::run(conn),
        34 => m034_projection_threads_snoozed::run(conn),
        35 => m035_projection_thread_title_regeneration::run(conn),
        36 => m036_projection_threads_pinned::run(conn),
        37 => m037_projection_turns_keyset_index::run(conn),
        38 => m038_projection_threads_pin_order_key::run(conn),
        39 => m039_projection_projects_default_thread_env_mode::run(conn),
        40 => m040_projection_project_favicon_path::run(conn),
        41 => m041_auth_session_client_connection::run(conn),
        42 => m042_projection_thread_linked_pull_request::run(conn),
        43 => m043_projection_threads_unsettled_at::run(conn),
        44 => m044_clear_automatic_project_model_defaults::run(conn),
        45 => m045_projection_projects_auto_pull::run(conn),
        46 => m046_repair_automatic_settlement_timestamps::run(conn),
        47 => m047_projection_project_icon::run(conn),
        48 => m048_projection_thread_branch_pull_request::run(conn),
        49 => m049_projection_threads_active_order_key::run(conn),
        50 => m050_projection_thread_pull_requests::run(conn),
        51 => m051_projection_thread_message_context::run(conn),
        52 => m052_projection_thread_title_state::run(conn),
        53 => m053_pull_request_files_viewed::run(conn),
        54 => m054_projection_threads_auto_settle_disabled_at::run(conn),
        55 => m055_orchestration_v2::run(conn),
        56 => m056_remove_redundant_projection_indexes::run(conn),
        57 => m057_scheduled_task_webhooks::run(conn),
        58 => m058_webhook_relay_deliveries::run(conn),
        59 => m059_mcp_app_model_context::run(conn),
        60 => m060_thread_snapshot_window_indexes::run(conn),
        61 => m061_pull_request_review_guides::run(conn),
        62 => m062_thread_failure_lookup_index::run(conn),
        63 => m063_drop_unused_v1_projections::run(conn),
        64 => m064_canonicalize_thread_pull_request_links::run(conn),
        65 => m065_codex_usage_native_turn_index::run(conn),
        66 => m066_repair_client_settlement_timestamps::run(conn),
        67 => m067_webhook_dedupe::run(conn),
        68 => m068_shell_stop_request_index::run(conn),
        69 => m069_thread_message_search::run(conn),
        70 => m070_peer_links::run(conn),
        71 => m071_peer_link_fence::run(conn),
        72 => m072_waiting_link_request_index::run(conn),
        73 => m073_active_turn_item_indexes::run(conn),
        74 => m074_exclude_attachment_placeholders_from_search::run(conn),
        75 => m075_subagent_delivery_state::run(conn),
        76 => m076_projection_projects_pin_archive::run(conn),
        77 => m077_repair_boolean_settled_override::run(conn),
        78 => m078_drop_orchestration_event_correlation_index::run(conn),
        79 => m079_delegated_recovery_indexes::run(conn),
        80 => m080_scheduled_task_thread_mode::run(conn),
        81 => m081_inference_requests::run(conn),
        82 => m082_inference_request_routing::run(conn),
        103 => m103_projection_message_search_text::run(conn),
        104 => m104_turn_item_conversation_index::run(conn),
        105 => m105_command_read_indexes::run(conn),
        106 => m106_last_executed_run_index::run(conn),
        107 => m107_turn_item_counts::run(conn),
        108 => m108_queued_turn_input_index::run(conn),
        109 => m109_projection_projects_custom_title::run(conn),
        110 => m110_turn_item_type_status_index::run(conn),
        111 => m111_shell_thread_read_indexes::run(conn),
        112 => m112_auth_connect_devices::run(conn),
        113 => m113_auth_connect_denied_requests::run(conn),
        114 => m114_queued_turn_input_index_json_valid::run(conn),
        115 => m115_provider_turn_attempt_index::run(conn),
        116 => m116_turn_item_message_ordinal_index::run(conn),
        117 => m117_turn_item_inline_work_output::run(conn),
        118 => m118_repair_stale_title_regeneration::run(conn),
        119 => m119_issue_tracker_bindings::run(conn),
        120 => m120_active_shell_index_indexes::run(conn),
        121 => m121_background_recovery_indexes::run(conn),
        122 => m122_turn_start_read_indexes::run(conn),
        123 => m123_delegated_task_read_indexes::run(conn),
        124 => m124_thread_item_counts::run(conn),
        125 => m125_inference_diagnostics::run(conn),
        126 => m126_issue_tracker_additional_scopes::run(conn),
        127 => m127_projection_projects_tracked_folders::run(conn),
        128 => m128_task_folders::run(conn),
        129 => m129_worktree_path_key_index::run(conn),
        130 => m130_deferred_slash_command_index::run(conn),
        132 => m132_issue_tracker_accounts::run(conn),
        133 => m133_workflows::run(conn),
        134 => m134_superseded_run_attempt_index::run(conn),
        135 => m135_layout_command_approvals::run(conn),
        136 => m136_workflow_skipped_runs::run(conn),
        137 => m137_workflow_run_indexes::run(conn),
        138 => m138_workflow_run_tags::run(conn),
        139 => m139_agent_task_list::run(conn),
        140 => m140_agent_task_scheduling::run(conn),
        141 => m141_agent_task_statuses::run(conn),
        142 => m142_agent_task_ownership::run(conn),
        143 => m143_team_workspaces::run(conn),
        144 => m144_team_workspace_leases::run(conn),
        _ => Err(format!("Unknown migration {id}")),
    }
}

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

/// `Migrator.MigrationError`.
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

/// `MigrationError | SqlError`.
#[derive(Debug)]
pub enum RunMigrationsError {
    Migration(MigrationError),
    Sql(rusqlite::Error),
}

impl std::fmt::Display for RunMigrationsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Migration(error) => error.fmt(formatter),
            Self::Sql(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for RunMigrationsError {}

impl From<MigrationError> for RunMigrationsError {
    fn from(error: MigrationError) -> Self {
        Self::Migration(error)
    }
}

impl From<rusqlite::Error> for RunMigrationsError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

/// Runs the migration with this id, inside the caller's transaction.
pub type ApplyMigration<'a> = &'a dyn Fn(i64, &Connection) -> Result<(), String>;

/// `runMigration`
pub(crate) fn apply_migration(
    conn: &Connection,
    apply: ApplyMigration<'_>,
    id: i64,
    name: &str,
) -> Result<(), MigrationError> {
    apply(id, conn).map_err(|cause| MigrationError {
        kind: "Failed",
        message: format!("Migration \"{id}_{name}\" failed: {cause}"),
    })
}

pub(crate) fn has_ledger(conn: &Connection) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'effect_sql_migrations')",
        [],
        |row| row.get(0),
    )
}

/// `assertV2MigrationsCanRun`: reject a ledger whose highest recorded id would skip V2 schema.
pub fn assert_v2_migrations_can_run(
    conn: &Connection,
    through_id: Option<i64>,
) -> Result<(), RunMigrationsError> {
    if !has_ledger(conn)? {
        return Ok(());
    }
    let recorded = read_recorded(conn)?;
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
    Err(MigrationError {
        kind: "BadState",
        message,
    }
    .into())
}

/// `hasPendingMigrations`: true when there is no ledger yet, the highest recorded id is below the
/// latest migration, or a V2 preview row (ids 53/54 named `OrchestrationV2`) remains.
pub fn has_pending_migrations(conn: &Connection) -> Result<bool, rusqlite::Error> {
    if !has_ledger(conn)? {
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

/// A line `runMigrations` logs. The desktop reads the messages from the server's output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationLog {
    Started,
    Progress { migration: String, progress: String },
    Current,
    Finished { migrations: Vec<String> },
    Diverged { divergent: Vec<String> },
}

impl MigrationLog {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Started => DATABASE_MIGRATIONS_STARTED_MESSAGE,
            Self::Progress { .. } => DATABASE_MIGRATION_PROGRESS_MESSAGE,
            Self::Current => "Database schema is current",
            Self::Finished { .. } => DATABASE_MIGRATIONS_FINISHED_MESSAGE,
            Self::Diverged { .. } => {
                "Database migration history diverges from this build; recorded migration ids are skipped, not reconciled by name."
            }
        }
    }
}

/// `run({ loader: makeMigrationLoader(throughId) })`: Effect's `Migrator` over SQLite. Runs the
/// entries above the highest recorded id, up to `through_id`, in one transaction.
fn run(
    conn: &Connection,
    through_id: i64,
    apply: ApplyMigration<'_>,
) -> Result<Vec<(i64, String)>, RunMigrationsError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS \"effect_sql_migrations\" (
  migration_id integer PRIMARY KEY NOT NULL,
  created_at datetime NOT NULL DEFAULT current_timestamp,
  name VARCHAR(255) NOT NULL
)",
    )?;
    let transaction = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let latest = latest_recorded_id(&transaction)?;
    let required: Vec<(i64, &str)> = MIGRATION_ENTRIES
        .iter()
        .copied()
        .filter(|&(id, _)| id > latest && id <= through_id)
        .collect();
    for &(id, name) in &required {
        let inserted = transaction.execute(
            "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (?1, ?2)",
            (id, name),
        );
        match inserted {
            // Another process is already running them.
            Err(error) if error.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) => {
                return Ok(Vec::new());
            }
            other => other?,
        };
    }
    for &(id, name) in &required {
        apply_migration(&transaction, apply, id, name)?;
    }
    transaction.commit()?;
    Ok(required
        .into_iter()
        .map(|(id, name)| (id, name.to_owned()))
        .collect())
}

fn latest_recorded_id(conn: &Connection) -> Result<i64, rusqlite::Error> {
    conn.query_row(
        "SELECT COALESCE(MAX(migration_id), 0) FROM effect_sql_migrations",
        [],
        |row| row.get(0),
    )
}

/// `runMigrations`: brings the schema up to date and returns the migrations that ran.
pub fn run_migrations(
    conn: &Connection,
    options: RunMigrationsOptions,
    apply: ApplyMigration<'_>,
    log: &mut dyn FnMut(MigrationLog),
) -> Result<Vec<(i64, String)>, RunMigrationsError> {
    let through_id = options.to_migration_inclusive;
    // The desktop waits past its readiness budget until the finished line follows this one.
    let has_pending = has_pending_migrations(conn)?;
    if has_pending {
        log(MigrationLog::Started);
    }
    let includes_v2 = through_id.is_none_or(|id| id >= FIRST_V2_MIGRATION_ID);
    // The reconcile takes the write lock; CLI startup must not contend with the server for a no-op.
    let mut executed = if includes_v2 && has_pending {
        reconcile_v2_preview_migration(conn, apply)?
    } else {
        Vec::new()
    };
    if includes_v2 {
        assert_v2_migrations_can_run(conn, through_id)?;
    }
    let latest_recorded = if has_ledger(conn)? {
        latest_recorded_id(conn)?
    } else {
        0
    };
    let pending: Vec<(i64, &str)> = MIGRATION_ENTRIES
        .iter()
        .copied()
        .filter(|&(id, _)| id > latest_recorded && through_id.is_none_or(|limit| id <= limit))
        .collect();
    // One transaction per migration: an index build on a large database can take minutes, and a
    // restart then resumes after the last finished migration instead of rolling all of them back.
    for (index, &(id, name)) in pending.iter().enumerate() {
        if latest_recorded > 0 {
            log(MigrationLog::Progress {
                migration: format!("{id}_{name}"),
                progress: format!("{} of {}", index + 1, pending.len()),
            });
        }
        executed.extend(run(conn, id, apply)?);
    }
    log(if executed.is_empty() {
        MigrationLog::Current
    } else {
        MigrationLog::Finished {
            migrations: executed
                .iter()
                .map(|(id, name)| format!("{id}_{name}"))
                .collect(),
        }
    });

    let manifest_names: HashMap<i64, &str> = MIGRATION_MANIFEST.iter().copied().collect();
    let divergent: Vec<String> = read_recorded(conn)?
        .into_iter()
        .filter_map(|row| match manifest_names.get(&row.id) {
            None => Some(format!("{}:{} (unknown to this build)", row.id, row.name)),
            Some(expected) if *expected == row.name => None,
            Some(expected) => Some(format!("{}:{} (this build: {expected})", row.id, row.name)),
        })
        .collect();
    if !divergent.is_empty() {
        log(MigrationLog::Diverged { divergent });
    }
    Ok(executed)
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

    fn migrate(
        conn: &Connection,
        to_migration_inclusive: Option<i64>,
    ) -> Result<Vec<(i64, String)>, RunMigrationsError> {
        let options = RunMigrationsOptions {
            to_migration_inclusive,
        };
        run_migrations(conn, options, &run_migration_module, &mut |_| {})
    }

    fn at(to_migration_inclusive: i64) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn, Some(to_migration_inclusive)).unwrap();
        conn
    }

    fn record(conn: &Connection, id: i64, name: &str) {
        conn.execute(
            "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (?1, ?2)",
            (id, name),
        )
        .unwrap();
    }

    fn manifest(keep: impl Fn(i64) -> bool) -> Vec<(i64, String)> {
        MIGRATION_MANIFEST
            .iter()
            .filter(|(id, _)| keep(*id))
            .map(|&(id, name)| (id, name.to_owned()))
            .collect()
    }

    fn history(conn: &Connection) -> Vec<(i64, String)> {
        let mut rows = read_recorded(conn).unwrap();
        rows.sort_by_key(|row| row.id);
        rows.into_iter().map(|row| (row.id, row.name)).collect()
    }

    fn v2_table_count(conn: &Connection) -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name LIKE 'orchestration_v2_%'",
            [],
            |row| row.get(0),
        )
        .unwrap()
    }

    const NEWER_MIGRATION_ID: i64 = LATEST_MIGRATION_ID + 1;

    #[test]
    fn upgrades_a_fork_database_without_skipping_upstream_migrations() {
        let conn = Connection::open_in_memory().unwrap();
        assert_eq!(migrate(&conn, Some(54)).unwrap(), manifest(|id| id <= 54));
        assert_eq!(migrate(&conn, None).unwrap(), manifest(|id| id >= 55));
        assert_eq!(history(&conn), manifest(|_| true));
        assert!(v2_table_count(&conn) > 0);
    }

    #[test]
    fn refuses_to_start_when_another_migration_took_a_v2_id() {
        let conn = at(54);
        record(&conn, 55, "FutureMainMigration");
        let before = history(&conn);
        assert_eq!(migrate(&conn, Some(54)).unwrap(), []);
        let error = migrate(&conn, None).unwrap_err().to_string();
        assert!(error.contains("55_OrchestrationV2 (recorded: FutureMainMigration)"));
        assert_eq!(history(&conn), before);
        assert_eq!(v2_table_count(&conn), 0);
    }

    #[test]
    fn refuses_to_start_when_a_later_id_would_skip_v2_migrations() {
        let conn = at(54);
        record(&conn, NEWER_MIGRATION_ID, "FutureMainMigration");
        let before = history(&conn);
        let error = migrate(&conn, None).unwrap_err().to_string();
        for (id, name) in manifest(|id| id >= 55) {
            assert!(error.contains(&format!("{id}_{name} (recorded: nothing)")));
        }
        assert_eq!(history(&conn), before);
        assert_eq!(v2_table_count(&conn), 0);
    }

    #[test]
    fn upgrades_a_database_at_exactly_54_then_rechecks_it_without_a_write_lock() {
        let conn = at(54);
        assert_eq!(migrate(&conn, None).unwrap(), manifest(|id| id >= 55));
        assert_eq!(history(&conn), manifest(|_| true));
        assert!(v2_table_count(&conn) > 0);
        // query_only rejects BEGIN IMMEDIATE, which CLI startup would otherwise take on the live database.
        conn.execute_batch("PRAGMA query_only = ON").unwrap();
        assert_eq!(migrate(&conn, None).unwrap(), []);
        assert_eq!(history(&conn), manifest(|_| true));
    }

    #[test]
    fn still_starts_with_a_site_local_migration() {
        for id in [30, 54] {
            let conn = at(54);
            conn.execute(
                "UPDATE effect_sql_migrations SET name = 'SiteLocalMigration' WHERE migration_id = ?1",
                [id],
            )
            .unwrap();
            assert_eq!(migrate(&conn, None).unwrap(), manifest(|id| id >= 55));
            assert!(v2_table_count(&conn) > 0);
        }
    }

    #[test]
    fn only_checks_v2_migrations_within_the_requested_limit() {
        let conn = at(55);
        record(&conn, 56, "SiteLocalMigration");
        record(&conn, NEWER_MIGRATION_ID, "NewerV2Migration");
        let before = history(&conn);
        assert_eq!(migrate(&conn, Some(55)).unwrap(), []);
        let error = migrate(&conn, Some(56)).unwrap_err().to_string();
        assert!(
            error.contains("56_RemoveRedundantProjectionIndexes (recorded: SiteLocalMigration)")
        );
        assert!(!error.contains("57_ScheduledTaskWebhooks"));
        assert_eq!(history(&conn), before);
    }

    #[test]
    fn keeps_the_migrations_that_finished_before_a_later_one_failed() {
        let conn = at(81);
        conn.execute_batch(
            "CREATE TABLE orchestration_v2_projection_turn_item_counts (thread_id TEXT)",
        )
        .unwrap();
        let error = migrate(&conn, None).unwrap_err().to_string();
        assert!(error.starts_with("Migration \"107_TurnItemCounts\" failed"));
        assert_eq!(history(&conn), manifest(|id| id <= 106));
    }

    #[test]
    fn reapplies_peer_link_migrations_whose_ledger_rows_are_missing() {
        let conn = at(72);
        conn.execute(
            "DELETE FROM effect_sql_migrations WHERE migration_id BETWEEN 70 AND 72",
            [],
        )
        .unwrap();
        assert_eq!(migrate(&conn, None).unwrap(), manifest(|id| id >= 70));
        assert_eq!(history(&conn), manifest(|_| true));
    }

    #[test]
    fn still_starts_after_a_newer_build_recorded_a_later_v2_migration() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn, None).unwrap();
        record(&conn, NEWER_MIGRATION_ID, "NewerV2Migration");
        assert_eq!(migrate(&conn, None).unwrap(), []);
    }

    #[test]
    fn registers_every_migration_file() {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../apps/server/src/persistence/Migrations");
        let mut files: Vec<(i64, String)> = std::fs::read_dir(directory)
            .unwrap()
            .filter_map(|entry| {
                let name = entry.unwrap().file_name().into_string().unwrap();
                let (id, name) = name.strip_suffix(".ts")?.split_once('_')?;
                let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
                name.bytes()
                    .all(word)
                    .then(|| Some((id.parse().ok()?, name.to_owned())))?
            })
            .collect();
        files.sort();
        assert_eq!(files, manifest(|_| true));
    }

    #[test]
    fn logs_the_lines_the_desktop_waits_for() {
        let conn = at(143);
        let mut lines = Vec::new();
        let mut run = |conn: &Connection| {
            lines.clear();
            run_migrations(
                conn,
                RunMigrationsOptions::default(),
                &run_migration_module,
                &mut |line| {
                    lines.push(line);
                },
            )
            .unwrap();
            lines.clone()
        };
        let migration = "144_TeamWorkspaceLeases".to_owned();
        assert_eq!(
            run(&conn),
            [
                MigrationLog::Started,
                MigrationLog::Progress {
                    migration: migration.clone(),
                    progress: "1 of 1".to_owned(),
                },
                MigrationLog::Finished {
                    migrations: vec![migration],
                },
            ]
        );
        record(&conn, NEWER_MIGRATION_ID, "NewerV2Migration");
        assert_eq!(
            run(&conn),
            [
                MigrationLog::Current,
                MigrationLog::Diverged {
                    divergent: vec!["145:NewerV2Migration (unknown to this build)".to_owned()],
                },
            ]
        );
    }

    #[test]
    fn moves_a_preview_ledger_to_mains_ids() {
        let conn = at(52);
        record(&conn, 53, "OrchestrationV2");
        let executed = migrate(&conn, Some(55)).unwrap();
        assert_eq!(executed, manifest(|id| id == 53 || id == 54));
        assert_eq!(history(&conn), manifest(|id| id <= 55));

        let conn = at(52);
        record(&conn, 53, "OrchestrationV2");
        record(&conn, 54, "UnknownFork");
        assert_eq!(
            migrate(&conn, None).unwrap_err().to_string(),
            "Cannot upgrade V2 preview with unexpected later migrations."
        );
    }
}
