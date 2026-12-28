//! What a watch tells about checks, and when it reads them again.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures::future::join;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::fixture::*;
use crate::orchestrator::helpers::{list, spread, text};
use crate::orchestrator::world::{World, message, on};
use crate::provider_session_manager::test_fixture::clock::Latch;
use crate::pull_request_watch_reactor::{PullRequestWatchReactor, WatchFingerprint};

/// "reports only failures after a watch that starts on $label CI".
#[tokio::test]
async fn reports_only_failures_after_the_watch_starts() {
    type Read = (&'static str, &'static str, &'static [&'static str]);
    let cases: [(&str, [Read; 2]); 3] = [
        // Failures from before the watch stay baseline, even with checks still running.
        (
            "failing",
            [("failure", "success", &[]), ("failure", "success", &[])],
        ),
        (
            "failing",
            [
                ("failure", "pending", &[]),
                ("failure", "failure", &["test"]),
            ],
        ),
        // Pending CI had no failure, so one the first read finds landed after the start.
        (
            "pending",
            [
                ("failure", "pending", &["lint"]),
                ("failure", "failure", &["test"]),
            ],
        ),
    ];
    for (at_start, reads) in cases {
        let (world, host) = (world().await, Host::new());
        let link = json!({ "url": url(13), "source": "manual" });
        let link = about(THREAD, 13, "thread.pull-request.link", link);
        world.dispatch(&link).await.unwrap();
        sync_link(&world, THREAD, 13, json!({ "checksState": at_start })).await;
        // A client start, which carries no CI state of its own.
        let start = json!({ "watching": true });
        let start = about(THREAD, 13, "thread.pull-request.watch", start);
        world.dispatch(&start).await.unwrap();

        let reactor = reactor(&world, &host);
        for (index, (lint, test, told)) in reads.into_iter().enumerate() {
            let checks = [check("lint", lint), check("test", test)];
            host.set_detail(json!({ "headSha": "ad70160aaa", "checks": checks }));
            let before = wakes(&world).await.len();
            let minutes = if index > 0 { 10 } else { 0 };
            sweep_after(&world, &reactor, minutes).await;
            let new = &wakes(&world).await[before..];
            assert_eq!(new.len(), usize::from(!told.is_empty()), "{at_start}");
            // The finished section lists every failing check, so only the failed one counts here.
            for name in ["lint", "test"] {
                let is_told = new.iter().any(|wake| {
                    let text = text(wake, "text").unwrap();
                    let failed = text.split("- Every check has finished").next().unwrap();
                    failed.contains(&format!("  - {name}"))
                });
                assert_eq!(is_told, told.contains(&name), "read {index} told {name}");
            }
        }
    }
}

/// "baselines a new watch across restarts and reports later changes".
#[tokio::test]
async fn baselines_a_new_watch_across_restarts() {
    let (world, host) = (watching(&[12]).await, Host::new());
    let on_head = |head_sha: &str| {
        let checks = [required("lint", "success"), required("test", "success")];
        host.set_detail(json!({ "headSha": head_sha, "checks": checks }));
    };
    on_head("ad70160aaa");
    let first = reactor(&world, &host);
    sweep(&world, &first).await;
    assert_eq!(summaries(&world).await, [""; 0]);
    let baseline = watch_of(&world, THREAD).await;
    assert_eq!(baseline["headSha"], "ad70160aaa");
    assert_eq!(baseline["passed"], true);
    assert_eq!(baseline["passedChecks"], json!(["lint", "test"]));
    sweep_after(&world, &first, 10).await;
    assert_eq!(summaries(&world).await, [""; 0]);

    let restarted = reactor(&world, &host);
    sweep(&world, &restarted).await;
    assert_eq!(summaries(&world).await, [""; 0]);

    on_head("bbbbbbbbbb");
    sweep_after(&world, &restarted, 10).await;
    assert_eq!(summaries(&world).await, ["#12: checks passed"]);

    watch(&world, THREAD, 12, false).await;
    watch(&world, THREAD, 12, true).await;
    sweep(&world, &restarted).await;
    assert_eq!(summaries(&world).await, ["#12: checks passed"]);

    on_head("cccccccccc");
    sweep_after(&world, &restarted, 10).await;
    assert_eq!(summaries(&world).await, ["#12: checks passed"; 2]);
}

