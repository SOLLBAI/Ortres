#![allow(clippy::unwrap_used, clippy::panic)]

//! `apps/server/src/orchestration-v2/ThreadFind.test.ts`.

use std::cell::Cell;

use ortres_store::orchestration_event_store::OrchestrationEventLog;
use ortres_store::project_store::apply_project_event;
use ortres_store::projection_apply::ProjectionWriter;
use ortres_store::thread_history_page::{
    ThreadHistoryPageRead, ThreadHistoryPageRequest, get_thread_history_page,
};
use ortres_store::thread_pull_requests::{ChangeRequestHosts, ChangeRequestLink};
use ortres_store::timeline_page::{
    TimelinePageOptions, TimelinePageRead, TimelineView, get_timeline_page,
};
use pretty_assertions::assert_eq;

use super::*;
use crate::thread_history_paging::thread_history_turn_starts::select_history_page_from_cursor;
use crate::thread_history_paging::{HistoryRow, encode_thread_history_cursor};

thread_local! {
    pub(super) static LOADS: Cell<usize> = const { Cell::new(0) };
    pub(super) static PARSES: Cell<usize> = const { Cell::new(0) };
}

const THREAD: &str = "thread:find";
const PROJECT: &str = "project:find";
const RUN: &str = "run:find";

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

/// The schema Node's migrations leave behind.
fn database() -> Connection {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/orchestration_writes/schema.json"
    ))
    .unwrap();
    let connection = Connection::open_in_memory().unwrap();
    for statement in schema["statements"].as_array().unwrap() {
        connection
            .execute_batch(statement.as_str().unwrap())
            .unwrap();
    }
    connection
}

fn whole_timeline(connection: &Connection, thread_id: &str) -> TimelinePageRead {
    let options = TimelinePageOptions {
        after_position: None,
        before_position: None,
        item_id: None,
        attachment_id: None,
        view: Some(TimelineView::Activity),
        limit: 1_000_000.0,
    };
    get_timeline_page(connection, thread_id, &options).unwrap()
}

fn read_index(
    connection: &Connection,
    thread_id: &str,
) -> Result<Vec<FindIndexRow>, ControlReadError> {
    let page = match whole_timeline(connection, thread_id) {
        TimelinePageRead::Page(page) => page,
        TimelinePageRead::ThreadNotFound(id) => {
            return Err(ControlReadError::thread_not_found(&id));
        }
        other => panic!("{other:?}"),
    };
    let owned = |value: &Value| value.as_str().unwrap().to_owned();
    Ok(page
        .items
        .iter()
        .map(|row| FindIndexRow {
            source_thread_id: owned(&row["sourceThreadId"]),
            source_item_id: owned(&row["sourceItemId"]),
            item_type: owned(&row["item"]["type"]),
            run_id: row["item"]["runId"].as_str().map(str::to_owned),
        })
        .collect())
}

fn at(minute: i64) -> String {
    let start = time::Date::from_calendar_date(2026, time::Month::September, 27)
        .unwrap()
        .midnight();
    let time = start + time::Duration::minutes(minute);
    format!(
        "{}T{:02}:{:02}:00.000Z",
        time.date(),
        time.hour(),
        time.minute()
    )
}

fn event(id: &str, event_type: &str, thread_id: &str, minute: i64, payload: Value) -> Value {
    json!({
        "id": id,
        "type": event_type,
        "threadId": thread_id,
        "occurredAt": at(minute),
        "payload": payload,
    })
}

fn thread(thread_id: &str) -> Value {
    let mut created = event(
        &format!("created:{thread_id}"),
        "thread.created",
        thread_id,
        0,
        json!({
            "createdBy": "user",
            "creationSource": "web",
            "id": thread_id,
            "projectId": PROJECT,
            "title": thread_id,
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5" },
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
            "activeProviderThreadId": null,
            "lineage": {
                "parentThreadId": null, "relationshipToParent": null, "rootThreadId": thread_id,
            },
            "forkedFrom": null,
            "createdAt": at(0),
            "updatedAt": at(0),
            "archivedAt": null,
            "settledOverride": null,
            "settledAt": null,
            "lastVisitedAt": null,
            "deletedAt": null,
        }),
    );
    created["providerInstanceId"] = json!("codex");
    created
}

/// The thread's `thread.metadata-updated` event that makes it a run fork.
fn forked(event_id: &str, parent: &str, parent_run: &str) -> Value {
    let mut child = thread(THREAD);
    child["id"] = json!(event_id);
    child["type"] = json!("thread.metadata-updated");
    child["payload"]["forkedFrom"] =
        json!({ "type": "run", "threadId": parent, "runId": parent_run });
    child
}

fn item_of(id: &str, ordinal: i64, body: &str, kind: &str, owner: &str) -> Value {
    let time = at(100 - ordinal);
    let mut item = json!({
        "id": id,
        "threadId": owner,
        "runId": RUN,
        "nodeId": null,
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": ordinal,
        "status": "completed",
        "title": null,
        "startedAt": time,
        "completedAt": time,
        "updatedAt": at(1),
    });
    let own = match kind {
        "proposed_plan" => json!({ "planId": id, "markdown": body, "streaming": false }),
        "user_message" => json!({
            "messageId": id,
            "text": body,
            "inputIntent": "turn_start",
            "attachments": [],
            "createdBy": "user",
            "creationSource": "web",
        }),
        "assistant_message" => json!({ "messageId": id, "text": body, "streaming": false }),
        _ => json!({}),
    };
    item["type"] = json!(kind);
    with(item, own)
}

fn item(id: &str, ordinal: i64, body: &str) -> Value {
    item_of(id, ordinal, body, "assistant_message", THREAD)
}

