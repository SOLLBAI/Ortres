#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::orchestrator::helpers::{find, list, spread, without_checks_answer};
use crate::orchestrator::world::{PROJECT, World, create, on};

const URL: &str = "https://github.com/pingdotgg/t3code/pull/7";

fn key(number: u64) -> Value {
    json!({"host": "github.com", "repository": "pingdotgg/t3code", "number": number})
}

fn command(command_type: &str, id: &str, fields: Value) -> Value {
    let command = spread(&on("a", command_type, key(7)), json!({"commandId": id}));
    spread(&command, fields)
}

fn watch(id: &str, fields: Value) -> Value {
    let command = command("thread.pull-request.watch", id, json!({"watching": true}));
    spread(&command, fields)
}

fn agent_watch(id: &str, fields: Value) -> Value {
    let link = json!({"link": {"url": URL, "source": "agent"}});
    spread(&watch(id, link), fields)
}

fn record(id: &str, started: &Value, watch: Value) -> Value {
    let fields = json!({"startedAt": started["startedAt"], "watch": watch});
    command("thread.pull-request-watch.sync", id, fields)
}

async fn watch_of(world: &World) -> Value {
    world.shell("a").await.unwrap()["pullRequests"][0]["watch"].clone()
}

async fn world() -> World {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    world
}

fn late_wake() -> Value {
    json!({
        "messageId": "late-wake",
        "text": "Update",
        "notification": {"source": {"kind": "monitor"}, "outcome": "updated", "summary": "#7"},
    })
}

/// "starts, records, and stops a pull request watch".
#[tokio::test]
async fn starts_records_and_stops_a_watch() {
    let world = world().await;
    world
        .dispatch(&agent_watch("start", json!({})))
        .await
        .unwrap();
    let shell = world.shell("a").await.unwrap();
    assert_eq!(shell["pullRequests"][0]["source"], "agent");
    let started = watch_of(&world).await;
    assert!(started.is_object());

    let linked = spread(&key(7), json!({"projectId": PROJECT, "url": URL}));
    let relink = json!({"commandId": "relink", "linkedPullRequest": linked});
    let relink = on("a", "thread.metadata.update", relink);
    world.dispatch(&relink).await.unwrap();
    assert_eq!(watch_of(&world).await, started);

    let changes = json!({"headSha": "abc123", "failedChecks": ["lint"], "wakes": 1});
    let recorded = spread(&started, changes);
    let sync = record("record", &started, recorded.clone());
    let result = world.dispatch(&sync).await.unwrap();
    assert_eq!(
        World::event_types(&result),
        ["thread.pull-request-link-updated"]
    );
    assert_eq!(watch_of(&world).await, recorded);
    world.rebuild().await;
    assert_eq!(watch_of(&world).await, recorded);

    let stop = json!({"watching": false});
    let stop = command("thread.pull-request.watch", "stop", stop);
    world.dispatch(&stop).await.unwrap();
    let late = record("late", &started, spread(&recorded, json!({"wakes": 2})));
    let late = spread(&late, json!({"wake": late_wake()}));
    world.refused(&late).await;
    assert_eq!(watch_of(&world).await, Value::Null);
    assert_eq!(world.projection("a").await["messages"], json!([]));

    // A client start sends no CI state, so the link's last sync seeds it.
    let snapshot = json!({
        "state": "open",
        "title": "Watched pull request",
        "headBranch": "feature",
        "baseBranch": "main",
        "isDraft": false,
        "updatedAt": null,
        "syncedAt": "2026-10-02T12:30:00.000Z",
        "checksState": "pending",
    });
    let fields = json!({"snapshot": snapshot, "stack": null});
    let running = command("thread.pull-request-link.sync", "ci-running", fields);
    world.dispatch(&running).await.unwrap();
    world
        .dispatch(&watch("client-start", json!({})))
        .await
        .unwrap();
    assert_eq!(watch_of(&world).await["checksPending"], true);
}

