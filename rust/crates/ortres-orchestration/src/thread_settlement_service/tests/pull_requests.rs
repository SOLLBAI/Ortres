//! How often a pull request is read again, and which threads a merge of one settles.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::{Value, json};

use super::fixture::{
    DAY_MS, Harness, MINUTE_MS, Options, SummaryCall, SummaryHook, answers_branch, answers_summary,
    at_now, background_ended, from_now, make_branch_pull_request, make_pull_request_summary,
    make_thread, merged, merged_link, opens_on_dispatch, reference, settings,
};
use crate::provider_session_manager::test_fixture::clock::{Latch, settle};

const RECENT: &str = "2026-08-27T00:00:00.000Z";

/// An open pull request that has been quiet for two days.
fn quiet_summary(call: &SummaryCall) -> Value {
    merged(
        make_pull_request_summary(&call.reference, "open"),
        json!({ "updatedAt": from_now(-2 * DAY_MS) }),
    )
}

#[tokio::test]
async fn reads_a_quiet_open_branch_pull_request_every_5_minutes() {
    let harness = Harness::started(Options {
        pull_request_summary: answers_summary(quiet_summary),
        ..at_now(vec![make_thread(
            "active-branch",
            json!({
                "branch": "feature",
                "latestUserMessageAt": RECENT,
                "branchPullRequest": reference("owner/repository", 42),
            }),
        )])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.summary_calls().len(), 1);

    for _ in 0..4 {
        harness.minute_sweep().await;
    }
    assert_eq!(world.summary_calls().len(), 1);

    harness.minute_sweep().await;
    assert_eq!(world.summary_calls().len(), 2);

    // An app merge the host completes later sends only a refresh; reads stay on the minute
    // cadence while the pull request still reads open.
    world.publish_refresh();
    for expected in [3, 4] {
        harness.minute_sweep().await;
        assert_eq!(world.summary_calls().len(), expected);
    }
}

async fn a_merge_rereads_a_quiet_pull_request_next_sweep(merge_during_read: bool) {
    let thread = make_thread(
        "busy-branch",
        json!({
            "branch": "feature",
            "latestUserMessageAt": RECENT,
            "branchPullRequest": reference("owner/repository", 42),
        }),
    );
    let started = Latch::default();
    let release = Latch::default();
    if !merge_during_read {
        release.open();
    }
    let summary: SummaryHook = {
        let (started, release) = (started.clone(), release.clone());
        Arc::new(move |call: SummaryCall| {
            let (started, release) = (started.clone(), release.clone());
            async move {
                started.open();
                release.wait().await;
                Ok::<_, Value>(quiet_summary(&call))
            }
            .boxed()
        })
    };
    let harness = Harness::new(Options {
        pull_request_summary: Some(summary),
        ..at_now(vec![thread.clone()])
    })
    .await;
    let world = &harness.world;
    harness.service.start().await.unwrap();
    world.activation.open();
    world.snapshot_reads.take().await;
    started.wait().await;
    if !merge_during_read {
        harness.service.drain().await;
    }
    assert_eq!(world.summary_calls().len(), 1);

    world.set_threads(Vec::new());
    world.publish_merge();
    world.snapshot_reads.take().await;
    release.open();
    harness.service.drain().await;

    world.set_threads(vec![thread]);
    world.clock.adjust(MINUTE_MS).await;
    harness.next_sweep().await;
    assert_eq!(world.summary_calls().len(), 2);
}

#[tokio::test]
async fn a_merge_after_a_quiet_pull_requests_read_while_its_thread_is_not_a_candidate_rereads_it_next_sweep()
 {
    a_merge_rereads_a_quiet_pull_request_next_sweep(false).await;
}

#[tokio::test]
async fn a_merge_during_a_quiet_pull_requests_read_while_its_thread_is_not_a_candidate_rereads_it_next_sweep()
 {
    a_merge_rereads_a_quiet_pull_request_next_sweep(true).await;
}

#[tokio::test]
async fn rereads_a_branch_without_a_pull_request_less_often_the_longer_its_thread_idles() {
    let recent = make_thread(
        "recent-branch",
        json!({
            "branch": "recent-feature",
            "latestUserMessageAt": from_now(-30 * MINUTE_MS),
        }),
    );
    let old = make_thread(
        "old-branch",
        json!({ "branch": "old-feature", "latestUserMessageAt": from_now(-2 * DAY_MS) }),
    );
    let harness = Harness::started(at_now(vec![recent, old])).await;
    let world = &harness.world;
    for _ in 1..=29 {
        harness.minute_sweep().await;
    }
    assert_eq!(
        world.sorted_branches(),
        vec!["old-feature", "recent-feature"]
    );

    harness.minute_sweep().await;
    assert_eq!(
        world.sorted_branches(),
        vec!["old-feature", "recent-feature", "recent-feature"]
    );

    // Work ending in the thread reads its branch at once.
    world.publish_event(background_ended(
        "event:old-branch:run-ended",
        "old-branch",
        "run:old-branch",
    ));
    harness.next_sweep().await;
    assert_eq!(
        world.sorted_branches(),
        vec![
            "old-feature",
            "old-feature",
            "recent-feature",
            "recent-feature",
        ]
    );
}

#[tokio::test]
async fn a_sweep_looks_up_a_few_branches_without_a_pull_request_not_every_one() {
    let branches: Vec<String> = (0..10).map(|index| format!("idle-{index}")).collect();
    let threads = (0_i64..)
        .zip(&branches)
        .map(|(index, branch)| {
            make_thread(
                branch,
                json!({
                    "branch": branch,
                    "latestUserMessageAt": from_now(-(index + 10) * MINUTE_MS),
                }),
            )
        })
        .collect();
    let harness = Harness::started(at_now(threads)).await;
    let world = &harness.world;
    // The most recently active first, then the rest in turn, each once.
    assert_eq!(
        world.sorted_branches(),
        vec!["idle-0", "idle-1", "idle-2", "idle-3"]
    );
    for _ in 1..=5 {
        harness.minute_sweep().await;
    }
    assert_eq!(world.sorted_branches(), branches);
}

#[tokio::test]
async fn a_merged_branch_pr_that_cannot_settle_its_thread_rereads_no_git_state() {
    let harness = Harness::started(Options {
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": null }))),
        branch_pull_request: answers_branch(|_| {
            Ok(Some(merged(
                make_branch_pull_request("merged"),
                json!({ "mergedAt": RECENT }),
            )))
        }),
        ..at_now(vec![make_thread(
            "worked-after-merge",
            json!({
                "branch": "merged-feature",
                "latestResumingMessageAt": "2026-08-28T06:00:00.000Z",
            }),
        )])
    })
    .await;
    let world = &harness.world;
    harness.minute_sweep().await;

    let calls = world.branch_calls();
    assert_eq!(calls.len(), 2);
    // `readsFreshGitState`.
    let fresh_reads = calls
        .iter()
        .filter(|call| {
            call.options.refresh || call.options.fresh_git_state || call.options.confirm_terminal
        })
        .count();
    assert_eq!(fresh_reads, 0);
    assert_eq!(world.commands(), Vec::<Value>::new());
}

#[tokio::test]
async fn a_remembered_merged_branch_pr_settles_only_after_fresh_git_state_agrees() {
    let fresh_state = Arc::new(Mutex::new("open"));
    let read = Arc::clone(&fresh_state);
    let harness = Harness::started(Options {
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": null }))),
        branch_pull_request: answers_branch(move |call| {
            let options = call.options;
            let is_fresh = options.refresh || options.fresh_git_state || options.confirm_terminal;
            let state = if is_fresh {
                *read.lock().unwrap()
            } else {
                "merged"
            };
            Ok(Some(make_branch_pull_request(state)))
        }),
        ..at_now(vec![make_thread(
            "merged-branch",
            json!({ "branch": "merged-feature" }),
        )])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.commands(), Vec::<Value>::new());

    *fresh_state.lock().unwrap() = "merged";
    harness.minute_sweep().await;

    assert_eq!(world.settled_ids(), vec!["merged-branch"]);
}

#[tokio::test]
async fn a_merge_does_not_settle_threads_linked_to_an_unrelated_pull_request() {
    let settled = Latch::default();
    let started = Latch::default();
    let release = Latch::default();
    let count = Arc::new(AtomicUsize::new(0));
    let summary: SummaryHook = {
        let (started, release) = (started.clone(), release.clone());
        Arc::new(move |call: SummaryCall| {
            let is_third = count.fetch_add(1, Ordering::SeqCst) == 2;
            let (started, release) = (started.clone(), release.clone());
            async move {
                if is_third {
                    started.open();
                    release.wait().await;
                }
                Ok::<_, Value>(make_pull_request_summary(&call.reference, "open"))
            }
            .boxed()
        })
    };
    let linked = |id: &str, number: u64| {
        make_thread(
            id,
            json!({
                "latestUserMessageAt": RECENT,
                "linkedPullRequest": reference("owner/repository", number),
            }),
        )
    };
    let harness = Harness::started(Options {
        pull_request_summary: Some(summary),
        on_dispatch: opens_on_dispatch(&settled),
        ..at_now(vec![
            linked("merged-in-app", 42),
            linked("unrelated-linked", 99),
        ])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.commands(), Vec::<Value>::new());

    world.publish_merge();
    started.wait().await;
    settled.wait().await;
    release.open();
    harness.service.drain().await;
    // The merge's own sweep is not one `drain` waits for.
    settle().await;

    assert_eq!(world.settled_ids(), vec!["merged-in-app"]);
    let mut numbers: Vec<u64> = world
        .summary_calls()
        .iter()
        .map(|call| call.reference["number"].as_u64().unwrap())
        .collect();
    numbers.sort_unstable();
    assert_eq!(numbers, vec![42, 99, 99]);
}

#[tokio::test]
async fn a_merge_does_not_settle_a_local_thread_on_the_branch_of_another_threads_pr() {
    let merged_at = from_now(0);
    let owner = make_thread(
        "pr-owner",
        json!({
            "branch": "feature",
            "pullRequests": [merged_link("2026-08-20T00:00:00.000Z", &merged_at)],
        }),
    );
    let local = |id: &str, linked: Value| {
        let thread = make_thread(
            id,
            json!({ "branch": "feature", "createdAt": RECENT, "latestUserMessageAt": RECENT }),
        );
        merged(thread, linked)
    };
    let cached = reference("owner/repository", 42);
    let sibling = local("local-sibling", json!({}));
    let cached_sibling = local("cached-sibling", json!({ "branchPullRequest": cached }));
    let legacy_owner = local("legacy-owner", json!({ "linkedPullRequest": cached }));
    let harness = Harness::started(Options {
        settings: Some(settings(json!({
            "sidebarAutoSettleOnMerge": true,
            "sidebarAutoSettleAfterDays": null,
        }))),
        branch_pull_request: answers_branch(|_| Ok(Some(make_branch_pull_request("merged")))),
        ..at_now(vec![owner, sibling, legacy_owner, cached_sibling])
    })
    .await;
    let world = &harness.world;
    world.publish_merge();
    harness.next_sweep().await;
    settle().await;

    let mut settled = world.settled_ids();
    settled.sort();
    settled.dedup();
    assert_eq!(settled, vec!["legacy-owner", "pr-owner"]);
}

#[tokio::test]
async fn an_archived_threads_pull_request_does_not_settle_a_local_thread_on_its_branch() {
    let merged_at = from_now(0);
    let owner = make_thread(
        "archived-owner",
        json!({
            "branch": "feature",
            "archivedAt": "2026-08-29T00:00:00.000Z",
            "pullRequests": [merged_link("2026-08-20T00:00:00.000Z", &merged_at)],
        }),
    );
    let sibling = make_thread(
        "local-sibling",
        json!({ "branch": "feature", "createdAt": RECENT, "latestUserMessageAt": RECENT }),
    );
    let harness = Harness::started(Options {
        settings: Some(settings(json!({
            "sidebarAutoSettleOnMerge": true,
            "sidebarAutoSettleAfterDays": null,
        }))),
        branch_pull_request: answers_branch(|_| Ok(Some(make_branch_pull_request("merged")))),
        ..at_now(vec![owner, sibling])
    })
    .await;
    let world = &harness.world;
    world.publish_merge();
    harness.next_sweep().await;
    settle().await;

    assert_eq!(world.commands(), Vec::<Value>::new());
}
