use pretty_assertions::assert_eq;

use super::*;
use crate::event_sink::write_effect::WriteWithEffectsInput;
use crate::orchestrator::helpers::{list, spread};
use crate::orchestrator::world::{World, codex, create, message, on};
use crate::provider_session_manager::test_fixture::clock::Latch;

const PARENT: &str = "a";

fn reactor(world: &World) -> DelegatedTaskQuestionReactor {
    DelegatedTaskQuestionReactor::new(DelegatedTaskQuestionServices {
        orchestrator: world.orchestrator.clone(),
        projections: Arc::new(world.sql.clone()),
        activation: None,
    })
}

/// A parent whose first run delegated one task: that run, the task and the task's run.
async fn delegate(world: &World, parent: &str, task: &str) -> (Value, Value, Value) {
    let create = create(parent, json!({}));
    world.dispatch(&create).await.unwrap();
    let message = message(parent, &format!("{parent}-1"), json!({}));
    world.dispatch(&message).await.unwrap();
    let parent_run = world.run(parent, 1).await;
    let command = json!({
        "type": "delegated_task.request",
        "commandId": format!("delegate:{parent}"),
        "parentThreadId": parent,
        "parentRunId": parent_run["id"],
        "parentNodeId": parent_run["rootNodeId"],
        "task": task,
        "completionWake": "settled_only",
        "modelSelection": codex(),
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "createdBy": "agent",
        "creationSource": "mcp",
    });
    world.dispatch(&command).await.unwrap();
    let task = world.projection(parent).await["subagents"][0].take();
    let child_run = world.run(text(&task, "childThreadId").unwrap(), 1).await;
    (parent_run, task, child_run)
}

/// A pending question of the run's agent.
fn question(world: &World, run: &Value, id: &str, capability: &str) -> Value {
    let capability = match capability {
        "live" => json!({ "type": "live", "providerSessionId": "session:question" }),
        _ => json!({ "type": "message" }),
    };
    json!({
        "type": "runtime-request.updated",
        "threadId": run["threadId"],
        "runId": run["id"],
        "payload": {
            "id": format!("request:{id}"),
            "nodeId": run["rootNodeId"],
            "providerTurnId": null,
            "nativeRequestRef": null,
            "kind": "user_input",
            "status": "pending",
            "responseCapability": capability,
            "createdAt": world.iso(),
            "resolvedAt": null,
        },
    })
}

fn with_payload(event: &Value, changes: Value) -> Value {
    let payload = spread(&event["payload"], changes);
    spread(event, json!({ "payload": payload }))
}

fn resolved(world: &World, question: &Value) -> Value {
    let changes = json!({ "status": "resolved", "resolvedAt": world.iso() });
    with_payload(question, changes)
}

fn run_updated(run: &Value, changes: Value) -> Value {
    json!({
        "type": "run.updated",
        "threadId": run["threadId"],
        "runId": run["id"],
        "payload": spread(run, changes),
    })
}

fn completed(world: &World, run: &Value) -> Value {
    run_updated(
        run,
        json!({ "status": "completed", "completedAt": world.iso() }),
    )
}

fn task_updated(task: &Value, changes: Value) -> Value {
    json!({
        "type": "subagent.updated",
        "threadId": task["threadId"],
        "payload": spread(task, changes),
    })
}

/// The orchestrator does not react to what the recovery stores.
async fn write_as_recovery(world: &World, id: &str, events: Vec<Value>) {
    let events = events.into_iter().enumerate().map(|(index, event)| {
        let id = format!("event:{id}:{index}");
        spread(&event, json!({ "id": id, "occurredAt": world.iso() }))
    });
    let input = WriteWithEffectsInput {
        command_id: Some(format!("command:runtime-reconcile:{id}")),
        events: events.collect(),
        ..WriteWithEffectsInput::default()
    };
    world.sink.write_with_effects(input).await.unwrap();
    world.settled().await;
}

async fn handle(world: &World, reactor: &DelegatedTaskQuestionReactor, event: &Value) {
    reactor.handle(event).await;
    world.settled().await;
}

async fn messages(world: &World, thread_id: &str) -> Vec<Value> {
    list(&world.projection(thread_id).await, "messages").to_vec()
}

async fn wakes(world: &World) -> Vec<Value> {
    let mut messages = messages(world, PARENT).await;
    messages.retain(|message| message.get("notification").is_some());
    messages
}

fn about<'a>(wakes: &'a [Value], request_id: &str) -> Vec<&'a Value> {
    let request = format!("requestId {request_id}.");
    let is_about = |wake: &&Value| text(wake, "text").unwrap().contains(&request);
    wakes.iter().filter(is_about).collect()
}