/// "keeps how long a watch holds across reads until the agent changes it".
#[tokio::test]
async fn keeps_how_long_a_watch_holds_across_reads() {
    let world = world().await;
    world
        .dispatch(&agent_watch("start", json!({})))
        .await
        .unwrap();
    assert!(watch_of(&world).await.get("until").is_none());

    let merged = agent_watch("on", json!({"until": "merged"}));
    world.dispatch(&merged).await.unwrap();
    let started = watch_of(&world).await;
    assert_eq!(started["until"], "merged");

    // A read that began before the agent set it must not drop it.
    let mut before = started.clone();
    before.as_object_mut().unwrap().remove("until");
    let read = spread(
        &before,
        json!({"headSha": "abc123", "checksPending": false}),
    );
    let sync = record("record", &started, read);
    world.dispatch(&sync).await.unwrap();
    assert_eq!(watch_of(&world).await["until"], "merged");
    assert_eq!(watch_of(&world).await["headSha"], "abc123");

    world
        .dispatch(&agent_watch("again", json!({})))
        .await
        .unwrap();
    world.rebuild().await;
    assert_eq!(watch_of(&world).await["until"], "merged");

    let checks = agent_watch("off", json!({"until": "checks"}));
    world.dispatch(&checks).await.unwrap();
    assert!(watch_of(&world).await.get("until").is_none());
    assert_eq!(watch_of(&world).await["headSha"], "abc123");

    let reopen = on("a", "thread.pull-request-watch.checks-reopen", json!({}));
    let answered = watch_of(&world).await;
    world.dispatch(&reopen).await.unwrap();
    assert_eq!(watch_of(&world).await, without_checks_answer(&answered));
}

/// "settling ends every pull request watch: %s".
async fn settling_ends_every_watch(command_type: &str) {
    let world = world().await;
    for number in [7, 8] {
        let url = format!("https://github.com/pingdotgg/t3code/pull/{number}");
        let fields = json!({"number": number, "link": {"url": url, "source": "agent"}});
        let start = watch(&format!("start-{number}"), fields);
        world.dispatch(&start).await.unwrap();
    }
    let before = world.shell("a").await.unwrap();
    let started = watch_of(&world).await;
    let fields = match command_type {
        "thread.auto-settle" => json!({"snapshotAt": before["updatedAt"]}),
        _ => json!({}),
    };
    let settle = on("a", command_type, fields);
    world.dispatch(&settle).await.unwrap();
    let mut expected = before["pullRequests"].clone();
    for link in expected.as_array_mut().unwrap() {
        let watch = link.as_object_mut().unwrap().remove("watch").unwrap();
        link["endedWatch"] = watch;
    }
    assert_eq!(world.shell("a").await.unwrap()["pullRequests"], expected);
    world.rebuild().await;
    assert_eq!(world.shell("a").await.unwrap()["pullRequests"], expected);

    let late = spread(&started, json!({"headSha": "late", "wakes": 1}));
    let sync = record("late", &started, late);
    world.refused(&sync).await;
    let woken = spread(
        &sync,
        json!({"commandId": "late-wake", "wake": late_wake()}),
    );
    world.refused(&woken).await;
    let refused = world.refused(&watch("blocked", json!({}))).await;
    assert_eq!(
        refused.cause().map(ToString::to_string),
        Some("Thread a is settled or archived and cannot watch pull requests.".to_owned())
    );
    assert_eq!(world.projection("a").await["messages"], json!([]));

    let unsettle = on("a", "thread.unsettle", json!({"reason": "user"}));
    world.dispatch(&unsettle).await.unwrap();
    world.dispatch(&watch("restart", json!({}))).await.unwrap();
    assert!(watch_of(&world).await.is_object());
}

#[tokio::test]
async fn settling_ends_every_watch_by_hand() {
    settling_ends_every_watch("thread.settle").await;
}

#[tokio::test]
async fn settling_ends_every_watch_automatically() {
    settling_ends_every_watch("thread.auto-settle").await;
}

