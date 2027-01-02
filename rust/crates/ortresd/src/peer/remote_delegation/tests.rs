use std::sync::Mutex;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use futures::{FutureExt as _, StreamExt as _};
use pretty_assertions::assert_eq;
use tokio::sync::{Notify, broadcast};

use super::*;
use crate::peer::peer_forwarding::tests::{BOX, HERE, PARENT, Peer, Said, scope};

const TASK: &str = "node:task";
const THERE: &str = "there";

/// The parent thread here: its runs and tasks, and what was written to it.
struct Threads {
    tasks: Mutex<Vec<Value>>,
    runs: Mutex<Vec<Value>>,
    commands: Mutex<Vec<Value>>,
    refuses: Mutex<Option<&'static str>>,
    events: broadcast::Sender<Value>,
}

impl Threads {
    fn new(tasks: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            tasks: Mutex::new(tasks),
            runs: Mutex::new(vec![json!({
                "id": "run", "ordinal": 1, "status": "running", "rootNodeId": "node:root",
                "providerInstanceId": "codex",
            })]),
            commands: Mutex::default(),
            refuses: Mutex::default(),
            events: broadcast::channel(16).0,
        })
    }

    fn commands(&self, kind: &str) -> Vec<Value> {
        let commands = self.commands.lock().unwrap();
        let kind = format!("delegated_task.remote.{kind}");
        let of_kind = commands.iter().filter(|command| command["type"] == kind);
        of_kind.cloned().collect()
    }

    /// Records a change of the task, as a Stop here does.
    fn change(&self, change: impl FnOnce(&mut Value)) {
        let task = {
            let mut tasks = self.tasks.lock().unwrap();
            change(&mut tasks[0]);
            tasks[0].clone()
        };
        let event = json!({ "type": "subagent.updated", "threadId": PARENT, "payload": task });
        self.events.send(event).ok();
    }

    fn write(&self, command: &Value) -> std::result::Result<Vec<Value>, String> {
        self.commands.lock().unwrap().push(command.clone());
        if *self.refuses.lock().unwrap() == command["type"].as_str() {
            return Err("refused".to_owned());
        }
        if command["type"] == "delegated_task.remote.request" {
            let task = json!({
                "id": TASK, "threadId": PARENT, "status": "running", "result": null,
                "remoteChild": command["remoteChild"], "origin": "app_owned",
            });
            self.tasks.lock().unwrap().push(task.clone());
            let event = json!({ "type": "subagent.updated", "payload": task });
            return Ok(vec![json!({ "event": event })]);
        }
        self.change(|task| {
            if task["result"].is_null() {
                task["result"] = command["result"].clone();
                task["status"] = command["status"].clone();
            }
            if command.get("stoppedThere").is_some() {
                task["remoteChild"]["stoppedThere"] = json!(true);
            }
        });
        Ok(Vec::new())
    }

    fn follow(&self) -> BoxStream<'static, std::result::Result<Value, String>> {
        let events = self.events.subscribe();
        stream::unfold(events, |mut events| async move {
            let event = events.recv().await.ok()?;
            Some((Ok(event), events))
        })
        .boxed()
    }
}

impl DelegationThreads for Arc<Threads> {
    fn records<'a>(
        &'a self,
        _thread_id: &'a str,
        _fields: &'a [Field],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, std::result::Result<ThreadRecords, String>> {
        let records = ThreadRecords {
            thread: json!({
                "id": PARENT, "title": "Parent", "projectId": "project",
                "providerInstanceId": "codex",
                "runtimeMode": "full-access", "interactionMode": "default",
                "modelSelection": {
                    "instanceId": "codex", "model": "m1",
                    "options": [{ "id": "effort", "value": "high" }],
                },
            }),
            runs: self.runs.lock().unwrap().clone(),
            subagents: self.tasks.lock().unwrap().clone(),
            ..ThreadRecords::default()
        };
        async move { Ok(records) }.boxed()
    }

    fn dispatch(&self, command: Value) -> BoxFuture<'_, std::result::Result<Vec<Value>, String>> {
        async move { self.write(&command) }.boxed()
    }

    fn event_sequence<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<f64, String>> {
        async { Ok(0.0) }.boxed()
    }

    fn task_updates(
        &self,
        _thread_id: &str,
        _sequence: f64,
    ) -> BoxStream<'static, std::result::Result<Value, String>> {
        self.follow()
            .map(|event| event.map(|event| json!({ "event": event })))
            .boxed()
    }

    fn domain_events(&self) -> BoxStream<'static, std::result::Result<Value, String>> {
        self.follow()
    }

    fn open_tasks(&self) -> BoxFuture<'_, std::result::Result<Vec<RemoteTask>, String>> {
        let tasks = self.tasks.lock().unwrap().clone();
        let open = tasks.iter().filter(|task| task["result"].is_null());
        let open = open.map(|task| RemoteTask {
            parent_thread_id: PARENT.to_owned(),
            task_id: owned(task, "id"),
        });
        let open: Vec<RemoteTask> = open.collect();
        async move { Ok(open) }.boxed()
    }

    fn repository_key<'a>(&'a self, _project_id: &'a str) -> BoxFuture<'a, Option<String>> {
        async { Some("host/repository".to_owned()) }.boxed()
    }
}

