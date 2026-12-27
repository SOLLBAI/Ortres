//! Where a branch is looked up, and what merges and events settle while a lookup is slow.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::{Value, json};

use super::fixture::{
    BranchCall, BranchHook, DAY_MS, Harness, NOW, Options, answers_branch, answers_summary, at_now,
    background_ended, default_project, domain_event, from_now, make_branch_pull_request,
    make_pull_request_summary, make_thread, merged, opens_on_dispatch, reference,
    synced_merged_link,
};
use crate::provider_session_manager::test_fixture::clock::Latch;

const RECENT: &str = "2026-08-27T00:00:00.000Z";

#[tokio::test]
async fn looks_up_a_branch_in_its_worktree_only_while_the_worktree_has_git() {
    let harness = Harness::started(Options {
        existing_worktree_paths: vec![
            "/worktrees/linked",
            "/worktrees/linked/.git",
            "/worktrees/emptied",
        ],
        ..at_now(vec![
            make_thread(
                "linked-worktree",
                json!({
                    "branch": "linked",
                    "worktreePath": "/worktrees/linked",
                    "latestUserMessageAt": RECENT,
                }),
            ),
            // A folder that outlived its .git makes git fail with not_a_repository.
            make_thread(
                "emptied-worktree",
                json!({
                    "branch": "emptied",
                    "worktreePath": "/worktrees/emptied",
                    "latestUserMessageAt": RECENT,
                }),
            ),
        ])
    })
    .await;
    let mut cwd_by_branch: Vec<(String, String)> = harness
        .world
        .branch_calls()
        .into_iter()
        .map(|call| (call.branch, call.cwd))
        .collect();
    cwd_by_branch.sort();
    cwd_by_branch.dedup();
    let expected = [
        ("emptied", "/workspace/project"),
        ("linked", "/worktrees/linked"),
    ]
    .map(|(branch, cwd)| (branch.to_owned(), cwd.to_owned()));
    assert_eq!(cwd_by_branch, expected.to_vec());
}

#[tokio::test]
async fn does_not_settle_a_thread_whose_worktree_cannot_be_checked() {
    let project = merged(
        default_project(),
        json!({
            "repositoryIdentity": {
                "canonicalKey": "example.test/owner/repository",
                "locator": {
                    "source": "git-remote",
                    "remoteName": "origin",
                    "remoteUrl": "https://example.test/owner/repository.git",
                },
                "provider": "github",
                "owner": "owner",
                "name": "repository",
            },
        }),
    );
    let harness = Harness::started(Options {
        projects: Some(vec![project]),
        existing_worktree_paths: vec!["/worktrees/readable", "/worktrees/readable/.git"],
        unreadable_paths: vec![
            "/worktrees/unreadable/.git",
            "/worktrees/unreadable-linked/.git",
        ],
        pull_request_summary: answers_summary(|call| {
            let summary = make_pull_request_summary(&call.reference, "merged");
            merged(summary, json!({ "mergedAt": NOW }))
        }),
        branch_pull_request: answers_branch(|call| {
            assert!(
                !call.cwd.starts_with("/worktrees/unreadable"),
                "git: permission denied"
            );
            Ok(Some(make_branch_pull_request("merged")))
        }),
        ..at_now(vec![
            make_thread(
                "unreadable-worktree",
                json!({
                    "branch": "unreadable",
                    "worktreePath": "/worktrees/unreadable",
                    "latestUserMessageAt": RECENT,
                }),
            ),
            // A merged linked pull request still needs the branch recheck before settling.
            make_thread(
                "unreadable-linked-worktree",
                json!({
                    "branch": "feature",
                    "worktreePath": "/worktrees/unreadable-linked",
                    "latestUserMessageAt": RECENT,
                    "linkedPullRequest": reference("owner/repository", 41),
                }),
            ),
            make_thread(
                "readable-worktree",
                json!({
                    "branch": "readable",
                    "worktreePath": "/worktrees/readable",
                    "latestUserMessageAt": RECENT,
                }),
            ),
        ])
    })
    .await;
    assert_eq!(harness.world.settled_ids(), vec!["readable-worktree"]);
}

