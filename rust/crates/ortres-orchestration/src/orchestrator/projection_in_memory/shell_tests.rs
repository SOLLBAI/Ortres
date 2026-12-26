//! The TypeScript cases that call `threadShellFromProjection`, `applyToProjection` or
//! `emptyProjection`. Where a case compares the SQL shell too, so does its port.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_store::projection_apply::ProjectionWriter;
use ortres_store::shell_snapshot::get_thread_shell;
use ortres_store::thread_records::ProjectionRecordField as Field;
use ortres_store::thread_records::records::get_thread_records;
use rusqlite::Connection;
use serde_json::json;

use super::tests::{NoHosts, database};
use super::*;
use crate::thread_deletion::plan_thread_deletion;

const NOW: &str = "2026-10-06T14:00:00.000Z";

fn spread(mut row: Value, changes: Value) -> Value {
    let Value::Object(changes) = changes else {
        panic!("changes are an object")
    };
    row.as_object_mut().unwrap().extend(changes);
    row
}

struct Store(Connection);

impl Store {
    fn new() -> Self {
        Self(database())
    }

    fn apply(&self, event_type: &str, thread_id: &str, payload: Value) {
        let event = json!({
            "id": format!("event:{event_type}"), "type": event_type, "threadId": thread_id,
            "occurredAt": NOW, "payload": payload,
        });
        ProjectionWriter {
            connection: &self.0,
            hosts: &NoHosts,
        }
        .apply(&event, None)
        .unwrap();
    }

    /// `getThreadProjection`.
    fn projection(&self, thread_id: &str) -> ThreadRecords {
        let fields = [
            Field::Runs,
            Field::Attempts,
            Field::Nodes,
            Field::Subagents,
            Field::ProviderSessions,
            Field::ProviderThreads,
            Field::ProviderTurns,
            Field::RuntimeRequests,
            Field::Messages,
            Field::Plans,
            Field::TurnItems,
            Field::CheckpointScopes,
            Field::Checkpoints,
            Field::ContextHandoffs,
            Field::ContextTransfers,
        ];
        get_thread_records(&self.0, thread_id, &fields, &Default::default()).unwrap()
    }

    fn memory(&self, thread_id: &str) -> Value {
        thread_shell_from_projection(&self.projection(thread_id), &NoHosts, 0).unwrap()
    }

    fn sql(&self, thread_id: &str) -> Value {
        get_thread_shell(&self.0, thread_id).flatten().unwrap()
    }

    fn shells(&self, thread_id: &str) -> [Value; 2] {
        [self.sql(thread_id), self.memory(thread_id)]
    }

    fn execute(&self, sql: &str, id: &str) {
        self.0.execute(sql, [id]).unwrap();
    }
}

fn thread(id: &str) -> Value {
    json!({
        "createdBy": "user", "creationSource": "web", "id": id, "projectId": "project",
        "title": "Thread", "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "runtimeMode": "full-access", "interactionMode": "default", "branch": null,
        "worktreePath": null, "activeProviderThreadId": null,
        "lineage": { "parentThreadId": null, "relationshipToParent": null, "rootThreadId": id },
        "forkedFrom": null, "createdAt": NOW, "updatedAt": NOW, "archivedAt": null,
        "settledOverride": null, "settledAt": null, "lastVisitedAt": null, "deletedAt": null,
    })
}

fn run(thread_id: &str, id: &str, status: &str) -> Value {
    json!({
        "id": id, "threadId": thread_id, "ordinal": 1, "providerInstanceId": "codex",
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
        "providerThreadId": null, "userMessageId": format!("message:{id}"),
        "rootNodeId": format!("node:{id}"), "activeAttemptId": null, "status": status,
        "requestedAt": NOW, "startedAt": NOW, "completedAt": null, "checkpointId": null,
        "contextHandoffId": null,
    })
}

fn turn_item(thread_id: &str, id: &str, ordinal: u32, changes: Value) -> Value {
    spread(
        json!({
            "id": id, "threadId": thread_id, "runId": null, "nodeId": null,
            "providerThreadId": null, "providerTurnId": null, "nativeItemRef": null,
            "parentItemId": null, "ordinal": ordinal, "status": "completed", "title": null,
            "startedAt": NOW, "completedAt": NOW, "updatedAt": NOW,
        }),
        changes,
    )
}

fn message(thread_id: &str, id: &str, changes: Value) -> Value {
    spread(
        json!({
            "id": id, "threadId": thread_id, "runId": null, "nodeId": null,
            "createdBy": "user", "creationSource": "web", "role": "user", "text": id,
            "attachments": [], "streaming": false, "createdAt": NOW, "updatedAt": NOW,
        }),
        changes,
    )
}

/// `addRolledBackRecoveryCandidate`.
fn rolled_back_candidate(store: &Store, suffix: &str) -> (String, String) {
    let thread_id = format!("thread:{suffix}:rolled-back");
    let run_id = format!("run:{suffix}:rolled-back");
    let node_id = format!("node:{suffix}:rolled-back");
    let running = spread(
        run(&thread_id, &run_id, "running"),
        json!({ "rootNodeId": node_id }),
    );
    store.apply("thread.created", &thread_id, thread(&thread_id));
    store.apply("run.created", &thread_id, running.clone());
    let item = turn_item(
        &thread_id,
        &format!("item:{suffix}:rolled-back"),
        1,
        json!({ "runId": run_id, "nodeId": node_id, "status": "running",
            "title": "abandoned command", "completedAt": null,
            "type": "command_execution", "input": "sleep 60" }),
    );
    store.apply("turn-item.updated", &thread_id, item);
    let rolled_back = json!({ "status": "rolled_back", "completedAt": NOW });
    store.apply("run.updated", &thread_id, spread(running, rolled_back));
    (thread_id, run_id)
}

fn key<'a>(shells: &'a [Value; 2], name: &str) -> [&'a Value; 2] {
    [&shells[0][name], &shells[1][name]]
}

