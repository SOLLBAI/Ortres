#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::{Value, json};

use super::ProjectionRecordField::*;
use super::records::get_thread_records;
use super::test_fixture::*;
use super::*;
use crate::control_reads::ReadCause;

fn run_records(
    connection: &Connection,
    thread_id: &str,
    fields: &[ProjectionRecordField],
    filter: &ProjectionRecordFilter,
) -> RunRecords {
    read(connection, thread_id, fields, filter, |read| {
        read.run_records().unwrap()
    })
}

/// The runs of the idle compaction test: 1 rolled back, 2 and 3 completed, 4 failed, 5 a cancelled
/// queued message.
fn idle_runs(connection: &Connection) -> String {
    let thread_id = recovery_candidate(connection, "idle");
    for (ordinal, status) in [
        (2, "completed"),
        (3, "completed"),
        (4, "failed"),
        (5, "cancelled"),
    ] {
        let mut value = run(&thread_id, &format!("run:idle:{ordinal}"), ordinal, status);
        if status == "cancelled" {
            value = with(value, json!({ "startedAt": null }));
        }
        apply(connection, "run.created", &thread_id, value);
    }
    thread_id
}

fn ordinals(runs: &[Value]) -> Vec<u64> {
    runs.iter()
        .map(|run| run["ordinal"].as_u64().unwrap())
        .collect()
}

// ProjectionStore.test.ts:565 "idle compaction filters keep the latest run, live work and the
// newest usage", the runs.
#[test]
fn run_filters_keep_the_latest_run() {
    let connection = database();
    let thread_id = idle_runs(&connection);
    let active = &["preparing", "starting", "running", "rolled_back"];
    // The failed latest run stays, and a cancelled queued run never counts as the latest.
    let latest = ProjectionRecordFilter {
        run_statuses: some(active),
        include_latest_run: true,
        ..Default::default()
    };
    assert_eq!(
        ordinals(&run_records(&connection, &thread_id, &[Runs], &latest).runs),
        [1, 4]
    );
    let statuses = ProjectionRecordFilter {
        run_statuses: some(active),
        ..Default::default()
    };
    assert_eq!(
        ordinals(&run_records(&connection, &thread_id, &[Runs], &statuses).runs),
        [1]
    );
    // Read only the matching runs, not every run in ordinal order.
    let status_plan = read(&connection, &thread_id, &[Runs], &statuses, |read| {
        plan(&connection, read.runs_query())
    });
    assert!(!status_plan.contains("runs_thread_ordinal_idx"));
    let search = status_plan
        .lines()
        .find(|line| line.starts_with("SEARCH orchestration_v2_projection_runs USING INDEX "))
        .expect("an index search");
    assert!(search.contains("status"), "{search}");

    let rolled_back = some(&["rolled_back"]);
    for (filter, expected) in [
        (
            ProjectionRecordFilter {
                latest_run_limit: Some(2),
                ..Default::default()
            },
            vec![4, 5],
        ),
        (
            ProjectionRecordFilter {
                latest_run_limit: Some(2),
                run_statuses: rolled_back.clone(),
                ..Default::default()
            },
            vec![1, 4, 5],
        ),
        (
            ProjectionRecordFilter {
                include_latest_executed_run: true,
                run_statuses: rolled_back,
                ..Default::default()
            },
            vec![1, 4],
        ),
    ] {
        assert_eq!(
            ordinals(&run_records(&connection, &thread_id, &[Runs], &filter).runs),
            expected
        );
        // Fetches the chosen runs by key instead of walking every run of the thread.
        let recent = read(&connection, &thread_id, &[Runs], &filter, |read| {
            plan(&connection, read.runs_query())
        });
        let first = recent.lines().next().unwrap();
        assert!(
            first.starts_with("SEARCH orchestration_v2_projection_runs USING INDEX ")
                && first.ends_with(" (run_id=?)"),
            "{recent}"
        );
    }
    let nothing = ProjectionRecordFilter {
        run_statuses: some(&[]),
        ..Default::default()
    };
    assert_eq!(
        run_records(&connection, &thread_id, &[Runs], &nothing).runs,
        Vec::<Value>::new()
    );
}

