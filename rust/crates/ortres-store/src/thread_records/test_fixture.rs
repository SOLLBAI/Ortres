#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The event payloads of `ProjectionStore.test.ts`, applied to a migrated in-memory database.

use rusqlite::Connection;
use serde_json::{Value, json};

use super::{ProjectionRecordField, ProjectionRecordFilter, RecordQuery, RecordsRead};
use crate::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use crate::projection_apply::ProjectionWriter;
use crate::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};

pub(crate) const NOW: &str = "2026-10-06T14:00:00.000Z";

struct NoHosts;

impl ChangeRequestHosts for NoHosts {
    fn parse_change_request_url(&self, _url: &str) -> Option<ChangeRequestLink> {
        None
    }

    fn canonical_repository_key(&self, key: &str) -> String {
        key.to_owned()
    }

    fn has_repository_key(&self, _key: &str) -> bool {
        false
    }
}

pub(crate) fn database() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    connection
}

/// `NOW` plus some seconds, below one day.
pub(crate) fn at(seconds: u32) -> String {
    let seconds = 14 * 3600 + seconds;
    format!(
        "2026-10-06T{:02}:{:02}:{:02}.000Z",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

pub(crate) fn apply(connection: &Connection, event_type: &str, thread_id: &str, payload: Value) {
    let event = json!({
        "id": format!("event:{event_type}"),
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

/// `{ ...value, ...patch }`.
pub(crate) fn with(mut value: Value, patch: Value) -> Value {
    let Value::Object(patch) = patch else {
        panic!("a patch is an object")
    };
    value.as_object_mut().unwrap().extend(patch);
    value
}

pub(crate) fn strings(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|&id| id.to_owned()).collect()
}

pub(crate) fn some(ids: &[&str]) -> Option<Vec<String>> {
    Some(strings(ids))
}

pub(crate) fn field<'a>(rows: &'a [Value], name: &str) -> Vec<&'a str> {
    rows.iter()
        .map(|row| row[name].as_str().unwrap_or("null"))
        .collect()
}

pub(crate) fn ids(rows: &[Value]) -> Vec<&str> {
    field(rows, "id")
}

pub(crate) fn thread(id: &str) -> Value {
    json!({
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
        "worktreePath": null,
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
    })
}

pub(crate) fn run(thread_id: &str, id: &str, ordinal: u32, status: &str) -> Value {
    json!({
        "id": id,
        "threadId": thread_id,
        "ordinal": ordinal,
        "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "providerThreadId": null,
        "userMessageId": format!("message:{id}"),
        "rootNodeId": format!("root:{id}"),
        "activeAttemptId": null,
        "status": status,
        "requestedAt": NOW,
        "startedAt": NOW,
        "completedAt": if status == "running" { None } else { Some(NOW) },
        "checkpointId": null,
        "contextHandoffId": null,
    })
}

/// Keys come in schema order, as the event sink stores them.
pub(crate) fn node(thread_id: &str, id: &str, run: &Value, kind: &str, status: &str) -> Value {
    json!({
        "id": id,
        "threadId": thread_id,
        "runId": run["id"],
        "parentNodeId": if kind == "root_turn" { Value::Null } else { run["rootNodeId"].clone() },
        "rootNodeId": if kind == "root_turn" { json!(id) } else { run["rootNodeId"].clone() },
        "kind": kind,
        "status": status,
        "countsForRun": kind == "root_turn",
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "runtimeRequestId": null,
        "checkpointScopeId": null,
        "startedAt": NOW,
        "completedAt": if status == "running" { None } else { Some(NOW) },
    })
}

pub(crate) fn subagent(thread_id: &str, id: &str, status: &str) -> Value {
    json!({
        "id": id,
        "threadId": thread_id,
        "runId": null,
        "parentNodeId": "node:parent",
        "origin": "app_owned",
        "createdBy": "agent",
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerThreadId": null,
        "childThreadId": null,
        "nativeTaskRef": null,
        "prompt": "Do the work",
        "title": "Delegated task",
        "model": null,
        "status": status,
        "result": null,
        "startedAt": NOW,
        "completedAt": if status == "running" { None } else { Some(NOW) },
        "updatedAt": NOW,
    })
}

pub(crate) fn message(thread_id: &str, id: &str, role: &str) -> Value {
    json!({
        "id": id,
        "threadId": thread_id,
        "runId": null,
        "nodeId": null,
        "createdBy": "agent",
        "creationSource": "server",
        "role": role,
        "text": format!("Complete body for {id}"),
        "attachments": [],
        "streaming": false,
        "createdAt": NOW,
        "updatedAt": NOW,
    })
}

pub(crate) fn turn_item(thread_id: &str, id: &str, ordinal: u32, patch: Value) -> Value {
    with(
        json!({
            "id": id,
            "threadId": thread_id,
            "runId": null,
            "nodeId": null,
            "providerThreadId": null,
            "providerTurnId": null,
            "nativeItemRef": null,
            "parentItemId": null,
            "ordinal": ordinal,
            "status": "completed",
            "title": null,
            "startedAt": NOW,
            "completedAt": NOW,
            "updatedAt": NOW,
        }),
        patch,
    )
}

pub(crate) fn provider_session(id: &str, status: &str) -> Value {
    let all = |names: &[&str]| -> Value {
        names
            .iter()
            .map(|&name| (name.to_owned(), json!(true)))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    json!({
        "id": id,
        "driver": "codex",
        "providerInstanceId": "codex",
        "status": status,
        "cwd": "/workspace",
        "model": "gpt-5.4",
        "capabilities": {
            "sessions": all(&[
                "supportsMultipleProviderThreadsPerSession", "supportsModelSwitchInSession",
                "supportsProviderSwitchingViaHandoff", "supportsRuntimeModeSwitchInSession",
                "pendingRequestsSurviveRestart",
            ]),
            "threads": all(&[
                "canCreateEmptyThread", "canReadThreadSnapshot", "canRollbackThread",
                "canForkThread", "canForkFromTurn", "canForkWhileSourceRunning",
                "canForkFromSubagentThread", "exposesNativeThreadId",
            ]),
            "turns": with(
                all(&[
                    "exposesNativeTurnId", "emitsTurnStarted", "emitsTurnCompleted",
                    "supportsInterrupt", "supportsNativeResume", "supportsActiveSteering",
                    "activeSteeringDuringCompaction", "supportsSteeringByInterruptRestart",
                    "supportsQueuedMessages",
                ]),
                json!({ "terminalStatusQuality": "strong" }),
            ),
            "streaming": all(&[
                "streamsAssistantText", "streamsReasoning", "streamsToolOutput",
                "streamsPlanText", "emitsMessageCompleted",
            ]),
            "tools": all(&[
                "exposesToolItemIds", "emitsToolStarted", "emitsToolCompleted",
                "emitsToolOutput", "supportsMcpTools", "supportsDynamicToolCallbacks",
            ]),
            "approvals": all(&[
                "supportsCommandApproval", "supportsFileReadApproval",
                "supportsFileChangeApproval", "supportsApplyPatchApproval",
                "approvalsHaveNativeRequestIds", "approvalCallbacksAreLiveOnly",
                "approvalsCanOriginateFromSubagents",
            ]),
            "planning": all(&[
                "emitsPlanUpdated", "emitsTodoList", "emitsProposedPlan",
                "supportsStructuredQuestions", "planDeltasHaveItemIds",
            ]),
            "subagents": all(&[
                "supportsSubagents", "exposesSubagentThreadIds", "emitsSubagentLifecycle",
                "canWaitForSubagents", "canCloseSubagents", "canForkSubagentThread",
            ]),
            "context": with(
                all(&[
                    "acceptsSystemContext", "acceptsDeveloperContext",
                    "acceptsSyntheticUserContext", "canGenerateSummaries",
                    "canConsumeHandoffSummaries", "supportsDeltaHandoff",
                    "supportsFullThreadHandoff",
                ]),
                json!({ "maxRecommendedHandoffChars": null }),
            ),
            "checkpointing": all(&[
                "appCanCheckpointFilesystem", "supportsNestedCheckpointScopes",
                "providerCanRollbackConversation", "providerRollbackReturnsSnapshot",
                "providerCanReadConversationSnapshot",
            ]),
            "identity": {
                "nativeThreadIds": "strong",
                "nativeTurnIds": "strong",
                "nativeItemIds": "strong",
                "nativeRequestIds": "strong",
            },
            "runtimePolicy": { "enforcement": "native" },
        },
        "createdAt": NOW,
        "updatedAt": NOW,
        "lastError": null,
    })
}

pub(crate) fn provider_thread(id: &str, app_thread_id: &str) -> Value {
    json!({
        "id": id,
        "appThreadId": app_thread_id,
        "driver": "codex",
        "providerInstanceId": "codex",
        "providerSessionId": null,
        "ownerNodeId": null,
        "nativeThreadRef": null,
        "nativeConversationHeadRef": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": null,
        "status": "idle",
        "firstRunOrdinal": null,
        "createdAt": NOW,
        "updatedAt": NOW,
    })
}

pub(crate) fn provider_turn(id: &str, provider_thread_id: &str, ordinal: u32) -> Value {
    json!({
        "id": id,
        "providerThreadId": provider_thread_id,
        "nodeId": "node:turn",
        "runAttemptId": null,
        "nativeTurnRef": null,
        "ordinal": ordinal,
        "status": "completed",
        "startedAt": NOW,
        "completedAt": NOW,
    })
}

pub(crate) fn runtime_request(id: &str, status: &str) -> Value {
    json!({
        "id": id,
        "nodeId": "node:request",
        "providerTurnId": null,
        "nativeRequestRef": null,
        "kind": "user_input",
        "status": status,
        "responseCapability": { "type": "message" },
        "createdAt": NOW,
        "resolvedAt": if status == "pending" { None } else { Some(NOW) },
    })
}

/// `addRolledBackRecoveryCandidate`: a thread whose rolled-back run 1 still has a running item.
pub(crate) fn recovery_candidate(connection: &Connection, suffix: &str) -> String {
    let thread_id = format!("thread:{suffix}:rolled-back");
    let run_id = format!("run:{suffix}:rolled-back");
    let running = run(&thread_id, &run_id, 1, "running");
    apply(connection, "thread.created", &thread_id, thread(&thread_id));
    apply(connection, "run.created", &thread_id, running.clone());
    apply(
        connection,
        "turn-item.updated",
        &thread_id,
        turn_item(
            &thread_id,
            &format!("item:{suffix}:rolled-back"),
            1,
            json!({
                "runId": run_id,
                "nodeId": running["rootNodeId"],
                "status": "running",
                "title": "abandoned command",
                "completedAt": null,
                "type": "command_execution",
                "input": "sleep 60",
            }),
        ),
    );
    apply(
        connection,
        "run.updated",
        &thread_id,
        with(
            running,
            json!({ "status": "rolled_back", "completedAt": NOW }),
        ),
    );
    thread_id
}

pub(crate) const SETTLED_TASKS: [(&str, bool, &str, Option<&str>); 8] = [
    ("delivered", false, "completed", Some("delivered")),
    ("acknowledged", false, "failed", Some("acknowledged")),
    ("disposed", false, "cancelled", Some("disposed")),
    ("pending-delivery", false, "completed", Some("pending")),
    ("claimed", false, "completed", Some("claimed")),
    ("no-delivery", false, "interrupted", None),
    ("running", false, "running", None),
    ("active-run-delivered", true, "completed", Some("delivered")),
];

/// The tasks a command keeps.
pub(crate) const KEPT_TASKS: [&str; 5] = [
    "active-run-delivered",
    "claimed",
    "no-delivery",
    "pending-delivery",
    "running",
];

/// The rows of `commandReadsSkipSettledLeafNodes`: nodes and tasks of a rolled-back and of an
/// active run. Each task has a node in this thread and a provider thread in its child thread.
pub(crate) fn settled_records(connection: &Connection) -> String {
    let thread_id = recovery_candidate(connection, "settled");
    let settled = run(&thread_id, "run:settled:rolled-back", 1, "rolled_back");
    let active = run(&thread_id, "run:settled:active", 2, "running");
    apply(connection, "run.created", &thread_id, active.clone());
    for (name, run, kind, status) in [
        ("settled-root", &settled, "root_turn", "completed"),
        ("settled-tool", &settled, "tool_call", "completed"),
        ("settled-message", &settled, "assistant_message", "failed"),
        ("settled-reasoning", &settled, "reasoning", "cancelled"),
        ("settled-subagent", &settled, "subagent", "completed"),
        ("settled-run-live-tool", &settled, "tool_call", "running"),
        ("settled-run-todo", &settled, "todo_list", "running"),
        ("active-run-done-tool", &active, "tool_call", "completed"),
        ("active-run-todo", &active, "todo_list", "running"),
    ] {
        let id = format!("node:{name}");
        apply(
            connection,
            "node.updated",
            &thread_id,
            node(&thread_id, &id, run, kind, status),
        );
    }
    for (name, in_active_run, status, delivery) in SETTLED_TASKS {
        let run = if in_active_run { &active } else { &settled };
        let id = format!("task:{name}");
        let provider_thread_id = format!("provider-thread:{name}");
        let mut task = with(
            subagent(&thread_id, &id, status),
            json!({
                "runId": run["id"],
                "parentNodeId": run["rootNodeId"],
                "providerThreadId": provider_thread_id,
                "title": name,
            }),
        );
        if let Some(delivery) = delivery {
            task = with(
                task,
                json!({ "completionDelivery": { "state": delivery, "observedByRunId": null } }),
            );
        }
        apply(connection, "subagent.updated", &thread_id, task);
        apply(
            connection,
            "node.updated",
            &thread_id,
            node(&thread_id, &id, run, "subagent", status),
        );
        // One settled task ran in a provider session this thread also uses.
        let session = (name == "acknowledged").then_some("session:shared");
        apply(
            connection,
            "provider-thread.updated",
            &thread_id,
            with(
                provider_thread(&provider_thread_id, &format!("thread:child:{name}")),
                json!({ "providerSessionId": session }),
            ),
        );
    }
    connection
        .execute(
            "INSERT INTO orchestration_v2_projection_provider_session_bindings
             (provider_session_id, thread_id) VALUES ('session:shared', ?1)",
            [&thread_id],
        )
        .unwrap();
    thread_id
}

/// Opens a read and hands it to `use_read`.
pub(crate) fn read<T>(
    connection: &Connection,
    thread_id: &str,
    fields: &[ProjectionRecordField],
    filter: &ProjectionRecordFilter,
    use_read: impl FnOnce(&RecordsRead<'_>) -> T,
) -> T {
    use_read(&RecordsRead::open(connection, thread_id, fields, filter).unwrap())
}

/// `EXPLAIN QUERY PLAN`, one detail a line.
pub(crate) fn plan(connection: &Connection, query: Option<RecordQuery>) -> String {
    let query = query.expect("a statement");
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {}", query.sql))
        .unwrap();
    statement
        .query_map(rusqlite::params_from_iter(&query.params), |row| {
            row.get::<_, String>("detail")
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n")
}