fn open_task() -> Value {
    json!({
        "id": TASK, "threadId": PARENT, "status": "running", "result": null,
        "startedAt": "2026-10-03T10:00:00.000Z",
        "remoteChild": {
            "environmentId": BOX, "threadId": THERE, "label": "Box", "title": "T", "runId": "r1",
        },
    })
}

fn page(items: Vec<Value>, runs: Vec<Value>) -> Value {
    json!({
        "thread": { "itemCount": items.len() }, "recentRuns": runs, "items": items,
        "nextPosition": null, "hasMore": false,
    })
}

fn project(id: &str) -> Value {
    json!({
        "id": id, "title": id, "repositoryIdentity": { "canonicalKey": "host/repository" },
    })
}

/// What a linked environment answers where every run has ended.
fn usual(tool: &str, arguments: &Value) -> Said {
    Ok(match tool {
        "t3_project_list" => json!({ "projects": [project("there")], "nextCursor": null }),
        "t3_thread_launch" => json!({
            "threadId": THERE, "projectId": arguments["projectId"], "runId": "r1",
            "modelSelection": arguments["modelSelection"], "status": "running",
        }),
        "t3_thread_wait" => json!({
            "threadId": THERE, "runId": "r1", "status": "completed", "timedOut": false,
        }),
        "t3_thread_interrupt" => json!({
            "threadId": THERE, "runId": "r1", "status": "interrupted",
        }),
        "t3_thread_read" => page(
            vec![
                json!({ "type": "assistant_message", "itemId": "i1", "runId": "r1", "text": "Done." }),
                json!({ "type": "assistant_message", "itemId": "i2", "runId": "r2", "text": "Later." }),
            ],
            vec![
                json!({ "runId": "r1", "status": "completed", "model": "m1", "executedModel": null }),
            ],
        ),
        other => panic!("unexpected tool {other}"),
    })
}

fn peer(answer: impl Fn(&str, &Value) -> Said + Send + Sync + 'static) -> Peer {
    Peer::new(move |tool, arguments| {
        let answer = answer(tool, arguments);
        async move { answer }.boxed()
    })
}

/// A peer whose waits never end, and what tells that one began.
fn still_running() -> (Peer, Arc<Notify>) {
    let waiting = Arc::new(Notify::new());
    let begun = Arc::clone(&waiting);
    let peer = Peer::new(move |tool, arguments| {
        if tool == "t3_thread_wait" {
            begun.notify_one();
            return futures::future::pending().boxed();
        }
        let answer = usual(tool, arguments);
        async move { answer }.boxed()
    });
    (peer, waiting)
}

struct Running {
    delegation: Arc<RemoteDelegation>,
    _following: AbortOnDrop,
}

fn run(peer: &Peer, threads: &Arc<Threads>) -> Running {
    let no_wait: Sleep = Arc::new(|_| tokio::time::sleep(Duration::from_millis(1)).boxed());
    let (delegation, asked) = make(
        Arc::new(peer.forwarding()),
        Arc::new(Arc::clone(threads)),
        HERE.to_owned(),
        no_wait,
    );
    let following = tokio::spawn(follow::follow_all(Arc::clone(&delegation), asked));
    Running {
        delegation,
        _following: AbortOnDrop(following),
    }
}

/// Waits for the first change of the task that `is_it`, which may already be there.
async fn task_when(threads: &Threads, is_it: impl Fn(&Value) -> bool) -> Value {
    let mut events = threads.events.subscribe();
    let found = async {
        loop {
            let task = threads.tasks.lock().unwrap().first().cloned();
            if let Some(task) = task.filter(&is_it) {
                return task;
            }
            events.recv().await.unwrap();
        }
    };
    let found = tokio::time::timeout(Duration::from_secs(20), found);
    found.await.expect("the task never got there")
}

