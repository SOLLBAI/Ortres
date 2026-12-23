#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! The cases of apps/server/src/tasks/TaskService.test.ts, and what only ortresd has to hold.

use super::*;
use crate::owned_tables::testing::{HEAD, TestTables, tables, tables_expecting};
use crate::task_input::{Source, list_input};
use pretty_assertions::assert_eq;

const PROJECT: &str = "project-1";

async fn call(tables: &TestTables, method: &str, payload: Value) -> Result<Value, Failure> {
    let input = TaskWrite::read(method, &payload, Source::Client).expect("canonical payload");
    write(&tables.owned, Caller::Client, input).await
}

async fn ok(tables: &TestTables, method: &str, payload: Value) -> Value {
    let result = call(tables, method, payload).await.expect(method);
    result.get("task").cloned().unwrap_or(result)
}

async fn refused(tables: &TestTables, method: &str, payload: Value) -> String {
    match call(tables, method, payload).await {
        Err(Failure::Fail(error)) => {
            assert_eq!(error["_tag"], "TaskError");
            error["message"].as_str().expect("message").to_string()
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}

async fn list_of(tables: &TestTables, payload: Value) -> Value {
    let input = list_input(&payload).expect("canonical payload");
    list(tables.store(), input)
        .await
        .expect("list")
        .expect("read")
}

/// `tasks.getDetail`'s own port, which must read what these writes store.
fn detail(tables: &TestTables, id: &str) -> Value {
    let detail = tables
        .store()
        .read(|connection| crate::task_detail::answer(connection, id))
        .expect("answered");
    let ours = read_task(&tables.node(), id, true).expect("read");
    assert_eq!(ours.as_ref(), detail.get("task"));
    detail
}

fn agent() -> Value {
    json!({ "type": "agent" })
}

/// Creates a task with `extra` over its id, project and title.
async fn create_with(tables: &TestTables, id: &str, extra: Value) -> Value {
    let mut payload = json!({ "id": id, "projectId": PROJECT, "title": format!("Task {id}") });
    for (key, value) in extra.as_object().expect("extra") {
        payload[key] = value.clone();
    }
    ok(tables, "create", payload).await
}

#[tokio::test(flavor = "multi_thread")]
async fn only_one_of_two_concurrent_claims_wins() {
    for round in 0..20 {
        let tables = tables();
        create_with(&tables, "raced", json!({})).await;
        // Two owners, so each claim runs on a connection of its own.
        let other = Arc::new(OwnedTables::default());
        other.set_location(tables.path.clone(), HEAD);
        let claim = |owned: Arc<OwnedTables>, team: &str| {
            let payload = json!({ "id": "raced", "teamId": team, "actor": agent() });
            let input = TaskWrite::read("claim", &payload, Source::Client).expect("claim");
            tokio::spawn(async move { write(&owned, Caller::Client, input).await })
        };
        let first = claim(tables.owned.clone(), "team-a");
        let second = claim(other, "team-b");
        let results = [first.await.expect("joined"), second.await.expect("joined")];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1, "{round}");
        let winner = if results[0].is_ok() {
            "team-a"
        } else {
            "team-b"
        };
        assert_eq!(detail(&tables, "raced")["task"]["teamId"], winner);
        let loser = results.into_iter().find_map(Result::err);
        assert_eq!(loser, Some(refusal(OTHER_TEAM, "raced")));
    }
}

#[tokio::test]
async fn rolls_parts_up_enforces_one_team_and_confirms() {
    let tables = tables();
    let parent = create_with(&tables, "backlog", json!({ "requiresConfirmation": true })).await;
    assert_eq!(parent["status"], "todo");
    let claim = json!({ "id": "backlog", "teamId": "team-a", "actor": agent() });
    assert_eq!(
        ok(&tables, "claim", claim.clone()).await["teamId"],
        "team-a"
    );
    // The same team again is told it owns the item, and nothing is written.
    let updates = ok(&tables, "claim", claim).await["updates"].clone();
    assert_eq!(updates.as_array().map(Vec::len), Some(2));
    let rival = json!({ "id": "backlog", "teamId": "team-b", "actor": agent() });
    assert_eq!(refused(&tables, "claim", rival).await, OTHER_TEAM);
    create_with(&tables, "part-1", json!({ "parentTaskId": "backlog" })).await;
    let part = json!({ "id": "part-1", "teamId": "team-a" });
    assert_eq!(
        refused(&tables, "claim", part).await,
        "Only a backlog item can be claimed by a team."
    );
    let confirm = json!({ "id": "backlog" });
    assert_eq!(
        refused(&tables, "confirm", confirm.clone()).await,
        PARTS_LEFT
    );
    let done = json!({ "id": "part-1", "status": "done", "actor": agent() });
    ok(&tables, "setStatus", done).await;
    assert_eq!(
        detail(&tables, "backlog")["task"]["rollup"],
        json!({ "partsTotal": 1, "partsDone": 1, "needsDecision": false, "awaitingConfirmation": true })
    );
    let confirmed = ok(&tables, "confirm", confirm).await;
    assert_eq!(confirmed["status"], "done");
    assert!(confirmed["confirmedAt"].is_string());
}

#[tokio::test]
async fn an_agent_moves_its_part_but_cannot_confirm() {
    let tables = tables();
    let worker = json!({ "type": "agent", "id": "thread:worker" });
    create_with(&tables, "own", json!({ "assignedAgent": "backend" })).await;
    let start = json!({ "id": "own", "status": "in_progress", "actor": worker });
    let started = ok(&tables, "setStatus", start).await;
    assert_eq!(started["status"], "in_progress");
    assert_eq!(started["updatedBy"], worker);
    create_with(&tables, "backlog", json!({ "requiresConfirmation": true })).await;
    create_with(&tables, "part", json!({ "parentTaskId": "backlog" })).await;
    let done = json!({ "id": "part", "status": "done", "actor": worker });
    ok(&tables, "setStatus", done).await;
    let confirm = json!({ "id": "backlog", "actor": worker });
    assert_eq!(
        refused(&tables, "confirm", confirm).await,
        "Only the user can confirm a backlog item."
    );
    let waiting = detail(&tables, "backlog");
    assert_eq!(waiting["task"]["status"], "todo");
    assert_eq!(waiting["task"]["rollup"]["awaitingConfirmation"], true);
    let confirmed = ok(&tables, "confirm", json!({ "id": "backlog" })).await;
    assert_eq!(confirmed["status"], "done");
}

#[tokio::test]
async fn a_reopened_item_waits_for_confirmation_again() {
    let tables = tables();
    create_with(&tables, "backlog", json!({ "requiresConfirmation": true })).await;
    create_with(&tables, "part", json!({ "parentTaskId": "backlog" })).await;
    let done = |id: &str| json!({ "id": id, "status": "done", "actor": agent() });
    ok(&tables, "setStatus", done("part")).await;
    ok(&tables, "confirm", json!({ "id": "backlog" })).await;
    let reopen = json!({ "id": "backlog", "status": "todo", "actor": { "type": "user" } });
    let reopened = ok(&tables, "setStatus", reopen).await;
    assert_eq!(reopened["status"], "todo");
    assert_eq!(reopened.get("confirmedAt"), None);
    assert_eq!(reopened.get("completedAt"), None);
    assert_eq!(reopened["rollup"]["awaitingConfirmation"], true);
    assert_eq!(
        refused(&tables, "setStatus", done("backlog")).await,
        "This task is waiting for the user to confirm it."
    );
    let again = ok(&tables, "confirm", json!({ "id": "backlog" })).await;
    assert!(again["confirmedAt"].is_string());
}

#[tokio::test]
async fn refusals_carry_the_task_they_are_about() {
    let tables = tables();
    create_with(&tables, "part", json!({})).await;
    let block = json!({ "id": "part", "status": "blocked", "actor": agent() });
    assert_eq!(
        call(&tables, "setStatus", block).await,
        Err(Failure::Fail(json!({
            "_tag": "TaskError",
            "message": "A blocked task needs a reason.",
            "taskId": "part",
        })))
    );
    for (method, payload) in [
        ("update", json!({ "id": "gone" })),
        ("setStatus", json!({ "id": "gone", "status": "todo" })),
        ("claim", json!({ "id": "gone", "teamId": "t" })),
        ("confirm", json!({ "id": "gone" })),
        ("assign", json!({ "id": "gone", "assignedAgent": null })),
        (
            "addUpdate",
            json!({ "id": "gone", "kind": "note", "message": "m" }),
        ),
        ("delete", json!({ "id": "gone" })),
    ] {
        assert_eq!(refused(&tables, method, payload).await, GONE, "{method}");
    }
    assert_eq!(
        refused(&tables, "confirm", json!({ "id": "part" })).await,
        "This task does not wait for confirmation."
    );
}

#[tokio::test]
async fn refuses_parents_that_do_not_fit() {
    let tables = tables();
    create_with(&tables, "level-0", json!({})).await;
    let foreign = json!({ "projectId": "project-2", "title": "Part", "parentTaskId": "level-0" });
    assert_eq!(
        refused(&tables, "create", foreign).await,
        "That parent task belongs to another project."
    );
    let orphan = json!({ "projectId": PROJECT, "title": "Part", "parentTaskId": "gone" });
    assert_eq!(
        refused(&tables, "create", orphan).await,
        "That parent task no longer exists."
    );
    for level in 1..MAX_TASK_DEPTH {
        let parent = json!({ "parentTaskId": format!("level-{}", level - 1) });
        create_with(&tables, &format!("level-{level}"), parent).await;
    }
    let deep = json!({ "projectId": PROJECT, "title": "Part", "parentTaskId": "level-7" });
    assert_eq!(refused(&tables, "create", deep).await, TOO_DEEP);
    let turned = json!({ "id": "level-0", "parentTaskId": "level-1" });
    assert_eq!(
        refused(&tables, "update", turned).await,
        "That would make the subtasks a loop."
    );
}

#[tokio::test]
async fn a_created_task_enters_its_status_through_the_rules() {
    let tables = tables();
    let create = |status: &str, actor: &str, confirm: bool| {
        json!({
            "projectId": PROJECT, "title": "T", "status": status,
            "requiresConfirmation": confirm, "actor": { "type": actor },
        })
    };
    for (payload, message) in [
        (
            create("failed", "user", false),
            "Only the agent working the task can move it to failed.",
        ),
        (
            create("blocked", "agent", false),
            "A blocked task needs a reason.",
        ),
        (
            create("done", "agent", true),
            "This task is waiting for the user to confirm it.",
        ),
    ] {
        assert_eq!(refused(&tables, "create", payload).await, message);
    }
    for actor in ["user", "agent"] {
        let started = ok(&tables, "create", create("in_progress", actor, false)).await;
        assert!(started["startedAt"].is_string());
        assert!(started["id"].as_str().expect("id").starts_with("task:"));
        let done = ok(&tables, "create", create("done", actor, false)).await;
        assert!(done["completedAt"].is_string());
        assert_eq!(done["progress"], 100);
    }
}

#[tokio::test]
async fn the_user_moves_a_task_by_hand_but_not_past_the_rules() {
    let tables = tables();
    create_with(&tables, "mine", json!({})).await;
    let to = |id: &str, status: &str| json!({ "id": id, "status": status });
    let started = ok(&tables, "setStatus", to("mine", "in_progress")).await;
    assert!(started["startedAt"].is_string());
    assert_eq!(
        refused(&tables, "setStatus", to("mine", "failed")).await,
        "Only the agent working the task can move it to failed."
    );
    let reviewed = ok(&tables, "setStatus", to("mine", "in_review")).await;
    assert_eq!(
        reviewed["updates"][2]["message"],
        "Status is now in review."
    );
    let done = ok(&tables, "setStatus", to("mine", "done")).await;
    assert_eq!(done["progress"], 100);
    assert!(done["completedAt"].is_string());

    create_with(&tables, "parent", json!({})).await;
    create_with(&tables, "part", json!({ "parentTaskId": "parent" })).await;
    assert_eq!(
        refused(&tables, "setStatus", to("parent", "done")).await,
        PARTS_LEFT
    );
    create_with(&tables, "waiting", json!({ "requiresConfirmation": true })).await;
    assert_eq!(
        refused(&tables, "setStatus", to("waiting", "done")).await,
        "This task is waiting for the user to confirm it."
    );
}

#[tokio::test]
async fn list_pages_caps_and_bounds_updates() {
    let tables = tables();
    for index in 0..5 {
        create_with(&tables, &format!("page-{index}"), json!({})).await;
        let note = json!({
            "id": format!("page-{index}"), "kind": "note",
            "message": format!("update {index}"), "actor": agent(),
        });
        ok(&tables, "addUpdate", note).await;
    }
    let first = json!({ "projectId": PROJECT, "limit": 2, "updatesPerTask": 0 });
    let first = list_of(&tables, first).await;
    let ids = |list: &Value| -> Vec<String> {
        list["tasks"]
            .as_array()
            .expect("tasks")
            .iter()
            .map(|task| task["id"].as_str().expect("id").to_string())
            .collect()
    };
    assert_eq!(ids(&first), ["page-0", "page-1"]);
    assert_eq!(first["tasks"][0]["updates"], json!([]));
    let second = json!({
        "projectId": PROJECT, "limit": 2, "cursor": first["nextCursor"], "updatesPerTask": 2,
    });
    let second = list_of(&tables, second).await;
    assert_eq!(ids(&second), ["page-2", "page-3"]);
    assert_eq!(second["tasks"][0]["updates"][1]["message"], "update 2");
    assert_eq!(second["tasks"][1]["updates"][1]["message"], "update 3");
    let capped = list_of(&tables, json!({ "projectId": PROJECT, "limit": 10_000 })).await;
    assert_eq!(ids(&capped).len(), 5);
    assert_eq!(capped.get("nextCursor"), None);
    // A cursor that is not one reads from the start, and an empty page has no cursor.
    let odd = list_of(&tables, json!({ "projectId": PROJECT, "cursor": "?" })).await;
    assert_eq!(ids(&odd).len(), 5);
    let none = list_of(&tables, json!({ "projectId": PROJECT, "limit": 0 })).await;
    assert_eq!(none, json!({ "tasks": [] }));
    let filtered = json!({ "projectId": PROJECT, "statuses": ["done", "failed"] });
    assert_eq!(list_of(&tables, filtered).await, json!({ "tasks": [] }));
}

#[tokio::test]
async fn detail_keeps_the_history_the_list_bounds() {
    let tables = tables();
    create_with(&tables, "chatty", json!({})).await;
    let mut last = Value::Null;
    for index in 0..55 {
        let note = json!({ "id": "chatty", "kind": "note", "message": format!("note {index}") });
        last = ok(&tables, "addUpdate", note).await;
    }
    assert_eq!(last["updates"].as_array().map(Vec::len), Some(50));
    // Without an actor, an update is the agent's.
    assert_eq!(last["updates"][49]["actor"], agent());
    let updates = detail(&tables, "chatty")["task"]["updates"].clone();
    assert_eq!(updates.as_array().map(Vec::len), Some(56));
    assert_eq!(updates[1]["message"], "note 0");
    let listed = json!({ "projectId": PROJECT, "updatesPerTask": 3 });
    let listed = list_of(&tables, listed).await;
    assert_eq!(
        listed["tasks"][0]["updates"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(listed["tasks"][0]["updates"][2]["message"], "note 54");
}

#[tokio::test]
async fn add_update_carries_a_status_or_writes_nothing() {
    let tables = tables();
    create_with(&tables, "review", json!({})).await;
    let review = json!({
        "id": "review", "kind": "progress", "message": "PR opened",
        "status": "in_review", "actor": agent(), "progress": 80,
        "artifact": { "label": "PR", "url": "https://example.com/pr/1" },
    });
    let reviewed = ok(&tables, "addUpdate", review).await;
    assert_eq!(reviewed["status"], "in_review");
    assert_eq!(reviewed["progress"], 80);
    assert_eq!(
        reviewed["artifacts"],
        json!([{ "label": "PR", "url": "https://example.com/pr/1" }])
    );
    assert_eq!(reviewed["updates"][1]["kind"], "progress");

    create_with(&tables, "waiting", json!({ "requiresConfirmation": true })).await;
    let before = detail(&tables, "waiting");
    let finish = json!({
        "id": "waiting", "kind": "progress", "message": "Trying to finish", "status": "done",
        "needsUser": true, "artifact": { "label": "PR" }, "actor": agent(),
    });
    assert_eq!(
        refused(&tables, "addUpdate", finish).await,
        "This task is waiting for the user to confirm it."
    );
    assert_eq!(detail(&tables, "waiting"), before);

    let block = json!({
        "id": "review", "kind": "blocker", "message": "Need an API key",
        "status": "blocked", "actor": agent(),
    });
    let blocked = ok(&tables, "addUpdate", block).await;
    assert_eq!(blocked["blockedReason"], "Need an API key");
    assert_eq!(blocked["updates"][2]["kind"], "blocker");
}

#[tokio::test]
async fn a_part_that_needs_the_user_flags_its_parent() {
    let tables = tables();
    create_with(&tables, "backlog", json!({})).await;
    let part = json!({ "parentTaskId": "backlog", "needsUser": true });
    create_with(&tables, "part", part).await;
    let needs =
        |tables: &TestTables| detail(tables, "backlog")["task"]["rollup"]["needsDecision"].clone();
    assert_eq!(needs(&tables), true);
    let done = json!({ "id": "part", "status": "done", "actor": agent() });
    ok(&tables, "setStatus", done).await;
    assert_eq!(needs(&tables), false);
}

#[tokio::test]
async fn items_without_open_parts_can_be_confirmed() {
    let tables = tables();
    let confirm = json!({ "requiresConfirmation": true });
    create_with(&tables, "alone", confirm.clone()).await;
    create_with(&tables, "parted", confirm).await;
    for (id, status) in [("part-a", "done"), ("part-b", "cancelled")] {
        // Tasks made in the same millisecond are listed by id, and "part-a" sorts before "parted".
        let part = json!({ "parentTaskId": "parted", "sortIndex": 1 });
        create_with(&tables, id, part).await;
        ok(&tables, "setStatus", json!({ "id": id, "status": status })).await;
    }
    let listed = list_of(&tables, json!({ "projectId": PROJECT })).await;
    for (index, id, total, done) in [(0, "alone", 0, 0), (1, "parted", 2, 1)] {
        assert_eq!(listed["tasks"][index]["id"], id);
        assert_eq!(
            listed["tasks"][index]["rollup"],
            json!({
                "partsTotal": total, "partsDone": done,
                "needsDecision": false, "awaitingConfirmation": true,
            })
        );
        let confirmed = ok(&tables, "confirm", json!({ "id": id })).await;
        assert_eq!(confirmed["status"], "done");
    }
}

#[tokio::test]
async fn an_update_keeps_what_it_does_not_name() {
    let tables = tables();
    let full = json!({
        "description": "Before", "dueAt": "2026-12-24", "assignedAgent": "backend",
        "threadId": "thread-1", "expectedOutput": "A PR", "teamId": "team-a",
        "criteria": [{ "satisfied": false, "label": "Tests pass" }],
        "dependencies": ["one", "two", "one"], "sortIndex": 3,
    });
    let before = create_with(&tables, "task", full).await;
    assert_eq!(before["dependencies"], json!(["one", "two"]));
    let edit = json!({
        "id": "task", "title": "After", "dueAt": null, "assignedAgent": null,
        "dependencies": ["three"], "actor": { "type": "user" },
    });
    let after = ok(&tables, "update", edit).await;
    let mut expected = before.clone();
    let fields = expected.as_object_mut().expect("task");
    fields.shift_remove("dueAt");
    fields.shift_remove("assignedAgent");
    fields.insert("title".into(), json!("After"));
    fields.insert("dependencies".into(), json!(["three"]));
    for key in ["updatedAt", "updates"] {
        fields.insert(key.into(), after[key].clone());
    }
    assert_eq!(after, expected);
    assert_eq!(after["updates"][1]["message"], "Task details updated.");
    let steal = json!({ "id": "task", "teamId": "team-b" });
    assert_eq!(refused(&tables, "update", steal).await, OTHER_TEAM);
    let release = json!({ "id": "task", "teamId": null });
    assert_eq!(ok(&tables, "update", release).await.get("teamId"), None);

    let assign = json!({ "id": "task", "assignedAgent": "frontend" });
    let assigned = ok(&tables, "assign", assign).await;
    assert_eq!(assigned["updates"][3]["message"], "Assigned to frontend.");
    let unassign = json!({ "id": "task", "assignedAgent": null });
    let unassigned = ok(&tables, "assign", unassign).await;
    assert_eq!(unassigned["updates"][4]["message"], "Task unassigned.");
}

#[tokio::test]
async fn deleting_reparents_children_or_takes_the_subtree() {
    let tables = tables();
    create_with(&tables, "root", json!({})).await;
    create_with(&tables, "middle", json!({ "parentTaskId": "root" })).await;
    create_with(&tables, "leaf", json!({ "parentTaskId": "middle" })).await;
    create_with(&tables, "waits", json!({ "dependencies": ["middle"] })).await;
    let deleted = ok(&tables, "delete", json!({ "id": "middle" })).await;
    assert_eq!(deleted, json!({ "id": "middle", "removed": 1 }));
    assert_eq!(detail(&tables, "leaf")["task"]["parentTaskId"], "root");
    assert_eq!(detail(&tables, "waits")["task"]["dependencies"], json!([]));
    let deleted = json!({ "id": "root", "cascade": true });
    assert_eq!(
        ok(&tables, "delete", deleted).await,
        json!({ "id": "root", "removed": 2 })
    );
    let left: (i64, i64) = tables
        .node()
        .query_row(
            "SELECT (SELECT COUNT(*) FROM agent_tasks), (SELECT COUNT(*) FROM agent_task_updates)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("count");
    assert_eq!(left, (1, 1));
}

#[tokio::test]
async fn deleting_links_that_form_a_loop_ends() {
    let tables = tables();
    create_with(&tables, "a", json!({})).await;
    create_with(&tables, "b", json!({ "parentTaskId": "a" })).await;
    create_with(&tables, "c", json!({ "parentTaskId": "b" })).await;
    ok(&tables, "update", json!({ "id": "a", "parentTaskId": "c" })).await;
    assert_eq!(
        ok(&tables, "delete", json!({ "id": "a", "cascade": true })).await["removed"],
        3
    );
}

#[tokio::test]
async fn a_write_whose_result_cannot_be_read_leaves_nothing() {
    let tables = tables();
    create_with(&tables, "task", json!({})).await;
    tables
        .node()
        .execute("UPDATE agent_tasks SET priority = 'urgent'", [])
        .expect("update");
    let started = json!({ "id": "task", "status": "in_progress" });
    match call(&tables, "setStatus", started).await {
        Err(Failure::Die(defect)) => assert_eq!(defect.get("_tag"), None),
        other => panic!("expected a defect, got {other:?}"),
    }
    let status: String = tables
        .node()
        .query_row("SELECT status FROM agent_tasks", [], |row| row.get(0))
        .expect("status");
    assert_eq!(status, "todo");
}

#[tokio::test]
async fn adding_an_artifact_keeps_ones_with_half_an_emoji() {
    let tables = tables();
    create_with(&tables, "task", json!({})).await;
    tables
        .node()
        .execute(
            "UPDATE agent_tasks SET artifacts_json = ?1",
            [r#"[{"label":"cut \ud83d"}]"#],
        )
        .expect("update");
    let add =
        json!({ "id": "task", "kind": "artifact", "message": "m", "artifact": { "label": "PR" } });
    assert_eq!(
        ok(&tables, "addUpdate", add).await["artifacts"],
        json!([{ "label": "cut \u{fffd}" }, { "label": "PR" }])
    );
}

#[tokio::test]
async fn a_subscriber_sees_its_project_change_whoever_writes() {
    let tables = tables();
    create_with(&tables, "mine", json!({})).await;
    let input = list_input(&json!({ "projectId": PROJECT })).expect("input");
    let mut lists = subscribe_list(tables.owned.clone(), tables.store(), input);
    let count = |chunk: Option<Result<Vec<Value>, Failure>>| {
        let chunk = chunk.expect("open").expect("list");
        chunk[0]["tasks"].as_array().map(Vec::len)
    };
    assert_eq!(count(lists.next().await), Some(1));
    ok(
        &tables,
        "create",
        json!({ "projectId": "project-2", "title": "Theirs" }),
    )
    .await;
    // As Node's service sends it.
    let payload = json!({ "projectId": PROJECT, "title": "Mine again" });
    let input = TaskWrite::read("create", &payload, Source::Node).expect("input");
    write(&tables.owned, Caller::Node, input)
        .await
        .expect("written");
    assert_eq!(count(lists.next().await), Some(2));
    // Nothing more: the other project's write woke nobody.
    assert!(futures::poll!(lists.next()).is_pending());
}

#[tokio::test]
async fn change_streams_start_at_once_and_follow_their_project() {
    let tables = tables();
    let mut changes = stream_changes(tables.owned.clone(), PROJECT.into());
    assert_eq!(changes.next().await, Some(Ok(vec![Value::Null])));
    create_with(&tables, "mine", json!({})).await;
    assert_eq!(changes.next().await, Some(Ok(vec![Value::Null])));
    assert!(futures::poll!(changes.next()).is_pending());
}

#[tokio::test]
async fn a_newer_databases_tasks_are_nodes() {
    let tables = tables_expecting(HEAD - 1);
    let deferred = hand_back_because(HandBack::Db);
    let mut changes = stream_changes(tables.owned.clone(), PROJECT.into());
    assert_eq!(changes.next().await, Some(Err(deferred.clone())));
    assert!(changes.next().await.is_none());
    let input = list_input(&json!({ "projectId": PROJECT })).expect("input");
    let mut lists = subscribe_list(tables.owned.clone(), tables.store(), input);
    assert_eq!(lists.next().await, Some(Err(deferred.clone())));
    assert!(lists.next().await.is_none());
    let create = json!({ "projectId": PROJECT, "title": "T" });
    assert_eq!(call(&tables, "create", create).await, Err(deferred));
}

#[tokio::test]
async fn answers_as_node_does_in_the_recorded_cases() {
    let tables = &tables();
    crate::owned_tables::testing::replay(
        include_str!("../../../../fixtures/golden/tasks/cases.json"),
        include_str!("../../../../fixtures/golden/tasks/node.ndjson"),
        |method, payload| async move {
            match method.strip_prefix("tasks.").expect("a task method") {
                "getDetail" => Ok(detail(tables, payload["id"].as_str().expect("id"))),
                method => call(tables, method, payload).await,
            }
        },
    )
    .await;
}