// ProjectionStore.test.ts:565, the reads by id and the filters every command reads with.
#[test]
fn id_and_command_filters_seek_their_rows() {
    let connection = database();
    let thread_id = idle_runs(&connection);
    let by_id = ProjectionRecordFilter {
        run_ids: some(&["run:idle:4"]),
        node_ids: some(&["node:idle"]),
        subagent_ids: some(&["node:idle"]),
        message_ids: some(&["message:idle"]),
        attempt_ids: some(&["attempt:idle"]),
        ..Default::default()
    };
    let fields = &[Runs, Attempts, Nodes, Subagents, Messages];
    read(&connection, &thread_id, fields, &by_id, |read| {
        assert_eq!(ids(&read.run_records().unwrap().runs), ["run:idle:4"]);
        for (table, query) in [
            ("runs", read.runs_query()),
            ("nodes", read.nodes_query()),
            ("subagents", read.subagents_query()),
            ("messages", read.messages_query()),
            ("run_attempts", read.attempts_query()),
        ] {
            let plan = plan(&connection, query);
            assert!(
                plan.contains(&format!(
                    "USING INDEX sqlite_autoindex_orchestration_v2_projection_{table}_1"
                )),
                "{plan}"
            );
        }
    });
    // A child thread's tasks are found through their own index.
    let children = ProjectionRecordFilter {
        subagent_child_thread_ids: Some(vec![thread_id.clone()]),
        ..Default::default()
    };
    let child_plan = read(&connection, &thread_id, &[Subagents], &children, |read| {
        plan(&connection, read.subagents_query())
    });
    assert!(
        child_plan.contains("USING INDEX orchestration_v2_projection_subagents_child_thread_idx"),
        "{child_plan}"
    );
    let command = ProjectionRecordFilter {
        omit_settled_leaf_nodes: true,
        omit_settled_subagents: Some(OmitSettledSubagents::All),
        ..Default::default()
    };
    read(
        &connection,
        &thread_id,
        &[Nodes, Subagents],
        &command,
        |read| {
            let nodes = plan(&connection, read.nodes_query());
            assert!(
                nodes.contains("nodes_settled_leaf_idx (thread_id=? AND <expr>=?)"),
                "{nodes}"
            );
            let subagents = plan(&connection, read.subagents_query());
            assert!(
                subagents.contains(
                    "USING COVERING INDEX orchestration_v2_projection_subagents_settled_idx"
                ),
                "{subagents}"
            );
        },
    );
}

// ProjectionStore.test.ts:1379 "record reads filter notification sources without dropping matching
// message bodies". The order by turn items belongs to the public read.
#[test]
fn message_filters_keep_whole_bodies() {
    let connection = database();
    let thread_id = recovery_candidate(&connection, "notifications");
    let notification = |kind: &str| json!({ "notification": { "source": { "kind": kind }, "outcome": "updated", "summary": "Background notification" } });
    let wake = json!({ "delegatedCompletion": { "parentRunId": "run:parent", "generation": 1, "taskIds": [] } });
    for (id, role, patch) in [
        ("ordinary", "user", json!({})),
        ("monitor", "user", notification("monitor")),
        ("system", "user", notification("system")),
        ("assistant-monitor", "assistant", notification("monitor")),
        ("wake", "user", wake),
    ] {
        apply(
            &connection,
            "message.updated",
            &thread_id,
            with(message(&thread_id, id, role), patch),
        );
    }
    let messages = |filter: ProjectionRecordFilter| {
        run_records(&connection, &thread_id, &[Messages], &filter).messages
    };
    let user = some(&["user"]);
    let monitors = messages(ProjectionRecordFilter {
        message_roles: user.clone(),
        monitor_notifications_only: true,
        ..Default::default()
    });
    assert_eq!(ids(&monitors), ["monitor"]);
    assert_eq!(monitors[0]["text"], "Complete body for monitor");
    let delegated = messages(ProjectionRecordFilter {
        message_roles: user.clone(),
        delegated_task_messages_only: true,
        ..Default::default()
    });
    assert_eq!(ids(&delegated), ["monitor", "wake"]);
    let users = messages(ProjectionRecordFilter {
        message_roles: user,
        ..Default::default()
    });
    assert_eq!(ids(&users), ["monitor", "ordinary", "system", "wake"]);
    assert_eq!(messages(ProjectionRecordFilter::default()).len(), 5);
    let all_monitors = messages(ProjectionRecordFilter {
        monitor_notifications_only: true,
        ..Default::default()
    });
    assert_eq!(all_monitors.len(), 2);
}

