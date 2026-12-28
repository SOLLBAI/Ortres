use std::sync::Arc;

use futures::FutureExt as _;
use ortres_provider::claude_result_failure::iso_from_epoch_ms;
use pretty_assertions::assert_eq;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use super::harness::{
    Entry, Gate, Setup, assistant_texts, emit, exchange, held, lock, notify, of_type, preamble,
    replay_turn, turn_completed, turn_items,
};

const THREAD: &str = "item-thread";
const TURN: &str = "item-turn";
const PROMPT: &str = "Work.";

fn item_event(phase: &str, item: Value) -> Entry {
    notify(&format!("item/{phase}"), item_params(item))
}

fn item_params(item: Value) -> Value {
    json!({ "threadId": THREAD, "turnId": TURN, "item": item })
}

fn script(entries: impl IntoIterator<Item = Entry>) -> Vec<Entry> {
    let mut script = preamble(THREAD, TURN, PROMPT);
    script.extend(entries);
    script
}

fn native_id(item: &Value) -> &str {
    item["nativeItemRef"]["nativeId"].as_str().unwrap()
}

fn position(events: &[Value], found: impl Fn(&Value) -> bool) -> usize {
    events.iter().position(found).unwrap()
}

fn statuses_of(events: &[Value], item_type: &str, id: &str) -> Vec<Value> {
    turn_items(events, item_type)
        .iter()
        .filter(|item| native_id(item) == id)
        .map(|item| item["status"].clone())
        .collect()
}

fn final_answer(text: &str) -> Entry {
    item_event(
        "completed",
        json!({ "type": "agentMessage", "id": "answer", "text": text, "phase": "final_answer" }),
    )
}