/// "wakes %s thread once for a pass that changed several of its pull requests".
#[tokio::test]
async fn wakes_a_thread_once_for_a_pass() {
    for busy in [false, true] {
        let (world, host) = (watching(&[12, 13, 14]).await, Host::new());
        if busy {
            let message = message(THREAD, "busy", json!({}));
            world.dispatch(&message).await.unwrap();
            world.running(THREAD, 1).await;
        }
        let with = |status: &'static str| {
            host.answer_detail(move |reference| {
                let head_sha = format!("head{}", reference["number"]);
                let checks = [required("test", status)];
                let changes = json!({ "headSha": head_sha, "checks": checks });
                Ok(detail(reference, changes))
            });
        };
        with("pending");
        let reactor = reactor(&world, &host);
        sweep(&world, &reactor).await;
        with("failure");
        sweep(&world, &reactor).await;
        let told = wakes(&world).await;
        assert_eq!(told.len(), 1, "busy: {busy}");
        let source = &told[0]["notification"]["source"];
        let mut numbers = vec![source["pullRequest"]["number"].as_u64()];
        let others = list(source, "otherPullRequests").iter();
        numbers.extend(others.map(|other| other["number"].as_u64()));
        numbers.sort_unstable();
        assert_eq!(numbers, [Some(12), Some(13), Some(14)]);
        for number in [12, 13, 14] {
            assert_has(&told[0], &format!("#{number}"));
        }
        if !busy {
            continue;
        }

        // A pull request unwatched while the wake waited leaves it; the others still start.
        watch(&world, THREAD, 12, false).await;
        world.ended(THREAD, 1, "completed").await;
        let woken = wakes(&world).await[0].clone();
        assert!(!text(&woken, "text").unwrap().contains("#12"));
        for number in [13, 14] {
            assert_has(&woken, &format!("#{number}"));
        }
        let projection = world.projection(THREAD).await;
        let mut runs = list(&projection, "runs").iter();
        let run = runs.find(|run| run["userMessageId"] == woken["id"]);
        assert_ne!(run.unwrap()["status"], "cancelled");
    }
}

/// `checksPending`: the one answer of both watches.
async fn checks_pending(world: &World) -> Option<bool> {
    let shell = world.shell(THREAD).await.unwrap();
    let links = list(&shell, "pullRequests").iter();
    let answers: Vec<Option<bool>> = links
        .map(|link| link["watch"]["checksPending"].as_bool())
        .collect();
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0], answers[1]);
    answers[0]
}

async fn reopen_checks(world: &World, id: &str) {
    let command = on(
        THREAD,
        "thread.pull-request-watch.checks-reopen",
        json!({ "commandId": format!("reopen:{id}") }),
    );
    world.dispatch(&command).await.unwrap();
}