// ProjectionStore.test.ts:3032 "reads message ordinals through their index": the order; the query
// plans are the TypeScript statement traces'.
#[test]
fn reads_message_ordinals_through_their_index() {
    let connection = database();
    let thread_id = "thread:message-ordinals";
    apply(&connection, "thread.created", thread_id, thread(thread_id));
    let conversation = |name: &str, first_ordinal: u32| {
        let run_id = format!("run:{name}");
        let node_id = format!("node:{name}:root");
        let user = format!("message:{name}:user");
        let assistant = format!("message:{name}:assistant");
        for (id, role, second) in [(&assistant, "assistant", 1), (&user, "user", 2)] {
            let value = with(
                message(thread_id, id, role),
                json!({ "runId": run_id, "nodeId": node_id, "createdAt": at(second) }),
            );
            apply(&connection, "message.updated", thread_id, value);
        }
        let item = |index: u32, patch: Value| {
            let base = turn_item(
                thread_id,
                &format!("item:{name}:{index}"),
                first_ordinal + index,
                json!({ "runId": run_id, "nodeId": node_id }),
            );
            apply(
                &connection,
                "turn-item.updated",
                thread_id,
                with(base, patch),
            );
        };
        let prompt = json!({ "type": "user_message", "createdBy": "user",
            "creationSource": "web", "messageId": user, "inputIntent": "turn_start",
            "text": format!("{name} user"), "attachments": [] });
        item(0, prompt);
        // A message streamed over two items keeps its first ordinal.
        for index in [1, 2] {
            let reply = json!({ "type": "assistant_message", "messageId": assistant,
                "text": format!("{name} assistant {index}"), "streaming": false });
            item(index, reply);
        }
        let tool = json!({ "type": "dynamic_tool", "toolName": "tool", "input": {},
            "output": { "messageId": user } });
        item(3, tool);
        (user, assistant)
    };
    let (first_user, first_assistant) = conversation("first", 1);
    let (second_user, second_assistant) = conversation("second", 10);
    let read = |filter: ProjectionRecordFilter| {
        get_thread_records(&connection, thread_id, &[Messages], &filter)
            .unwrap()
            .messages
    };
    assert_eq!(
        ids(&read(Default::default())),
        [
            &first_user,
            &first_assistant,
            &second_user,
            &second_assistant
        ]
    );
    let by_id = ProjectionRecordFilter {
        message_ids: Some(vec![second_assistant.clone(), first_user.clone()]),
        ..Default::default()
    };
    assert_eq!(ids(&read(by_id)), [&first_user, &second_assistant]);
    let by_run = ProjectionRecordFilter {
        message_run_ids: some(&["run:first"]),
        ..Default::default()
    };
    assert_eq!(ids(&read(by_run)), [&first_user, &first_assistant]);
    let by_role = ProjectionRecordFilter {
        message_roles: some(&["user"]),
        ..Default::default()
    };
    assert_eq!(ids(&read(by_role)), [&first_user, &second_user]);
}

// The message order of the bounded history case (`ProjectionStore.test.ts`
// "message:bounded-sql-history"): another thread's item and items naming no message do not move it.
#[test]
fn selected_message_reads_order_by_the_earliest_item_of_each_message() {
    let connection = database();
    let thread_id = "thread:bounded-sql-history";
    apply(&connection, "thread.created", thread_id, thread(thread_id));
    let first = "message:bounded-sql-history:1";
    let last = "message:bounded-sql-history:1000";
    for (second, id) in [(1, first), (2, last)] {
        let value = with(
            message(thread_id, id, "user"),
            json!({ "runId": format!("run:{id}"), "createdAt": at(second) }),
        );
        apply(&connection, "message.updated", thread_id, value);
    }
    for (suffix, item_thread, ordinal, payload) in [
        ("first", thread_id, 10, json!({ "messageId": first })),
        ("last", thread_id, 1000, json!({ "messageId": last })),
        ("duplicate", thread_id, 0, json!({ "messageId": last })),
        (
            "other-thread",
            "thread:bounded-sql-history:other",
            -1,
            json!({ "messageId": first }),
        ),
        ("null-id", thread_id, -2, json!({ "messageId": null })),
        ("missing-id", thread_id, -3, json!({})),
    ] {
        connection
            .execute(
                "INSERT INTO orchestration_v2_projection_turn_items (
                  turn_item_id, thread_id, run_id, node_id, provider_thread_id, provider_turn_id,
                  parent_item_id, ordinal, type, status, updated_at, payload_json
                ) VALUES (?1, ?2, NULL, NULL, NULL, NULL, NULL, ?3, 'user_message', 'completed',
                  ?4, ?5)",
                rusqlite::params![suffix, item_thread, ordinal, at(0), payload.to_string()],
            )
            .unwrap();
    }
    for filter in [
        ProjectionRecordFilter::default(),
        ProjectionRecordFilter {
            message_roles: some(&["user", "assistant"]),
            ..Default::default()
        },
        ProjectionRecordFilter {
            message_ids: some(&[first, last, "message:bounded-sql-history:absent"]),
            ..Default::default()
        },
        ProjectionRecordFilter {
            message_run_ids: Some(vec![format!("run:{first}"), format!("run:{last}")]),
            ..Default::default()
        },
    ] {
        let records = get_thread_records(&connection, thread_id, &[Messages], &filter).unwrap();
        assert_eq!(ids(&records.messages), [last, first]);
    }
}