#[test]
fn shells_flag_a_latest_run_triggered_by_a_provider_background_wake() {
    let store = Store::new();
    let (thread_id, _) = rolled_back_candidate(&store, "background-wake");
    let first = store.projection(&thread_id).runs[0].clone();
    let cases = [
        ("background-task", "background_task", "updated", true),
        ("monitor", "monitor", "updated", true),
        ("command", "command", "updated", true),
        ("command-finished", "command", "completed", false),
        ("monitor-stopped", "monitor", "cancelled", false),
        ("subagent", "subagent", "updated", false),
        ("delegated", "delegated_task", "updated", false),
        ("steered", "background_task", "updated", false),
    ];
    for (ordinal, (id, kind, outcome, expected)) in (2..).zip(cases) {
        let message_id = format!("message:background-wake:{id}");
        let source = if kind == "delegated_task" {
            json!({ "kind": kind, "taskIds": [] })
        } else {
            json!({ "kind": kind })
        };
        let mut wake = message(
            &thread_id,
            &message_id,
            json!({ "createdBy": "agent", "creationSource": "server", "notification": {
                "source": source, "outcome": outcome,
                "summary": "Background activity updated" } }),
        );
        if id == "delegated" {
            wake["delegatedCompletion"] =
                json!({ "parentRunId": first["id"], "generation": 1, "taskIds": [] });
        }
        store.apply("message.updated", &thread_id, wake);
        let run_id = format!("run:background-wake:{id}");
        let changes = json!({ "id": run_id, "ordinal": ordinal, "userMessageId": message_id,
            "status": "completed", "completedAt": NOW });
        store.apply("run.created", &thread_id, spread(first.clone(), changes));
        if id == "steered" {
            let follow_up = message(
                &thread_id,
                "message:background-wake:steered:follow-up",
                json!({ "runId": run_id }),
            );
            store.apply("message.updated", &thread_id, follow_up);
        }
        let shells = store.shells(&thread_id);
        assert_eq!(
            key(&shells, "latestRunBackgroundWake"),
            [&json!(expected); 2],
            "{id}"
        );
    }
}

