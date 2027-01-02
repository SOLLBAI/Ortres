#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use ortres_store::project_store::apply_project_event;
use ortres_store::projection_apply::ProjectionWriter;
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::{Value, json};

use super::*;
use crate::checkpoint_restore_safety::is_checkpoint_restore_isolated;
use crate::event_sink::test_fixture::NoHosts;
use crate::event_sink::write_effect::WriteCause;

const NOW: &str = "2026-10-06T14:00:00.000Z";

/// Holds the database and the folders the threads work in. Declare it before the client, so the
/// client closes its connection first: Windows keeps open files.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ortres-restore-{}", random_uuid_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn child(&self, name: &str) -> String {
        let path = self.0.join(name);
        std::fs::create_dir_all(&path).unwrap();
        path.to_str().unwrap().to_owned()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn database(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    connection
}

fn apply(connection: &Connection, event_type: &str, thread_id: &str, payload: Value) {
    let event = json!({
        "id": format!("event:{event_type}:{thread_id}"),
        "type": event_type,
        "threadId": thread_id,
        "occurredAt": NOW,
        "payload": payload,
    });
    ProjectionWriter {
        connection,
        hosts: &NoHosts,
    }
    .apply(&event, None)
    .unwrap();
}

fn thread(connection: &Connection, id: &str, worktree_path: Option<&str>) {
    let payload = json!({
        "createdBy": "user",
        "creationSource": "web",
        "id": id,
        "projectId": "project",
        "title": id,
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": worktree_path,
        "activeProviderThreadId": null,
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": id },
        "forkedFrom": null,
        "createdAt": NOW,
        "updatedAt": NOW,
        "archivedAt": null,
        "settledOverride": null,
        "settledAt": null,
        "lastVisitedAt": null,
        "deletedAt": null,
    });
    apply(connection, "thread.created", id, payload);
}

fn project(connection: &Connection, workspace_root: &str) {
    apply_project_event(
        connection,
        &json!({
            "type": "project.created",
            "payload": {
                "projectId": "project",
                "title": "project",
                "workspaceRoot": workspace_root,
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": NOW,
                "updatedAt": NOW,
            },
        }),
    )
    .unwrap();
}

fn scope(connection: &Connection, thread_id: &str, cwd: &str) {
    let payload = json!({
        "id": format!("scope:{thread_id}"),
        "threadId": thread_id,
        "runId": null,
        "nodeId": "node",
        "parentScopeId": null,
        "providerThreadId": null,
        "kind": "manual",
        "ordinalWithinParent": 0,
        "advancesAppRunCount": false,
        "cwd": cwd,
        "createdAt": NOW,
    });
    apply(connection, "checkpoint-scope.created", thread_id, payload);
}

fn session(connection: &Connection, thread_id: &str, cwd: &str, shares: bool) {
    let mut capabilities = codex_capabilities();
    capabilities["sessions"]["supportsMultipleProviderThreadsPerSession"] = json!(shares);
    let payload = json!({
        "id": format!("session:{thread_id}"),
        "driver": "codex",
        "providerInstanceId": "codex",
        "status": "running",
        "cwd": cwd,
        "model": "gpt-5.4",
        "capabilities": capabilities,
        "createdAt": NOW,
        "updatedAt": NOW,
        "lastError": null,
    });
    apply(connection, "provider-session.attached", thread_id, payload);
}

