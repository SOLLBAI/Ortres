#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::delegation::tasks::{child_of, request, task_id, working};
use crate::orchestrator::helpers::{list, spread};
use crate::orchestrator::world::{World, claude, create, message, queue};

/// `a` whose finished task `x` left its result.
async fn finished() -> (World, Value) {
    finished_as(json!({})).await
}

async fn finished_as(fields: Value) -> (World, Value) {
    let (world, run) = working().await;
    let asked = request(
        &run,
        "x",
        json!({"modelSelection": claude(), "title": "Task x"}),
    );
    world.dispatch(&asked).await.unwrap();
    world.task_finished("x", fields).await;
    (world, run)
}

fn from_agent(sender: Option<&str>) -> Value {
    let fields = json!({"createdBy": "agent", "creationSource": "mcp"});
    match sender {
        None => fields,
        Some(sender) => spread(&fields, json!({"senderThreadId": sender})),
    }
}

/// What the provider reports by itself.
fn wake(kind: &str, outcome: &str) -> Value {
    json!({
        "createdBy": "agent",
        "creationSource": "provider",
        "notification": {
            "source": {"kind": kind},
            "outcome": outcome,
            "summary": "Background activity updated",
        },
    })
}

async fn task_ids(world: &World) -> Vec<Value> {
    let projection = world.projection("a").await;
    let tasks = list(&projection, "subagents").iter();
    tasks.map(|task| task["id"].clone()).collect()
}

/// The task that the run of `message:<id>` works on.
async fn task_of(world: &World, id: &str) -> Option<Value> {
    let run = world.run_of(&child_of("x"), id).await;
    run.get("delegatedTaskId").cloned()
}

async fn end_run_of(world: &World, id: &str) {
    let run = world.run_of(&child_of("x"), id).await;
    let end = json!({"status": "completed", "completedAt": world.iso()});
    world.set_run(&run, end).await;
}

/// The binding of "delivers a %s follow-up independently of the original task".
#[tokio::test]
async fn a_message_to_a_finished_task_gives_the_parent_a_new_task() {
    // `t3 thread send` and unscoped MCP sessions carry no sender thread.
    let senders = [json!({}), from_agent(None), from_agent(Some("a"))];
    for sender in senders {
        let (world, _) = finished_as(json!({
            "cancelledRunId": "run:cancelled",
            "progress": "Half way",
        }))
        .await;
        world.running("a", 1).await;
        let original = world.task(&task_id("task:x")).await;
        let asked = message(&child_of("x"), "again", sender.clone());
        world.dispatch(&asked).await.unwrap();

        let id = task_id("send:again");
        assert_eq!(task_of(&world, "again").await, Some(id.clone()), "{sender}");
        let child_run = world.run_of(&child_of("x"), "again").await;
        let task = world.task(&id).await;
        let run = world.run("a", 1).await;
        assert_eq!(task["runId"], run["id"]);
        assert_eq!(task["parentNodeId"], run["rootNodeId"]);
        assert_eq!(task["childThreadId"], child_of("x"));
        assert_eq!(task["createdBy"], asked["createdBy"]);
        assert_eq!(task["prompt"], "Text of again");
        assert_eq!(task["title"], "Task x");
        assert_eq!(task["driver"], "claudeAgent");
        assert_eq!(task["modelSelection"], claude());
        assert_eq!(task["providerThreadId"], child_run["providerThreadId"]);
        assert_eq!(task["completionWake"], "always");
        let delivery = json!({"state": "pending", "observedByRunId": null});
        assert_eq!(task["completionDelivery"], delivery);
        assert_eq!(task["status"], "running");
        assert_eq!(task["result"], Value::Null);
        assert_eq!(task["startedAt"], world.iso());
        // The follow-up is its own task, even after the original one was cancelled.
        assert_eq!(task.get("cancelledRunId"), None);
        assert_eq!(task.get("progress"), None);
        assert_eq!(world.task(&task_id("task:x")).await, original);
        let node = world.row("a", "nodes", &id).await;
        assert_eq!(node["rootNodeId"], run["rootNodeId"]);
        let item = json!("turn-item:delegated-task:send%3Aagain");
        let item = world.row("a", "turnItems", &item).await;
        assert_eq!(item["providerTurnId"], "turn:a:1");
        assert_eq!(item["title"], "Task x");
        assert_eq!(item["status"], "running");

        // The send that is repeated finds its receipt.
        world.dispatch(&asked).await.unwrap();
        assert_eq!(task_ids(&world).await.len(), 2);
    }
}

#[tokio::test]
async fn a_message_from_another_thread_is_not_the_parents_task() {
    let (world, _) = finished().await;
    world.dispatch(&create("b", json!({}))).await.unwrap();
    let asked = message(&child_of("x"), "again", from_agent(Some("b")));
    world.dispatch(&asked).await.unwrap();
    assert_eq!(task_of(&world, "again").await, None);
    assert_eq!(task_ids(&world).await, [task_id("task:x")]);
}

/// The work that a task still does belongs to that task.
#[tokio::test]
async fn a_message_to_an_open_task_belongs_to_it() {
    let (world, run) = working().await;
    let asked = request(&run, "x", json!({}));
    world.dispatch(&asked).await.unwrap();
    let more = queue(&child_of("x"), "more", json!({}));
    world.dispatch(&more).await.unwrap();
    assert_eq!(task_of(&world, "more").await, None);
    assert_eq!(task_ids(&world).await, [task_id("task:x")]);
}