/// A `branchPullRequest` whose first read answers an open pull request, and whose later reads do
/// the same only once `release` opens.
fn slow_after_first(
    count: &Arc<AtomicUsize>,
    started: &Latch,
    release: &Latch,
) -> Option<BranchHook> {
    let (count, started, release) = (Arc::clone(count), started.clone(), release.clone());
    Some(Arc::new(move |_: BranchCall| {
        let is_first = count.fetch_add(1, Ordering::SeqCst) == 0;
        let (started, release) = (started.clone(), release.clone());
        async move {
            if !is_first {
                started.open();
                release.wait().await;
            }
            Ok::<_, Value>(Some(make_branch_pull_request("open")))
        }
        .boxed()
    }))
}

#[tokio::test]
async fn reevaluates_immediately_after_a_pull_request_merge() {
    let started = Latch::default();
    let release = Latch::default();
    let settled = Latch::default();
    let count = Arc::new(AtomicUsize::new(0));
    let harness = Harness::started(Options {
        branch_pull_request: slow_after_first(&count, &started, &release),
        on_dispatch: opens_on_dispatch(&settled),
        ..at_now(vec![
            make_thread(
                "merged-in-app",
                json!({
                    "latestUserMessageAt": RECENT,
                    "linkedPullRequest": reference("Owner/Repository", 42),
                }),
            ),
            make_thread(
                "slow-periodic-lookup",
                json!({ "branch": "another-feature", "latestUserMessageAt": RECENT }),
            ),
        ])
    })
    .await;
    let world = &harness.world;
    world.update_settings(json!({ "sidebarAutoSettleAfterDays": 4 }));
    started.wait().await;

    world.publish_merge();
    settled.wait().await;

    assert_eq!(world.settled_ids(), vec!["merged-in-app"]);
    release.open();
    harness.service.drain().await;
}