fn caller(scope: &McpInvocationScope) -> McpThreadInvocationScope<'_> {
    let thread = scope.thread.as_ref().unwrap();
    McpThreadInvocationScope { scope, thread }
}

async fn delegate(
    running: &Running,
    input: DelegateTaskInput,
    target: McpTarget,
) -> Result<String> {
    let scope = scope("session");
    let delegation = &running.delegation;
    delegation
        .delegate(caller(&scope), &input, &target, BOX)
        .await
}

fn review() -> DelegateTaskInput {
    DelegateTaskInput {
        task: "Review it.".to_owned(),
        client_request_id: Some("key".to_owned()),
        ..DelegateTaskInput::default()
    }
}

#[tokio::test]
async fn a_task_there_inherits_the_model_and_completes_here_with_its_reply() {
    let peer = peer(usual);
    let threads = Threads::new(Vec::new());
    let running = run(&peer, &threads);
    let task_id = delegate(&running, review(), McpTarget::default()).await;
    assert_eq!(task_id.unwrap(), TASK);
    let done = task_when(&threads, |task| !task["result"].is_null()).await;
    assert_eq!(done["result"], "Done.");
    assert_eq!(done["status"], "completed");

    let calls = peer.calls();
    let (_, launch) = calls
        .iter()
        .find(|call| call.0 == "t3_thread_launch")
        .unwrap();
    assert_eq!(launch["projectId"], "there");
    assert_eq!(launch["message"], "Review it.");
    assert_eq!(launch["modelSelection"]["model"], "m1");
    assert_eq!(launch["modelSelection"]["options"][0]["value"], "high");
    // The parent is full-access; the link's auto access caps the child.
    assert_eq!(launch["runtimeMode"], "auto");
    assert_eq!(launch["interactionMode"], "default");
    assert_eq!(
        launch["delegatedFrom"],
        json!({ "environmentId": HERE, "threadId": PARENT, "title": "Parent" })
    );
    let request = threads.commands("request").remove(0);
    assert_eq!(
        request["commandId"],
        "command:mcp:session:remote-delegate:key"
    );
    assert_eq!(request["completionWake"], "always");
    assert_eq!(request["remoteChild"]["label"], "Box");
    assert_eq!(request["remoteChild"]["runId"], "r1");
    assert_eq!(threads.commands("complete")[0]["stoppedThere"], "ran-out");
}

#[tokio::test]
async fn a_task_there_inherits_a_full_access_thread_when_the_link_allows_it() {
    let peer = peer(usual);
    peer.links.resolved.lock().unwrap().link.access = "full-access".to_owned();
    let threads = Threads::new(Vec::new());
    let running = run(&peer, &threads);
    let task_id = delegate(&running, review(), McpTarget::default()).await;
    assert_eq!(task_id.unwrap(), TASK);

    let calls = peer.calls();
    let (_, launch) = calls
        .iter()
        .find(|call| call.0 == "t3_thread_launch")
        .unwrap();
    assert_eq!(launch["runtimeMode"], "full-access");
    assert_eq!(launch["interactionMode"], "default");
}

#[tokio::test]
async fn what_a_task_there_cannot_do_is_refused_before_it_starts() {
    let peer = peer(|tool, arguments| match tool {
        "orchestrator_capabilities" => Ok(json!({
            "parentThreadId": null, "inheritedProviderInstanceId": null, "inheritedModel": null,
            "runtimeMode": "auto", "interactionMode": "default", "features": {},
            "providers": [{
                "providerInstanceId": "claude", "driverKind": "claudeAgent",
                "canRunChildTask": true,
            }],
        })),
        "t3_project_list" => {
            Ok(json!({ "projects": [project("a"), project("b")], "nextCursor": null }))
        }
        _ => usual(tool, arguments),
    });
    let threads = Threads::new(Vec::new());
    let running = run(&peer, &threads);
    let driver = |driver: &str| McpTarget {
        driver_kind: Some(driver.to_owned()),
        ..McpTarget::default()
    };
    let worktree = DelegateTaskInput {
        worktree: true,
        ..review()
    };
    for (input, target, code) in [
        (worktree, McpTarget::default(), "invalid_request"),
        // Another provider there never gets this thread's model.
        (review(), driver("claudeAgent"), "target_required"),
        (review(), driver("cursor"), "provider_unavailable"),
        // Two projects there have the repository.
        (review(), McpTarget::default(), "invalid_request"),
    ] {
        let refused = delegate(&running, input, target).await.unwrap_err();
        assert_eq!(refused.code, code, "{}", refused.message);
    }
    threads.runs.lock().unwrap().clear();
    let refused = delegate(&running, review(), McpTarget::default()).await;
    assert_eq!(refused.unwrap_err().code, "parent_not_active");
    assert!(threads.commands.lock().unwrap().is_empty());
    assert!(!peer.calls().iter().any(|call| call.0 == "t3_thread_launch"));
}