// CodexAdapterV2.test.ts:2564
#[tokio::test]
async fn keeps_native_image_views_available_to_the_clients() {
    let path = "file:///workspace/reference.png";
    let image = json!({ "type": "imageView", "id": "image-view", "path": path });
    let entries = script([
        item_event("started", image.clone()),
        item_event("completed", image),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    let harness = Setup::new("image-view", entries).start().await;
    harness.run_turn("image-view-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    let images = turn_items(&harness.events(), "dynamic_tool");
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["viewedImagePath"], path);
    assert_eq!(images[0]["status"], "completed");
}

// CodexAdapterV2.test.ts:3644
#[tokio::test]
async fn keeps_an_asynchronous_question_actionable_after_the_turn_completes() {
    let usage = json!({
        "totalTokens": 15,
        "inputTokens": 10,
        "cachedInputTokens": 2,
        "outputTokens": 5,
        "reasoningOutputTokens": 1,
    });
    let entries = script([
        item_event(
            "completed",
            json!({
                "type": "agentMessage",
                "id": "async-question-item",
                "text": "Which branch?",
                "delivery": "async",
                "questions": [{ "title": "Which branch?", "options": ["main", "dev"] }],
            }),
        ),
        notify(
            "thread/tokenUsage/updated",
            json!({
                "threadId": THREAD,
                "turnId": TURN,
                "tokenUsage": { "total": usage, "last": usage, "modelContextWindow": 200_000 },
            }),
        ),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    let harness = Setup::new("async-question", entries).start().await;
    harness.run_turn("async-question-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    let events = harness.events();
    let requests = of_type(&events, "runtime_request.updated");
    assert_eq!(requests.len(), 1);
    let request = &requests[0]["runtimeRequest"];
    assert_eq!(request["status"], "pending");
    assert_eq!(request["responseCapability"], json!({ "type": "message" }));
    let question = &turn_items(&events, "user_input_request")[0];
    let options = question["questions"][0]["options"].as_array().unwrap();
    let labels: Vec<_> = options.iter().map(|option| &option["label"]).collect();
    assert_eq!(labels, ["main", "dev"]);
    assert_eq!(question["responseMode"], "message");
    let nodes = of_type(&events, "node.updated");
    let node = nodes
        .iter()
        .find(|event| event["node"]["id"] == request["nodeId"])
        .unwrap();
    assert_eq!(node["node"]["countsForRun"], false);
    let turns = of_type(&events, "provider_turn.updated");
    let turn_with = |found: &dyn Fn(&Value) -> bool| {
        let mut turns = turns.iter().map(|event| &event["providerTurn"]);
        turns.find(|turn| found(turn)).unwrap().clone()
    };
    let reported = turn_with(&|turn| !turn["tokenUsage"].is_null());
    assert_eq!(reported["runAttemptId"], "async-question-attempt");
    assert_eq!(reported["providerThreadId"], harness.provider_thread["id"]);
    assert_eq!(reported["tokenUsage"]["usedTokens"], 15);
    assert_eq!(reported["tokenUsage"]["maxTokens"], 200_000);
    assert_eq!(
        turn_with(&|turn| turn["status"] == "completed")["turnTokenUsage"],
        json!({
            "usageStatus": "complete",
            "usageScope": "main_agent",
            "hasSubagents": false,
            "inputTokens": 10,
            "cachedInputTokens": 2,
            "outputTokens": 5,
            "reasoningTokens": 1,
        })
    );
    assert!(assistant_texts(&events).is_empty());
}

// CodexAdapterV2.test.ts:3785
#[tokio::test]
async fn keeps_an_asynchronous_alert_distinguishable_from_the_final_answer() {
    let message = |id: &str, text: &str, delivery: Value| {
        item_event(
            "completed",
            json!({
                "type": "agentMessage",
                "id": id,
                "text": text,
                "phase": "final_answer",
                "delivery": delivery,
                "questions": null,
            }),
        )
    };
    let entries = script([
        message(
            "call_alert_1",
            "I found an important detail.",
            json!("async"),
        ),
        message(
            "msg_final",
            "Here is the ordinary final answer.",
            Value::Null,
        ),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    let harness = Setup::new("async-alert", entries).start().await;
    harness.run_turn("async-alert-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    let items = turn_items(&harness.events(), "assistant_message");
    let delivery = |id: &str| {
        let item = items.iter().rfind(|item| native_id(item) == id).unwrap();
        item.get("delivery").cloned()
    };
    assert_eq!(delivery("call_alert_1"), Some(json!("async")));
    assert_eq!(delivery("msg_final"), None);
}

// CodexAdapterV2.test.ts:4912. `stop_tests` has the Stop rows.
#[tokio::test]
async fn settles_unfinished_items_without_changing_completed_ones() {
    let ms = |ms: i64| json!(iso_from_epoch_ms(ms));
    for (item_type, outcome) in [
        ("contextCompaction", "failed"),
        ("contextCompaction", "interrupted"),
        ("webSearch", "completed"),
        ("webSearch", "failed"),
        ("webSearch", "interrupted"),
    ] {
        let search = item_type == "webSearch";
        let event = |phase: &str, id: &str, at: &str, ms: i64| {
            let mut item = json!({ "type": item_type, "id": id });
            if search {
                item["query"] = json!("Ortres");
                item["action"] = Value::Null;
            }
            let mut params = item_params(item);
            params[at] = json!(ms);
            notify(&format!("item/{phase}"), params)
        };
        let error = json!({
            "message": "Remote item stream disconnected",
            "codexErrorInfo": "other",
            "additionalDetails": null,
        });
        let mut turn = replay_turn(TURN, outcome);
        if outcome == "failed" {
            turn["error"] = error.clone();
        }
        let entries = script([
            event(
                "started",
                "completed-item",
                "startedAtMs",
                1_782_622_441_000,
            ),
            event(
                "completed",
                "completed-item",
                "completedAtMs",
                1_782_622_442_000,
            ),
            event(
                "started",
                "unfinished-item",
                "startedAtMs",
                1_782_622_443_000,
            ),
            notify(
                "turn/completed",
                json!({ "threadId": THREAD, "turn": turn }),
            ),
        ]);
        let harness = Setup::new("unfinished-item", entries).start().await;
        harness.run_turn("unfinished-attempt", PROMPT).await;
        harness.await_terminals(1).await;
        let events = harness.events();
        let items = turn_items(&events, if search { "web_search" } else { "compaction" });
        let of = |id: &str| -> Vec<&Value> {
            items.iter().filter(|item| native_id(item) == id).collect()
        };
        let status = if outcome == "completed" {
            "cancelled"
        } else {
            outcome
        };
        let [running, settled] = of("unfinished-item")[..] else {
            panic!("{item_type} {outcome}: {items:#?}");
        };
        assert_eq!(running["status"], "running");
        assert_eq!(settled["status"], status);
        assert_eq!(settled["id"], running["id"]);
        assert_eq!(settled["startedAt"], ms(1_782_622_443_000));
        assert_eq!(settled["completedAt"], ms(1_782_622_450_000));
        if search {
            assert_eq!(settled["patterns"], json!(["Ortres"]));
            let nodes = of_type(&events, "node.updated");
            let nodes: Vec<_> = nodes
                .iter()
                .map(|event| &event["node"])
                .filter(|node| node["nativeItemRef"]["nativeId"] == "unfinished-item")
                .map(|node| node["status"].clone())
                .collect();
            assert_eq!(nodes, ["running", status]);
        }
        let [started, completed] = of("completed-item")[..] else {
            panic!("{item_type} {outcome}: {items:#?}");
        };
        assert_eq!(started["status"], "running");
        assert_eq!(completed["status"], "completed");
        assert_eq!(completed["startedAt"], ms(1_782_622_441_000));
        if search {
            assert_eq!(completed["completedAt"], completed["updatedAt"]);
        } else {
            assert_eq!(completed["completedAt"], ms(1_782_622_442_000));
        }
        let terminal = &harness.terminals()[0];
        assert_eq!(terminal["status"], outcome);
        if outcome == "failed" {
            assert_eq!(terminal["failure"]["message"], error["message"]);
        }
    }
}

// CodexAdapterV2.test.ts:6903
#[tokio::test]
async fn projects_generated_images() {
    let result = "aW1hZ2UtYnl0ZXMtbXVzdC1uZXZlci1yZWFjaC1jbGllbnRz";
    for (reply, images, expected) in [
        (
            Some("Done."),
            json!([
                { "savedPath": "/tmp/a.png" },
                { "savedPath": "/tmp/a.png" },
                { "savedPath": "/tmp/failed.png", "status": "failed" },
                {
                    "savedPath": "/tmp/limited.png",
                    "failure": { "type": "usageLimitExceeded", "limitId": "image-generation" },
                },
                { "savedPath": null },
            ]),
            "Done.\n\n![](</tmp/a.png>)",
        ),
        (
            None,
            json!([{ "savedPath": "/tmp/a.png" }]),
            "![](</tmp/a.png>)",
        ),
    ] {
        let images = images.as_array().unwrap();
        let mut entries = script(reply.map(final_answer));
        for (index, image) in images.iter().enumerate() {
            let mut item = json!({
                "type": "imageGeneration",
                "id": format!("image-{index}"),
                "status": "completed",
                "result": result,
                "revisedPrompt": "A tree shaped like T3",
                "transparentBackground": true,
            });
            for (key, value) in image.as_object().unwrap() {
                item[key] = value.clone();
            }
            entries.push(item_event("completed", item));
        }
        entries.push(turn_completed(THREAD, TURN, "completed"));
        let harness = Setup::new("generated-images", entries).start().await;
        harness.run_turn("generated-images-attempt", PROMPT).await;
        harness.await_terminals(1).await;
        let events = harness.events();
        let items = turn_items(&events, "dynamic_tool");
        assert_eq!(items.len(), images.len());
        for (item, image) in items.iter().zip(images) {
            assert_eq!(item["toolName"], "image_gen.imagegen");
            assert_eq!(item["title"], "Generate image");
            let failed = image["status"] == "failed" || !image["failure"].is_null();
            assert_eq!(item["status"], if failed { "failed" } else { "completed" });
            assert_eq!(
                item["input"],
                json!({ "prompt": "A tree shaped like T3", "transparent_background": true })
            );
            let mut output = Map::new();
            output.insert("status".to_owned(), json!("completed"));
            output.extend(image.as_object().unwrap().clone());
            output.retain(|_, value| !value.is_null());
            assert_eq!(item["output"], Value::Object(output));
        }
        let messages = of_type(&events, "message.updated");
        let last = &messages.last().unwrap()["message"];
        assert_eq!(last["text"], expected);
        assert_eq!(last["streaming"], false);
        for message in &messages {
            assert_eq!(message["message"]["id"], last["id"]);
        }
        // Image bytes stay with Codex; clients load the saved file.
        assert!(!json!(events).to_string().contains(result));
    }
}

// CodexAdapterV2.test.ts:7018. `stop_tests` has the stop row.
#[tokio::test]
async fn retains_generating_images_after_settlement_until_they_complete() {
    let image = |id: &str, phase: &str| {
        let mut item = json!({
            "type": "imageGeneration",
            "id": id,
            "revisedPrompt": "A friendly green tree",
            "transparentBackground": true,
            "status": "inProgress",
            "result": "",
        });
        if phase == "completed" {
            item["status"] = json!("completed");
            item["savedPath"] = json!(format!("/tmp/{id}.png"));
        }
        emit(
            &format!("{id}-{phase}"),
            json!({ "method": format!("item/{phase}"), "params": item_params(item) }),
        )
    };
    let entries = script([
        image("first", "started"),
        image("second", "started"),
        final_answer("Done."),
        turn_completed(THREAD, TURN, "completed"),
        image("first", "completed"),
        image("second", "completed"),
    ]);
    // How many of the images may complete.
    let (allowed, permits) = watch::channel(0);
    let gate: Gate = Arc::new(move |label| {
        let mut permits = permits.clone();
        async move {
            let needed = match label.as_str() {
                "first-completed" => 1,
                "second-completed" => 2,
                _ => 0,
            };
            let _ = permits.wait_for(|permits| *permits >= needed).await;
        }
        .boxed()
    });
    let harness = Setup::new("retained-image", entries)
        .gate(gate)
        .start()
        .await;
    harness.run_turn("retained-image-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    let pending = || {
        [
            harness
                .session
                .has_pending_background_work_for_thread(&harness.provider_thread),
            harness.session.has_pending_background_work(),
        ]
    };
    assert_eq!(pending(), [true, true]);
    assert_eq!(assistant_texts(&harness.events()), ["Done."]);
    let first = "Done.\n\n![](</tmp/first.png>)";
    let both = format!("{first}\n\n![](</tmp/second.png>)");
    let shows = |event: &Value, text: &str| {
        event["type"] == "message.updated" && event["message"]["text"] == text
    };
    let work = |event: &Value, pending| {
        event["type"] == "background_work.updated" && event["pending"] == pending
    };

    allowed.send_replace(1);
    harness
        .until(|seen| lock(&seen.events).iter().any(|event| shows(event, first)))
        .await;
    // The second image is still generating, so the first must not release the turn.
    assert_eq!(pending(), [true, true]);
    assert!(!harness.events().iter().any(|event| work(event, false)));
    allowed.send_replace(2);
    harness
        .until(|seen| lock(&seen.events).iter().any(|event| work(event, false)))
        .await;
    assert_eq!(pending(), [false, false]);
    let events = harness.events();
    assert_eq!(harness.terminals().len(), 1);
    let items = turn_items(&events, "dynamic_tool");
    for id in ["first", "second"] {
        let updates: Vec<_> = items.iter().filter(|item| native_id(item) == id).collect();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0]["status"], "running");
        assert_eq!(updates[1]["status"], "completed");
        assert_eq!(updates[1]["ordinal"], updates[0]["ordinal"]);
        for update in updates {
            assert_eq!(
                update["input"],
                json!({ "prompt": "A friendly green tree", "transparent_background": true })
            );
        }
    }
    // Run ingestion follows these updates, so they must bracket the terminal and the images.
    let started = position(&events, |event| work(event, true));
    let terminal = position(&events, |event| event["type"] == "turn.terminal");
    let projected = position(&events, |event| shows(event, &both));
    let finished = position(&events, |event| work(event, false));
    assert!(started < terminal && terminal < projected && projected < finished);
    let messages = of_type(&events, "message.updated");
    let last = &messages.last().unwrap()["message"];
    assert_eq!(last["id"], messages[0]["message"]["id"]);
    assert_eq!(last["streaming"], false);
}

// CodexAdapterV2.test.ts:10010
#[tokio::test]
async fn settles_running_commands_before_the_end_of_a_failed_turn() {
    let mut turn = replay_turn(TURN, "failed");
    turn["error"] = json!({ "message": "provider failed mid-command" });
    let entries = script([
        item_event(
            "started",
            json!({
                "type": "commandExecution",
                "id": "abandoned",
                "command": "sleep 30",
                "status": "inProgress",
                "aggregatedOutput": null,
                "exitCode": null,
            }),
        ),
        notify(
            "turn/completed",
            json!({ "threadId": THREAD, "turn": turn }),
        ),
    ]);
    let harness = Setup::new("failed-mid-command", entries).start().await;
    harness.run_turn("failed-mid-command-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["failed"]);
    let events = harness.events();
    let command = position(&events, |event| {
        event["turnItem"]["type"] == "command_execution" && event["turnItem"]["status"] == "failed"
    });
    let terminal = position(&events, |event| event["type"] == "turn.terminal");
    assert!(command < terminal);
    assert!(!harness.session.has_pending_background_work());
}

// CodexAdapterV2.test.ts:10558
#[tokio::test]
async fn settles_leftover_tools_but_not_persistent_ones_when_a_turn_completes() {
    let wait = |id: &str, status: &str| {
        json!({
            "type": "mcpToolCall",
            "id": id,
            "server": "t3-code",
            "tool": "t3_thread_wait",
            "status": status,
            "arguments": { "threadId": format!("thread:{id}"), "timeoutMs": 30_000 },
        })
    };
    let monitor = |status: &str| {
        json!({
            "type": "dynamicToolCall",
            "id": "monitor",
            "namespace": "grok",
            "tool": "monitor",
            "status": status,
            "arguments": { "persistent": true, "command": "tail -f" },
        })
    };
    let entries = script([
        item_event("started", wait("completed-wait", "inProgress")),
        item_event("completed", wait("completed-wait", "completed")),
        item_event("started", wait("orphan-wait", "inProgress")),
        item_event("started", monitor("inProgress")),
        turn_completed(THREAD, TURN, "completed"),
        emit(
            "monitor stops",
            json!({ "method": "item/completed", "params": item_params(monitor("completed")) }),
        ),
    ]);
    let (stop, gate) = held("monitor stops");
    let harness = Setup::new("orphaned-tool", entries)
        .gate(gate)
        .start()
        .await;
    harness.run_turn("orphaned-tool-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    assert_eq!(harness.terminal_statuses(), ["completed"]);
    let events = harness.events();
    // Everything here came before the end of the turn, which is the last event.
    assert_eq!(events.last().unwrap()["type"], "turn.terminal");
    let statuses = |events: &[Value], id: &str| statuses_of(events, "dynamic_tool", id);
    assert_eq!(statuses(&events, "orphan-wait"), ["running", "cancelled"]);
    assert_eq!(
        statuses(&events, "completed-wait"),
        ["running", "completed"]
    );
    assert_eq!(statuses(&events, "monitor"), ["running"]);
    assert!(harness.session.has_pending_background_work());
    stop.send_replace(true);
    harness
        .until(|seen| statuses(&lock(&seen.events), "monitor").len() == 2)
        .await;
    assert_eq!(
        statuses(&harness.events(), "monitor"),
        ["running", "completed"]
    );
    assert_eq!(harness.terminals().len(), 1);
    assert!(!harness.session.has_pending_background_work());
}

/// No Node case of its own: a command that outlives its turn still shows its output, and ends with
/// its native thread.
#[tokio::test]
async fn follows_a_background_command_until_its_thread_closes() {
    let [asked, live] = exchange(
        4,
        "thread/backgroundTerminals/list",
        json!({ "threadId": THREAD }),
        json!({ "result": { "data": [{ "processId": "1" }], "nextCursor": null } }),
    );
    let command = |status: &str| {
        json!({
            "type": "commandExecution", "id": "server", "command": "serve", "status": status,
        })
    };
    let entries = script([
        item_event("started", command("inProgress")),
        turn_completed(THREAD, TURN, "completed"),
        asked,
        live,
        notify(
            "item/commandExecution/outputDelta",
            json!({ "threadId": THREAD, "turnId": TURN, "itemId": "server", "delta": "ready\n" }),
        ),
        notify("thread/closed", json!({ "threadId": THREAD })),
    ]);
    let (close, gate) = held("thread/closed");
    let harness = Setup::new("background-command", entries)
        .gate(gate)
        .start()
        .await;
    harness.run_turn("background-command-attempt", PROMPT).await;
    let chunks = |events: &[Value]| of_type(events, "command_output.delta");
    harness
        .until(|seen| !chunks(&lock(&seen.events)).is_empty())
        .await;
    let events = harness.events();
    let item = &turn_items(&events, "command_execution")[0];
    assert_eq!(chunks(&events)[0]["chunk"], "ready\n");
    assert_eq!(chunks(&events)[0]["itemId"], item["id"]);
    assert!(harness.session.has_pending_background_work());
    close.send_replace(true);
    let statuses = |events: &[Value]| statuses_of(events, "command_execution", "server");
    harness
        .until(|seen| statuses(&lock(&seen.events)).len() == 2)
        .await;
    assert_eq!(statuses(&harness.events()), ["running", "interrupted"]);
    assert!(!harness.session.has_pending_background_work());
}

/// No Node case: `buildProposedPlanArtifacts` and `buildTodoListArtifacts`.
#[tokio::test]
async fn shows_proposed_plans_and_todo_lists() {
    let todo = |status: &str| {
        notify(
            "turn/plan/updated",
            json!({
                "threadId": THREAD,
                "turnId": TURN,
                "explanation": " Two steps ",
                "plan": [
                    { "step": "Read", "status": "completed" },
                    { "step": "  ", "status": status },
                ],
            }),
        )
    };
    let entries = script([
        notify(
            "item/plan/delta",
            json!({ "threadId": THREAD, "turnId": TURN, "itemId": "plan", "delta": "# Dra" }),
        ),
        item_event(
            "completed",
            json!({ "type": "plan", "id": "plan", "text": "# Draft" }),
        ),
        todo("inProgress"),
        todo("completed"),
        turn_completed(THREAD, TURN, "completed"),
    ]);
    let harness = Setup::new("plans", entries).start().await;
    harness.run_turn("plans-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    let events = harness.events();
    let proposed = turn_items(&events, "proposed_plan");
    let last = proposed.last().unwrap();
    assert_eq!(last["markdown"], "# Draft");
    assert_eq!(last["streaming"], false);
    assert_eq!(last["status"], "completed");
    let plans: Vec<Value> = of_type(&events, "plan.updated")
        .iter()
        .map(|event| event["plan"].clone())
        .collect();
    let plan = plans.iter().find(|plan| plan["id"] == last["planId"]);
    assert_eq!(plan.unwrap()["status"], "active");
    let lists = turn_items(&events, "todo_list");
    assert_eq!(lists.len(), 2);
    assert_eq!(lists[0]["planId"], lists[1]["planId"]);
    assert_eq!(lists[1]["explanation"], "Two steps");
    assert_eq!(lists[1]["steps"][1]["text"], "Step 2");
    assert_eq!(lists[0]["steps"][1]["id"], "step-2");
}