#[tokio::test]
async fn settles_a_merged_thread_when_its_background_work_ends_during_a_slow_full_sweep() {
    let started = Latch::default();
    let release = Latch::default();
    let settled = Latch::default();
    let count = Arc::new(AtomicUsize::new(0));
    let waiting = make_thread(
        "waiting-on-subagent",
        json!({
            "pullRequests": [synced_merged_link("2026-08-20T00:00:00.000Z")],
            "pendingBackgroundTasks": [
                { "taskId": "child", "kind": "subagent", "description": "Review" },
            ],
        }),
    );
    let slow = make_thread(
        "slow-periodic-lookup",
        json!({ "branch": "another-feature", "latestUserMessageAt": RECENT }),
    );
    let harness = Harness::started(Options {
        branch_pull_request: slow_after_first(&count, &started, &release),
        on_dispatch: opens_on_dispatch(&settled),
        ..at_now(vec![waiting.clone(), slow.clone()])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.commands(), Vec::<Value>::new());
    world.update_settings(json!({ "sidebarAutoSettleAfterDays": 4 }));
    started.wait().await;

    world.set_threads(vec![
        merged(waiting, json!({ "pendingBackgroundTasks": [] })),
        slow,
    ]);
    world.publish_event(background_ended(
        "event:background-ended",
        "waiting-on-subagent",
        "run:waiting",
    ));
    settled.wait().await;

    assert_eq!(world.settled_ids(), vec!["waiting-on-subagent"]);
    release.open();
    harness.service.drain().await;
}

#[tokio::test]
async fn settles_a_stopped_thread_while_another_threads_lookup_is_slow() {
    let started = Latch::default();
    let release = Latch::default();
    let settled = Latch::default();
    let count = Arc::new(AtomicUsize::new(0));
    let slow = make_thread(
        "slow-lookup",
        json!({ "branch": "feature", "latestUserMessageAt": RECENT }),
    );
    let merged_thread = make_thread(
        "merged",
        json!({
            "latestUserMessageAt": RECENT,
            "pullRequests": [synced_merged_link(RECENT)],
            "pendingBackgroundTasks": [
                { "taskId": "child", "kind": "subagent", "description": "Review" },
            ],
        }),
    );
    let harness = Harness::started(Options {
        branch_pull_request: slow_after_first(&count, &started, &release),
        on_dispatch: opens_on_dispatch(&settled),
        ..at_now(vec![slow.clone(), merged_thread.clone()])
    })
    .await;
    let world = &harness.world;
    let ended = |thread_id: &str| {
        background_ended(
            &format!("event:background-ended:{thread_id}"),
            thread_id,
            &format!("run:{thread_id}"),
        )
    };
    world.publish_event(ended("slow-lookup"));
    started.wait().await;
    // More events for the slow thread coalesce into one more pass, not more sweeps.
    for _ in 0..9 {
        world.publish_event(ended("slow-lookup"));
    }

    world.set_threads(vec![
        slow,
        merged(merged_thread, json!({ "pendingBackgroundTasks": [] })),
    ]);
    world.publish_event(ended("merged"));
    settled.wait().await;

    assert_eq!(world.settled_ids(), vec!["merged"]);
    release.open();
    harness.service.drain().await;
    // The startup sweep, the first per-thread sweep, and one coalesced rerun.
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

async fn settles_a_branch_thread_its_agent_merged_from_a_shell(linked: bool) {
    let mut thread = make_thread(
        "shell-merged",
        json!({ "branch": "saved-feature", "latestUserMessageAt": RECENT }),
    );
    if linked {
        thread["branchPullRequest"] = reference("owner/repository", 42);
    }
    let harness = Harness::started(Options {
        // The host already merged it; only a fresh read sees that past the cached open lookup.
        branch_pull_request: answers_branch(|call| {
            let state = if call.options.refresh {
                "merged"
            } else {
                "open"
            };
            Ok(Some(make_branch_pull_request(state)))
        }),
        pull_request_summary: answers_summary(|call| {
            let bypass = call.options.bypass_cache;
            let state = if bypass { "merged" } else { "open" };
            let mut summary = make_pull_request_summary(&call.reference, state);
            summary["updatedAt"] = json!(from_now(-2 * DAY_MS));
            if bypass {
                summary["mergedAt"] = json!(NOW);
            }
            summary
        }),
        ..at_now(vec![thread])
    })
    .await;
    let world = &harness.world;
    world.publish_event(background_ended(
        "event:shell-merged:run-ended",
        "shell-merged",
        "run:shell-merged",
    ));
    harness.next_sweep().await;
    assert_eq!(world.commands(), Vec::<Value>::new());

    let item = json!({
        "id": "item:shell-merged:command",
        "threadId": "shell-merged",
        "runId": "run:shell-merged",
        "nodeId": null,
        "providerThreadId": null,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 1,
        "status": "completed",
        "title": null,
        "startedAt": NOW,
        "completedAt": NOW,
        "updatedAt": NOW,
        "type": "command_execution",
        "input": "gh pr merge 42 --squash",
    });
    let mut updated = domain_event(
        "turn-item.updated",
        "event:shell-merged:command",
        "shell-merged",
        item,
    );
    updated["runId"] = json!("run:shell-merged");
    world.publish_event(updated);
    harness.next_sweep().await;
    assert_eq!(world.settled_ids(), vec!["shell-merged"]);
}

#[tokio::test]
async fn settles_an_unlinked_branch_thread_its_agent_merged_from_a_shell_past_the_cache() {
    settles_a_branch_thread_its_agent_merged_from_a_shell(false).await;
}

#[tokio::test]
async fn settles_a_quiet_linked_branch_thread_its_agent_merged_from_a_shell_past_the_cache() {
    settles_a_branch_thread_its_agent_merged_from_a_shell(true).await;
}

#[tokio::test]
async fn settles_branch_threads_on_a_pull_request_merge_without_waiting_for_the_next_sweep() {
    let state = Arc::new(Mutex::new("open"));
    let settled = Latch::default();
    let read = Arc::clone(&state);
    let harness = Harness::started(Options {
        branch_pull_request: answers_branch(move |_| {
            Ok(Some(make_branch_pull_request(*read.lock().unwrap())))
        }),
        on_dispatch: opens_on_dispatch(&settled),
        ..at_now(vec![make_thread(
            "branch-thread",
            json!({ "branch": "saved-feature", "latestUserMessageAt": RECENT }),
        )])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.commands(), Vec::<Value>::new());
    assert!(world.invalidated_cwds().is_empty());

    *state.lock().unwrap() = "merged";
    world.publish_merge();
    settled.wait().await;

    assert_eq!(world.settled_ids(), vec!["branch-thread"]);
    assert_eq!(world.invalidated_cwds(), vec!["/workspace/project"]);
    harness.service.drain().await;
}
