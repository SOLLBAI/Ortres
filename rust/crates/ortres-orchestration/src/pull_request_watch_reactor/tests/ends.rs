//! How a watch ends: with its pull request, with the reads of it, and with its own limit.

use std::sync::atomic::Ordering;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::fixture::*;
use crate::orchestrator::helpers::{list, spread};
use crate::orchestrator::world::create;
use crate::provider_session_manager::test_fixture::clock::Latch;
use crate::pull_request_watch::PULL_REQUEST_WATCH_WAKE_LIMIT;
use crate::pull_request_watch_reactor::{PullRequestWatchReactor, PullRequestWatchServices};

/// "handles repeated host read failures: $reason (activity fails: $activityFails)".
#[tokio::test]
async fn handles_repeated_host_read_failures() {
    for (reason, activity_fails) in [
        ("failed", false),
        ("not-found", false),
        ("failed", true),
        ("not-found", true),
        ("forbidden", true),
        ("cli-unauthenticated", false),
    ] {
        let (world, host) = (watching(&[8]).await, Host::new());
        host.set_detail(json!({ "checks": [required("test", "pending")] }));
        let reactor = reactor(&world, &host);
        sweep(&world, &reactor).await;
        assert_eq!(summaries(&world).await, [""; 0], "{reason}");

        if activity_fails {
            host.answer_activity(|_| Err(operation_error("failed")));
        }
        for pass in 0..15 {
            let is_generic = reason == "failed" && (pass == 0 || (2..=8).contains(&pass));
            host.answer_detail(move |_| {
                assert!(!is_generic, "host read failed");
                Err(match reason {
                    "cli-unauthenticated" => json!({
                        "_tag": "PullRequestUnavailableError",
                        "reason": reason,
                        "message": "GitHub is not set up. Run `gh auth login`.",
                        "cause": { "message": "private subprocess output" },
                    }),
                    _ => operation_error(reason),
                })
            });
            sweep_after(&world, &reactor, 2).await;
        }

        let watch = watch_of(&world, THREAD).await;
        if reason != "failed" {
            assert_eq!(watch, Value::Null, "{reason}");
            let stopped = wakes(&world).await;
            let is_unusable = reason == "cli-unauthenticated";
            let expected = if is_unusable {
                "#8: stopped watching, host not set up on the server"
            } else {
                "#8: stopped watching, could not read it"
            };
            assert_eq!(summaries(&world).await, [expected]);
            if is_unusable {
                assert_has(&stopped[0], "Run `gh auth login`.");
                assert!(!stopped[0].to_string().contains("private subprocess output"));
            }
            continue;
        }
        assert!(watch.is_object());
        assert_eq!(summaries(&world).await, [""; 0]);
        host.set_detail(json!({ "checks": [required("test", "success")] }));
        host.answer_activity(|_| Ok(activity(&[])));
        sweep(&world, &reactor).await;
        assert_eq!(summaries(&world).await, ["#8: checks passed"]);
        sweep_after(&world, &reactor, 10).await;
        assert_eq!(summaries(&world).await, ["#8: checks passed"]);
    }
}

/// "wakes once when a watched pull request merges, naming the merge commit".
#[tokio::test]
async fn wakes_once_when_a_watched_pull_request_merges() {
    let (world, host) = (watching(&[15]).await, Host::new());
    host.set_detail(json!({
        "state": "merged",
        "mergedAt": "2026-10-02T12:00:00.000Z",
        "mergeCommitSha": "3b2f958603a51d8c42c4ede02eee7b8cb310b2d9",
        "mergedBy": { "login": "juliusmarminge", "name": null, "avatarUrl": null },
    }));
    let reactor = reactor(&world, &host);
    sweep(&world, &reactor).await;
    sweep_after(&world, &reactor, 10).await;

    assert_eq!(watch_of(&world, THREAD).await, Value::Null);
    assert_eq!(summaries(&world).await, ["#15: merged, stopped watching"]);
    let wakes = wakes(&world).await;
    assert_has(&wakes[0], "merged into main by juliusmarminge as 3b2f958");
}