#[tokio::test]
async fn a_task_that_is_not_recorded_is_stopped_there() {
    let peer = peer(usual);
    let threads = Threads::new(Vec::new());
    *threads.refuses.lock().unwrap() = Some("delegated_task.remote.request");
    let running = run(&peer, &threads);
    let refused = delegate(&running, review(), McpTarget::default()).await;
    let message = refused.unwrap_err().message;
    assert_eq!(message, "Unable to record the delegated task.");
    let (tool, stop) = peer.calls().pop().unwrap();
    assert_eq!(
        (tool.as_str(), &stop["stop"]),
        ("t3_thread_interrupt", &json!(true))
    );
}

#[tokio::test]
async fn an_open_task_is_followed_again_after_a_restart() {
    let peer = peer(usual);
    let threads = Threads::new(vec![open_task()]);
    let _running = run(&peer, &threads);
    let done = task_when(&threads, |task| !task["result"].is_null()).await;
    assert_eq!(done["result"], "Done.");
}

#[tokio::test]
async fn a_link_that_was_revoked_fails_the_task_and_a_machine_that_is_away_does_not() {
    let away = Mutex::new(2);
    let peer = peer(move |tool, arguments| {
        if tool != "t3_thread_wait" {
            return usual(tool, arguments);
        }
        let mut away = away.lock().unwrap();
        if *away > 0 {
            *away -= 1;
            return Err(("orchestration_error", "Asleep.".to_owned()));
        }
        Err(("capability_denied", "The link was revoked.".to_owned()))
    });
    let threads = Threads::new(vec![open_task()]);
    let _running = run(&peer, &threads);
    let done = task_when(&threads, |task| !task["result"].is_null()).await;
    assert_eq!(done["status"], "failed");
    assert_eq!(done["result"], "The link was revoked.");
    assert_eq!(threads.commands("complete").len(), 1);
}

#[tokio::test]
async fn a_cancel_stops_the_thread_there_and_the_task_here() {
    let (peer, _) = still_running();
    let threads = Threads::new(vec![open_task()]);
    let running = run(&peer, &threads);
    let scope = scope("session");
    let input = TaskCancelInput {
        task_id: TASK.to_owned(),
        reason: Some("Not needed.".to_owned()),
        client_request_id: Some("c1".to_owned()),
    };
    let delegation = &running.delegation;
    let answer = delegation
        .cancel(caller(&scope), &open_task(), &input)
        .await;
    let expected = json!({ "taskId": TASK, "status": "cancel_requested" });
    assert_eq!(answer.unwrap(), expected);
    let done = task_when(&threads, |task| !task["result"].is_null()).await;
    assert_eq!(done["status"], "cancelled");
    assert_eq!(done["result"], "Cancelled: Not needed.");
    let calls = peer.calls();
    let (_, stop) = calls
        .iter()
        .find(|call| call.0 == "t3_thread_interrupt")
        .unwrap();
    assert_eq!(stop["reason"], "Not needed.");
}

#[tokio::test]
async fn a_cancel_while_the_machine_is_away_says_that_it_may_still_run() {
    let peer =
        Peer::new(|_, _| async { Err(("orchestration_error", "Asleep.".to_owned())) }.boxed());
    let threads = Threads::new(vec![open_task()]);
    let running = run(&peer, &threads);
    let scope = scope("session");
    let input = TaskCancelInput::default();
    let delegation = &running.delegation;
    let answer = delegation
        .cancel(caller(&scope), &open_task(), &input)
        .await;
    assert_eq!(answer.unwrap()["status"], "cancel_requested");
    let result = threads.tasks.lock().unwrap()[0]["result"].clone();
    assert_eq!(
        result,
        "Cancelled. It could not be stopped in Box and may still run there: Asleep."
    );
    assert_eq!(threads.commands("complete")[0].get("stoppedThere"), None);
}