// ProjectionStore.test.ts:4026 "record reads select subagents by id".
#[test]
fn selects_subagents_by_id() {
    let connection = database();
    let thread_id = recovery_candidate(&connection, "subagents");
    for id in ["task:a", "task:b"] {
        let task = subagent(&thread_id, id, "running");
        apply(&connection, "subagent.updated", &thread_id, task);
    }
    let read = |subagent_ids: Option<Vec<String>>| {
        let filter = ProjectionRecordFilter {
            subagent_ids,
            ..Default::default()
        };
        run_records(&connection, &thread_id, &[Subagents], &filter).subagents
    };
    assert_eq!(ids(&read(None)), ["task:a", "task:b"]);
    assert_eq!(ids(&read(some(&["task:b"]))), ["task:b"]);
    assert_eq!(read(some(&[])), Vec::<Value>::new());
}

fn sorted(rows: &[Value], name: &str) -> Vec<String> {
    let mut names = strings(&field(rows, name));
    names.sort();
    names
}

// ProjectionStore.test.ts:4027 "command reads skip finished leaf nodes of finished runs", the nodes
// and subagents.
#[test]
fn command_reads_skip_settled_leaf_nodes_and_tasks() {
    let connection = database();
    let thread_id = settled_records(&connection);
    let nodes = |filter: ProjectionRecordFilter| {
        sorted(
            &run_records(&connection, &thread_id, &[Nodes], &filter).nodes,
            "id",
        )
    };
    let without_tasks = |names: Vec<String>| {
        names
            .into_iter()
            .filter(|name| name.starts_with("node:"))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        without_tasks(nodes(ProjectionRecordFilter {
            omit_settled_leaf_nodes: true,
            ..Default::default()
        })),
        [
            "node:active-run-done-tool",
            "node:active-run-todo",
            "node:settled-root",
            "node:settled-run-live-tool",
            "node:settled-run-todo",
            "node:settled-subagent",
        ]
    );
    assert_eq!(
        without_tasks(nodes(ProjectionRecordFilter::default())).len(),
        9
    );

    let command = ProjectionRecordFilter {
        omit_settled_leaf_nodes: true,
        omit_settled_subagent_records: true,
        ..Default::default()
    };
    let mut kept: Vec<String> = KEPT_TASKS
        .iter()
        .map(|name| format!("task:{name}"))
        .collect();
    let task_nodes: Vec<String> = nodes(command.clone())
        .into_iter()
        .filter(|name| name.starts_with("task:"))
        .collect();
    assert_eq!(task_nodes, kept);
    // A subagent node that no task record names stays.
    assert!(nodes(command.clone()).contains(&"node:settled-subagent".to_owned()));
    let node_plan = read(&connection, &thread_id, &[Nodes], &command, |read| {
        plan(&connection, read.nodes_query())
    });
    for seek in [
        "SEARCH node USING INTEGER PRIMARY KEY",
        "SEARCH settled USING COVERING INDEX",
        "SEARCH settled_node USING COVERING INDEX",
        "subagents_settled_idx (thread_id=?)",
        "SEARCH run USING COVERING INDEX orchestration_v2_projection_runs_run_status_idx",
    ] {
        assert!(node_plan.contains(seek), "{seek} in {node_plan}");
    }
    assert!(!node_plan.contains("SCAN orchestration_v2_projection_nodes"));

    let tasks = |omit: Option<OmitSettledSubagents>| {
        let filter = ProjectionRecordFilter {
            omit_settled_subagents: omit,
            node_ids: some(&["node:settled-tool"]),
            ..Default::default()
        };
        let records = run_records(&connection, &thread_id, &[Subagents, Nodes], &filter);
        assert_eq!(ids(&records.nodes), ["node:settled-tool"]);
        sorted(&records.subagents, "id")
    };
    assert_eq!(tasks(Some(OmitSettledSubagents::All)), kept);
    assert_eq!(tasks(None).len(), SETTLED_TASKS.len());
    // A command about one settled task keeps it.
    kept.push("task:delivered".to_owned());
    kept.sort();
    assert_eq!(
        tasks(Some(OmitSettledSubagents::Except(strings(&[
            "task:delivered"
        ])))),
        kept
    );
}