/// "archiving ends watches, and an archived thread cannot start one".
#[tokio::test]
async fn archiving_ends_watches() {
    let world = world().await;
    world
        .dispatch(&agent_watch("start", json!({})))
        .await
        .unwrap();
    assert!(watch_of(&world).await.is_object());

    let archive = on("a", "thread.archive", json!({}));
    world.dispatch(&archive).await.unwrap();
    assert_eq!(watch_of(&world).await, Value::Null);
    world.refused(&agent_watch("restart", json!({}))).await;

    let unarchive = on("a", "thread.unarchive", json!({}));
    world.dispatch(&unarchive).await.unwrap();
    assert_eq!(watch_of(&world).await, Value::Null);
}

/// "watching a dismissed stack layer again keeps what its last watch told".
#[tokio::test]
async fn watching_a_dismissed_layer_again_keeps_what_was_told() {
    let world = world().await;
    let fields = json!({"url": URL, "source": "stack"});
    let link = command("thread.pull-request.link", "link", fields);
    world.dispatch(&link).await.unwrap();
    world
        .dispatch(&agent_watch("start", json!({})))
        .await
        .unwrap();
    let started = watch_of(&world).await;
    let told = json!({"headSha": "abc1234def", "passed": true, "passedChecks": ["lint"]});
    let sync = record("told", &started, spread(&started, told));
    world.dispatch(&sync).await.unwrap();
    let unlink = command("thread.pull-request.unlink", "unlink", json!({}));
    world.dispatch(&unlink).await.unwrap();

    world
        .dispatch(&agent_watch("again", json!({})))
        .await
        .unwrap();

    let again = watch_of(&world).await;
    assert_eq!(again["headSha"], "abc1234def");
    assert_eq!(again["passed"], true);
    let end = command(
        "thread.pull-request.watch",
        "end",
        json!({"watching": false}),
    );
    world.dispatch(&end).await.unwrap();
}

/// "persists only the changed PR link and replays it without losing other links".
#[tokio::test]
async fn stores_only_the_link_a_sync_changed() {
    let world = world().await;
    let web_url = "https://github.com/pingdotgg/t3code/pull/2";
    for number in [1, 2] {
        let url = format!("https://github.com/pingdotgg/t3code/pull/{number}");
        let mut fields = json!({"number": number, "url": url, "source": "manual"});
        if number == 2 {
            fields["repositoryWebUrl"] = json!(web_url);
        }
        let id = format!("link-{number}");
        let link = command("thread.pull-request.link", &id, fields);
        world.dispatch(&link).await.unwrap();
    }
    let watched = json!({
        "url": "https://github.com/pingdotgg/t3code/pull/3",
        "repositoryWebUrl": "https://github.com/pingdotgg/t3code/pull/3",
        "source": "manual",
    });
    let new = json!({"number": 3, "link": watched});
    world.dispatch(&watch("new", new)).await.unwrap();
    let existing = json!({"number": 2});
    world.dispatch(&watch("existing", existing)).await.unwrap();
    let before = world.shell("a").await.unwrap()["pullRequests"].clone();

    let snapshot = json!({
        "state": "open",
        "title": "Updated PR",
        "headBranch": "feature/pr",
        "baseBranch": "main",
        "isDraft": false,
        "updatedAt": null,
        "syncedAt": "2026-10-13T12:00:00.000Z",
    });
    let stack = json!({
        "kind": "native",
        "id": "updated",
        "number": 2,
        "url": web_url,
        "base": "main",
        "layers": [],
    });
    let fields = json!({"number": 2, "snapshot": snapshot, "stack": stack});
    let sync = command("thread.pull-request-link.sync", "sync", fields);
    let result = world.dispatch(&sync).await.unwrap();

    assert_eq!(
        World::event_types(&result),
        ["thread.pull-request-link-updated"]
    );
    let payload = &result.stored_events[0]["event"]["payload"];
    assert_eq!(payload["number"], 2);
    assert!(payload.get("pullRequests").is_none());
    let after = world.shell("a").await.unwrap()["pullRequests"].clone();
    assert_eq!(after.as_array().unwrap().len(), 3);
    assert_eq!(after[0], before[0]);
    assert_eq!(after[2], before[2]);
    assert_eq!(after[1]["stack"]["id"], "updated");
    assert_eq!(after[1]["repositoryWebUrl"], web_url);
    for (key, value) in watched.as_object().unwrap() {
        assert_eq!(&after[2][key], value, "{key}");
    }
    world.rebuild().await;
    assert_eq!(world.shell("a").await.unwrap()["pullRequests"], after);
}