#[test]
fn sql_shells_use_the_latest_subagent_owner_for_duplicate_provider_thread_ids() {
    let store = Store::new();
    let (thread_id, _) = rolled_back_candidate(&store, "duplicate-provider-thread-owner");
    let initial = store.projection(&thread_id);
    let (other_thread_id, _) =
        rolled_back_candidate(&store, "duplicate-provider-thread-owner:other");
    let other = store.projection(&other_thread_id);
    let other_run = other.runs[0].clone();
    let completed = json!({ "status": "completed", "completedAt": NOW });
    store.apply(
        "run.updated",
        &other_thread_id,
        spread(other_run.clone(), completed.clone()),
    );
    let switched = json!({ "providerInstanceId": "codex-other",
        "modelSelection": { "instanceId": "codex-other", "model": "gpt-5.4" } });
    store.apply(
        "thread.provider-switched",
        &other_thread_id,
        spread(other.thread.clone(), switched.clone()),
    );
    let provider_thread_id = "provider-thread:duplicate-owner";
    let native_task_id = "native-task:duplicate-provider-thread-owner";
    for (app_thread_id, owner, tasks) in [
        (
            &other_thread_id,
            "codex-other",
            json!([{ "taskId": native_task_id, "kind": "subagent", "description": "Review" }]),
        ),
        (&thread_id, "codex", json!([])),
    ] {
        let provider_thread = json!({
            "id": provider_thread_id, "driver": "codex", "providerInstanceId": owner,
            "providerSessionId": null, "appThreadId": app_thread_id, "ownerNodeId": null,
            "nativeThreadRef": null, "nativeConversationHeadRef": null, "status": "idle",
            "firstRunOrdinal": 1, "lastRunOrdinal": 1, "handoffIds": [], "forkedFrom": null,
            "createdAt": NOW, "updatedAt": NOW, "pendingBackgroundTasks": tasks,
        });
        store.apply("provider-thread.updated", app_thread_id, provider_thread);
    }
    store.apply(
        "run.updated",
        &thread_id,
        spread(initial.runs[0].clone(), completed),
    );
    let item = spread(
        initial.turn_items[0].clone(),
        json!({ "id": "item:duplicate-provider-thread-owner",
            "providerThreadId": provider_thread_id,
            "nativeItemRef": { "driver": "codex", "nativeId": native_task_id,
                "strength": "strong" },
            "type": "subagent", "status": "running",
            "subagentId": "node:duplicate-provider-thread-owner", "origin": "provider_native",
            "driver": "codex", "providerInstanceId": "codex", "childThreadId": null,
            "title": "Review", "prompt": "Review", "result": null }),
    );
    store.apply("turn-item.updated", &thread_id, item.clone());
    let other_item = json!({ "id": "item:duplicate-provider-thread-owner:other",
        "threadId": other_thread_id, "runId": other_run["id"], "nodeId": other_run["rootNodeId"],
        "subagentId": "node:duplicate-provider-thread-owner:other" });
    store.apply(
        "turn-item.updated",
        &other_thread_id,
        spread(item.clone(), other_item),
    );
    store.apply(
        "thread.provider-switched",
        &thread_id,
        spread(initial.thread.clone(), switched),
    );
    assert_eq!(
        store.projection(&other_thread_id).provider_threads,
        Vec::<Value>::new()
    );
    let owners = |target: &str, expected: Value| {
        let shell = store.sql(target);
        assert_eq!(shell["providerInstanceId"], "codex-other");
        assert_eq!(shell["activeRunId"], Value::Null);
        let subagents: Vec<Value> = shell["pendingBackgroundTasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|task| task["kind"] == "subagent")
            .cloned()
            .collect();
        assert_eq!(Value::Array(subagents), expected);
    };
    let owned = json!([{ "taskId": native_task_id, "description": "Review", "kind": "subagent",
        "providerInstanceId": "codex" }]);
    owners(&thread_id, owned.clone());
    owners(&other_thread_id, owned);
    let stopped = json!({ "status": "cancelled", "completedAt": NOW });
    store.apply("turn-item.updated", &thread_id, spread(item, stopped));
    owners(&thread_id, json!([]));
    let snapshot = store.projection(&thread_id).provider_threads[0].clone();
    // Rollback writes its provider snapshot before the rolled-back run events.
    store.apply("provider-thread.updated", &other_thread_id, snapshot);
    let rolled_back = json!({ "status": "rolled_back", "completedAt": NOW });
    store.apply(
        "run.updated",
        &other_thread_id,
        spread(other_run, rolled_back),
    );
    assert_eq!(
        store.projection(&other_thread_id).provider_threads,
        Vec::<Value>::new()
    );
    assert_eq!(
        store.projection(&thread_id).thread["activeProviderThreadId"],
        provider_thread_id
    );
    assert_eq!(
        store.memory(&other_thread_id)["pendingBackgroundTasks"],
        json!([])
    );
}

#[test]
fn keeps_the_shell_on_the_users_last_turn_only_during_silent_runs() {
    for (name, created_by, creation_source, idle_compaction, silent, text) in [
        (
            "Ortres-s-idle-compaction",
            "agent",
            "server",
            None,
            true,
            "/compact",
        ),
        (
            "compacting-on-return",
            "user",
            "web",
            Some("onReturn"),
            true,
            "/compact",
        ),
        ("a-typed-compact", "user", "mobile", None, false, "/compact"),
        (
            "a-normalized-idle-command",
            "agent",
            "server",
            None,
            true,
            " \t\u{a0}/COMPACT\u{3000}\n",
        ),
        (
            "an-ordinary-prompt-with-idle-metadata",
            "user",
            "web",
            Some("onReturn"),
            false,
            "Continue",
        ),
    ] {
        let store = Store::new();
        let thread_id = format!("thread:projection-shell-silent:{name}");
        let run_id = format!("run:projection-shell-silent:{name}");
        let message_id = format!("message:projection-shell-silent:{name}");
        store.apply("thread.created", &thread_id, thread(&thread_id));
        let mut prompt = message(
            &thread_id,
            &message_id,
            json!({ "createdBy": created_by, "creationSource": creation_source, "runId": run_id,
                "text": text }),
        );
        if let Some(mode) = idle_compaction {
            prompt["idleCompaction"] = json!(mode);
        }
        store.apply("message.updated", &thread_id, prompt);
        let running = spread(
            run(&thread_id, &run_id, "running"),
            json!({ "userMessageId": message_id, "rootNodeId": null }),
        );
        store.apply("run.created", &thread_id, running);
        let presented = || {
            store.shells(&thread_id).map(|shell| {
                json!([
                    shell["latestRunId"],
                    shell["activityRunStatus"],
                    shell["activeRunId"],
                    !shell["latestUserMessageAt"].is_null(),
                ])
            })
        };
        let visible = json!([run_id, "running", run_id, true]);
        let hidden = json!([null, null, null, false]);
        let expected = if silent { &hidden } else { &visible };
        assert_eq!(presented(), [expected.clone(), expected.clone()], "{name}");

        // A follow-up removed before it started stays latest unless a visible run outlives it.
        let removed_run_id = format!("{run_id}:removed");
        let removed = json!({ "id": removed_run_id, "ordinal": 2,
            "userMessageId": format!("{message_id}:removed"), "status": "cancelled",
            "startedAt": null, "completedAt": NOW });
        store.apply(
            "run.updated",
            &thread_id,
            spread(store.projection(&thread_id).runs[0].clone(), removed),
        );
        let latest = if silent { &removed_run_id } else { &run_id };
        assert_eq!(
            key(&store.shells(&thread_id), "latestRunId"),
            [&json!(latest); 2]
        );

        // A run that fails outright, e.g. on a provider error, needs the user too.
        let running = store.projection(&thread_id).runs[0].clone();
        let set_status = |status: &str, completed_at: Value| {
            let changes = json!({ "status": status, "completedAt": completed_at });
            store.apply("run.updated", &thread_id, spread(running.clone(), changes));
        };
        set_status("failed", json!(NOW));
        assert_eq!(
            key(&store.shells(&thread_id), "latestRunId"),
            [&json!(run_id); 2]
        );
        set_status("running", Value::Null);

        // Claude can finish the run successfully even when its /compact failed.
        let failed = turn_item(
            &thread_id,
            &format!("item:projection-shell-silent:{name}:compaction"),
            1,
            json!({ "runId": run_id, "type": "compaction", "driver": "codex",
                "status": "failed", "title": "Context compaction failed",
                "summary": "Not enough messages to compact." }),
        );
        store.apply("turn-item.updated", &thread_id, failed);
        // A failure needs the user, so it surfaces even though its prompt stays hidden.
        let surfaced = json!([run_id, "running", run_id, !silent]);
        assert_eq!(presented(), [surfaced.clone(), surfaced], "{name}");
    }
}

#[test]
fn only_exposes_interruptible_runs_through_the_shell_active_run_id() {
    let store = Store::new();
    let thread_id = "thread:projection-shell-interruptible";
    let run_id = "run:projection-shell-interruptible";
    let node_id = format!("node:{run_id}");
    let base = run(thread_id, run_id, "running");
    store.apply("thread.created", thread_id, thread(thread_id));
    store.apply("run.created", thread_id, base.clone());

    let shell = store.sql(thread_id);
    assert_eq!(shell["status"], "running");
    assert_eq!(shell["activeRunId"], run_id);
    assert_eq!(shell["latestRunRequestedAt"], NOW);
    assert_eq!(shell["latestRunStartedAt"], NOW);
    assert_eq!(shell["latestRunCompletedAt"], Value::Null);

    let request_id = "request:projection-shell-question";
    for (capability, blocking) in [
        (json!({ "type": "message" }), false),
        (
            json!({ "type": "live", "providerSessionId": "session:question" }),
            true,
        ),
    ] {
        let request = json!({ "id": request_id, "nodeId": node_id, "providerTurnId": null,
            "nativeRequestRef": null, "kind": "user_input", "status": "pending",
            "responseCapability": capability, "createdAt": NOW, "resolvedAt": null });
        store.apply("runtime-request.updated", thread_id, request);
        for shell in store.shells(thread_id) {
            assert_eq!(shell["activeRunId"], run_id);
            assert_eq!(
                shell["pendingRuntimeRequest"],
                json!({ "id": request_id, "kind": "user_input", "createdAt": NOW,
                    "blocking": blocking })
            );
        }
    }

    let update = |changes: Value| {
        store.apply("run.updated", thread_id, spread(base.clone(), changes));
    };
    update(json!({ "status": "waiting" }));
    let shell = store.sql(thread_id);
    assert_eq!(shell["status"], "waiting");
    assert_eq!(shell["activeRunId"], Value::Null);
    let later = "2026-10-06T15:00:00.000Z";
    let newer = "run:clock:newer";
    for status in ["queued", "cancelled"] {
        let completed_at = (status == "cancelled").then_some(later);
        update(
            json!({ "id": newer, "ordinal": 2, "status": status, "requestedAt": later,
            "startedAt": null, "completedAt": completed_at }),
        );
        for activity in ["preparing", "running", "waiting", "completed"] {
            let started_at = (activity != "preparing").then_some(NOW);
            let completed_at = (activity == "completed").then_some(later);
            update(json!({ "status": activity, "startedAt": started_at,
                "completedAt": completed_at }));
            let expected = json!((activity != "completed").then_some(NOW));
            let shells = store.shells(thread_id);
            assert_eq!(
                key(&shells, "activityRunStartedAt"),
                [&expected; 2],
                "{status} {activity}"
            );
            // A queued message steered or removed before it started never ran, so the run that
            // did presents.
            let latest = json!(if status == "cancelled" { run_id } else { newer });
            assert_eq!(
                key(&shells, "latestRunId"),
                [&latest; 2],
                "{status} {activity}"
            );
        }
    }
    // Removing a message after the earlier run ended leaves the cancelled run as the latest.
    update(json!({ "status": "completed", "startedAt": NOW, "completedAt": NOW }));
    assert_eq!(
        key(&store.shells(thread_id), "latestRunId"),
        [&json!(newer); 2]
    );

    update(
        json!({ "id": newer, "ordinal": 2, "status": "queued", "queueHeld": true,
        "requestedAt": later, "startedAt": null, "completedAt": null }),
    );
    let shells = store.shells(thread_id);
    assert_eq!(key(&shells, "latestRunId"), [&json!(run_id); 2]);
    assert_eq!(key(&shells, "status"), [&json!("completed"); 2]);

    update(
        json!({ "status": "queued", "queueHeld": true, "startedAt": null,
        "completedAt": null }),
    );
    let shells = store.shells(thread_id);
    assert_eq!(key(&shells, "latestRunId"), [&Value::Null; 2]);
    assert_eq!(key(&shells, "status"), [&json!("idle"); 2]);

    update(
        json!({ "status": "running", "requestedAt": later, "startedAt": later,
        "workStartedAt": NOW }),
    );
    assert_eq!(
        key(&store.shells(thread_id), "activityRunStartedAt"),
        [&json!(NOW); 2]
    );
}

#[test]
fn a_running_run_with_transcript_items_still_has_a_shell() {
    let store = Store::new();
    let thread_id = "thread:transcript";
    store.apply("thread.created", thread_id, thread(thread_id));
    store.apply("run.created", thread_id, run(thread_id, "run:t", "running"));
    let waiting = json!({ "runId": "run:t", "status": "running", "completedAt": null,
        "type": "dynamic_tool", "toolName": "t3_thread_wait", "input": {}, "output": null });
    store.apply(
        "turn-item.updated",
        thread_id,
        turn_item(thread_id, "item:wait", 1, waiting),
    );
    for (ordinal, kind) in (2..).zip(["user_message", "assistant_message", "reasoning"]) {
        let item = json!({ "runId": "run:t", "type": kind, "text": "hi",
            "messageId": "message:t", "inputIntent": "turn_start", "attachments": [],
            "streaming": false, "createdBy": "user", "creationSource": "web" });
        store.apply(
            "turn-item.updated",
            thread_id,
            turn_item(thread_id, &format!("item:{kind}"), ordinal, item),
        );
    }
    let shells = store.shells(thread_id);
    assert_eq!(key(&shells, "status"), [&json!("running"); 2]);
    assert_eq!(key(&shells, "blockedOnThreadWait"), [&json!(true); 2]);
}

fn codex_capabilities() -> Value {
    let all = |names: &str| -> Value {
        names
            .split_whitespace()
            .map(|name| (name.to_owned(), json!(true)))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    json!({
        "sessions": all("supportsMultipleProviderThreadsPerSession supportsModelSwitchInSession
            supportsProviderSwitchingViaHandoff supportsRuntimeModeSwitchInSession
            pendingRequestsSurviveRestart"),
        "threads": all("canCreateEmptyThread canReadThreadSnapshot canRollbackThread canForkThread
            canForkFromTurn canForkWhileSourceRunning canForkFromSubagentThread
            exposesNativeThreadId"),
        "turns": spread(all("exposesNativeTurnId emitsTurnStarted emitsTurnCompleted
            supportsInterrupt supportsNativeResume supportsActiveSteering
            activeSteeringDuringCompaction supportsSteeringByInterruptRestart
            supportsQueuedMessages"), json!({ "terminalStatusQuality": "strong" })),
        "streaming": all("streamsAssistantText streamsReasoning streamsToolOutput streamsPlanText
            emitsMessageCompleted"),
        "tools": all("exposesToolItemIds emitsToolStarted emitsToolCompleted emitsToolOutput
            supportsMcpTools supportsDynamicToolCallbacks"),
        "approvals": all("supportsCommandApproval supportsFileReadApproval
            supportsFileChangeApproval supportsApplyPatchApproval approvalsHaveNativeRequestIds
            approvalCallbacksAreLiveOnly approvalsCanOriginateFromSubagents"),
        "planning": all("emitsPlanUpdated emitsTodoList emitsProposedPlan
            supportsStructuredQuestions planDeltasHaveItemIds"),
        "subagents": all("supportsSubagents exposesSubagentThreadIds emitsSubagentLifecycle
            canWaitForSubagents canCloseSubagents canForkSubagentThread"),
        "context": spread(all("acceptsSystemContext acceptsDeveloperContext
            acceptsSyntheticUserContext canGenerateSummaries canConsumeHandoffSummaries
            supportsDeltaHandoff supportsFullThreadHandoff"),
            json!({ "maxRecommendedHandoffChars": null })),
        "checkpointing": all("appCanCheckpointFilesystem supportsNestedCheckpointScopes
            providerCanRollbackConversation providerRollbackReturnsSnapshot
            providerCanReadConversationSnapshot"),
        "identity": { "nativeThreadIds": "strong", "nativeTurnIds": "strong",
            "nativeItemIds": "strong", "nativeRequestIds": "strong" },
        "runtimePolicy": { "enforcement": "native" },
    })
}

#[test]
fn projects_only_the_latest_failed_root_turns_limit_into_sql_and_memory_shells() {
    let store = Store::new();
    let (thread_id, _) = rolled_back_candidate(&store, "limit-shell");
    let (other_thread_id, _) = rolled_back_candidate(&store, "other-limit-shell");
    let original = store.projection(&thread_id).runs[0].clone();
    let limit_item = turn_item(
        &thread_id,
        "limit-shell:error",
        2,
        json!({ "runId": original["id"], "nodeId": original["rootNodeId"], "status": "failed",
            "title": "Usage limit reached", "type": "error",
            "failure": { "class": "usage_limit", "message": "Plan limit reached.",
                "resetAt": "2099-01-01T00:00:00.000Z", "code": "usageLimitExceeded",
                "retryable": null } }),
    );
    let apply_run = |status: &str, root_node_id: &Value| {
        let changes = json!({ "rootNodeId": root_node_id, "status": status });
        store.apply("run.updated", &thread_id, spread(original.clone(), changes));
    };
    let assert_summary = |last_error: Option<&str>, class: Option<&str>| {
        for shell in store.shells(&thread_id) {
            assert_eq!(shell["lastError"], json!(last_error));
            assert_eq!(shell["lastErrorClass"], json!(class));
            let reset = (class == Some("usage_limit")).then_some("2099-01-01T00:00:00.000Z");
            assert_eq!(shell["usageLimitResetAt"], json!(reset));
        }
        assert_eq!(store.sql(&other_thread_id)["lastErrorClass"], Value::Null);
    };
    let limited = (Some("Plan limit reached."), Some("usage_limit"));
    store.apply("turn-item.updated", &thread_id, limit_item.clone());
    apply_run("failed", &original["rootNodeId"]);
    assert_summary(limited.0, limited.1);

    let later_run = |name: &str, offset: i64, changes: Value| {
        let row = spread(
            original.clone(),
            json!({ "id": format!("run:limit-shell:{name}"),
                "ordinal": original["ordinal"].as_i64().unwrap() + offset,
                "rootNodeId": format!("node:limit-shell:{name}"),
                "userMessageId": format!("message:limit-shell:{name}") }),
        );
        store.apply("run.created", &thread_id, spread(row, changes));
    };
    later_run(
        "queued",
        1,
        json!({ "status": "queued", "startedAt": null, "completedAt": null }),
    );
    assert_summary(limited.0, limited.1);
    for shell in store.shells(&thread_id) {
        assert_eq!(shell["status"], "failed");
        assert_eq!(shell["latestRunId"], original["id"]);
    }
    let queued = store.projection(&thread_id);
    let queued = queued
        .runs
        .iter()
        .find(|run| run["id"] == "run:limit-shell:queued")
        .unwrap();
    assert_eq!(queued["status"], "queued");

    later_run(
        "cancelled-queued",
        2,
        json!({ "status": "cancelled", "startedAt": null, "completedAt": NOW }),
    );
    let prompt = turn_item(
        &thread_id,
        "limit-shell:cancelled-queued-message",
        3,
        json!({ "createdBy": "user", "creationSource": "web",
            "runId": "run:limit-shell:cancelled-queued",
            "nodeId": "node:limit-shell:cancelled-queued", "type": "user_message",
            "messageId": "message:limit-shell:cancelled-queued", "inputIntent": "turn_start",
            "text": "cancelled before the provider started", "attachments": [] }),
    );
    store.apply("turn-item.updated", &thread_id, prompt);
    assert_summary(limited.0, limited.1);
    later_run(
        "ran-ahead",
        3,
        json!({ "status": "completed", "startedAt": "2026-10-06T13:50:00.000Z",
            "completedAt": "2026-10-06T13:55:00.000Z" }),
    );
    assert_summary(limited.0, limited.1);
    let delete = "DELETE FROM orchestration_v2_projection_runs WHERE run_id = ?1";
    store.execute(delete, "run:limit-shell:ran-ahead");
    store.execute(delete, "run:limit-shell:queued");
    assert_summary(limited.0, limited.1);
    store.execute(delete, "run:limit-shell:cancelled-queued");

    let session = json!({ "id": "session:limit-shell", "driver": "codex",
        "providerInstanceId": "codex", "status": "ready", "cwd": "/workspace",
        "model": "gpt-5.4", "capabilities": codex_capabilities(), "createdAt": NOW,
        "updatedAt": NOW, "lastError": null });
    for bound in [&thread_id, &other_thread_id] {
        store.apply("provider-session.attached", bound, session.clone());
    }
    assert_summary(limited.0, limited.1);
    let failed = json!({ "status": "error", "lastError": "Provider process exited." });
    store.apply(
        "provider-session.updated",
        &thread_id,
        spread(session.clone(), failed),
    );
    assert_summary(Some("Provider process exited."), None);
    store.apply("provider-session.updated", &thread_id, session);
    assert_summary(limited.0, limited.1);
    let failure = |message: &str| {
        let mut failure = limit_item["failure"].clone();
        failure["class"] = json!("provider_error");
        failure["message"] = json!(message);
        failure
    };
    let child = json!({ "id": "limit-shell:child-error", "nodeId": "child-node", "ordinal": 3,
        "failure": failure("Child failed.") });
    store.apply(
        "turn-item.updated",
        &thread_id,
        spread(limit_item.clone(), child),
    );
    assert_summary(limited.0, limited.1);
    let replacement = json!({ "id": "limit-shell:replacement", "ordinal": 4,
        "failure": failure("Provider failed.") });
    store.apply(
        "turn-item.updated",
        &thread_id,
        spread(limit_item.clone(), replacement),
    );
    assert_summary(Some("Provider failed."), Some("provider_error"));
    for status in [
        "running",
        "completed",
        "interrupted",
        "cancelled",
        "rolled_back",
    ] {
        apply_run(status, &original["rootNodeId"]);
        assert_summary(None, None);
    }
    apply_run("failed", &json!("new-attempt-root"));
    assert_summary(None, None);
}

#[test]
fn selects_the_latest_waiting_secret_only_from_active_runs() {
    let store = Store::new();
    let (thread_id, run_id) = rolled_back_candidate(&store, "shell-pending-secret");
    let node_id = "node:shell-pending-secret:rolled-back";
    for (id, ordinal, status) in [
        ("secret:a", 2, "waiting"),
        ("secret:b", 3, "waiting"),
        ("secret:c", 4, "completed"),
    ] {
        let secret = turn_item(
            &thread_id,
            id,
            ordinal,
            json!({ "runId": run_id, "nodeId": node_id, "status": status, "completedAt": null,
                "updatedAt": format!("2026-10-06T14:00:0{ordinal}.000Z"),
                "type": "secret_request", "label": "Test credential",
                "reason": "Test pending input",
                "secretStatus": if status == "waiting" { "pending" } else { "saved" } }),
        );
        store.apply("turn-item.updated", &thread_id, secret);
    }
    let set_run_status = |status: &str| {
        store.execute(
            &format!(
                "UPDATE orchestration_v2_projection_runs
                SET status = '{status}',
                    payload_json = json_set(payload_json, '$.status', '{status}')
                WHERE run_id = ?1"
            ),
            &run_id,
        );
    };
    set_run_status("running");
    for shell in store.shells(&thread_id) {
        let pending = &shell["pendingRuntimeRequest"];
        assert_eq!(pending["id"], "secret:b");
        assert_eq!(pending["blocking"], true);
        assert_eq!(pending["userOnly"], true);
    }

    let request_id = "request:shell-pending-secret:async";
    let earlier = "2026-10-06T13:59:59.000Z";
    let request = |capability: &Value, created_at: &str| {
        let request = json!({ "id": request_id, "nodeId": node_id, "providerTurnId": null,
            "nativeRequestRef": null, "kind": "user_input", "status": "pending",
            "responseCapability": capability, "createdAt": created_at, "resolvedAt": null });
        store.apply("runtime-request.updated", &thread_id, request);
    };
    request(&json!({ "type": "message" }), earlier);
    for capability in [
        json!({ "type": "live", "providerSessionId": "session:pending-secret" }),
        json!({ "type": "message" }),
    ] {
        for fresh in [true, false] {
            let created_at = if fresh {
                "2026-10-06T14:00:05.000Z"
            } else {
                earlier
            };
            request(&capability, created_at);
            for shell in store.shells(&thread_id) {
                assert_eq!(
                    shell["pendingRuntimeRequest"]["id"],
                    if fresh { request_id } else { "secret:b" }
                );
            }
        }
    }

    for status in [
        "preparing",
        "starting",
        "running",
        "waiting",
        "completed",
        "rolled_back",
    ] {
        set_run_status(status);
        let terminal = matches!(status, "completed" | "rolled_back");
        for shell in store.shells(&thread_id) {
            let pending = &shell["pendingRuntimeRequest"];
            let expected = if terminal { request_id } else { "secret:b" };
            assert_eq!(pending["id"], expected, "{status}");
            assert_eq!(pending["blocking"], !terminal, "{status}");
            assert_eq!(
                pending.get("userOnly"),
                (!terminal).then_some(&json!(true)),
                "{status}"
            );
        }
    }
}

/// `ProjectionSettlement.test.ts`. Its `isSnoozed` assertions need the shared snooze rule.
#[test]
fn pending_approvals_wake_a_snoozed_question_even_with_older_creation_times() {
    let store = Store::new();
    let thread_id = "thread:settlement:snoozed-question-approval";
    let now = "2026-09-04T12:00:00.000Z";
    let old = "2026-08-25T12:00:00.000Z";
    let snoozed = json!({ "snoozedAt": now, "snoozedUntil": "2026-09-05T12:00:00.000Z" });
    store.apply(
        "thread.created",
        thread_id,
        spread(thread(thread_id), snoozed),
    );
    let question = json!({ "id": "question", "nodeId": "node:question", "providerTurnId": null,
        "nativeRequestRef": null, "kind": "user_input", "status": "pending",
        "responseCapability": { "type": "message" },
        "createdAt": "2026-09-04T11:00:00.000Z", "resolvedAt": null });
    let approval = spread(
        question.clone(),
        json!({ "id": "approval", "kind": "command", "createdAt": old }),
    );
    let newer = spread(
        approval.clone(),
        json!({ "id": "newer-approval", "createdAt": "2026-08-25T13:00:00.000Z" }),
    );
    let set = |request: &Value| {
        store.apply("runtime-request.updated", thread_id, request.clone());
    };
    let pending = |expected: &str| {
        for shell in store.shells(thread_id) {
            assert_eq!(shell["pendingRuntimeRequest"]["id"], expected);
        }
    };
    set(&spread(
        question.clone(),
        json!({ "id": "older-question", "createdAt": old }),
    ));
    set(&question);
    pending("question");
    // A request becoming pending can retain a creation time older than the snooze.
    set(&approval);
    pending("approval");
    set(&newer);
    pending("newer-approval");
    let resolved = json!({ "status": "resolved", "resolvedAt": now });
    set(&spread(newer, resolved.clone()));
    pending("approval");
    set(&spread(approval, resolved));
    pending("question");
}

/// `WireProjection.test.ts`.
#[test]
fn keeps_transcript_bodies_out_of_shell_rows() {
    let projection = ThreadRecords {
        thread: thread("thread-shell-budget"),
        messages: vec![json!({ "id": "message-shell-budget", "role": "assistant",
            "text": "x".repeat(1_000_000), "updatedAt": NOW })],
        ..Default::default()
    };
    let shell = thread_shell_from_projection(&projection, &NoHosts, 0).unwrap();
    assert_eq!(shell["latestVisibleMessage"], Value::Null);
    assert!(shell.to_string().len() < 2_000);
}

/// The shell assertions of the two `PeerLinkRequests.test.ts` cases, over the records their
/// linking leaves. The linking itself is the peer link service's.
#[test]
fn a_link_card_asks_until_the_user_writes_or_it_ends() {
    let card = |status: &str| {
        json!({ "id": "item:card", "type": "link_request", "nodeId": "node", "runId": "run",
            "status": status, "startedAt": NOW, "updatedAt": NOW })
    };
    let mut projection = ThreadRecords {
        thread: thread("thread:link"),
        turn_items: vec![card("waiting")],
        ..Default::default()
    };
    let pending = |projection: &ThreadRecords| {
        thread_shell_from_projection(projection, &NoHosts, 0).unwrap()["pendingRuntimeRequest"]
            .clone()
    };
    assert_eq!(pending(&projection)["kind"], "user_input");
    projection.messages = vec![message(
        "thread:link",
        "message:user-writes",
        json!({ "updatedAt": "2026-10-06T14:00:01.000Z" }),
    )];
    assert_eq!(pending(&projection), Value::Null);
    projection.messages.clear();
    for ended in ["completed", "cancelled"] {
        projection.turn_items = vec![card(ended)];
        assert_eq!(pending(&projection), Value::Null);
    }
}

const DELETE_AT: &str = "2026-09-04T00:00:00.000Z";
const CREATED_AT: &str = "2026-09-01T00:00:00.000Z";

/// `makeProjection` of `ThreadDeletion.test.ts`.
fn deletion_projection() -> ThreadRecords {
    let created = json!({ "id": "event:delete-plan-created", "type": "thread.created",
        "threadId": "thread:delete-plan", "occurredAt": CREATED_AT,
        "payload": spread(thread("thread:delete-plan"), json!({
            "title": "Delete the thread", "branch": "feature",
            "worktreePath": "/workspace/feature", "createdAt": CREATED_AT,
            "updatedAt": CREATED_AT })) });
    let mut projection = empty_projection(&created);
    let statuses = [
        "preparing",
        "queued",
        "starting",
        "running",
        "waiting",
        "completed",
    ];
    for (ordinal, status) in (1..).zip(statuses) {
        let done = (status == "completed").then_some(CREATED_AT);
        let id = |kind: &str| format!("{kind}:delete-plan:{status}");
        projection.runs.push(spread(
            run("thread:delete-plan", &id("run"), status),
            json!({ "ordinal": ordinal, "providerThreadId": "provider-thread:delete-plan",
                "userMessageId": id("message"), "rootNodeId": id("node"),
                "activeAttemptId": id("attempt"),
                "queuePosition": (status == "queued").then_some(1),
                "requestedAt": CREATED_AT, "startedAt": CREATED_AT, "completedAt": done }),
        ));
        projection
            .attempts
            .push(json!({ "id": id("attempt"), "runId": id("run"),
            "attemptOrdinal": 1, "rootNodeId": id("node"), "providerInstanceId": "codex",
            "providerThreadId": "provider-thread:delete-plan", "providerTurnId": null,
            "reason": "initial", "status": if done.is_some() { "completed" } else { "running" },
            "startedAt": CREATED_AT, "completedAt": done }));
        projection
            .nodes
            .push(json!({ "id": id("node"), "threadId": "thread:delete-plan",
            "runId": id("run"), "parentNodeId": null, "rootNodeId": id("node"),
            "kind": "root_turn", "status": if done.is_some() { "completed" } else { "waiting" },
            "countsForRun": true, "providerThreadId": "provider-thread:delete-plan",
            "providerTurnId": null, "nativeItemRef": null, "runtimeRequestId": null,
            "checkpointScopeId": null, "startedAt": CREATED_AT, "completedAt": done }));
    }
    projection.runtime_requests = ["pending", "resolved"]
        .map(|status| {
            json!({ "id": format!("request:delete-plan:{status}"),
                "nodeId": "node:delete-plan:running", "providerTurnId": null,
                "nativeRequestRef": null, "kind": "user_input", "status": status,
                "responseCapability": { "type": "message" }, "createdAt": CREATED_AT,
                "resolvedAt": (status == "resolved").then_some(CREATED_AT) })
        })
        .to_vec();
    projection
}

/// Plans the deletion and applies its events.
fn delete(projection: &ThreadRecords) -> (ThreadRecords, Vec<Value>, Vec<Value>) {
    let value = json!({
        "thread": projection.thread, "runs": projection.runs, "attempts": projection.attempts,
        "nodes": projection.nodes, "subagents": projection.subagents,
        "runtimeRequests": projection.runtime_requests,
        "providerSessions": projection.provider_sessions, "messages": projection.messages,
    });
    let attachment_ids: Vec<String> = projection
        .messages
        .iter()
        .flat_map(|message| message["attachments"].as_array().unwrap())
        .map(|attachment| attachment["id"].as_str().unwrap().to_owned())
        .collect();
    let command = json!({ "type": "thread.delete", "commandId": "command:delete-plan",
        "threadId": "thread:delete-plan" });
    let mut counter = 0;
    let plan = plan_thread_deletion(&command, &value, &attachment_ids, DELETE_AT, |_, _| {
        counter += 1;
        Ok(format!("event:{counter}"))
    })
    .unwrap();
    let deleted = plan
        .events
        .iter()
        .fold(projection.clone(), |records, event| {
            apply_to_projection(records, event, &NoHosts)
        });
    let requests = plan
        .effects
        .iter()
        .map(|effect| serde_json::to_value(effect).unwrap()["request"].clone())
        .collect();
    (deleted, plan.events, requests)
}

#[test]
fn cancels_active_work_without_reviving_a_run_while_disposing_delegated_completion() {
    let mut projection = deletion_projection();
    let parent = projection.runs[3].clone();
    let queued = projection.runs[1].clone();
    let task_id = "task:delete-plan";
    projection.runs[3]["delegatedCompletion"] = json!({ "disposition": "open",
        "nextGeneration": 3, "delivery": { "generation": 2,
            "messageId": queued["userMessageId"], "taskIds": [task_id] } });
    projection.subagents = vec![json!({ "id": task_id, "threadId": "thread:delete-plan",
        "runId": parent["id"], "parentNodeId": parent["rootNodeId"], "origin": "app_owned",
        "createdBy": "agent", "driver": "codex", "providerInstanceId": "codex",
        "providerThreadId": null, "childThreadId": null, "nativeTaskRef": null,
        "prompt": "Inspect the project", "title": null, "model": null,
        "completionDelivery": { "state": "claimed", "observedByRunId": null },
        "status": "completed", "result": "done", "startedAt": CREATED_AT,
        "completedAt": CREATED_AT, "updatedAt": CREATED_AT })];
    let (deleted, events, _) = delete(&projection);
    assert_eq!(deleted.thread["deletedAt"], DELETE_AT);
    assert_eq!(deleted.thread["worktreePath"], "/workspace/feature");
    assert_eq!(projection.thread["deletedAt"], Value::Null);
    let status = |id: &Value| {
        if id.as_str().unwrap().ends_with(":completed") {
            "completed"
        } else {
            "cancelled"
        }
    };
    for run in &deleted.runs {
        assert_eq!(run["status"], status(&run["id"]));
        let at = if status(&run["id"]) == "completed" {
            CREATED_AT
        } else {
            DELETE_AT
        };
        assert_eq!(run["completedAt"], at);
    }
    for attempt in &deleted.attempts {
        assert_eq!(attempt["status"], status(&attempt["runId"]));
    }
    for node in &deleted.nodes {
        assert_eq!(node["status"], status(&node["runId"]));
    }
    let pending = &deleted.runtime_requests[0];
    assert_eq!(pending["status"], "cancelled");
    assert_eq!(
        pending["responseCapability"],
        json!({ "type": "not_resumable", "reason": "The thread was deleted." })
    );
    assert_eq!(deleted.runtime_requests[1], projection.runtime_requests[1]);
    assert_eq!(
        deleted.runs[3]["delegatedCompletion"],
        json!({ "disposition": "disposed", "nextGeneration": 3, "delivery": null })
    );
    assert_eq!(
        deleted.subagents[0]["completionDelivery"]["state"],
        "disposed"
    );
    let queued_updates = events
        .iter()
        .filter(|event| event["type"] == "run.updated" && event["payload"]["id"] == queued["id"])
        .count();
    assert_eq!(queued_updates, 1);
}

#[test]
fn queues_provider_and_resource_cleanup_and_preserves_an_earlier_deletion_timestamp() {
    let mut projection = deletion_projection();
    projection.thread["deletedAt"] = json!(CREATED_AT);
    projection.provider_sessions = ["running", "stopped", "error"]
        .map(|status| {
            json!({ "id": format!("session:delete-plan:{status}"), "driver": "codex",
                "providerInstanceId": "codex", "status": status, "cwd": "/workspace/feature",
                "model": null, "capabilities": codex_capabilities(), "createdAt": CREATED_AT,
                "updatedAt": CREATED_AT, "lastError": null })
        })
        .to_vec();
    projection.messages = (0..2)
        .map(|index| {
            message(
                "thread:delete-plan",
                &format!("message:attachment:{index}"),
                json!({ "text": "Inspect this file", "attachments": [{ "type": "file",
                    "id": "shared_file", "name": "input.txt", "mimeType": "text/plain",
                    "sizeBytes": 10 }] }),
            )
        })
        .collect();
    let (deleted, _, requests) = delete(&projection);
    assert_eq!(deleted.thread["deletedAt"], CREATED_AT);
    assert_eq!(deleted.provider_sessions, Vec::<Value>::new());
    let detach = |status: &str| {
        json!({ "type": "provider-session.detach",
            "providerSessionId": format!("session:delete-plan:{status}"),
            "detail": "Thread deleted.", "revokeMcpCredential": true })
    };
    assert_eq!(
        requests,
        [
            detach("running"),
            detach("stopped"),
            detach("error"),
            json!({ "type": "scheduled-tasks.cleanup" }),
            json!({ "type": "terminal.cleanup" }),
            json!({ "type": "preview.cleanup" }),
            json!({ "type": "attachment.cleanup", "attachmentIds": ["shared_file"] }),
        ]
    );
}