#[tokio::test]
async fn a_follow_up_to_an_idle_parent_belongs_to_the_run_that_worked_last() {
    let (world, run) = finished().await;
    world.ended("a", 1, "completed").await;
    let asked = message(&child_of("x"), "again", json!({}));
    world.dispatch(&asked).await.unwrap();
    let task = world.task(&task_id("send:again")).await;
    assert_eq!(task["runId"], run["id"]);
    let shell = world.shell("a").await.unwrap();
    let mut works = list(&shell, "pendingBackgroundTasks").iter();
    let work = works.find(|work| work["kind"] == "subagent").unwrap();
    assert_eq!(work["childThreadId"], child_of("x"));
}

#[tokio::test]
async fn a_follow_up_belongs_to_the_run_that_works_now() {
    let (world, _) = finished().await;
    world.ended("a", 1, "completed").await;
    world.dispatch(&message("a", "2", json!({}))).await.unwrap();
    let later = world.running("a", 2).await;
    let waiting = queue("a", "3", json!({}));
    world.dispatch(&waiting).await.unwrap();
    let asked = message(&child_of("x"), "again", json!({}));
    world.dispatch(&asked).await.unwrap();
    let task = world.task(&task_id("send:again")).await;
    assert_eq!(task["runId"], later["id"]);
}

#[tokio::test]
async fn tracks_a_users_follow_up_but_not_the_compaction_sent_ahead_of_it() {
    let (world, _) = finished().await;
    let compact = queue(&child_of("x"), "compact", json!({"text": "/compact"}));
    world.dispatch(&compact).await.unwrap();
    let ask = queue(&child_of("x"), "ask", json!({}));
    world.dispatch(&ask).await.unwrap();
    assert_eq!(task_of(&world, "compact").await, None);
    assert_eq!(task_of(&world, "ask").await, Some(task_id("send:ask")));
    assert_eq!(task_ids(&world).await.len(), 2);
}

/// The queue half of "delivers a overlapping follow-up …" and of "pauses queued follow-up cards and
/// resumes them".
#[tokio::test]
async fn a_follow_up_behind_another_waits_as_its_run_does() {
    let (world, _) = finished().await;
    let active = queue(&child_of("x"), "active", json!({}));
    world.dispatch(&active).await.unwrap();
    let queued = queue(&child_of("x"), "queued", json!({}));
    world.dispatch(&queued).await.unwrap();
    let status = async |id: &str| world.task(&task_id(id)).await["status"].clone();
    assert_eq!(status("send:active").await, "running");
    assert_eq!(status("send:queued").await, "pending");

    let held = world.run_of(&child_of("x"), "queued").await;
    world.set_run(&held, json!({"queueHeld": true})).await;
    let behind = queue(&child_of("x"), "behind", from_agent(None));
    world.dispatch(&behind).await.unwrap();
    let run = world.run_of(&child_of("x"), "behind").await;
    assert_eq!(run["queueHeld"], true);
    assert_eq!(status("send:behind").await, "idle");
    let node = world.row("a", "nodes", &task_id("send:behind")).await;
    assert_eq!(node["status"], "idle");
}

/// The binding of "delivers the run a background command's wake starts after the original result"
/// and of the monitor update at the end of "delivers a completed follow-up …".
#[tokio::test]
async fn work_that_goes_on_after_the_result_is_a_new_task_until_it_ends() {
    let (world, _) = finished().await;
    let child = child_of("x");
    let update = queue(&child, "update", wake("monitor", "updated"));
    world.dispatch(&update).await.unwrap();
    assert_eq!(task_of(&world, "update").await, None);
    end_run_of(&world, "update").await;

    let first = queue(&child, "first", wake("command", "completed"));
    world.dispatch(&first).await.unwrap();
    let id = task_id("send:first");
    assert_eq!(task_of(&world, "first").await, Some(id.clone()));
    end_run_of(&world, "first").await;
    // What the task's own work reports later continues it while it has no result.
    if world.task(&id).await["result"].is_null() {
        let second = queue(&child, "second", wake("monitor", "completed"));
        let bound = world.dispatch(&second).await.unwrap();
        assert_eq!(task_of(&world, "second").await, Some(id.clone()));
        let changed = World::event_types(&bound);
        assert!(!changed.contains(&"subagent.updated"), "{changed:?}");
        end_run_of(&world, "second").await;
    }

    let task = world.task(&id).await;
    let cancelled = json!({"cancelledRunId": world.run_of(&child, "first").await["id"]});
    world
        .write(vec![json!({
            "type": "subagent.updated",
            "threadId": "a",
            "nodeId": id,
            "payload": spread(&task, cancelled),
        })])
        .await;
    let third = queue(&child, "third", wake("command", "completed"));
    world.dispatch(&third).await.unwrap();
    assert_eq!(task_of(&world, "third").await, Some(task_id("send:third")));
}

/// A user's follow-up is always its own task, even while another one is open.
#[tokio::test]
async fn only_a_wake_continues_an_open_follow_up() {
    let (world, _) = finished().await;
    let child = child_of("x");
    world
        .dispatch(&queue(&child, "one", json!({})))
        .await
        .unwrap();
    world
        .dispatch(&queue(&child, "two", json!({})))
        .await
        .unwrap();
    assert_eq!(task_of(&world, "one").await, Some(task_id("send:one")));
    assert_eq!(task_of(&world, "two").await, Some(task_id("send:two")));
}