fn snapshot(state: &str, synced_at: &str) -> Value {
    json!({
        "state": state,
        "title": "Watched pull request",
        "headBranch": "feature",
        "baseBranch": "main",
        "isDraft": false,
        "updatedAt": null,
        "syncedAt": synced_at,
    })
}

fn link_sync(id: &str, snapshot: Value) -> Value {
    let fields = json!({"snapshot": snapshot, "stack": null});
    command("thread.pull-request-link.sync", id, fields)
}

/// The commands of "reports only failures after a watch that starts on $label CI".
#[tokio::test]
async fn a_client_start_takes_the_ci_state_of_the_links_last_sync() {
    for (at_start, pending) in [("failing", Value::Null), ("pending", json!(true))] {
        let world = world().await;
        let fields = json!({"url": URL, "source": "manual"});
        let link = command("thread.pull-request.link", "link", fields);
        world.dispatch(&link).await.unwrap();
        let mut read = snapshot("open", "2026-10-02T12:00:00.000Z");
        read["checksState"] = json!(at_start);
        world.dispatch(&link_sync("sync", read)).await.unwrap();

        world.dispatch(&watch("watch", json!({}))).await.unwrap();

        assert_eq!(
            watch_of(&world).await["checksPending"],
            pending,
            "{at_start}"
        );
    }
}

/// The commands of "records when a watched PR's checks finish, unless a push cleared that during
/// the read", with the reactor's two syncs written out.
#[tokio::test]
async fn a_push_clears_the_answer_about_checks() {
    let world = world().await;
    for number in [17, 18] {
        let url = format!("https://github.com/pingdotgg/t3code/pull/{number}");
        let fields = json!({"number": number, "link": {"url": url, "source": "agent"}});
        let start = watch(&format!("start-{number}"), fields);
        world.dispatch(&start).await.unwrap();
    }
    let answers = async || {
        let links = world.shell("a").await.unwrap()["pullRequests"].clone();
        let links = links.as_array().unwrap();
        assert_eq!(links.len(), 2);
        links
            .iter()
            .map(|link| link["watch"]["checksPending"].clone())
            .collect::<Vec<_>>()
    };
    let read = async |id: &str, number: u64, changes: Value, before: Option<bool>| {
        let links = world.shell("a").await.unwrap()["pullRequests"].clone();
        let at = usize::from(number == 18);
        let started = links[at]["watch"].clone();
        let mut sync = record(id, &started, spread(&started, changes));
        sync["number"] = json!(number);
        if let Some(before) = before {
            sync["checksPendingBefore"] = json!(before);
        }
        world.dispatch(&sync).await.unwrap();
    };
    for number in [17, 18] {
        let id = format!("pending-{number}");
        read(&id, number, json!({"checksPending": true}), None).await;
    }
    assert_eq!(answers().await, [json!(true), json!(true)]);
    let reopen = |id: &str| {
        let fields = json!({"commandId": id});
        on("a", "thread.pull-request-watch.checks-reopen", fields)
    };

    world.dispatch(&reopen("push-pending")).await.unwrap();
    assert_eq!(answers().await, [Value::Null, Value::Null]);
    for number in [17, 18] {
        let id = format!("finished-{number}");
        read(&id, number, json!({"checksPending": false}), None).await;
    }
    assert_eq!(answers().await, [json!(false), json!(false)]);

    world.dispatch(&reopen("push")).await.unwrap();
    let again = world.dispatch(&reopen("push-again")).await.unwrap();
    assert!(again.stored_events.is_empty());
    // A read that began before the push carries the old head's answer.
    for number in [17, 18] {
        let id = format!("stale-{number}");
        read(&id, number, json!({"checksPending": false}), Some(false)).await;
    }
    assert_eq!(answers().await, [Value::Null, Value::Null]);
}