fn user(id: &str, ordinal: i64, body: &str) -> Value {
    item_of(id, ordinal, body, "user_message", THREAD)
}

fn with(mut item: Value, fields: Value) -> Value {
    let Value::Object(fields) = fields else {
        panic!("fields must be an object");
    };
    item.as_object_mut().unwrap().extend(fields);
    item
}

fn question(id: &str, ordinal: i64, request_id: &str) -> Value {
    with(
        item_of(id, ordinal, "", "user_input_request", THREAD),
        json!({
            "requestId": request_id,
            "questions": [],
            "questionAnswer": {
                "requestId": request_id, "answers": {}, "attachmentsByQuestionId": {},
            },
        }),
    )
}

fn run_of(owner: &str, id: &str, ordinal: i64, status: &str) -> Value {
    event(
        &format!("run:{owner}:{id}:{status}"),
        "run.created",
        owner,
        1,
        json!({
            "id": id,
            "threadId": owner,
            "ordinal": ordinal,
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-6" },
            "providerThreadId": null,
            "userMessageId": "prompt",
            "rootNodeId": null,
            "activeAttemptId": null,
            "status": status,
            "requestedAt": at(1),
            "startedAt": at(1),
            "completedAt": at(2),
            "checkpointId": null,
            "contextHandoffId": null,
        }),
    )
}

fn run(owner: &str, id: &str, ordinal: i64) -> Value {
    run_of(owner, id, ordinal, "completed")
}

fn query(query: &str) -> OrchestrationV2SearchThreadInput {
    OrchestrationV2SearchThreadInput {
        thread_id: THREAD.to_owned(),
        query: query.to_owned(),
        ..Default::default()
    }
}

fn starting(text: &str, entry_id: &str, occurrence: usize) -> OrchestrationV2SearchThreadInput {
    OrchestrationV2SearchThreadInput {
        start: Some(SearchStart {
            entry_id: entry_id.to_owned(),
            occurrence,
        }),
        ..query(text)
    }
}

fn at_index(text: &str, index: usize) -> OrchestrationV2SearchThreadInput {
    OrchestrationV2SearchThreadInput {
        index: Some(index),
        ..query(text)
    }
}

fn entry(result: &OrchestrationV2SearchThreadResult) -> Option<&str> {
    (result.matched.as_ref()).map(|matched| matched.entry_id.as_str())
}

struct Store {
    sql: SqlClient,
    log: Mutex<OrchestrationEventLog>,
    find: ThreadFind,
}

impl Store {
    /// A database that holds only the project.
    fn empty() -> Self {
        let connection = database();
        let created = json!({
            "sequence": 0,
            "eventId": format!("created:{PROJECT}"),
            "aggregateKind": "project",
            "aggregateId": PROJECT,
            "occurredAt": at(0),
            "commandId": null,
            "causationEventId": null,
            "correlationId": null,
            "metadata": {},
            "type": "project.created",
            "payload": {
                "projectId": PROJECT,
                "title": PROJECT,
                "workspaceRoot": format!("/work/{PROJECT}"),
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": at(0),
                "updatedAt": at(0),
            },
        });
        apply_project_event(&connection, &created).unwrap();
        let sql = SqlClient::new(connection);
        Self {
            find: ThreadFind::new(sql.clone(), Arc::new(read_index)),
            log: Mutex::default(),
            sql,
        }
    }

    async fn setup() -> Self {
        let store = Self::empty();
        store
            .commit(vec![thread(THREAD), run(THREAD, RUN, 1)])
            .await;
        store
    }

    async fn commit(&self, events: Vec<Value>) {
        self.sql
            .run(|connection| {
                let transaction = connection.unchecked_transaction().unwrap();
                let stored = lock(&self.log)
                    .append_agent_events(&transaction, None, &events)
                    .unwrap();
                let writer = ProjectionWriter {
                    connection: &transaction,
                    hosts: &NoHosts,
                };
                for stored in stored {
                    writer.apply(&stored["event"], None).unwrap();
                }
                transaction.commit().unwrap();
            })
            .await;
    }

    async fn put_items(&self, items: Vec<Value>, version: &str) {
        let events = (items.into_iter())
            .map(|payload| {
                let owner = payload["threadId"].as_str().unwrap().to_owned();
                let id = format!("{owner}:{}:{version}", payload["id"].as_str().unwrap());
                event(&id, "turn-item.updated", &owner, 1, payload)
            })
            .collect();
        self.commit(events).await;
    }

    async fn put(&self, items: Vec<Value>) {
        self.put_items(items, "initial").await;
    }

    async fn search(
        &self,
        input: OrchestrationV2SearchThreadInput,
    ) -> OrchestrationV2SearchThreadResult {
        self.find.search_thread(input).await.unwrap()
    }

    async fn total(&self, text: &str) -> usize {
        self.search(query(text)).await.total_matches
    }

    async fn sequence(&self) -> i64 {
        (self.sql)
            .run(|connection| {
                connection.query_row(
                    "SELECT MAX(sequence) FROM orchestration_events",
                    [],
                    |row| row.get(0),
                )
            })
            .await
            .unwrap()
    }

    async fn visible_rows(&self) -> Vec<Value> {
        match (self.sql)
            .run(|connection| whole_timeline(connection, THREAD))
            .await
        {
            TimelinePageRead::Page(page) => page.items,
            other => panic!("{other:?}"),
        }
    }

    async fn read_history(
        &self,
        cursor: &str,
        through_entry_id: Option<&str>,
        conversation_only: bool,
    ) -> ThreadHistoryPageRead {
        let request = ThreadHistoryPageRequest {
            thread_id: THREAD,
            cursor,
            through_entry_id,
            conversation_only,
            work_mode: None,
        };
        (self.sql)
            .run(|connection| get_thread_history_page(connection, &request))
            .await
            .unwrap()
    }