async fn run_of(world: &World, thread_id: &str, message_id: &Value) -> Value {
    let projection = world.projection(thread_id).await;
    let mut runs = list(&projection, "runs").iter();
    let run = runs.find(|run| run["userMessageId"] == *message_id);
    run.cloned().unwrap()
}

#[tokio::test]
async fn wakes_the_parent_once_when_its_delegated_task_asks_a_question() {
    let world = World::new().await;
    let reactor = reactor(&world);
    let (parent_run, task, child_run) = delegate(&world, PARENT, "Research the sources").await;
    let child_thread_id = text(&task, "childThreadId").unwrap();
    let live = question(&world, &child_run, "question", "live");
    let asynchronous = question(&world, &child_run, "async-question", "message");
    let answered = question(&world, &child_run, "answered", "live");
    let approval = question(&world, &child_run, "approval", "message");
    let approval = with_payload(&approval, json!({ "kind": "command" }));
    let asked = [&live, &asynchronous, &answered, &approval];
    world.write(asked.map(Value::clone).to_vec()).await;

    handle(&world, &reactor, &live).await;
    assert_eq!(wakes(&world).await.len(), 0);
    handle(&world, &reactor, &asynchronous).await;
    assert_eq!(wakes(&world).await.len(), 1);
    handle(&world, &reactor, &asynchronous).await;
    handle(&world, &reactor, &answered).await;
    world.write(vec![resolved(&world, &answered)]).await;
    handle(&world, &reactor, &answered).await;
    handle(&world, &reactor, &approval).await;

    let woken = wakes(&world).await;
    assert_eq!(woken.len(), 1);
    let task_id = text(&task, "id").unwrap();
    assert_eq!(
        woken[0]["text"],
        format!(
            "Delegated task {task_id} asked a question and is still working. Read it with t3_pending_request action read, threadId {child_thread_id}, and requestId request:async-question. Decide it yourself when the task, the code, the docs or the user's instructions answer it. Otherwise ask the user once, batched with every pending question, the child, the options and your recommendation, then answer the child. Record the user's choice in the team notes. If it is no longer pending, it was answered or dismissed."
        )
    );
    assert_eq!(
        woken[0]["notification"],
        json!({
            "source": {
                "kind": "delegated_task",
                "taskIds": [task_id],
                "childThreadId": child_thread_id,
            },
            "outcome": "updated",
            "summary": "Delegated task \"Research the sources\" has a question",
        })
    );

    let wake_id = &woken[0]["id"];
    assert_eq!(run_of(&world, PARENT, wake_id).await["status"], "queued");
    let answer = resolved(&world, &asynchronous);
    world.write(vec![answer.clone()]).await;
    handle(&world, &reactor, &answer).await;
    assert_eq!(run_of(&world, PARENT, wake_id).await["status"], "cancelled");

    for status in [
        "preparing",
        "starting",
        "running",
        "queued",
        "cancelled",
        "rolled_back",
        "interrupted",
    ] {
        let update = run_updated(&parent_run, json!({ "status": status }));
        handle(&world, &reactor, &update).await;
    }
    assert_eq!(messages(&world, PARENT).await.len(), 2);
    let parent_completed = completed(&world, &parent_run);
    world.write(vec![parent_completed.clone()]).await;
    for state in ["disposed", "pending"] {
        let delivery = json!({ "state": state, "observedByRunId": null });
        let update = task_updated(&task, json!({ "completionDelivery": delivery }));
        world.write(vec![update]).await;
        handle(&world, &reactor, &parent_completed).await;
        if state == "disposed" {
            assert_eq!(messages(&world, PARENT).await.len(), 2);
        }
    }
    handle(&world, &reactor, &parent_completed).await;
    let caught_up = wakes(&world).await;
    assert_eq!(caught_up.len(), 2);
    assert_eq!(about(&caught_up, "request:question").len(), 1);
    let blocked = text(&caught_up[1], "text").unwrap();
    assert!(blocked.contains("is blocked on a question"), "{blocked}");
    assert_eq!(about(&caught_up, "request:answered").len(), 0);
    handle(&world, &reactor, &live).await;
    assert_eq!(wakes(&world).await.len(), 2);

    let terminal = question(&world, &child_run, "terminal-question", "live");
    world.write(vec![terminal.clone()]).await;
    handle(&world, &reactor, &terminal).await;
    assert_eq!(wakes(&world).await.len(), 3);

    let running_again = json!({ "status": "running", "completedAt": null });
    world
        .write(vec![run_updated(&parent_run, running_again)])
        .await;
    let wait_ended = json!({
        "type": "delegated_task.wake-policy",
        "commandId": "terminal-question-wait-ended",
        "parentThreadId": PARENT,
        "taskId": task_id,
        "completionWake": "always",
    });
    world.dispatch(&wait_ended).await.unwrap();
    let upgraded = question(&world, &child_run, "upgraded-question", "live");
    world.write(vec![upgraded.clone()]).await;
    handle(&world, &reactor, &upgraded).await;
    assert_eq!(wakes(&world).await.len(), 4);

    let wait_delivered = question(&world, &child_run, "wait-delivered", "live");
    world
        .write(vec![wait_delivered, parent_completed.clone()])
        .await;
    handle(&world, &reactor, &parent_completed).await;
    let woken = wakes(&world).await;
    assert_eq!(about(&woken, "request:wait-delivered").len(), 0);

    let task_end = json!({
        "status": "completed",
        "result": "Sources researched.",
        "completedAt": world.iso(),
    });
    let ended = vec![completed(&world, &child_run), task_updated(&task, task_end)];
    write_as_recovery(&world, "question-followup", ended).await;
    let send = message(child_thread_id, "question-followup", json!({}));
    world.dispatch(&send).await.unwrap();
    let followup = run_of(&world, child_thread_id, &send["messageId"]).await;
    assert!(followup["delegatedTaskId"].is_string());
    assert!(followup["delegatedTaskId"] != task["id"]);
    let followup_question = question(&world, &followup, "followup-question", "live");
    world.write(vec![followup_question.clone()]).await;
    handle(&world, &reactor, &followup_question).await;
    let woken = wakes(&world).await;
    assert_eq!(
        about(&woken, "request:followup-question")[0]["notification"]["source"],
        json!({
            "kind": "delegated_task",
            "taskIds": [followup["delegatedTaskId"]],
            "childThreadId": child_thread_id,
        })
    );
}