/// The commands of "a watch that ends on the comment limit keeps what its last pass saw", with the
/// reactor's sync that ends it written out.
#[tokio::test]
async fn watching_again_keeps_what_the_ended_watch_saw() {
    let world = world().await;
    world
        .dispatch(&agent_watch("start", json!({})))
        .await
        .unwrap();
    let started = watch_of(&world).await;
    let told = json!({
        "headSha": "abc1234def",
        "passed": true,
        "passedChecks": ["lint"],
        "wakes": 9,
    });
    let told = spread(&started, told);
    world
        .dispatch(&record("told", &started, told.clone()))
        .await
        .unwrap();
    let last = spread(&told, json!({"passed": false, "wakes": 10}));
    let end = record("limit", &started, Value::Null);
    let end = spread(&end, json!({"endedWatch": last}));
    world.dispatch(&end).await.unwrap();
    let link = world.shell("a").await.unwrap()["pullRequests"][0].clone();
    assert!(link.get("watch").is_none());
    assert_eq!(link["endedWatch"], last);

    world.advance(600_000);
    world
        .dispatch(&agent_watch("again", json!({})))
        .await
        .unwrap();

    let again = watch_of(&world).await;
    for key in ["headSha", "passed", "passedChecks"] {
        assert_eq!(again[key], last[key], "{key}");
    }
    assert_eq!(again["wakes"], 0);
    assert_eq!(again["remarkIds"], json!([]));
    assert_eq!(again["remarksThrough"], again["startedAt"]);
}

/// `createWatchedThread`, and when the link's snapshot below was read: after the watch started,
/// or, for `reopened`, before the watch that now stands.
async fn watched(reopened: bool) -> (World, Value, String) {
    let world = world().await;
    world
        .dispatch(&agent_watch("start", json!({})))
        .await
        .unwrap();
    let mut started = watch_of(&world).await;
    let mut synced_at = "2099-10-02T12:00:00.000Z".to_owned();
    if reopened {
        synced_at = world.iso();
        let end = record("end-watch", &started, Value::Null);
        world.dispatch(&end).await.unwrap();
        world.advance(1);
        world.dispatch(&watch("rewatch", json!({}))).await.unwrap();
        started = watch_of(&world).await;
    }
    (world, started, synced_at)
}

fn wake(summary: &str) -> Value {
    spread(
        &late_wake(),
        json!({
            "messageId": "message:wake",
            "notification": {
                "source": {"kind": "monitor"},
                "outcome": "updated",
                "summary": summary,
            },
        }),
    )
}

/// "revalidates a pull-request wake before idle dispatch: %s".
#[tokio::test]
async fn revalidates_a_wake_before_idle_dispatch() {
    for (mode, state, deliverable) in [
        ("open", "open", true),
        ("merged", "merged", false),
        ("closed", "closed", false),
        ("closed notice", "closed", true),
        ("reopened", "closed", true),
    ] {
        let (world, started, synced_at) = watched(mode == "reopened").await;
        let read = snapshot(state, &synced_at);
        world.dispatch(&link_sync("snapshot", read)).await.unwrap();
        let notice = mode == "closed notice";
        let next = match notice {
            true => Value::Null,
            false => spread(&started, json!({"headSha": "abc123", "wakes": 1})),
        };
        let sync = record("wake", &started, next);
        let sync = spread(&sync, json!({"wake": wake("#7: checks failed")}));

        world.dispatch(&sync).await.unwrap();

        let projection = world.projection("a").await;
        let runs: Vec<_> = list(&projection, "runs")
            .iter()
            .map(|run| (run["userMessageId"].clone(), run["status"].clone()))
            .collect();
        let messages: Vec<_> = list(&projection, "messages")
            .iter()
            .map(|message| message["id"].clone())
            .collect();
        if deliverable {
            assert_eq!(runs, [(json!("message:wake"), json!("starting"))], "{mode}");
            assert_eq!(messages, [json!("message:wake")], "{mode}");
        } else {
            assert!(runs.is_empty() && messages.is_empty(), "{mode}");
        }
    }
}

