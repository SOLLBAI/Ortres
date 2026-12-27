use pretty_assertions::assert_eq;
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use super::*;
use crate::thread_records::test_fixture::*;

fn created(connection: &Connection, thread_id: &str) {
    apply(connection, "thread.created", thread_id, thread(thread_id));
}

fn create_run(
    connection: &Connection,
    thread_id: &str,
    ordinal: u32,
    status: &str,
    patch: Value,
) -> String {
    let id = format!("run:{thread_id}:{ordinal}");
    let value = with(run(thread_id, &id, ordinal, status), patch);
    apply(connection, "run.created", thread_id, value);
    id
}

fn break_run(connection: &Connection, run_id: &str) {
    let changed = connection
        .execute(
            "UPDATE orchestration_v2_projection_runs SET payload_json = '{broken'
             WHERE run_id = ?1",
            [run_id],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

fn recovery(connection: &Connection, thread_id: &str) -> ThreadRecords {
    get_runtime_recovery_projection(connection, thread_id).unwrap()
}

fn query_plan(connection: &Connection, sql: &str, thread_id: &str) -> Vec<String> {
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    statement
        .query_map([thread_id], |row| row.get::<_, String>("detail"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

// apps/server/src/orchestration-v2/ProjectionRecovery.test.ts:397
#[test]
fn selects_unfinished_recovery_work_without_reading_settled_thread_histories() {
    let connection = database();
    let settled = "thread:recovery:settled-599";
    created(&connection, settled);
    let settled_run = create_run(&connection, settled, 1, "completed", json!({}));
    let queued = "thread:recovery:queued";
    created(&connection, queued);
    let finished = create_run(&connection, queued, 1, "completed", json!({}));
    let waiting = create_run(&connection, queued, 2, "queued", json!({}));
    break_run(&connection, &settled_run);
    break_run(&connection, &finished);

    assert_eq!(ids(&recovery(&connection, queued).runs), [waiting.as_str()]);
}

// apps/server/src/orchestration-v2/ProjectionRecovery.test.ts:760
#[test]
fn includes_shared_sessions_and_provider_owned_background_rosters_in_recovery() {
    let connection = database();
    let prepared = "thread:recovery:prepared-continuation";
    let session_id = "session:recovery:prepared";
    let provider_thread_id = "provider-thread:recovery:prepared";
    created(&connection, prepared);
    apply(
        &connection,
        "provider-session.attached",
        prepared,
        provider_session(session_id, "stopped"),
    );
    apply(
        &connection,
        "provider-thread.updated",
        prepared,
        with(
            provider_thread(provider_thread_id, prepared),
            json!({
                "providerSessionId": session_id,
                "nativeThreadRef": {
                    "driver": "codex",
                    "nativeId": "native:prepared",
                    "strength": "strong",
                },
                "firstRunOrdinal": 1,
                "lastRunOrdinal": 1,
                "pendingBackgroundTasks": [],
            }),
        ),
    );
    create_run(
        &connection,
        prepared,
        1,
        "starting",
        json!({
            "providerThreadId": provider_thread_id,
            "restartContinuationOfRunId": "run:recovery:source",
        }),
    );

    assert_eq!(
        ids(&recovery(&connection, prepared).provider_sessions),
        [session_id]
    );
}

// apps/server/src/orchestration-v2/ProjectionRecovery.test.ts:949
#[test]
fn bounds_streaming_recovery_reads_by_candidate_runs_and_preserves_message_ordering() {
    let connection = database();
    let thread_id = "thread:recovery:streaming";
    let other = "thread:recovery:streaming-other";
    let empty = "thread:recovery:streaming-empty";
    for id in [thread_id, other, empty] {
        created(&connection, id);
    }
    let mut expected: Vec<String> = Vec::new();
    let statuses = [
        "queued",
        "preparing",
        "starting",
        "running",
        "waiting",
        "completed",
        "interrupted",
        "rolled_back",
        "failed",
        "cancelled",
    ];
    for (index, status) in (0_u32..).zip(statuses) {
        let run_id = create_run(&connection, thread_id, index + 1, status, json!({}));
        for suffix in ["b", "a", "settled", "wrong-thread"] {
            let id = format!("message:streaming:{index}:{suffix}");
            let message_thread = if suffix == "wrong-thread" {
                other
            } else {
                thread_id
            };
            apply(
                &connection,
                "message.updated",
                message_thread,
                with(
                    message(message_thread, &id, "assistant"),
                    json!({
                        "runId": run_id,
                        "creationSource": "provider",
                        "text": id,
                        "streaming": suffix != "settled",
                        "createdAt": at(10 - index),
                    }),
                ),
            );
        }
        if index < 5 {
            expected.splice(
                0..0,
                [
                    format!("message:streaming:{index}:a"),
                    format!("message:streaming:{index}:b"),
                ],
            );
        }
    }
    let foreign_run = create_run(&connection, other, 1, "running", json!({}));
    connection
        .execute(
            "INSERT INTO orchestration_v2_projection_messages
               (message_id, thread_id, run_id, role, streaming, created_at, updated_at,
                payload_json)
             VALUES ('foreign-run', ?1, ?2, 'assistant', 1, '', '', '{}')",
            params![thread_id, foreign_run],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO orchestration_v2_projection_messages
               (message_id, thread_id, run_id, role, streaming, created_at, updated_at,
                payload_json)
             VALUES ('old-history', ?1, NULL, 'assistant', 1, '', '', '{}')",
            [empty],
        )
        .unwrap();

    assert_eq!(ids(&recovery(&connection, thread_id).messages), expected);
    assert_eq!(ids(&recovery(&connection, empty).messages), [""; 0]);
    for id in [thread_id, empty] {
        let plan = query_plan(&connection, MESSAGES, id);
        assert!(
            plan.iter().any(|row| row.contains("SEARCH message_run ")),
            "{plan:?}"
        );
        assert!(
            plan.iter().any(|row| row.contains("messages_run_idx")),
            "{plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|row| row == "SCAN message" || row.starts_with("SCAN message ")),
            "{plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|row| row.contains("messages_thread_created_idx")),
            "{plan:?}"
        );
    }
}

// apps/server/src/orchestration-v2/ProjectionRecovery.test.ts:1056
#[test]
fn bounds_runtime_provider_thread_reads_by_ownership_and_preserves_recovery_liveness() {
    let connection = database();
    let thread_id = "thread:recovery:ownership";
    let other = "thread:recovery:other-owner";
    created(&connection, thread_id);
    created(&connection, other);
    let owner_node_id = "node:recovery:owner";
    apply(
        &connection,
        "node.updated",
        thread_id,
        node(
            thread_id,
            owner_node_id,
            &json!({ "id": null, "rootNodeId": null }),
            "root_turn",
            "completed",
        ),
    );
    let cases = [
        ("direct", "direct", "active", Some(2), true),
        ("owner", "owner", "active", None, true),
        ("owner-only", "owner", "active", Some(1), true),
        ("subagent", "subagent", "active", Some(1), true),
        ("duplicate", "all", "active", Some(1), true),
        ("roster", "direct", "idle", Some(3), true),
        ("run", "owner", "idle", Some(4), true),
        ("item", "subagent", "idle", Some(5), true),
        ("waiting-run", "direct", "idle", Some(6), true),
        ("settled", "all", "idle", Some(7), false),
        ("unrelated", "none", "active", Some(8), false),
        ("unrelated-run", "none", "idle", Some(9), false),
    ];
    for (name, ownership, status, ordinal, _) in cases {
        let id = format!("provider-thread:ownership:{name}");
        let app_thread_id = if name == "owner-only" {
            None
        } else if ownership == "direct" || ownership == "all" {
            Some(thread_id)
        } else {
            Some(other)
        };
        let owner = (ownership == "owner" || ownership == "all").then_some(owner_node_id);
        let tasks = if name == "roster" {
            json!([{ "taskId": "shell", "description": "background", "kind": "command" }])
        } else {
            json!([])
        };
        apply(
            &connection,
            "provider-thread.updated",
            thread_id,
            with(
                provider_thread(&id, thread_id),
                json!({
                    "appThreadId": app_thread_id,
                    "ownerNodeId": owner,
                    "status": status,
                    "firstRunOrdinal": ordinal,
                    "lastRunOrdinal": ordinal,
                    "pendingBackgroundTasks": tasks,
                }),
            ),
        );
        if ownership == "subagent" || ownership == "all" {
            for suffix in ["a", "b"] {
                connection
                    .execute(
                        "INSERT INTO orchestration_v2_projection_subagents
                           (subagent_id, thread_id, parent_node_id, provider, provider_thread_id,
                            origin, status, updated_at, payload_json)
                         VALUES (?1, ?2, ?3, 'codex', ?4,
                           'provider_native', 'completed', '', '{}')",
                        params![format!("{id}:{suffix}"), thread_id, owner_node_id, id],
                    )
                    .unwrap();
            }
        }
        if let Some(ordinal) = ordinal
            && (name == "run" || name == "unrelated-run")
        {
            create_run(
                &connection,
                thread_id,
                ordinal,
                "waiting",
                json!({ "providerThreadId": id }),
            );
        }
    }
    let waiting_run_id = create_run(
        &connection,
        thread_id,
        6,
        "completed",
        json!({ "providerThreadId": "provider-thread:ownership:waiting-run" }),
    );
    connection
        .execute(
            "INSERT INTO orchestration_v2_projection_turn_items
               (turn_item_id, thread_id, run_id, node_id, provider_thread_id, ordinal, type,
                status, updated_at, payload_json)
             VALUES ('item:ownership', ?1, ?2, ?3,
               'provider-thread:ownership:item', 1, 'assistant_message', 'waiting', '', '{}')",
            params![thread_id, waiting_run_id, owner_node_id],
        )
        .unwrap();

    let records = recovery(&connection, thread_id);
    let node_plan = query_plan(&connection, &nodes(), thread_id);
    assert!(
        node_plan.iter().any(
            |row| row.starts_with("SEARCH node USING INDEX ") && row.contains("nodes_live_idx")
        ),
        "{node_plan:?}"
    );
    let mut included: Vec<_> = cases.iter().filter(|case| case.4).collect();
    included.sort_by_key(|case| (case.3.unwrap_or(0), case.0));
    let expected: Vec<String> = included
        .iter()
        .map(|case| format!("provider-thread:ownership:{}", case.0))
        .collect();
    assert_eq!(ids(&records.provider_threads), expected);
    let plan = query_plan(&connection, &provider_threads(), thread_id);
    assert!(
        !plan
            .iter()
            .any(|row| row == "SCAN provider_thread" || row.starts_with("SCAN provider_thread ")),
        "{plan:?}"
    );
    assert!(
        plan.iter()
            .any(|row| row.contains("provider_threads_owner_idx")),
        "{plan:?}"
    );
    assert!(
        !plan.iter().any(|row| {
            ["SEARCH owner USING INDEX ", "SEARCH n USING INDEX "]
                .iter()
                .any(|prefix| {
                    row.split_once(prefix)
                        .is_some_and(|(_, rest)| rest.contains("nodes_thread"))
                })
        }),
        "{plan:?}"
    );
}

// apps/server/src/orchestration-v2/ProjectionRecovery.test.ts:1212
#[test]
fn reads_the_run_that_owns_a_background_roster_not_a_queued_or_resumed_one() {
    let connection = database();
    let with_roster = |thread_id: &str| {
        apply(
            &connection,
            "provider-thread.updated",
            thread_id,
            with(
                provider_thread(&format!("provider-thread:{thread_id}"), thread_id),
                json!({
                    "pendingBackgroundTasks": [
                        { "taskId": "background", "description": "Still running", "kind": "command" },
                    ],
                }),
            ),
        );
    };
    let run_ids = |thread_id: &str, expected: &[&String]| {
        assert_eq!(ids(&recovery(&connection, thread_id).runs), expected);
    };
    let owned = |thread_id: &str, completed_at: &str| {
        json!({
            "providerThreadId": format!("provider-thread:{thread_id}"),
            "completedAt": completed_at,
        })
    };

    let settled = "thread:recovery:roster-before-queue";
    created(&connection, settled);
    let settled_run = create_run(&connection, settled, 1, "completed", owned(settled, NOW));
    let queued_run = create_run(
        &connection,
        settled,
        2,
        "queued",
        json!({ "completedAt": null }),
    );
    with_roster(settled);
    run_ids(settled, &[&settled_run, &queued_run]);

    let resumed = "thread:recovery:roster-after-resume";
    created(&connection, resumed);
    let resumed_run = create_run(
        &connection,
        resumed,
        1,
        "completed",
        owned(resumed, "2026-10-03T10:05:00.000Z"),
    );
    let continuation_run = create_run(
        &connection,
        resumed,
        2,
        "completed",
        owned(resumed, "2026-10-03T10:00:00.000Z"),
    );
    with_roster(resumed);
    run_ids(resumed, &[&resumed_run, &continuation_run]);

    let quiet = "thread:recovery:no-roster-before-queue";
    created(&connection, quiet);
    create_run(&connection, quiet, 1, "completed", json!({}));
    let quiet_queued = create_run(
        &connection,
        quiet,
        2,
        "queued",
        json!({ "completedAt": null }),
    );
    run_ids(quiet, &[&quiet_queued]);
}

// apps/server/src/orchestration-v2/ProjectionStore.test.ts:8740
#[test]
fn selects_only_threads_with_runtime_state_that_needs_recovery() {
    let connection = database();
    let member_thread_id = "thread:recovery-candidates:member";
    let child_thread_id = "thread:recovery-candidates:child";
    created(&connection, member_thread_id);
    created(&connection, child_thread_id);
    let member_id = "node:recovery-candidates:member";
    let child_root_node_id = "node:recovery-candidates:child-root";
    let coordinator = json!({
        "id": null,
        "rootNodeId": "node:recovery-candidates:coordinator-root",
    });
    let native_task_ref =
        json!({ "driver": "codex", "nativeId": "workflow:agent:1", "strength": "strong" });
    apply(
        &connection,
        "subagent.updated",
        member_thread_id,
        with(
            subagent(member_thread_id, member_id, "running"),
            json!({
                "parentNodeId": coordinator["rootNodeId"],
                "origin": "provider_native",
                "childThreadId": child_thread_id,
                "nativeTaskRef": native_task_ref,
                "title": "Member",
            }),
        ),
    );
    let native = json!({ "nativeItemRef": native_task_ref });
    apply(
        &connection,
        "node.updated",
        member_thread_id,
        with(
            node(
                member_thread_id,
                member_id,
                &coordinator,
                "subagent",
                "running",
            ),
            native.clone(),
        ),
    );
    apply(
        &connection,
        "node.updated",
        child_thread_id,
        with(
            node(
                child_thread_id,
                child_root_node_id,
                &coordinator,
                "root_turn",
                "running",
            ),
            native,
        ),
    );

    let member = recovery(&connection, member_thread_id);
    let child = recovery(&connection, child_thread_id);
    assert_eq!(ids(&member.subagents), [member_id]);
    assert_eq!(ids(&member.nodes), [member_id]);
    assert_eq!(ids(&child.nodes), [child_root_node_id]);
}

// apps/server/src/orchestration-v2/ProjectionStore.test.ts:12048
#[test]
fn dates_a_completion_released_by_held_background_work_at_the_release() {
    let connection = database();
    let thread_id = "thread:held-completion";
    let run_id = "run:held-completion";
    let newer_run_id = "run:held-completion:new-provider";
    let provider_thread_id = "provider-thread:held-completion";
    let completed_at = "2026-09-28T12:00:00.000Z";
    let released_at = "2026-09-28T12:05:00.000Z";
    let held = with(
        provider_thread(provider_thread_id, thread_id),
        json!({
            "firstRunOrdinal": 1,
            "lastRunOrdinal": 1,
            "pendingBackgroundTasks": [{ "taskId": "watch", "kind": "monitor", "awaited": true }],
            "createdAt": completed_at,
            "updatedAt": completed_at,
        }),
    );
    let first_run = with(
        run(thread_id, run_id, 1, "completed"),
        json!({
            "providerThreadId": provider_thread_id,
            "rootNodeId": null,
            "requestedAt": completed_at,
            "startedAt": completed_at,
            "completedAt": completed_at,
        }),
    );
    created(&connection, thread_id);
    apply(&connection, "run.created", thread_id, first_run.clone());
    for value in [
        held.clone(),
        with(
            held.clone(),
            json!({ "pendingBackgroundTasks": [], "updatedAt": released_at }),
        ),
        with(held, json!({ "updatedAt": released_at })),
    ] {
        apply(&connection, "provider-thread.updated", thread_id, value);
    }
    apply(
        &connection,
        "run.created",
        thread_id,
        with(
            first_run,
            json!({
                "id": newer_run_id,
                "ordinal": 2,
                "providerThreadId": "provider-thread:held-completion:new-provider",
                "requestedAt": released_at,
                "startedAt": released_at,
                "completedAt": released_at,
            }),
        ),
    );

    assert_eq!(
        ids(&recovery(&connection, thread_id).runs),
        [run_id, newer_run_id]
    );
    // Live-item filters must hit the active partial indexes, not walk the thread's history.
    for sql in [turn_items().as_str(), RUNS] {
        for detail in query_plan(&connection, sql, thread_id) {
            assert!(
                !detail.ends_with("turn_items_thread_ordinal_idx (thread_id=?)")
                    && !detail.ends_with("turn_items_thread_run_idx (thread_id=?)"),
                "{detail}"
            );
        }
    }
}

#[test]
fn reads_a_live_session_that_the_thread_detached() {
    let connection = database();
    let thread_id = "thread:recovery:detached-session";
    created(&connection, thread_id);
    for (session_id, status) in [
        ("session:recovery:detached", "ready"),
        ("session:recovery:stopped", "stopped"),
    ] {
        apply(
            &connection,
            "provider-session.attached",
            thread_id,
            provider_session(session_id, status),
        );
        apply(
            &connection,
            "provider-session.detached",
            thread_id,
            json!({ "providerSessionId": session_id, "detachedAt": NOW, "reason": "Thread settled." }),
        );
    }

    assert_eq!(
        ids(&recovery(&connection, thread_id).provider_sessions),
        ["session:recovery:detached"]
    );
}

#[test]
fn an_unknown_thread_is_not_found() {
    let connection = database();
    let Err(ControlReadError::ThreadNotFound(error)) =
        get_runtime_recovery_projection(&connection, "thread:unknown")
    else {
        panic!("expected ThreadNotFound")
    };
    assert_eq!(error.thread_id, "thread:unknown");
}

#[test]
fn an_unreadable_live_run_fails_the_read() {
    let connection = database();
    let thread_id = "thread:recovery:unreadable";
    created(&connection, thread_id);
    let run_id = create_run(&connection, thread_id, 1, "running", json!({}));
    break_run(&connection, &run_id);

    assert!(matches!(
        get_runtime_recovery_projection(&connection, thread_id),
        Err(ControlReadError::Read(_))
    ));
}