#[tokio::test]
async fn a_task_that_was_stopped_here_is_stopped_there_too() {
    let (peer, waiting) = still_running();
    let threads = Threads::new(vec![open_task()]);
    let _running = run(&peer, &threads);
    waiting.notified().await;
    threads.change(|task| {
        task["status"] = json!("cancelled");
        task["result"] = json!("Stopped.");
        task["remoteChild"]["stoppedThere"] = json!(false);
        task["remoteChild"]["stopCount"] = json!(1);
    });
    task_when(&threads, |task| task["remoteChild"]["stoppedThere"] == true).await;
    let calls = peer.calls();
    let (_, stop) = calls
        .iter()
        .find(|call| call.0 == "t3_thread_interrupt")
        .unwrap();
    assert!(
        stop["clientRequestId"]
            .as_str()
            .unwrap()
            .starts_with("fwd:")
    );
    let complete = threads.commands("complete").remove(0);
    assert_eq!(complete["stopCount"], 1);
    assert_eq!(complete["result"], "Stopped.");
}

#[tokio::test]
async fn a_long_reply_is_read_whole_with_the_model_that_ran() {
    let peer = peer(|tool, arguments| {
        if tool != "t3_thread_read" {
            return usual(tool, arguments);
        }
        if arguments.get("textOffset").is_some() {
            return Ok(page(vec![json!({ "text": "end." })], Vec::new()));
        }
        let run = json!({
            "runId": "r1", "status": "completed", "model": "m1", "executedModel": "m2",
        });
        Ok(page(
            vec![json!({
                "type": "assistant_message", "itemId": "i1", "runId": "r1", "text": "Start, ",
                "textTruncated": true, "nextTextOffset": 7,
            })],
            vec![run],
        ))
    });
    let threads = Threads::new(vec![open_task()]);
    let _running = run(&peer, &threads);
    let done = task_when(&threads, |task| !task["result"].is_null()).await;
    let result = done["result"].as_str().unwrap();
    assert!(result.starts_with("Requested model m1;"), "{result}");
    assert!(result.ends_with("Start, end."), "{result}");
    assert_eq!(threads.commands("complete")[0]["executedModel"], "m2");
}

#[tokio::test]
async fn a_message_to_a_finished_task_there_is_a_new_task() {
    let (peer, _) = still_running();
    let mut finished = open_task();
    finished["result"] = json!("Done.");
    finished["status"] = json!("completed");
    finished["remoteChild"]["stoppedThere"] = json!(true);
    finished["providerInstanceId"] = json!("codex");
    finished["model"] = json!("m1");
    finished["driver"] = json!("remote");
    finished["title"] = json!("T");
    let threads = Threads::new(vec![finished]);
    let running = run(&peer, &threads);
    let scope = scope("session");
    let request = arguments(json!({ "message": "And now?" }));
    let send = |delivery: &str, thread: &str| {
        let sent = json!({
            "threadId": thread, "messageId": "m", "runId": "r2", "status": "running",
            "delivery": delivery,
        });
        let delegation = &running.delegation;
        delegation.follow_up(&scope, BOX, &request, sent)
    };
    assert_eq!(send("steered", THERE).await.unwrap().get("taskId"), None);
    assert_eq!(send("started", "other").await.unwrap().get("taskId"), None);
    assert!(threads.commands("request").is_empty());
    assert_eq!(send("started", THERE).await.unwrap()["taskId"], TASK);
    let request = threads.commands("request").remove(0);
    let id = format!("command:remote-followup:{PARENT}:{BOX}:m");
    assert_eq!(request["commandId"], json!(id));
    assert_eq!(request["task"], "And now?");
    assert_eq!(request["remoteChild"]["runId"], "r2");
}

#[test]
fn a_follow_up_belongs_to_the_active_run_or_the_last_that_ran() {
    let run = |id: &str, ordinal: i64, status: &str, end: Value| {
        json!({
            "id": id, "ordinal": ordinal, "status": status, "completedAt": end,
            "startedAt": "2026-10-03T10:00:00.000Z",
        })
    };
    let early = run("early", 2, "completed", json!("2026-10-03T10:01:00.000Z"));
    let late = run("late", 1, "completed", json!("2026-10-03T10:02:00.000Z"));
    let queued = run("queued", 3, "queued", Value::Null);
    let active = run("active", 0, "running", Value::Null);
    let owner = |runs: &[&Value]| {
        let runs: Vec<Value> = runs.iter().map(|run| (*run).clone()).collect();
        follow_up_owner_run(&runs).map(|run| owned(run, "id"))
    };
    assert_eq!(owner(&[&early, &late, &queued]).as_deref(), Some("late"));
    assert_eq!(owner(&[&early, &active]).as_deref(), Some("active"));
    assert_eq!(owner(&[&queued]), None);
}