    async fn history(&self, cursor: &str, through: Option<&str>, conversation: bool) -> Value {
        match self.read_history(cursor, through, conversation).await {
            ThreadHistoryPageRead::Page(page) => page,
            other => panic!("{other:?}"),
        }
    }
}

fn source_ids(rows: &Value) -> Vec<&str> {
    (rows.as_array().unwrap().iter())
        .map(|row| row["sourceItemId"].as_str().unwrap())
        .collect()
}

async fn rendered_snapshot_budget(body: &str) {
    let store = Store::setup().await;
    let items = (0..65).map(|i| item(&format!("message:{i}"), i, body));
    store.put(items.collect()).await;
    let first = store.search(query("needle")).await;
    let initial_batches = LOADS.get();
    let second = store.search(query("need")).await;
    assert_eq!(second.total_matches, first.total_matches);
    assert!(initial_batches > 0);
    assert_eq!(LOADS.get(), initial_batches * 2);
}

// ThreadFind.test.ts:214, "rendered text"
#[tokio::test]
async fn does_not_retain_rendered_snapshots_over_the_rendered_text_budget() {
    rendered_snapshot_budget(&"needle ".repeat(2500)).await;
}

// ThreadFind.test.ts:214, "source text"
#[tokio::test]
async fn does_not_retain_rendered_snapshots_over_the_source_text_budget() {
    let image = "a".repeat(35_000);
    rendered_snapshot_budget(&format!("needle ![image](data:image/png;base64,{image})")).await;
}

// "finishes one snapshot while later searches include newly inserted matches"
#[tokio::test]
async fn finishes_one_snapshot_while_later_searches_include_inserted_matches() {
    let store = Store::setup().await;
    let items = vec![
        item("selected", 1, "snapshot needle"),
        item("last", 2, "snapshot last needle"),
    ];
    store.put(items).await;
    store.search(query("snapshot")).await;
    let mut stream = store.find.search_thread_stream(query("needle"));
    let mut frames = Vec::new();
    while let Some(frame) = stream.next().await {
        let frame = frame.unwrap();
        if frame.complete == Some(false) {
            let inserted = vec![item("inserted", 0, "snapshot inserted needle")];
            store.put_items(inserted, "during-search").await;
        }
        frames.push(frame);
    }
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[1].total_matches, 2);
    assert_eq!(frames[1].matched, frames[0].matched);
    let updated = store.search(starting("needle", "selected", 0)).await;
    assert_eq!(updated.total_matches, 3);
    assert_eq!(updated.active_index, 1);
    assert_eq!(entry(&updated), Some("selected"));
}

// "returns bounded navigation counts around the selection, including wraparound"
#[tokio::test]
async fn returns_bounded_navigation_around_the_selection_with_wraparound() {
    let store = Store::setup().await;
    let items = (0..30_i64).map(|i| {
        item(
            &format!("message:{i}"),
            i,
            &"needle ".repeat(i as usize % 3 + 1),
        )
    });
    store.put(items.collect()).await;
    let current = store.search(starting("needle", "message:14", 1)).await;
    assert_eq!(current.total_matches, 60);
    assert_eq!(current.active_index, 28);
    let navigation = current.navigation.unwrap();
    let ids: Vec<&str> = navigation
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect();
    let expected: Vec<String> = (0..17).map(|i| format!("message:{}", i + 6)).collect();
    assert_eq!(ids, expected);
    assert_eq!(
        navigation
            .iter()
            .find(|entry| entry.entry_id == "message:14"),
        Some(&FindNavigationEntry {
            entry_id: "message:14".to_owned(),
            run_id: Some(RUN.to_owned()),
            start_index: 27,
            count: 3,
        })
    );
    let first = store.search(query("needle")).await.navigation.unwrap();
    assert_eq!(first.len(), 17);
    assert!(first.iter().any(|entry| entry.entry_id == "message:29"));
    let empty = store.search(query("absent")).await;
    assert_eq!(empty.navigation, Some(Vec::new()));
}

// "keeps navigation compact for a message with thousands of occurrences"
#[tokio::test]
async fn keeps_navigation_compact_for_thousands_of_occurrences() {
    let store = Store::setup().await;
    store
        .put(vec![item("many", 1, &"needle ".repeat(5000))])
        .await;
    let result = store.search(at_index("needle", 2000)).await;
    let json = serde_json::to_value(&result).unwrap();
    assert_eq!(json["totalMatches"], 5000);
    assert_eq!(json["match"]["occurrence"], 2000);
    assert_eq!(
        json["navigation"],
        json!([{ "entryId": "many", "runId": RUN, "startIndex": 0, "count": 5000 }])
    );
    assert!(json.to_string().len() < 500);
}

// "cycles relative to the current match when new matches are inserted"
#[tokio::test]
async fn cycles_relative_to_the_current_match_when_matches_are_inserted() {
    let store = Store::setup().await;
    let needle = |id: &str, ordinal| item(id, ordinal, "needle");
    let first = vec![
        needle("first", 10),
        needle("current", 20),
        needle("last", 30),
    ];
    store.put(first).await;
    let initial = store.search(at_index("needle", 1)).await;
    assert_eq!(entry(&initial), Some("current"));
    let inserted = vec![
        needle("new-before", 15),
        needle("new-after", 25),
        needle("new-last", 40),
    ];
    store.put(inserted).await;
    let refreshed = store.search(starting("needle", "current", 0)).await;
    assert_eq!(refreshed.total_matches, 6);
    assert_eq!(refreshed.active_index, 2);
    assert_eq!(entry(&refreshed), Some("current"));
    for (start, offset, expected) in [
        ("current", 1, "new-after"),
        ("current", -1, "new-before"),
        ("last", 1, "new-last"),
        ("new-last", 1, "first"),
        ("first", -1, "new-last"),
    ] {
        let input = OrchestrationV2SearchThreadInput {
            offset: Some(offset),
            ..starting("needle", start, 0)
        };
        assert_eq!(entry(&store.search(input).await), Some(expected));
    }
}