// ProjectionStore.test.ts:811 "a compacted thread reads every run, but records and prompts only for
// recent ones", the run side.
#[test]
fn a_compacted_thread_reads_records_of_recent_runs() {
    let connection = database();
    let thread_id = recovery_candidate(&connection, "compacted");
    let compaction = |ordinal: u32, status: &str| {
        let item = turn_item(
            &thread_id,
            &format!("compaction:{ordinal}"),
            ordinal * 10 + 1,
            json!({
                "runId": format!("run:{ordinal}"),
                "status": status,
                "type": "compaction",
                "driver": "codex",
            }),
        );
        apply(&connection, "turn-item.updated", &thread_id, item);
    };
    for ordinal in 2..=15 {
        let requested = at(ordinal * 60);
        let (status, ended) = match ordinal {
            2 => ("queued", None),
            // A held queue ran this old run after the compactions.
            4 => ("completed", Some(at(11 * 60 + 30))),
            13 => ("rolled_back", Some(at(ordinal * 60 + 30))),
            15 => ("running", None),
            _ => ("completed", Some(at(ordinal * 60 + 30))),
        };
        let run_id = format!("run:{ordinal}");
        let value = with(
            run(&thread_id, &run_id, ordinal, status),
            json!({
                "requestedAt": requested,
                "startedAt": (status != "queued").then_some(&requested),
                "completedAt": ended,
            }),
        );
        let state = if ended.is_none() {
            "running"
        } else {
            "completed"
        };
        apply(&connection, "run.created", &thread_id, value.clone());
        apply(
            &connection,
            "run-attempt.created",
            &thread_id,
            json!({
                "id": format!("attempt:{ordinal}"),
                "runId": run_id,
                "attemptOrdinal": 1,
                "rootNodeId": value["rootNodeId"],
                "providerInstanceId": "codex",
                "providerThreadId": "provider-thread:compacted",
                "providerTurnId": null,
                "reason": "initial",
                "status": state,
                "startedAt": requested,
                "completedAt": ended,
            }),
        );
        apply(
            &connection,
            "node.updated",
            &thread_id,
            node(
                &thread_id,
                &format!("root:{run_id}"),
                &value,
                "root_turn",
                state,
            ),
        );
        apply(
            &connection,
            "message.updated",
            &thread_id,
            with(
                message(&thread_id, &format!("message:{run_id}"), "user"),
                json!({ "runId": run_id }),
            ),
        );
    }
    let read_runs = |keep_run_ids: &[&str], keep_message_id: &str| {
        let filter = ProjectionRecordFilter {
            message_roles: some(&["user"]),
            omit_settled_leaf_nodes: true,
            since_last_compaction: Some(SinceLastCompaction {
                keep_run_ids: strings(keep_run_ids),
                keep_message_id: keep_message_id.to_owned(),
            }),
            ..Default::default()
        };
        let records = run_records(
            &connection,
            &thread_id,
            &[Runs, Attempts, Nodes, Messages],
            &filter,
        );
        assert_eq!(records.runs.len(), 15);
        let of = |rows: &[Value]| {
            let mut runs: Vec<u32> = field(rows, "runId")
                .iter()
                .map(|id| id.rsplit(':').next().unwrap().parse().unwrap())
                .collect();
            runs.sort_unstable();
            runs
        };
        let runs = of(&records.attempts);
        assert_eq!(of(&records.nodes), runs);
        assert_eq!(of(&records.messages), runs);
        runs
    };
    assert_eq!(read_runs(&[], "none"), (2..=15).collect::<Vec<_>>());
    // Queued run 2 and held run 4 are older than the compaction's run but had not ended by then.
    compaction(7, "completed");
    assert_eq!(
        read_runs(&[], "none"),
        [2, 4, 7, 8, 9, 10, 11, 12, 13, 14, 15]
    );
    compaction(11, "completed");
    let latest = [2, 4, 11, 12, 13, 14, 15];
    assert_eq!(read_runs(&[], "none"), latest);
    // A compaction that was rolled back, failed or is still running does not move the window.
    compaction(13, "completed");
    compaction(14, "failed");
    compaction(15, "running");
    assert_eq!(read_runs(&[], "none"), latest);
    // A named run and the run that holds a re-sent message are read too.
    assert_eq!(
        read_runs(&["run:3"], "message:run:6"),
        [2, 3, 4, 6, 11, 12, 13, 14, 15]
    );

    // Only an unfiltered read with runs narrows its prompts.
    let narrows = |fields: &[ProjectionRecordField], patch: ProjectionRecordFilter| {
        let filter = ProjectionRecordFilter {
            since_last_compaction: Some(SinceLastCompaction::default()),
            ..patch
        };
        read(&connection, &thread_id, fields, &filter, |read| {
            read.prompt_run_ids().is_some()
        })
    };
    assert!(narrows(
        &[Runs, TurnItems],
        ProjectionRecordFilter::default()
    ));
    assert!(!narrows(&[TurnItems], ProjectionRecordFilter::default()));
    for patch in [
        ProjectionRecordFilter {
            turn_item_run_ids: Some(vec![None]),
            ..Default::default()
        },
        ProjectionRecordFilter {
            turn_item_run_id: Some("run:5".to_owned()),
            ..Default::default()
        },
        ProjectionRecordFilter {
            run_ids: some(&["run:15"]),
            ..Default::default()
        },
    ] {
        assert!(!narrows(&[Runs, TurnItems], patch));
    }
}