/// A parent with a queued wake for the question of a task that has completed since: the parent's
/// run, the task, the event of its end and the wake's message id.
async fn stale_wake(
    world: &World,
    reactor: &DelegatedTaskQuestionReactor,
) -> (Value, Value, Value, Value) {
    let (parent_run, task, child_run) = delegate(world, PARENT, "Capture the proof").await;
    let asked = question(world, &child_run, "stale-question", "message");
    world.write(vec![asked.clone()]).await;
    handle(world, reactor, &asked).await;
    let wake_id = wakes(world).await[0]["id"].take();
    assert_eq!(run_of(world, PARENT, &wake_id).await["status"], "queued");

    // The child finishes without ever resolving its message-capability question.
    let child_completed = completed(world, &child_run);
    let task_end = json!({
        "status": "completed",
        "result": "Proof captured.",
        "completedAt": world.iso(),
    });
    let task_completed = task_updated(&task, task_end);
    let ended = vec![child_completed.clone(), task_completed.clone()];
    write_as_recovery(world, "stale-question", ended).await;
    handle(world, reactor, &child_completed).await;
    (parent_run, task, task_completed, wake_id)
}

/// The parent's run has ended while nobody saw it, and its queue goes on.
async fn resume_after_missed_end(world: &World, parent_run: &Value) {
    let ended = vec![completed(world, parent_run)];
    write_as_recovery(world, "parent-finished", ended).await;
    let resume = on(PARENT, "queue.resume", json!({}));
    world.dispatch(&resume).await.unwrap();
}

#[tokio::test]
async fn drops_a_stale_question_wake_when_the_task_ends() {
    let world = World::new().await;
    let reactor = reactor(&world);
    let (parent_run, task, task_completed, wake_id) = stale_wake(&world, &reactor).await;
    handle(&world, &reactor, &task_completed).await;
    assert_eq!(
        run_of(&world, PARENT, &wake_id).await["status"],
        "cancelled"
    );

    let child_thread_id = text(&task, "childThreadId").unwrap();
    let send = message(child_thread_id, "stale-question-followup", json!({}));
    world.dispatch(&send).await.unwrap();
    let followup = run_of(&world, child_thread_id, &send["messageId"]).await;
    let asked = question(&world, &followup, "stale-question-followup", "message");
    world.write(vec![asked.clone()]).await;
    handle(&world, &reactor, &asked).await;
    let wake_id = json!("message:delegated-task-question:a:request:stale-question-followup");
    assert_eq!(run_of(&world, PARENT, &wake_id).await["status"], "queued");
    handle(&world, &reactor, &task_completed).await;
    assert_eq!(run_of(&world, PARENT, &wake_id).await["status"], "queued");
    resume_after_missed_end(&world, &parent_run).await;
    assert_eq!(run_of(&world, PARENT, &wake_id).await["status"], "starting");
}