// "searches visible rendered messages and plans in canonical item order"
#[tokio::test]
async fn searches_visible_rendered_messages_and_plans_in_item_order() {
    let store = Store::setup().await;
    let items = vec![
        user("user", 1, "Check **the build**"),
        item("assistant", 2, "check the build twice: check the build"),
        item_of(
            "plan-item",
            3,
            "# Check the build\nShip it",
            "proposed_plan",
            THREAD,
        ),
        item("url", 4, "[documentation](https://hidden.example/needle)"),
    ];
    store.put(items).await;
    let mut matches = Vec::new();
    for index in 0..4 {
        let result = store.search(at_index("CHECK THE BUILD", index)).await;
        assert_eq!(result.total_matches, 4);
        matches.push(serde_json::to_value(result.matched).unwrap());
    }
    assert_eq!(
        matches,
        [
            json!({ "entryId": "user", "runId": RUN, "occurrence": 0 }),
            json!({ "entryId": "assistant", "runId": RUN, "occurrence": 0 }),
            json!({ "entryId": "assistant", "runId": RUN, "occurrence": 1 }),
            json!({ "entryId": "plan-item", "runId": RUN, "occurrence": 0 }),
        ]
    );
    assert_eq!(store.total("hidden.example").await, 0);
    assert_eq!(store.search(at_index("check", 99)).await.active_index, 3);
}

fn tool(id: &str, ordinal: i64, tool_name: &str, output: Value) -> Value {
    with(
        item_of(id, ordinal, "", "dynamic_tool", THREAD),
        json!({ "toolName": tool_name, "input": {}, "output": output }),
    )
}

// "skips the empty-response fallback the timeline hides beside an HTML render"
#[tokio::test]
async fn skips_the_empty_response_fallback_beside_an_html_render() {
    let store = Store::setup().await;
    store.commit(vec![run(THREAD, "run:shown", 2)]).await;
    let render = json!({
        "htmlRender": { "attachmentId": "visual", "title": "Result", "height": 120 },
    });
    let items = vec![
        tool("render", 0, "html_render", render),
        item("hidden", 1, ""),
        with(item("shown", 2, ""), json!({ "runId": "run:shown" })),
    ];
    store.put(items).await;
    let result = store.search(query("empty")).await;
    assert_eq!(result.total_matches, 1);
    assert_eq!(entry(&result), Some("shown"));
    let changed = store.search(query("response")).await;
    assert_eq!(changed.total_matches, 1);
    assert_eq!(entry(&changed), Some("shown"));
}

// Not in the TypeScript tests: the MCP app half of the same rule.
#[tokio::test]
async fn skips_the_empty_response_fallback_beside_an_mcp_app() {
    for (tool_name, expected) in [
        ("charts.draw", 0),
        ("mcp__charts__draw", 0),
        ("other.draw", 1),
    ] {
        let store = Store::setup().await;
        let app = json!({ "t3McpApp": {
            "attachmentId": "app", "server": "charts", "tool": "draw",
            "resourceUri": "ui://charts/draw",
        } });
        let items = vec![tool("app", 0, tool_name, app), item("reply", 1, "")];
        store.put(items).await;
        assert_eq!(store.total("empty").await, expected, "{tool_name}");
    }
}

// "searches displayed skill labels and invalidates parsed text when labels change"
#[tokio::test]
async fn searches_displayed_skill_labels_and_follows_label_changes() {
    let store = Store::setup().await;
    store
        .put(vec![item("skill", 1, "Use $test-t3-app now")])
        .await;
    let labelled = |text: &str| OrchestrationV2SearchThreadInput {
        skills: Some(vec![SearchSkill {
            name: "test-t3-app".to_owned(),
            display_name: Some("T3 App Testing".to_owned()),
        }]),
        ..query(text)
    };
    let unlabelled = OrchestrationV2SearchThreadInput {
        skills: Some(Vec::new()),
        ..query("T3 App Testing")
    };
    assert_eq!(
        store.search(labelled("T3 App Testing")).await.total_matches,
        1
    );
    assert_eq!(store.search(unlabelled).await.total_matches, 0);
    let plan = item_of(
        "skill-plan",
        2,
        "# Verify\nUse $test-t3-app now",
        "proposed_plan",
        THREAD,
    );
    store.put_items(vec![plan], "plan").await;
    assert_eq!(
        store.search(labelled("T3 App Testing")).await.total_matches,
        1
    );
    assert_eq!(
        store.search(labelled("$test-t3-app")).await.total_matches,
        1
    );
    assert_eq!(store.search(labelled("App")).await.total_matches, 2);
}

// "searches only the picture file chips visible in the viewer's theme"
#[tokio::test]
async fn searches_only_the_picture_file_chips_of_the_viewers_theme() {
    let store = Store::setup().await;
    let items = vec![
        item(
            "picture",
            1,
            r#"<picture><source media="(prefers-color-scheme: dark)" srcset="/workspace/repo/notes.ts#L42-L64"><img src="/workspace/repo/screenshot.png" alt="notes"></picture>"#,
        ),
        item(
            "fallback",
            2,
            r#"<picture><source media="(prefers-color-scheme: dark)" srcset="/workspace/repo/dark.png"><img src="/workspace/repo/fallback.ts#L42-L64" alt="notes"></picture>"#,
        ),
    ];
    store.put(items).await;
    let themed = |text: &str, theme| OrchestrationV2SearchThreadInput {
        theme: Some(theme),
        ..query(text)
    };
    let dark = store.search(themed("L42–64", SearchTheme::Dark)).await;
    assert_eq!(dark.total_matches, 1);
    assert_eq!(entry(&dark), Some("picture"));
    let hidden = store.search(themed("notes.ts", SearchTheme::Light)).await;
    assert_eq!(hidden.total_matches, 0);
    let light = store.search(themed("L42–64", SearchTheme::Light)).await;
    assert_eq!(light.total_matches, 1);
    assert_eq!(entry(&light), Some("fallback"));
    let dark = store.search(themed("L42–64", SearchTheme::Dark)).await;
    assert_eq!(entry(&dark), Some("picture"));
}