/// "records when a watched PR's checks finish, unless a push cleared that during the read".
#[tokio::test]
async fn records_when_checks_finish_unless_a_push_cleared_that() {
    // Two watches, as with a stack, so news on both wakes the thread once for both.
    let (world, host) = (watching(&[17, 18]).await, Host::new());
    let with = |e2e: &str| {
        host.set_detail(json!({ "checks": [check("test", "failure"), check("e2e", e2e)] }));
    };
    with("pending");
    let reactor = reactor(&world, &host);
    sweep(&world, &reactor).await;
    assert_eq!(summaries(&world).await, [""; 0]);
    assert_eq!(checks_pending(&world).await, Some(true));
    // A push forgets a running answer too, so a read begun before it cannot settle it.
    reopen_checks(&world, "push-pending").await;
    assert_eq!(checks_pending(&world).await, None);

    with("success");
    sweep_after(&world, &reactor, 10).await;
    assert_eq!(
        summaries(&world).await,
        ["#17: checks finished; #18: checks finished"]
    );
    assert_eq!(checks_pending(&world).await, Some(false));

    // A push clears the answer while a read with news is in flight. That read's answer is the old
    // head's, so the answer stays cleared while its news still wakes the agent.
    let release = Latch::default();
    *host.gate.lock().unwrap() = Some(release.clone());
    let comment = json!({
        "id": "comment-1",
        "kind": "issue-comment",
        "author": { "login": "reviewer", "name": null, "avatarUrl": null },
        "body": "Looks good once CI passes.",
        "createdAt": "2999-01-01T00:00:00.000Z",
        "url": null,
        "path": null,
        "reviewState": null,
    });
    host.answer_activity(move |_| Ok(activity(std::slice::from_ref(&comment))));
    world.advance(10 * MINUTE_MS);
    let reads = host.reads();
    let pushes = async {
        host.has_read(reads + 1).await;
        reopen_checks(&world, "push").await;
        // Another push before the watch read again finds nothing to clear, which is fine.
        reopen_checks(&world, "push-again").await;
        *host.gate.lock().unwrap() = None;
        release.open();
    };
    join(sweep(&world, &reactor), pushes).await;
    assert_eq!(summaries(&world).await.len(), 2);
    assert_eq!(checks_pending(&world).await, None);

    // The next sweep reads it again though nothing on the host changed.
    sweep_after(&world, &reactor, 2).await;
    assert_eq!(checks_pending(&world).await, Some(false));
}

/// "recovers %s watches".
#[tokio::test]
async fn recovers_watches() {
    let run_url = "https://github.com/pingdotgg/t3code/actions/runs/123";
    for (initial, field, owed) in [
        ("pending", "owedChecks", "test"),
        ("action-required", "awaitingApproval", run_url),
    ] {
        let (world, host) = (watching(&[12]).await, Host::new());
        let with = |status: &str| {
            let test = json!({ "url": format!("{run_url}/job/7"), "required": false });
            let test = spread(&check("test", status), test);
            let checks = [required("lint", "success"), test];
            host.set_detail(json!({ "headSha": "ad70160aaa", "checks": checks }));
        };
        with(initial);
        let first = reactor(&world, &host);
        sweep(&world, &first).await;
        sweep_after(&world, &first, 10).await;
        assert_eq!(summaries(&world).await, [""; 0], "{initial}");
        assert_eq!(watch_of(&world, THREAD).await[field], json!([owed]));
        // The fresh reactor reloads the nonempty obligation from the persisted watch.
        let restarted = reactor(&world, &host);
        sweep(&world, &restarted).await;
        assert_eq!(summaries(&world).await, [""; 0], "{initial}");

        // A new watch on the same pull request knows what the last one told, and that its checks
        // were still running. A finished answer may be an older head's, so it reads again.
        watch(&world, THREAD, 12, false).await;
        watch(&world, THREAD, 12, true).await;
        let again = watch_of(&world, THREAD).await;
        let pending = (initial == "pending").then_some(json!(true));
        assert_eq!(again.get("checksPending"), pending.as_ref());
        sweep(&world, &restarted).await;
        assert_eq!(summaries(&world).await, [""; 0], "{initial}");
        assert_eq!(watch_of(&world, THREAD).await[field], json!([owed]));

        with("success");
        sweep_after(&world, &restarted, 10).await;
        assert_eq!(summaries(&world).await, ["#12: checks passed"]);
        sweep_after(&world, &restarted, 10).await;
        assert_eq!(summaries(&world).await, ["#12: checks passed"]);
        assert_eq!(watch_of(&world, THREAD).await["owedChecks"], json!([]));
    }
}

async fn an_hour_of_sweeps(world: &World, reactor: &PullRequestWatchReactor) {
    sweep(world, reactor).await;
    for _ in 0..6 {
        sweep_after(world, reactor, 10).await;
    }
}