/// "ends a watch without a wake when the thread's own agent merged it ($name)".
#[tokio::test]
async fn ends_a_watch_without_a_wake_when_the_agent_merged_it() {
    let failure = "GraphQL: Pull request is not mergeable\n<exited with exit code 1>";
    for (status, result, is_own) in [
        // The agent's merge of #19 needs no wake, but its command did not close #20.
        ("completed", json!({}), true),
        // A merge command that failed ended nothing itself.
        ("failed", json!({}), false),
        ("completed", json!({ "exitCode": 1 }), false),
        ("completed", json!({ "output": failure }), false),
    ] {
        let (world, host) = (watching(&[19, 20]).await, Host::new());
        // Reads of an open pull request are slow, so the first sweep outlasts the merge.
        let release = Latch::default();
        *host.gate.lock().unwrap() = Some(release.clone());
        // A fingerprint that never changes, so only a forced read sees an end.
        host.answer_fingerprint(|_| Ok(Some(fingerprint("steady", ""))));
        let (engine, listings) = (Engine::of(&world), Listings::of(&world));
        let reactor = PullRequestWatchReactor::new(PullRequestWatchServices {
            orchestrator: engine.clone(),
            projections: listings.clone(),
            ..services(&world, &host)
        });
        let command = |status: &str, result: Value| {
            let item = json!({
                "id": "item:merge",
                "status": status,
                "type": "command_execution",
                "input": "gh pr merge 19 --squash",
            });
            let event = json!({
                "type": "turn-item.updated",
                "threadId": THREAD,
                "payload": spread(&item, result),
            });
            engine.events.send(event).unwrap();
        };
        reactor.start();
        // The first sweep has read both as open, and has not recorded that yet.
        host.has_read(2).await;

        // While the agent merges #19, someone else closes #20.
        command("running", json!({}));
        host.answer_detail(|reference| {
            let is_own = reference["number"] == 19;
            let state = if is_own { "merged" } else { "closed" };
            Ok(detail(reference, json!({ "state": state })))
        });
        *host.gate.lock().unwrap() = None;
        // The command's end reads the thread's watches in full, after that sweep.
        command(status, result.clone());
        until(|| listings.of_one.load(Ordering::SeqCst) == 1).await;
        assert_eq!(host.reads(), 2);
        release.open();
        host.has_read(4).await;
        // A sweep waits for that read to finish.
        sweep(&world, &reactor).await;

        let shell = world.shell(THREAD).await.unwrap();
        let mut links = list(&shell, "pullRequests").iter();
        assert!(links.all(|link| link.get("watch").is_none()), "{result}");
        let mut told = summaries(&world).await;
        told.sort_unstable();
        let mut expected = vec!["#20: closed, stopped watching"];
        if !is_own {
            expected.insert(0, "#19: merged, stopped watching");
        }
        assert_eq!(told, expected, "{status} {result}");
    }
}

/// "a pull request closed, reopened, and then merged wakes once for each end".
#[tokio::test]
async fn wakes_once_for_each_end() {
    let (world, host) = (watching(&[16]).await, Host::new());
    let in_state = |state: &str| {
        let checks = [check("lint", "pending")];
        host.set_detail(json!({ "state": state, "checks": checks }));
    };
    in_state("closed");
    let reactor = reactor(&world, &host);
    sweep(&world, &reactor).await;
    assert_eq!(summaries(&world).await, ["#16: closed, stopped watching"]);
    assert_eq!(watch_of(&world, THREAD).await, Value::Null);

    // Reopening does not restart the watch; the agent was told to watch again.
    in_state("open");
    watch(&world, THREAD, 16, true).await;
    sweep_after(&world, &reactor, 10).await;
    assert!(watch_of(&world, THREAD).await.is_object());
    assert_eq!(summaries(&world).await, ["#16: closed, stopped watching"]);

    // The link's own sync can see the merge before the watch reads it.
    in_state("merged");
    let merged = json!({ "state": "merged", "mergedAt": "2026-10-02T12:30:00.000Z" });
    sync_link(&world, THREAD, 16, merged).await;
    sweep_after(&world, &reactor, 10).await;
    assert_eq!(
        summaries(&world).await,
        [
            "#16: closed, stopped watching",
            "#16: merged, stopped watching"
        ]
    );
    assert_eq!(watch_of(&world, THREAD).await, Value::Null);
}