/// "revalidates a queued pull-request wake before promotion: %s".
#[tokio::test]
async fn revalidates_a_queued_wake_before_promotion() {
    for mode in [
        "unwatch",
        "unlink",
        "new watch",
        "merged",
        "closed",
        "newer head",
        "comments then newer head",
        "comment limit",
        "still watching",
        "closed notice",
        "closed notice unlinked and relinked",
        "reopened",
    ] {
        let (world, started, synced_at) = watched(mode == "reopened").await;
        let final_notice = mode.starts_with("closed notice");
        let deliverable = [
            "still watching",
            "closed notice",
            "reopened",
            "comments then newer head",
            "comment limit",
        ]
        .contains(&mode);
        let send = |id: &str, dispatch_mode: &str| {
            json!({
                "type": "message.dispatch",
                "commandId": id,
                "threadId": "a",
                "messageId": id,
                "text": "Work",
                "attachments": [],
                "dispatchMode": {"type": dispatch_mode},
                "createdBy": "user",
                "creationSource": "web",
            })
        };
        world
            .dispatch(&send("active", "start_immediately"))
            .await
            .unwrap();
        let recorded = spread(&started, json!({"headSha": "abc123", "wakes": 1}));
        let next = match final_notice {
            true => Value::Null,
            false => recorded.clone(),
        };
        let summary = match final_notice {
            true => "#7: closed, stopped watching",
            false => "#7: checks failed",
        };
        let mut queued_wake = wake(summary);
        if mode == "comments then newer head" || mode == "comment limit" {
            queued_wake["includesRemarks"] = json!(true);
        }
        let sync = record("wake", &started, next);
        let sync = spread(&sync, json!({"wake": queued_wake}));
        world.dispatch(&sync).await.unwrap();
        world
            .dispatch(&send("user", "queue_after_active"))
            .await
            .unwrap();
        let active = world.run("a", 1).await;
        let waking = world.run("a", 2).await;
        assert_eq!(waking["userMessageId"], "message:wake", "{mode}");
        assert_eq!(waking["status"], "queued", "{mode}");
        assert_eq!(world.run("a", 3).await["status"], "queued", "{mode}");

        let number = key(7);
        let unwatch = watch("unwatch", json!({"watching": false}));
        match mode {
            "unwatch" => {
                world.dispatch(&unwatch).await.unwrap();
            }
            "new watch" => {
                world.dispatch(&unwatch).await.unwrap();
                world.advance(1);
                world.dispatch(&watch("rewatch", json!({}))).await.unwrap();
                let restarted = watch_of(&world).await;
                assert_ne!(restarted["startedAt"], started["startedAt"]);
                let head = spread(&restarted, json!({"headSha": "abc123"}));
                let same = record("same-head", &restarted, head);
                world.dispatch(&same).await.unwrap();
            }
            "unlink" | "closed notice unlinked and relinked" => {
                let unlink = command("thread.pull-request.unlink", "unlink", number.clone());
                world.dispatch(&unlink).await.unwrap();
                if mode != "unlink" {
                    let fields = json!({"url": URL, "source": "manual"});
                    let relink = command("thread.pull-request.link", "relink", fields);
                    world.dispatch(&relink).await.unwrap();
                }
            }
            "merged" | "closed" | "closed notice" | "reopened" => {
                let state = match mode {
                    "merged" => "merged",
                    _ => "closed",
                };
                let read = snapshot(state, &synced_at);
                world.dispatch(&link_sync("snapshot", read)).await.unwrap();
            }
            "comment limit" => {
                let exhausted = spread(
                    &wake("#7: new comments, stopped watching"),
                    json!({"messageId": "message:exhausted", "includesRemarks": true}),
                );
                let end = record("exhausted", &started, Value::Null);
                let end = spread(&end, json!({"endedWatch": recorded, "wake": exhausted}));
                world.dispatch(&end).await.unwrap();
            }
            "newer head" | "comments then newer head" => {
                let head = spread(&recorded, json!({"headSha": "def456"}));
                let advance = record("advance", &started, head);
                world.dispatch(&advance).await.unwrap();
            }
            _ => {}
        }

        let now = world.iso();
        let changes = json!({"status": "completed", "completedAt": now});
        let event = json!({
            "type": "run.updated",
            "threadId": "a",
            "runId": active["id"],
            "payload": spread(&active, changes),
        });
        world.write(vec![event]).await;

        let after = world.projection("a").await;
        let status = |records: &str, id: &Value| {
            find(list(&after, records), id.as_str()).unwrap()["status"].clone()
        };
        let user = list(&after, "runs")
            .iter()
            .find(|run| run["userMessageId"] == "user")
            .unwrap();
        let (woke, followed) = match deliverable {
            true => ("starting", "queued"),
            false => ("cancelled", "starting"),
        };
        assert_eq!(status("runs", &waking["id"]), woke, "{mode}");
        assert_eq!(user["status"], followed, "{mode}");
        if !deliverable {
            let attempt = status("attempts", &waking["activeAttemptId"]);
            assert_eq!(attempt, "cancelled", "{mode}");
            assert_eq!(status("nodes", &waking["rootNodeId"]), "cancelled");
            assert!(
                !list(&after, "turnItems")
                    .iter()
                    .any(|item| item["runId"] == waking["id"]),
                "{mode}"
            );
        }
        let message = find(list(&after, "messages"), Some("message:wake")).unwrap();
        assert_eq!(message["notification"]["summary"], summary, "{mode}");
    }
}