/// "wakes once when no checks report on the head, without saying they passed".
#[tokio::test]
async fn wakes_once_when_no_checks_report() {
    let (world, host) = (watching(&[14]).await, Host::new());
    // A docs-only push that path filters keep every workflow off.
    host.set_detail(json!({ "headSha": "6074dd48ff", "checks": [] }));
    let reactor = reactor(&world, &host);
    an_hour_of_sweeps(&world, &reactor).await;
    let told = wakes(&world).await;
    assert_eq!(told.len(), 1, "one wake for a head with no checks");
    let words = text(&told[0], "text").unwrap().to_lowercase();
    let mut words = words.split(|c: char| !c.is_ascii_alphanumeric());
    assert!(!words.any(|word| word.starts_with("pass")));
    assert_ne!(told[0]["notification"]["outcome"], "completed");

    // An empty read on a head whose checks were seen is a failed read, not "no checks".
    let checks = [required("lint", "pending")];
    host.set_detail(json!({ "headSha": "7777777777", "checks": checks }));
    // Without a fingerprint, a quiet pull request is read again only once the reread is due.
    sweep_after(&world, &reactor, 10).await;
    host.set_detail(json!({ "headSha": "7777777777", "checks": [] }));
    an_hour_of_sweeps(&world, &reactor).await;
    assert_eq!(wakes(&world).await.len(), 1);
}

/// "wakes for checks that complete after the no-checks notice on the same head".
#[tokio::test]
async fn wakes_for_checks_after_the_no_checks_notice() {
    let (world, host) = (watching(&[14]).await, Host::new());
    let with = |checks: Value| {
        host.set_detail(json!({ "headSha": "6074dd48ff", "checks": checks }));
    };
    with(json!([]));
    let reactor = reactor(&world, &host);
    sweep(&world, &reactor).await;
    assert_eq!(wakes(&world).await.len(), 0);
    sweep_after(&world, &reactor, 20).await;
    let told = wakes(&world).await;
    assert_eq!(told.len(), 1);
    assert_has(&told[0], "No checks have reported");
    assert_eq!(told[0]["notification"]["outcome"], "updated");

    with(json!([required("lint", "pending")]));
    sweep_after(&world, &reactor, 10).await;
    assert_eq!(wakes(&world).await.len(), 1);

    host.answer_activity(|_| panic!("comments unavailable"));
    with(json!([required("lint", "success")]));
    sweep_after(&world, &reactor, 10).await;
    let told = wakes(&world).await;
    assert_eq!(told.len(), 2);
    assert_eq!(summary(&told[1]), "#14: checks passed");
    assert_has(&told[1], "All 1 required check passed on 6074dd4.");
    assert_eq!(told[1]["notification"]["outcome"], "completed");

    sweep_after(&world, &reactor, 60).await;
    let told = wakes(&world).await;
    assert_eq!(told.len(), 2);
    let is_notice = |wake: &&Value| {
        let text = text(wake, "text").unwrap();
        text.contains("No checks have reported")
    };
    assert_eq!(told.iter().filter(is_notice).count(), 1);
}

/// "reads a quiet head when its no-checks notice comes due (fingerprint: %s)".
#[tokio::test]
async fn reads_a_quiet_head_when_its_notice_comes_due() {
    for is_fingerprinted in [true, false] {
        let (world, host) = (watching(&[14]).await, Host::new());
        // The host reports the same fingerprint throughout, so only the deadline can prompt a read.
        host.answer_fingerprint(
            move |_| Ok(is_fingerprinted.then(|| fingerprint("quiet", "none"))),
        );
        host.set_detail(json!({ "headSha": "6074dd48ff", "checks": [] }));
        let reactor = reactor(&world, &host);
        sweep(&world, &reactor).await;
        sweep_after(&world, &reactor, 10).await;
        assert_eq!(wakes(&world).await.len(), 0);

        sweep_after(&world, &reactor, 6).await;
        let told = wakes(&world).await;
        assert_eq!(told.len(), 1);
        assert_has(&told[0], "No checks have reported");
        assert_has(&told[0], "after 16 minutes");

        // The notice clears the deadline, so the watch returns to its quiet cadence.
        let reads = host.reads();
        sweep_after(&world, &reactor, 2).await;
        assert_eq!(host.reads(), reads);
        assert_eq!(wakes(&world).await.len(), 1);
    }
}