#[test]
fn a_missing_thread_and_a_bad_row_fail_the_read() {
    let connection = database();
    let fields = &[Runs, Plans];
    let filter = ProjectionRecordFilter::default();
    let missing = RecordsRead::open(&connection, "gone", fields, &filter).err();
    assert!(matches!(missing, Some(ControlReadError::ThreadNotFound(_))));

    let thread_id = idle_runs(&connection);
    connection
        .execute(
            "UPDATE orchestration_v2_projection_runs SET payload_json = '{}' WHERE run_id = 'run:idle:2'",
            [],
        )
        .unwrap();
    let failed = read(&connection, &thread_id, fields, &filter, |read| {
        read.run_records().unwrap_err()
    });
    assert!(
        matches!(&failed, ControlReadError::Read(error) if matches!(error.cause, ReadCause::Rejected))
    );
    // A run the filter leaves out is not decoded, nor is a collection nobody asked for.
    let selected = ProjectionRecordFilter {
        run_ids: some(&["run:idle:3"]),
        ..Default::default()
    };
    assert_eq!(
        ids(&run_records(&connection, &thread_id, fields, &selected).runs),
        ["run:idle:3"]
    );
    assert_eq!(
        run_records(&connection, &thread_id, &[Plans], &filter),
        RunRecords::default()
    );
}

/// `keepRecordedRunOutput` copies the output as JSON, which keeps the escape of half an emoji.
#[test]
fn reads_a_run_whose_output_was_cut_inside_an_emoji() {
    let connection = database();
    apply(&connection, "thread.created", "t", thread("t"));
    let output = |value: &str| json!({ "output": { "value": value, "submittedAt": NOW } });
    let ran = with(run("t", "run:1", 1, "running"), output("cut"));
    apply(&connection, "run.created", "t", ran.clone());
    connection
        .execute_batch(
            r#"UPDATE orchestration_v2_projection_runs
               SET payload_json = replace(payload_json, '"cut"', '"cut \ud83d"')"#,
        )
        .unwrap();
    let ended = with(ran, json!({ "status": "completed", "completedAt": NOW }));
    apply(&connection, "run.updated", "t", ended);
    let filter = ProjectionRecordFilter::default();
    let records = run_records(&connection, "t", &[Runs], &filter);
    assert_eq!(records.runs[0]["status"], "completed");
    assert_eq!(records.runs[0]["output"], output("cut \u{fffd}")["output"]);
}