#[tokio::test]
async fn drops_a_stale_question_wake_after_a_missed_terminal_event() {
    let world = World::new().await;
    let reactor = reactor(&world);
    let (parent_run, task, _, wake_id) = stale_wake(&world, &reactor).await;
    // An acknowledged result drops the task from the parent's command projection.
    let acknowledge = json!({
        "type": "delegated_task.completion-delivery.acknowledge",
        "commandId": "ack-stale-question-task",
        "parentThreadId": PARENT,
        "taskId": task["id"],
        "observedByRunId": parent_run["id"],
    });
    world.dispatch(&acknowledge).await.unwrap();
    resume_after_missed_end(&world, &parent_run).await;
    assert_eq!(
        run_of(&world, PARENT, &wake_id).await["status"],
        "cancelled"
    );

    let run_count = async || list(&world.projection(PARENT).await, "runs").len();
    let before = run_count().await;
    let child = world.run(text(&task, "childThreadId").unwrap(), 1).await;
    let delayed = question(&world, &child, "delayed-question", "message");
    world.write(vec![delayed.clone()]).await;
    handle(&world, &reactor, &delayed).await;
    // A stale delivery is accepted without starting work, not rejected.
    let redelivery = message(
        PARENT,
        "stale-question-redelivery",
        json!({
            "text": "Answer the delegated question",
            "notification": {
                "source": {
                    "kind": "delegated_task",
                    "taskIds": [task["id"]],
                    "childThreadId": task["childThreadId"],
                },
                "outcome": "updated",
                "summary": "Delegated task has a question",
            },
            "dispatchMode": { "type": "queue_after_active" },
            "createdBy": "agent",
            "creationSource": "server",
        }),
    );
    world.dispatch(&redelivery).await.unwrap();
    assert_eq!(run_count().await, before);
}

// regression: one coordinator's busy lock held up every other coordinator's question wake
#[tokio::test]
async fn wakes_an_idle_coordinator_while_the_lock_of_another_is_busy() {
    let world = World::new().await;
    let reactor = reactor(&world);
    reactor.start();
    let (_, _, busy_child) = delegate(&world, "busy", "Research the sources.").await;
    let (_, _, idle_child) = delegate(&world, "idle", "Research the sources.").await;
    let was_woken = async |thread_id: &str| {
        for _ in 0..20 {
            world.turns().await;
        }
        let messages = messages(&world, thread_id).await;
        let wake_id = format!("message:delegated-task-question:{thread_id}:request:{thread_id}");
        messages.iter().any(|message| message["id"] == wake_id)
    };

    let (held, release) = (Latch::default(), Latch::default());
    let locked = {
        let locks = Arc::clone(&world.thread_dispatch);
        let (held, release) = (held.clone(), release.clone());
        tokio::spawn(async move {
            let holds = async {
                held.open();
                release.wait().await;
            };
            locks.with_lock("busy".to_owned(), holds).await;
        })
    };
    held.wait().await;
    for (child, id) in [(&busy_child, "busy"), (&idle_child, "idle")] {
        let asked = question(&world, child, id, "message");
        world.write_unsettled(vec![asked]).await;
    }
    assert!(was_woken("idle").await);
    assert!(!was_woken("busy").await);
    release.open();
    locked.await.unwrap();
    assert!(was_woken("busy").await);
}

/// Lets a started reactor take what was stored.
async fn reacted(world: &World) {
    for _ in 0..20 {
        world.turns().await;
    }
    world.settled().await;
}

#[tokio::test]
async fn a_restart_does_not_repeat_the_wake_for_a_question() {
    let world = World::new().await;
    let before = reactor(&world);
    before.start();
    let (_, _, child_run) = delegate(&world, PARENT, "Research the sources").await;
    let asked = question(&world, &child_run, "question", "message");
    world.write(vec![asked.clone()]).await;
    reacted(&world).await;
    assert_eq!(wakes(&world).await.len(), 1);
    drop(before);

    let after = reactor(&world);
    after.start();
    reacted(&world).await;
    // The provider reports the same question again.
    world.write(vec![asked]).await;
    reacted(&world).await;
    assert_eq!(wakes(&world).await.len(), 1);
}

#[tokio::test]
async fn a_question_from_before_the_start_wakes_the_parent_once_its_run_ends() {
    let world = World::new().await;
    let (parent_run, task, child_run) = delegate(&world, PARENT, "Research the sources").await;
    let delivery = json!({ "state": "pending", "observedByRunId": null });
    let delivery = task_updated(&task, json!({ "completionDelivery": delivery }));
    let asked = question(&world, &child_run, "question", "live");
    world.write(vec![delivery, asked.clone()]).await;

    let reactor = reactor(&world);
    reactor.start();
    reacted(&world).await;
    assert_eq!(wakes(&world).await.len(), 0);
    world.write(vec![completed(&world, &parent_run)]).await;
    reacted(&world).await;
    let woken = wakes(&world).await;
    assert_eq!(about(&woken, "request:question").len(), 1);
    world.write(vec![asked]).await;
    reacted(&world).await;
    assert_eq!(wakes(&world).await.len(), 1);
}