// "refreshes file labels when the project cwd changes without a thread event"
#[tokio::test]
async fn refreshes_file_labels_when_the_project_cwd_changes() {
    let store = Store::setup().await;
    let paths = "[local](src/main.ts) [other](/elsewhere/src/main.ts)";
    store.put(vec![item("paths", 1, paths)]).await;
    assert_eq!(store.total("project:find/src").await, 1);
    (store.sql)
        .run(|connection| {
            connection.execute(
                "UPDATE projection_projects SET workspace_root = '/elsewhere' WHERE project_id = ?1",
                [PROJECT],
            )
        })
        .await
        .unwrap();
    assert_eq!(store.total("project:find").await, 0);
    assert_eq!(store.total("main.ts").await, 2);
}

// "never mixes message versions when the searched thread changes during a scan"
#[tokio::test]
async fn never_mixes_message_versions_when_the_thread_changes_during_a_scan() {
    let store = Store::setup().await;
    let items = |body: &str| -> Vec<Value> {
        (0..260)
            .map(|i| item(&format!("message:{i}"), i, body))
            .collect()
    };
    store.put(items("needle")).await;
    let (during, ()) = tokio::join!(
        store.search(query("needle")),
        store.put_items(items("needle needle"), "concurrent"),
    );
    assert!([260, 520].contains(&during.total_matches));
    assert_eq!(store.total("needle").await, 520);
}

// "starts at the reading position and wraps when no later match exists"
#[tokio::test]
async fn starts_at_the_reading_position_and_wraps() {
    let store = Store::setup().await;
    let items = vec![
        item("first", 1, "needle"),
        item("reading", 2, "needle above, needle below"),
        item("between", 3, "nothing"),
        item("last", 4, "needle"),
        item("end", 5, "nothing"),
    ];
    store.put(items).await;
    let from = |entry_id: &str, occurrence| store.search(starting("needle", entry_id, occurrence));
    assert_eq!(from("reading", 0).await.active_index, 1);
    let below = from("reading", 1).await;
    assert_eq!(below.active_index, 2);
    assert_eq!(below.matched.unwrap().occurrence, 1);
    assert_eq!(entry(&from("between", 0).await), Some("last"));
    assert_eq!(from("reading", 2).await.active_index, 3);
    assert_eq!(entry(&from("end", 0).await), Some("first"));
    assert_eq!(from("missing", 0).await.active_index, 0);
    let explicit = OrchestrationV2SearchThreadInput {
        index: Some(1),
        ..starting("needle", "last", 0)
    };
    assert_eq!(entry(&store.search(explicit).await), Some("reading"));
}

// Not in the TypeScript tests: the first frame names the match the last one selects.
#[tokio::test]
async fn the_first_frame_starts_at_the_reading_position_too() {
    let store = Store::setup().await;
    let items = vec![
        item("first", 1, "needle"),
        item("reading", 2, "needle above, needle below"),
        item("end", 3, "nothing"),
    ];
    store.put(items).await;
    for (entry_id, occurrence, expected) in [
        ("reading", 1, ("reading", 1)),
        ("reading", 2, ("first", 0)),
        ("end", 0, ("first", 0)),
    ] {
        let input = starting("needle", entry_id, occurrence);
        // A fresh cache, so that no completed scan answers.
        let find = ThreadFind::new(store.sql.clone(), Arc::new(read_index));
        let frames: Vec<_> = find.search_thread_stream(input).collect().await;
        assert_eq!(frames.len(), 2);
        for frame in &frames {
            let matched = frame.as_ref().unwrap().matched.as_ref().unwrap();
            assert_eq!((matched.entry_id.as_str(), matched.occurrence), expected);
        }
    }
    let frames: Vec<_> = (store.find)
        .search_thread_stream(query("absent"))
        .collect()
        .await;
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].as_ref().unwrap().matched, None);
}

#[tokio::test]
async fn a_row_node_refuses_after_the_match_fails_behind_the_first_frame() {
    let store = Store::setup().await;
    let items = vec![item("match", 1, "needle"), item("broken", 2, "nothing")];
    store.put(items).await;
    // The timeline index refuses the broken row too, so the search gets the one read before.
    let index = store
        .sql
        .run(|connection| {
            let index = read_index(connection, THREAD).unwrap();
            let changed = connection.execute(
                "UPDATE orchestration_v2_projection_turn_items SET payload_json = json_object('type', type) \
                 WHERE turn_item_id = 'broken'",
                [],
            );
            assert_eq!(changed.unwrap(), 1);
            index
        })
        .await;
    let find = ThreadFind::new(
        store.sql.clone(),
        Arc::new(move |_: &Connection, _: &str| {
            let rows = index.iter().map(|row| FindIndexRow {
                source_thread_id: row.source_thread_id.clone(),
                source_item_id: row.source_item_id.clone(),
                item_type: row.item_type.clone(),
                run_id: row.run_id.clone(),
            });
            Ok(rows.collect())
        }),
    );
    let frames: Vec<_> = find.search_thread_stream(query("needle")).collect().await;
    assert_eq!(frames.len(), 2);
    let first = frames[0].as_ref().unwrap().matched.as_ref().unwrap();
    assert_eq!(first.entry_id, "match");
    assert!(frames[1].is_err());
}