/// "wakes from a merged snapshot when the host cannot be read ($name)".
#[tokio::test]
async fn wakes_from_a_merged_snapshot_when_the_host_cannot_be_read() {
    // A transport failure, which an open pull request's watch outlasts, and a rate limit, which
    // pauses the watch before its detail read.
    for reason in ["failed", "rate-limited"] {
        let (world, host) = (watching(&[8]).await, Host::new());
        // Another thread watches the same pull request, before its own link syncs.
        world.dispatch(&create("b", json!({}))).await.unwrap();
        watch(&world, "b", 8, true).await;
        let merged = json!({ "state": "merged", "mergedAt": "2026-10-02T12:30:00.000Z" });
        sync_link(&world, THREAD, 8, merged).await;
        if reason == "rate-limited" {
            host.answer_fingerprint(move |_| Err(operation_error(reason)));
        }
        host.answer_detail(move |_| Err(operation_error(reason)));
        host.answer_activity(move |_| Err(operation_error(reason)));
        let reactor = reactor(&world, &host);
        sweep(&world, &reactor).await;
        sweep_after(&world, &reactor, 10).await;

        assert_eq!(watch_of(&world, THREAD).await, Value::Null, "{reason}");
        assert!(watch_of(&world, "b").await.is_object(), "{reason}");
        assert_eq!(summaries(&world).await, ["#8: merged, stopped watching"]);
        assert_has(&wakes(&world).await[0], "merged into main, so");
    }
}

/// "ends a watch on a closed pull request whose activity cannot be read".
#[tokio::test]
async fn ends_a_watch_on_a_closed_pull_request_whose_activity_cannot_be_read() {
    let (world, host) = (watching(&[8]).await, Host::new());
    host.set_detail(json!({ "state": "closed" }));
    host.answer_activity(|_| panic!("host unreachable"));
    sweep(&world, &reactor(&world, &host)).await;
    assert_eq!(watch_of(&world, THREAD).await, Value::Null);
    assert_eq!(summaries(&world).await, ["#8: closed, stopped watching"]);
}

/// "a watch that ends on the comment limit keeps what its last pass saw".
#[tokio::test]
async fn a_watch_that_ends_on_the_comment_limit_keeps_what_it_saw() {
    let (world, host) = (watching(&[13]).await, Host::new());
    let started = watch_of(&world, THREAD).await;
    let told = json!({
        "headSha": "abc1234def",
        "passed": true,
        "passedChecks": ["lint"],
        "wakes": PULL_REQUEST_WATCH_WAKE_LIMIT - 1,
    });
    let fields = json!({ "startedAt": started["startedAt"], "watch": spread(&started, told) });
    let sync = about(THREAD, 13, "thread.pull-request-watch.sync", fields);
    world.dispatch(&sync).await.unwrap();

    host.set_detail(json!({ "checks": [required("lint", "pending")] }));
    let comment = json!({
        "id": "reviewer-comment",
        "kind": "issue-comment",
        "author": { "login": "reviewer", "name": null, "avatarUrl": null },
        "body": "One more thing.",
        "createdAt": world.iso(),
        "url": "https://github.com/pingdotgg/t3code/pull/13#comment",
        "path": null,
        "reviewState": null,
    });
    host.answer_activity(move |_| Ok(activity(std::slice::from_ref(&comment))));
    let reactor = reactor(&world, &host);
    sweep(&world, &reactor).await;
    let link = world.shell(THREAD).await.unwrap()["pullRequests"][0].take();
    assert_eq!(link.get("watch"), None);
    assert_eq!(link["endedWatch"]["passed"], false);
    let ended = "#13: new comments, stopped watching";
    assert_eq!(summaries(&world).await, [ended]);

    host.set_detail(json!({ "checks": [required("lint", "success")] }));
    world.advance(10 * MINUTE_MS);
    watch(&world, THREAD, 13, true).await;
    sweep(&world, &reactor).await;
    // The pass was told on this commit before the watch ended.
    assert_eq!(summaries(&world).await, [ended]);
}

#[tokio::test]
async fn a_stopped_watch_is_not_read_again() {
    let (world, host) = (watching(&[7]).await, Host::new());
    let reactor = reactor(&world, &host);
    sweep(&world, &reactor).await;
    assert_eq!(host.reads(), 1);
    watch(&world, THREAD, 7, false).await;
    sweep_after(&world, &reactor, 10).await;
    assert_eq!(host.reads(), 1);
}

#[tokio::test]
async fn a_merge_while_no_reactor_ran_wakes_once() {
    let (world, host) = (watching(&[15]).await, Host::new());
    sweep(&world, &reactor(&world, &host)).await;
    let before = summaries(&world).await;
    host.set_detail(json!({ "state": "merged", "mergedAt": "2026-10-02T12:00:00.000Z" }));
    for _ in 0..2 {
        sweep_after(&world, &reactor(&world, &host), 10).await;
        let told = summaries(&world).await;
        assert_eq!(
            told[before.len()..].to_vec(),
            ["#15: merged, stopped watching"]
        );
    }
}