/// `CodexProviderCapabilitiesV2`, as far as the decoder requires it.
fn codex_capabilities() -> Value {
    let all = |names: &str| -> Value {
        Value::Object(
            (names.split(' '))
                .map(|name| (name.to_owned(), json!(true)))
                .collect(),
        )
    };
    let mut turns = all(
        "exposesNativeTurnId emitsTurnStarted emitsTurnCompleted supportsInterrupt supportsActiveSteering supportsSteeringByInterruptRestart supportsQueuedMessages",
    );
    turns["terminalStatusQuality"] = json!("strong");
    let mut context = all(
        "acceptsSystemContext acceptsDeveloperContext acceptsSyntheticUserContext canGenerateSummaries canConsumeHandoffSummaries supportsDeltaHandoff supportsFullThreadHandoff",
    );
    context["maxRecommendedHandoffChars"] = Value::Null;
    json!({
        "sessions": all(
            "supportsMultipleProviderThreadsPerSession supportsModelSwitchInSession supportsProviderSwitchingViaHandoff supportsRuntimeModeSwitchInSession pendingRequestsSurviveRestart",
        ),
        "threads": all(
            "canCreateEmptyThread canReadThreadSnapshot canRollbackThread canForkThread canForkFromTurn canForkFromSubagentThread exposesNativeThreadId",
        ),
        "turns": turns,
        "streaming": all(
            "streamsAssistantText streamsReasoning streamsToolOutput streamsPlanText emitsMessageCompleted",
        ),
        "tools": all(
            "exposesToolItemIds emitsToolStarted emitsToolCompleted emitsToolOutput supportsMcpTools supportsDynamicToolCallbacks",
        ),
        "approvals": all(
            "supportsCommandApproval supportsFileReadApproval supportsFileChangeApproval supportsApplyPatchApproval approvalsHaveNativeRequestIds approvalCallbacksAreLiveOnly approvalsCanOriginateFromSubagents",
        ),
        "planning": all(
            "emitsPlanUpdated emitsTodoList emitsProposedPlan supportsStructuredQuestions planDeltasHaveItemIds",
        ),
        "subagents": all(
            "supportsSubagents exposesSubagentThreadIds emitsSubagentLifecycle canWaitForSubagents canCloseSubagents canForkSubagentThread",
        ),
        "context": context,
        "checkpointing": all(
            "appCanCheckpointFilesystem supportsNestedCheckpointScopes providerCanRollbackConversation providerRollbackReturnsSnapshot providerCanReadConversationSnapshot",
        ),
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "strong",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong",
        },
        "runtimePolicy": { "enforcement": "native" },
    })
}

/// What makes [`SqlClient`] the `checkpoint_restore_safety` of the orchestrator's services.
#[test]
fn serves_as_the_restore_safety_of_the_orchestrator() {
    fn takes<Stores: RestoreSafetyStores + Send + Sync>()
    where
        Stores::Error: Into<WriteCause>,
    {
    }
    takes::<SqlClient>();
}

async fn isolated_with(sql: &SqlClient, worktree: &str, managed_worktree: bool) -> bool {
    is_checkpoint_restore_isolated(
        "current",
        Some(worktree),
        worktree,
        &[],
        managed_worktree,
        sql,
    )
    .await
    .unwrap()
}

async fn isolated(sql: &SqlClient, worktree: &str) -> bool {
    isolated_with(sql, worktree, false).await
}

/// `current` works in its own worktree; `other` is set up by `arrange`.
async fn isolated_beside(arrange: impl FnOnce(&Connection, &Folder, &str)) -> bool {
    let folder = Folder::new();
    let worktree = folder.child("worktree");
    let connection = database(&folder.0.join("state.sqlite"));
    project(&connection, &folder.child("project"));
    thread(&connection, "current", Some(&worktree));
    arrange(&connection, &folder, &worktree);
    let sql = SqlClient::new(connection);
    isolated(&sql, &worktree).await
}

#[tokio::test]
async fn reads_every_folder_another_thread_can_write_in_from_the_database() {
    let elsewhere = isolated_beside(|connection, folder, _| {
        thread(connection, "other", Some(&folder.child("elsewhere")));
    });
    assert!(elsewhere.await);
    let same_worktree = isolated_beside(|connection, _, worktree| {
        thread(connection, "other", Some(worktree));
    });
    assert!(!same_worktree.await);
    let checkpoint_scope = isolated_beside(|connection, folder, worktree| {
        thread(connection, "other", Some(&folder.child("elsewhere")));
        scope(connection, "other", worktree);
    });
    assert!(!checkpoint_scope.await);
    for (shares, expected) in [(false, false), (true, true)] {
        let live_session = isolated_beside(|connection, folder, worktree| {
            thread(connection, "other", Some(&folder.child("elsewhere")));
            session(connection, "other", worktree, shares);
        });
        assert_eq!(live_session.await, expected, "shares: {shares}");
    }
}