/// "rereads pending checks only on a fingerprint change when it covers them (covers: %s)".
#[tokio::test]
async fn rereads_pending_checks_only_on_a_fingerprint_change() {
    for covers_detail in [true, false] {
        let (world, host) = (world().await, Host::new());
        let link = "https://gitlab.com/acme/web/-/merge_requests/15";
        let start = json!({
            "host": "gitlab.com",
            "repository": "acme/web",
            "watching": true,
            "link": { "url": link, "source": "agent" },
        });
        let start = about(THREAD, 15, "thread.pull-request.watch", start);
        world.dispatch(&start).await.unwrap();
        let with = |status: &'static str| {
            host.answer_fingerprint(move |_| {
                Ok(Some(WatchFingerprint {
                    covers_detail,
                    ..fingerprint(status, "none")
                }))
            });
        };
        with("running");
        host.set_detail(json!({ "checks": [required("lint", "pending")] }));
        let reactor = reactor(&world, &host);
        sweep(&world, &reactor).await;
        sweep_after(&world, &reactor, 2).await;
        assert_eq!(host.reads(), if covers_detail { 1 } else { 2 });

        with("passed");
        sweep_after(&world, &reactor, 2).await;
        assert_eq!(host.reads(), if covers_detail { 2 } else { 3 });
    }
}

/// "persists each merge queue removal wake across reactor restarts".
#[tokio::test]
async fn persists_each_merge_queue_removal_across_restarts() {
    let (world, host) = (watching(&[7]).await, Host::new());
    host.answer_fingerprint(|_| Ok(Some(fingerprint("green", "none"))));
    host.set_detail(json!({ "checks": [check("lint", "success")] }));
    let first = reactor(&world, &host);
    sweep(&world, &first).await;
    let removed = |id: &'static str| {
        host.answer_fingerprint(move |_| Ok(Some(fingerprint(id, "none"))));
        host.set_detail(json!({
            "checks": [check("lint", "success")],
            "mergeQueueRemoval": {
                "id": id,
                "removedAt": "2000-01-01T00:00:00Z",
                "reason": "Required checks failed",
            },
        }));
    };
    removed("first");
    sweep(&world, &first).await;
    let recorded = watch_of(&world, THREAD).await;
    assert_eq!(recorded["mergeQueueRemovalId"], "first");
    let restarted = reactor(&world, &host);
    sweep(&world, &restarted).await;
    removed("second");
    sweep(&world, &restarted).await;
    sweep(&world, &restarted).await;

    let mut removals = wakes(&world).await;
    removals.retain(|wake| summary(wake) == "#7: removed from merge queue");
    assert_eq!(removals.len(), 2);
    for wake in &removals {
        assert_eq!(wake["notification"]["outcome"], "failed");
        assert_has(wake, "Required checks failed");
    }
    let recorded = watch_of(&world, THREAD).await;
    assert_eq!(recorded["mergeQueueRemovalId"], "second");
}

#[tokio::test]
async fn asks_every_fingerprint_once_per_sweep() {
    let (world, host) = (watching(&[21, 22, 23]).await, Host::new());
    let asked = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&asked);
    host.answer_fingerprint(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(Some(fingerprint("steady", "none")))
    });
    let reactor = reactor(&world, &host);
    sweep(&world, &reactor).await;
    assert_eq!((asked.load(Ordering::SeqCst), host.reads()), (3, 3));
    sweep_after(&world, &reactor, 2).await;
    assert_eq!((asked.load(Ordering::SeqCst), host.reads()), (6, 3));
}