/// The commands of "keeps a pull request watch its agent started after asking to settle"; the
/// deferred settle is `ThreadManagementService`'s.
#[tokio::test]
async fn an_agents_watch_stays_when_its_run_completes() {
    let world = world().await;
    let fields = json!({
        "type": "message.dispatch",
        "commandId": "send",
        "threadId": "a",
        "messageId": "send",
        "text": "Settle this thread, then watch the pull request.",
        "attachments": [],
        "dispatchMode": {"type": "start_immediately"},
        "createdBy": "user",
        "creationSource": "web",
    });
    world.dispatch(&fields).await.unwrap();
    let run = world.run("a", 1).await;
    world
        .dispatch(&agent_watch("watch", json!({})))
        .await
        .unwrap();
    assert!(watch_of(&world).await.is_object());

    let now = world.iso();
    let changes = json!({"status": "completed", "startedAt": now, "completedAt": now});
    let event = json!({
        "type": "run.updated",
        "threadId": "a",
        "runId": run["id"],
        "payload": spread(&run, changes),
    });
    world.write(vec![event]).await;

    assert!(watch_of(&world).await.is_object());
    assert_eq!(
        world.shell("a").await.unwrap()["settledOverride"],
        Value::Null
    );
}

#[tokio::test]
async fn a_subagent_thread_cannot_watch() {
    let world = world().await;
    let mut thread = world.thread("a").await;
    thread["lineage"]["relationshipToParent"] = json!("subagent");
    let event = json!({"type": "thread.metadata-updated", "threadId": "a", "payload": thread});
    world.write(vec![event]).await;

    let refused = world.refused(&watch("watch", json!({}))).await;

    let refused = refused.cause().map(ToString::to_string).unwrap_or_default();
    assert!(
        refused.ends_with("is a subagent; its parent thread watches pull requests."),
        "{refused}"
    );
}