#[tokio::test]
async fn a_thread_with_only_a_legacy_pull_request_link_does_not_block_every_restore() {
    let linked = isolated_beside(|connection, folder, _| {
        thread(connection, "other", Some(&folder.child("elsewhere")));
        connection
            .execute_batch(
                "UPDATE orchestration_v2_projection_threads
                   SET payload_json = json_set(
                     json_remove(payload_json, '$.pullRequests'),
                     '$.linkedPullRequest',
                     json('{\"projectId\":\"project\",\"repository\":\"acme/app\",\"number\":1,\"url\":\"https://github.com/acme/app/pull/1\"}')
                   )
                   WHERE thread_id = 'other'",
            )
            .unwrap();
    });
    assert!(linked.await);
}

#[tokio::test]
async fn a_managed_worktree_ignores_an_archived_thread_rooted_above_it() {
    let folder = Folder::new();
    let worktree = folder.child("worktrees/repo/feature");
    let connection = database(&folder.0.join("state.sqlite"));
    project(&connection, folder.0.to_str().unwrap());
    thread(&connection, "other", None);
    connection
        .execute_batch(
            "UPDATE orchestration_v2_projection_threads
               SET payload_json = json_set(payload_json, '$.archivedAt', '2026-10-06T15:00:00.000Z')
               WHERE thread_id = 'other'",
        )
        .unwrap();
    let sql = SqlClient::new(connection);
    assert!(isolated_with(&sql, &worktree, true).await);
    assert!(!isolated_with(&sql, &worktree, false).await);
    let inside = folder.child("worktrees/repo/feature/nested");
    sql.run(|connection| thread(connection, "inside", Some(&inside)))
        .await;
    assert!(!isolated_with(&sql, &worktree, true).await);
}

#[tokio::test]
async fn a_thread_without_a_worktree_works_in_its_projects_root() {
    let folder = Folder::new();
    let worktree = folder.child("project/worktree");
    let connection = database(&folder.0.join("state.sqlite"));
    thread(&connection, "current", Some(&worktree));
    thread(&connection, "other", None);
    let sql = SqlClient::new(connection);
    // Its project is not stored, so nothing says where it writes.
    assert!(!isolated(&sql, &worktree).await);
    sql.run(|connection| project(connection, &folder.child("elsewhere")))
        .await;
    assert!(isolated(&sql, &worktree).await);
    sql.run(|connection| {
        connection
            .execute_batch("DELETE FROM projection_projects")
            .unwrap();
        project(connection, &folder.child("project"));
    })
    .await;
    assert!(!isolated(&sql, &worktree).await);
    // A deleted project's root is still where its threads write.
    sql.run(|connection| {
        apply_project_event(
            connection,
            &json!({
                "type": "project.deleted",
                "payload": { "projectId": "project", "deletedAt": NOW },
            }),
        )
        .unwrap();
    })
    .await;
    assert!(!isolated(&sql, &worktree).await);
}

#[tokio::test]
async fn fails_rather_than_guessing_when_the_database_cannot_be_read() {
    let folder = Folder::new();
    let worktree = folder.child("worktree");
    let connection = database(&folder.0.join("state.sqlite"));
    thread(&connection, "current", Some(&worktree));
    thread(&connection, "other", Some(&folder.child("elsewhere")));
    connection
        .execute_batch("DROP TABLE orchestration_v2_projection_checkpoint_scopes")
        .unwrap();
    let sql = SqlClient::new(connection);
    let checked =
        is_checkpoint_restore_isolated("current", Some(&worktree), &worktree, &[], false, &sql);
    assert!(matches!(
        checked.await.unwrap_err(),
        RestoreSafetyStoreError::Projection(ControlReadError::Read(_))
    ));
}

#[tokio::test]
async fn half_an_emoji_in_a_thread_does_not_block_every_restore() {
    for (folder_name, expected) in [("elsewhere", true), ("worktree", false)] {
        let isolated = isolated_beside(|connection, folder, _| {
            thread(connection, "other", Some(&folder.child(folder_name)));
            connection
                .execute_batch(
                    r#"UPDATE orchestration_v2_projection_threads
                       SET payload_json = replace(payload_json, '"title":"', '"title":"\ud83d')"#,
                )
                .unwrap();
        });
        assert_eq!(isolated.await, expected, "{folder_name}");
    }
}