// "finds matches beyond the recent history window"
#[tokio::test]
async fn finds_matches_beyond_the_recent_history_window() {
    let store = Store::setup().await;
    let items = (0..520).map(|i| {
        let body = if i == 8 || i == 510 {
            "sentinel"
        } else {
            "other message"
        };
        item(&format!("message:{i}"), i + 1, body)
    });
    store.put(items.collect()).await;
    let first = store.search(query("sentinel")).await;
    assert_eq!(LOADS.get(), 5);
    let changed = store.search(query("other message")).await;
    assert_eq!(changed.total_matches, 518);
    assert_eq!(entry(&changed), Some("message:0"));
    assert_eq!(LOADS.get(), 5);
    let last = store.search(at_index("sentinel", 1)).await;
    assert_eq!(first.total_matches, 2);
    assert_eq!(entry(&first), Some("message:8"));
    assert_eq!(entry(&last), Some("message:510"));
}

async fn advance(seconds: u64) {
    tokio::time::advance(Duration::from_secs(seconds)).await;
    // The expiry task needs turns of its own after its deadline passed.
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

// "keeps its caches while Find is in use and drops them after one idle minute"
#[tokio::test(start_paused = true)]
async fn keeps_its_caches_while_in_use_and_drops_them_after_one_idle_minute() {
    let store = Store::setup().await;
    let items = vec![
        item("one", 1, "idle needle one"),
        item("two", 2, "idle needle two"),
    ];
    store.put(items).await;
    // One idle minute passes inside this search. The later counts fail if it let the caches go.
    let mut stream = store.find.search_thread_stream(query("needle"));
    while let Some(frame) = stream.next().await {
        if frame.unwrap().complete == Some(false) {
            advance(60).await;
        }
    }
    drop(stream);
    assert_eq!(PARSES.get(), 2);
    advance(40).await;
    store.search(query("idle")).await;
    advance(40).await;
    // A repeated query is answered from the completed scan and still counts as use.
    let repeated: Vec<_> = (store.find)
        .search_thread_stream(query("needle"))
        .collect()
        .await;
    assert_eq!(repeated.len(), 1);
    advance(40).await;
    store.search(query("one")).await;
    assert_eq!(PARSES.get(), 2);
    advance(60).await;
    store.search(query("needle")).await;
    assert_eq!(PARSES.get(), 4);
}

// "invalidates cached counts when streamed text changes or a run rolls back"
#[tokio::test]
async fn follows_streamed_text_and_rolled_back_runs() {
    let store = Store::setup().await;
    let original = item("streaming", 1, "needle");
    store.put(vec![original.clone()]).await;
    assert_eq!(store.total("needle").await, 1);
    let streamed = with(
        original,
        json!({ "text": "needle needle", "streaming": true }),
    );
    store.put_items(vec![streamed], "streaming").await;
    assert_eq!(store.total("needle").await, 2);
    assert_eq!(store.total("need").await, 2);
    let updated = with(
        run_of(THREAD, RUN, 1, "rolled_back"),
        json!({ "type": "run.updated" }),
    );
    store.commit(vec![updated]).await;
    assert_eq!(store.total("needle").await, 0);
}

// "does not search undispatched inputs, cancelled queue rows, or folded question answers"
#[tokio::test]
async fn does_not_search_undispatched_cancelled_or_folded_inputs() {
    let store = Store::setup().await;
    let mut cancelled = run_of(THREAD, "queued:cancelled", 2, "cancelled");
    cancelled["payload"]["startedAt"] = Value::Null;
    store.commit(vec![cancelled]).await;
    let queued = with(
        user("cancelled", 1, "needle"),
        json!({ "runId": "queued:cancelled", "inputIntent": "queued_turn" }),
    );
    let asked = question("question", 3, "question");
    let items = vec![
        queued,
        user("async-answer:question", 2, "needle"),
        asked.clone(),
    ];
    store.put(items).await;
    let undispatched = json!({
        "id": "undispatched",
        "threadId": THREAD,
        "runId": null,
        "nodeId": null,
        "role": "user",
        "text": "needle",
        "attachments": [],
        "streaming": false,
        "createdBy": "user",
        "creationSource": "web",
        "createdAt": at(2),
        "updatedAt": at(2),
    });
    let message = event("undispatched", "message.updated", THREAD, 2, undispatched);
    store.commit(vec![message]).await;
    let result = store.search(query("needle")).await;
    assert_eq!(result.total_matches, 0);
    assert_eq!(result.matched, None);
    assert_eq!(store.total("need").await, 0);
    let mut unfolded = asked;
    unfolded.as_object_mut().unwrap().remove("questionAnswer");
    store.put_items(vec![unfolded], "unfolded").await;
    assert_eq!(store.total("need").await, 1);
}

// "finds an async answer that started a later run"
#[tokio::test]
async fn finds_an_async_answer_that_started_a_later_run() {
    let store = Store::empty();
    let events = vec![
        thread(THREAD),
        run(THREAD, RUN, 1),
        run(THREAD, "run:queued", 2),
        run(THREAD, "run:answer", 3),
    ];
    store.commit(events).await;
    let items = vec![
        question("question", 1, "late"),
        with(
            user("queued", 2, "queued follow-up"),
            json!({ "runId": "run:queued" }),
        ),
        with(
            user("async-answer:late", 3, "needle"),
            json!({ "runId": "run:answer" }),
        ),
    ];
    store.put(items).await;
    let result = store.search(query("needle")).await;
    assert_eq!(result.total_matches, 1);
    assert_eq!(
        serde_json::to_value(result.matched).unwrap(),
        json!({ "entryId": "async-answer:late", "runId": "run:answer", "occurrence": 0 })
    );
}

// "searches inherited fork history through the fork boundary, using source item identities"
#[tokio::test]
async fn searches_inherited_fork_history_through_the_fork_boundary() {
    let store = Store::setup().await;
    let parent = "thread:parent";
    let events = vec![
        thread(parent),
        run(parent, "run:parent", 1),
        run(parent, "run:later", 2),
    ];
    store.commit(events).await;
    let of_parent = |id: &str, ordinal, body: &str, run_id: &str| {
        let item = item_of(id, ordinal, body, "assistant_message", parent);
        with(item, json!({ "runId": run_id }))
    };
    let items = vec![
        of_parent("inherited", 1, "needle", "run:parent"),
        of_parent("after-fork", 2, "needle", "run:later"),
    ];
    store.put(items).await;
    store
        .commit(vec![forked("child:fork", parent, "run:parent")])
        .await;
    store.put(vec![item("local", 1, "needle")]).await;
    let inherited = store.search(query("needle")).await;
    assert_eq!(inherited.total_matches, 2);
    assert_eq!(entry(&inherited), Some("inherited"));
    let local = store.search(at_index("needle", 1)).await;
    assert_eq!(entry(&local), Some("local"));
    assert_eq!(store.total("need").await, 2);
    let sequence = store.sequence().await;
    let cursor = encode_thread_history_cursor(sequence, THREAD, "local", 2, false);
    let history = store.history(&cursor, None, false).await;
    let mut rows = store.visible_rows().await;
    rows.pop();
    assert_eq!(history["items"], json!(rows));
    assert_eq!(history["items"][0]["sourceThreadId"], parent);
    let last = history["items"].as_array().unwrap().last().unwrap();
    assert_eq!(last["item"]["type"], "fork");
    let gone = of_parent("inherited", 1, "gone", "run:parent");
    store.put_items(vec![gone], "parent-update").await;
    assert_eq!(store.total("needle").await, 1);
}

// "rejects deleted threads and keeps results scoped to their thread"
#[tokio::test]
async fn rejects_deleted_threads_and_keeps_results_scoped_to_their_thread() {
    let store = Store::setup().await;
    let other = "thread:other";
    store
        .commit(vec![thread(other), run(other, "run:other", 1)])
        .await;
    let items = vec![
        item("shared-id", 1, "needle"),
        item_of("other-id", 1, "other text", "assistant_message", other),
    ];
    store.put(items).await;
    assert_eq!(store.total("needle").await, 1);
    let elsewhere = OrchestrationV2SearchThreadInput {
        thread_id: other.to_owned(),
        ..query("needle")
    };
    assert_eq!(store.search(elsewhere).await.total_matches, 0);
    let mut deleted = thread(THREAD);
    deleted["id"] = json!("deleted");
    deleted["type"] = json!("thread.deleted");
    deleted["payload"]["deletedAt"] = json!(at(3));
    store.commit(vec![deleted]).await;
    let error = store.find.search_thread(query("needle")).await.unwrap_err();
    assert!(matches!(error, ControlReadError::ThreadNotFound(_)));
    let cursor = encode_thread_history_cursor(0, THREAD, "shared-id", 0, false);
    assert_eq!(
        store.read_history(&cursor, None, false).await,
        ThreadHistoryPageRead::ThreadNotFound(THREAD.to_owned())
    );
}

// "invalidates a cached fork search when its empty source gains its first message"
#[tokio::test]
async fn follows_the_first_message_of_an_empty_fork_source() {
    let store = Store::setup().await;
    let parent = "thread:empty-parent";
    let parent_run = "run:empty-parent";
    store
        .commit(vec![thread(parent), run(parent, parent_run, 1)])
        .await;
    store
        .commit(vec![forked("child:empty-fork", parent, parent_run)])
        .await;
    store.put(vec![item("local", 1, "needle")]).await;
    assert_eq!(store.total("needle").await, 1);
    let inherited = with(
        item_of("inherited", 1, "needle", "assistant_message", parent),
        json!({ "runId": parent_run }),
    );
    store.put(vec![inherited]).await;
    let updated = store.search(query("needle")).await;
    assert_eq!(updated.total_matches, 2);
    assert_eq!(entry(&updated), Some("inherited"));
}

// Not in the TypeScript tests: `load` fails for an index row without its item.
#[tokio::test]
async fn fails_when_an_indexed_item_is_gone() {
    let store = Store::setup().await;
    let index: ReadIndex = Arc::new(|_, thread_id| {
        Ok(vec![FindIndexRow {
            source_thread_id: thread_id.to_owned(),
            source_item_id: "gone".to_owned(),
            item_type: "assistant_message".to_owned(),
            run_id: None,
        }])
    });
    let find = ThreadFind::new(store.sql.clone(), index);
    let error = find.search_thread(query("needle")).await.unwrap_err();
    assert!(matches!(error, ControlReadError::Read(error) if error.thread_id == THREAD));
}

// Not in the TypeScript tests: the bounded maps drop the entry used longest ago.
#[test]
fn a_full_cache_drops_its_least_recently_used_entry() {
    let mut cache = Lru::new(2);
    cache.insert("a", 1);
    cache.insert("b", 2);
    assert_eq!(cache.get(&"a"), Some(1));
    cache.insert("c", 3);
    assert_eq!(cache.peek(&"b"), None);
    cache.insert("a", 4);
    cache.insert("d", 5);
    assert_eq!(cache.peek(&"c"), None);
    assert_eq!((cache.peek(&"a"), cache.peek(&"d")), (Some(4), Some(5)));
    assert_eq!(cache.order.len(), 2);
}

// "combines history pages through a match's message identity without skipping intervening turns"
#[tokio::test]
async fn combines_history_pages_through_a_matchs_message_identity() {
    let store = Store::setup().await;
    let items: Vec<Value> = (0..45)
        .flat_map(|turn| {
            let command = with(
                item_of(
                    &format!("tool:{turn}"),
                    turn * 3 + 2,
                    "",
                    "command_execution",
                    THREAD,
                ),
                json!({ "input": "pwd", "output": "huge output".repeat(1000), "exitCode": 0 }),
            );
            let answer = item(
                &format!("answer:{turn}"),
                turn * 3 + 1,
                &format!("answer {turn}"),
            );
            [
                user(&format!("user:{turn}"), turn * 3, &format!("turn {turn}")),
                with(answer, json!({ "messageId": format!("message:{turn}") })),
                command,
            ]
        })
        .collect();
    let ids: Vec<String> = (items.iter())
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect();
    store.put(items).await;
    let sequence = store.sequence().await;
    let cursor = encode_thread_history_cursor(sequence, THREAD, "absent", 135, false);
    let ordinary = store.history(&cursor, None, false).await;
    assert_eq!(ordinary["items"][0]["sourceItemId"], "user:25");
    let targeted = store.history(&cursor, Some("message:10"), false).await;
    assert_eq!(targeted["items"][0]["sourceItemId"], "user:10");
    assert_eq!(source_ids(&targeted["items"]), ids[30..]);
    let conversation = store.history(&cursor, Some("message:10"), true).await;
    assert_eq!(conversation["nextCursor"], targeted["nextCursor"]);
    assert_eq!(conversation["hasMoreHistory"], targeted["hasMoreHistory"]);
    let messages: Vec<&str> = (source_ids(&targeted["items"]).into_iter())
        .filter(|id| !id.starts_with("tool:"))
        .collect();
    assert_eq!(source_ids(&conversation["items"]), messages);
    assert_eq!(messages.len(), 70);
    assert_eq!(source_ids(&targeted["items"]).len(), 105);
    assert_eq!(targeted["hasMoreHistory"], true);
    let next = targeted["nextCursor"].as_str().unwrap();
    let earlier = store.history(next, None, false).await;
    assert_eq!(source_ids(&earlier["items"]), ids[..30]);
    assert_eq!(earlier["hasMoreHistory"], false);
    let capped = store.history(&cursor, Some("message:0"), false).await;
    assert_eq!(capped["items"][0]["sourceItemId"], "user:5");
    let absent = store
        .history(&cursor, Some("another-thread-message"), false)
        .await;
    assert_eq!(absent, ordinary);
}

/// Pages back from the newest row. The store hands a page near the byte budget back to Node, so
/// those come from the selector alone; every other page must be the same from both.
async fn page_back(store: &Store) -> Vec<Vec<HistoryRow>> {
    let sequence = store.sequence().await;
    let rows: Vec<HistoryRow> = (store.visible_rows().await.into_iter())
        .map(|row| serde_json::from_value(row).unwrap())
        .collect();
    let end = i64::try_from(rows.len()).unwrap();
    let mut cursor = Some(encode_thread_history_cursor(
        sequence, THREAD, "absent", end, false,
    ));
    let mut pages = Vec::new();
    while let Some(current) = cursor {
        let page = select_history_page_from_cursor(
            &rows, &current, sequence, None, None, None, None, None,
        )
        .unwrap();
        match store.read_history(&current, None, false).await {
            ThreadHistoryPageRead::Page(read) => assert_eq!(
                read,
                json!({
                    "snapshotSequence": sequence,
                    "items": page.items,
                    "nextCursor": page.next_cursor,
                    "hasMoreHistory": page.has_more_history,
                })
            ),
            other => panic!("{other:?}"),
        }
        cursor = page.next_cursor;
        pages.push(page.items);
    }
    pages
}

// "pages long turns without duplicating or skipping messages"
#[tokio::test]
async fn pages_long_turns_without_duplicating_or_skipping_messages() {
    let store = Store::setup().await;
    let items: Vec<Value> = (0..45)
        .flat_map(|turn| {
            let answer = if turn == 40 {
                "large ".repeat(200_000)
            } else {
                format!("answer {turn}")
            };
            [
                user(&format!("user:{turn}"), turn * 3, &format!("turn {turn}")),
                with(
                    user(&format!("steer:{turn}"), turn * 3 + 1, "steer"),
                    json!({ "inputIntent": "steer" }),
                ),
                item(&format!("answer:{turn}"), turn * 3 + 2, &answer),
            ]
        })
        .collect();
    let ids: Vec<String> = (items.iter())
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect();
    store.put(items).await;
    let pages = page_back(&store).await;
    // A turn larger than the byte budget is split, but only a lone oversized item may exceed it.
    for page in &pages {
        assert!(page.len() == 1 || json!(page).to_string().len() <= 1_048_576);
    }
    let collected: Vec<&str> = (pages.iter().rev().flatten())
        .map(|row| row.source_item_id.as_str())
        .collect();
    assert_eq!(collected, ids);
}

// "enforces fallback item and byte limits and always admits an oversized row"
#[tokio::test]
async fn enforces_item_and_byte_limits_and_admits_an_oversized_row() {
    let store = Store::setup().await;
    let large = "large ".repeat(200_000);
    let items = (0..80).map(|ordinal| {
        let body = if ordinal < 78 { "small" } else { &large };
        item(&format!("row:{ordinal}"), ordinal, body)
    });
    store.put(items.collect()).await;
    let sizes: Vec<usize> = page_back(&store).await.iter().map(Vec::len).collect();
    assert_eq!(sizes, [1, 1, 75, 3]);
}
