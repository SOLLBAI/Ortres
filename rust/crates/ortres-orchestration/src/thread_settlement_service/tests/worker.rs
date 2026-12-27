//! The sweeps: which threads settle, and what follows a thread's own events.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt;
use serde_json::{Value, json};

use super::fixture::{
    DAY_MS, DispatchHook, Harness, NOW, Options, PROJECT_ID, Store, UnitHook, World,
    answers_branch, app_thread, at_now, domain_event, from_now, id_of, make_branch_pull_request,
    make_thread, merged, merged_link, persisted_link, settings, settled_event, synced_merged_link,
};
use crate::provider_session_manager::test_fixture::clock::Latch;

fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort();
    names
}

#[tokio::test]
async fn skips_settings_and_pr_decisions_for_recent_branchless_threads() {
    let threads: Vec<Value> = (0..32)
        .map(|index| {
            make_thread(
                &format!("recent-{index}"),
                json!({ "updatedAt": NOW, "latestUserMessageAt": from_now(-2 * DAY_MS) }),
            )
        })
        .collect();
    let every_id = sorted(threads.iter().map(|t| id_of(t).to_owned()).collect());
    let harness = Harness::started(Options {
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": 3 }))),
        ..at_now(threads)
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.commands(), Vec::<Value>::new());
    assert!(world.branch_calls().is_empty());
    assert_eq!(world.settings_reads(), 2);
    world.update_settings(json!({ "sidebarAutoSettleAfterDays": 1 }));
    harness.next_sweep().await;
    let mut settled = sorted(world.settled_ids());
    settled.dedup();
    assert_eq!(settled, every_id);
}

#[tokio::test]
async fn settles_a_merged_pull_request_stored_only_in_the_thread_links() {
    let link = synced_merged_link("2026-08-20T00:00:00.000Z");
    let thread = make_thread("merged-link", json!({ "pullRequests": [link] }));
    let harness = Harness::started(Options {
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": null }))),
        ..at_now(vec![thread])
    })
    .await;
    assert_eq!(harness.world.settled_ids(), ids(&["merged-link"]));
}

#[tokio::test]
async fn settles_an_idle_thread_with_an_open_persisted_link_on_the_inactivity_sweep() {
    let link = persisted_link(Some("open"), "2026-08-20T00:00:00.000Z");
    let thread = make_thread("open-link", json!({ "pullRequests": [link] }));
    let harness = Harness::started(Options {
        settings: Some(settings(json!({
            "sidebarAutoSettleAfterDays": 3,
            "sidebarAutoSettleKeepPullRequests": false,
        }))),
        ..at_now(vec![thread])
    })
    .await;
    assert_eq!(harness.world.settled_ids(), ids(&["open-link"]));
}

#[tokio::test]
async fn keeps_idle_unlinked_branch_threads_with_an_open_pr_under_retention() {
    let earlier = "2026-08-19T00:00:00.000Z";
    let open_pr = make_thread(
        "idle-open",
        json!({ "branch": "open", "latestUserMessageAt": earlier }),
    );
    let reused = make_thread("idle-reused", json!({ "branch": "reused" }));
    let reused_owner = make_thread(
        "archived-reused-owner",
        json!({
            "branch": "reused",
            "archivedAt": "2026-07-02T00:00:00.000Z",
            "pullRequests": [
                merged_link("2026-06-20T00:00:00.000Z", "2026-07-01T00:00:00.000Z"),
            ],
        }),
    );
    let no_pr = make_thread("idle-none", json!({ "branch": "none" }));
    let merged_thread = make_thread("idle-merged", json!({ "branch": "merged" }));
    let failed = make_thread("idle-failed", json!({ "branch": "failed" }));
    let harness = Harness::started(Options {
        settings: Some(settings(json!({
            "sidebarAutoSettleAfterDays": 3,
            "sidebarAutoSettleKeepPullRequests": true,
        }))),
        branch_pull_request: answers_branch(move |call| {
            let merged_at = |time: &str| {
                merged(
                    make_branch_pull_request("merged"),
                    json!({ "mergedAt": time }),
                )
            };
            Ok(match call.branch.as_str() {
                "open" => Some(make_branch_pull_request("open")),
                "reused" if call.options.fresh_git_state => Some(merged(
                    make_branch_pull_request("open"),
                    json!({ "number": 43 }),
                )),
                "reused" => Some(merged_at("2026-07-01T00:00:00.000Z")),
                "merged" => Some(merged_at(earlier)),
                "failed" => {
                    return Err(json!({
                        "_tag": "GitManagerError",
                        "operation": "branchPullRequest",
                        "cwd": call.cwd,
                        "detail": "failed",
                    }));
                }
                _ => None,
            })
        }),
        ..at_now(vec![
            open_pr,
            reused,
            reused_owner,
            no_pr,
            merged_thread,
            failed,
        ])
    })
    .await;
    assert_eq!(
        sorted(harness.world.settled_ids()),
        ids(&["idle-failed", "idle-merged", "idle-none"])
    );
}

#[tokio::test]
async fn does_not_auto_settle_a_thread_whose_terminal_has_an_active_subprocess() {
    let harness = Harness::started(Options {
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": 3 }))),
        has_active_subprocess: Some(Arc::new(|thread_id: String| {
            std::future::ready(thread_id == "active-terminal").boxed()
        })),
        ..at_now(vec![make_thread("active-terminal", json!({}))])
    })
    .await;
    assert_eq!(harness.world.settled_ids(), ids(&[]));
}

#[tokio::test]
async fn settles_only_the_project_opted_in_while_environment_settlement_is_disabled() {
    let thread = make_thread(
        "project-opt-in",
        json!({ "latestRunCompletedAt": "2026-08-25T00:00:00.000Z" }),
    );
    let other = make_thread("environment-off", json!({ "projectId": "other-project" }));
    let harness = Harness::started(Options {
        settings: Some(settings(json!({
            "sidebarAutoSettleAfterDays": null,
            "sidebarAutoSettleOnMerge": false,
            "projectSettingsOverrides": { PROJECT_ID: { "sidebarAutoSettleAfterDays": 2 } },
        }))),
        ..at_now(vec![thread, other])
    })
    .await;
    assert_eq!(harness.world.settled_ids(), ids(&["project-opt-in"]));
}

#[tokio::test]
async fn stops_settling_the_rest_of_a_sweep_once_auto_settlement_is_turned_off() {
    // Sweeps settle 8 threads at a time, so the ninth starts after a dispatch turned it off.
    let threads: Vec<Value> = (0..9)
        .map(|index| make_thread(&format!("idle-{index}"), json!({})))
        .collect();
    let disable: DispatchHook = Arc::new(|world: Arc<World>, _: Value| {
        world.update_settings(json!({ "sidebarAutoSettleAfterDays": null }));
        std::future::ready(()).boxed()
    });
    let harness = Harness::started(Options {
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": 3 }))),
        on_dispatch: Some(disable),
        ..at_now(threads)
    })
    .await;
    assert!(!harness.world.settled_ids().contains(&"idle-8".to_owned()));
}

fn create_threads(store: &Store, threads: &[Value]) {
    for thread in threads {
        let event_id = format!("created:{}", id_of(thread));
        store.apply(&domain_event(
            "thread.created",
            &event_id,
            id_of(thread),
            thread.clone(),
        ));
    }
}

fn subagent_of(thread: Value, parent_id: &str) -> Value {
    merged(
        thread,
        json!({
            "lineage": {
                "rootThreadId": parent_id,
                "parentThreadId": parent_id,
                "relationshipToParent": "subagent",
            },
        }),
    )
}

/// Stores the settled form of the command's thread, and answers that event.
fn settle_in_store(store: &Store, command: &Value) -> Value {
    let thread_id = command["threadId"].as_str().unwrap();
    let thread = store.get_thread(thread_id).unwrap();
    let settled = merged(
        thread,
        json!({ "settledOverride": "settled", "settledAt": NOW }),
    );
    let event = settled_event(&settled);
    store.apply(&event);
    event
}

fn settles_in(store: &Arc<Store>) -> Option<DispatchHook> {
    let store = Arc::clone(store);
    Some(Arc::new(move |_: Arc<World>, command: Value| {
        settle_in_store(&store, &command);
        std::future::ready(()).boxed()
    }))
}

fn auto_settle_of(command: &Value) -> (&Value, &Value, &Value) {
    (
        &command["type"],
        &command["threadId"],
        &command["snapshotAt"],
    )
}

// The SQL store is an in-memory `Store` here: `getSettlementCandidates` has no Rust port yet.
#[tokio::test]
async fn drains_idle_subagents_of_a_settled_parent_and_retries_busy_children_without_pr_lookups() {
    let store = Arc::new(Store::default());
    let parent = app_thread("subagent-parent", Some("settled"), None);
    let child = |id: &str, overrides: Value| {
        let thread = merged(app_thread(id, None, None), json!({ "branch": "feature" }));
        merged(subagent_of(thread, "subagent-parent"), overrides)
    };
    let marker = app_thread("marker", Some("settled"), None);
    create_threads(
        &store,
        &[
            parent,
            child("empty", json!({})),
            child("recent", json!({})),
            child("busy", json!({})),
            marker.clone(),
            child("pinned", json!({ "pinnedAt": NOW })),
            child("opted-out", json!({ "autoSettleDisabledAt": NOW })),
        ],
    );
    let run = |thread_id: &str, status: &str| {
        json!({
            "id": format!("run:{thread_id}"),
            "threadId": thread_id,
            "ordinal": 1,
            "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt-5" },
            "providerThreadId": null,
            "userMessageId": format!("message:{thread_id}"),
            "rootNodeId": null,
            "activeAttemptId": null,
            "status": status,
            "requestedAt": NOW,
            "startedAt": NOW,
            "completedAt": (status == "completed").then_some(NOW),
            "checkpointId": null,
            "contextHandoffId": null,
        })
    };
    for payload in [run("recent", "completed"), run("busy", "running")] {
        let thread_id = payload["threadId"].as_str().unwrap().to_owned();
        let event_id = format!("created:{}", id_of(&payload));
        store.apply(&domain_event("run.created", &event_id, &thread_id, payload));
    }
    let harness = Harness::started(Options {
        store: Some(Arc::clone(&store)),
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": 2 }))),
        on_dispatch: settles_in(&store),
        ..at_now(Vec::new())
    })
    .await;
    let world = &harness.world;
    assert_eq!(sorted(world.settled_ids()), ids(&["empty", "recent"]));
    for command in world.commands() {
        assert_eq!(command["snapshotAt"], NOW);
        assert_eq!(command.get("settledAt"), None);
    }
    let finished = domain_event(
        "run.updated",
        "busy:completed",
        "busy",
        run("busy", "completed"),
    );
    store.apply(&finished);
    world.publish_event(finished);
    // Cleanup of the following event marks delivery of the run event before draining.
    world.publish_event(settled_event(&marker));
    assert_eq!(world.closed_idle.take().await, "marker");
    harness.service.drain().await;
    assert_eq!(world.settled_ids(), ids(&["empty", "recent", "busy"]));
    assert!(world.branch_calls().is_empty());
    assert!(world.summary_calls().is_empty());
}

// The SQL store is an in-memory `Store` here: `getSettlementCandidates` has no Rust port yet.
#[tokio::test]
async fn manual_parent_settlement_drains_hidden_children_with_automatic_settlement_disabled() {
    let store = Arc::new(Store::default());
    let parent = app_thread("manual-parent", None, None);
    let child = merged(
        app_thread("manual-child", None, None),
        json!({ "branch": "feature" }),
    );
    let child = subagent_of(child, "manual-parent");
    let marker = app_thread("marker", Some("settled"), None);
    create_threads(&store, &[parent.clone(), child.clone(), marker.clone()]);
    let harness = Harness::started(Options {
        store: Some(Arc::clone(&store)),
        settings: Some(settings(json!({ "sidebarAutoSettleAfterDays": 2 }))),
        on_dispatch: settles_in(&store),
        ..at_now(Vec::new())
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.commands(), Vec::<Value>::new());
    assert!(world.branch_calls().is_empty());
    // Avoid a settings-change sweep: the parent event must trigger the child dispatch.
    *world.settings.lock().unwrap() = settings(json!({
        "sidebarAutoSettleAfterDays": null,
        "sidebarAutoSettleOnMerge": false,
    }));
    let event = settled_event(&merged(
        parent,
        json!({ "settledOverride": "settled", "settledAt": NOW }),
    ));
    store.apply(&event);
    world.publish_event(event);
    world.publish_event(settled_event(&marker));
    assert_eq!(world.closed_idle.take().await, "manual-parent");
    assert_eq!(world.closed_idle.take().await, "marker");
    harness.service.drain().await;
    let commands = world.commands();
    assert_eq!(commands.len(), 1);
    assert_eq!(
        auto_settle_of(&commands[0]),
        (
            &json!("thread.auto-settle"),
            &json!("manual-child"),
            &child["updatedAt"]
        )
    );
    assert!(world.branch_calls().is_empty());
    assert!(world.summary_calls().is_empty());
}

// The SQL store is an in-memory `Store` here: `getSettlementCandidates` has no Rust port yet.
#[tokio::test]
async fn settles_a_finished_task_delegated_from_a_linked_environment_which_has_no_parent_here() {
    let store = Arc::new(Store::default());
    let delegated = merged(
        app_thread("delegated-here", None, None),
        json!({
            "branch": "feature",
            "delegatedFrom": {
                "environmentId": "environment-elsewhere",
                "threadId": "parent-elsewhere",
                "title": "Parent",
            },
        }),
    );
    let ordinary = merged(
        app_thread("ordinary", None, None),
        json!({ "branch": "feature" }),
    );
    create_threads(&store, &[delegated.clone(), ordinary]);
    let harness = Harness::started(Options {
        store: Some(store),
        settings: Some(settings(json!({
            "sidebarAutoSettleAfterDays": null,
            "sidebarAutoSettleOnMerge": false,
        }))),
        ..at_now(Vec::new())
    })
    .await;
    let world = &harness.world;
    harness.service.drain().await;
    let commands = world.commands();
    assert_eq!(commands.len(), 1);
    assert_eq!(
        auto_settle_of(&commands[0]),
        (
            &json!("thread.auto-settle"),
            &json!("delegated-here"),
            &delegated["updatedAt"]
        )
    );
    assert!(world.branch_calls().is_empty());
}

/// Publishes an event that changes nothing, and waits until the service takes it: the one before
/// it has then been handled.
async fn mark_delivery(world: &World, marker: &Value, id: &str) {
    let created = domain_event("thread.created", id, id_of(marker), marker.clone());
    world.publish_event(created);
    while world.observed_events.take().await != id {}
}

// The SQL store is an in-memory `Store` here: `getSettlementCandidates` has no Rust port yet.
#[tokio::test]
async fn coalesces_bulk_cleanup_wakes_and_still_drains_children_discovered_during_a_sweep() {
    let store = Arc::new(Store::default());
    let sweep_started = Latch::default();
    let release_sweep = Latch::default();
    let child_settled = Latch::default();
    let parent = app_thread("bulk-parent", None, None);
    let child = subagent_of(app_thread("bulk-child", None, None), "bulk-parent");
    let marker = app_thread("bulk-marker", Some("settled"), None);
    let mut parents = vec![parent];
    parents.extend((0..233).map(|i| app_thread(&format!("bulk-parent-{i}"), None, None)));
    create_threads(&store, &parents);
    create_threads(&store, &[child, marker.clone()]);
    let block_next_sweep = Arc::new(AtomicBool::new(false));
    let after_candidates: UnitHook = {
        let block = Arc::clone(&block_next_sweep);
        let started = sweep_started.clone();
        let release = release_sweep.clone();
        Arc::new(move || {
            let (block, started, release) = (block.clone(), started.clone(), release.clone());
            async move {
                if block.swap(false, Ordering::SeqCst) {
                    started.open();
                    release.wait().await;
                }
            }
            .boxed()
        })
    };
    let on_dispatch: DispatchHook = {
        let store = Arc::clone(&store);
        let child_settled = child_settled.clone();
        Arc::new(move |world: Arc<World>, command: Value| {
            let event = settle_in_store(&store, &command);
            world.publish_event(event);
            child_settled.open();
            std::future::ready(()).boxed()
        })
    };
    let harness = Harness::started(Options {
        settings: Some(settings(json!({
            "sidebarAutoSettleAfterDays": null,
            "sidebarAutoSettleOnMerge": false,
        }))),
        store: Some(Arc::clone(&store)),
        after_candidates: Some(after_candidates),
        on_dispatch: Some(on_dispatch),
        ..at_now(Vec::new())
    })
    .await;
    let world = &harness.world;
    world.candidate_reads.lock().unwrap().clear();
    block_next_sweep.store(true, Ordering::SeqCst);
    world.publish_event(settled_event(&marker));
    sweep_started.wait().await;

    for (i, thread) in parents.iter().enumerate() {
        let (kind, change) = match i % 3 {
            0 => (
                "thread.settled",
                json!({ "settledOverride": "settled", "settledAt": NOW }),
            ),
            1 => ("thread.archived", json!({ "archivedAt": NOW })),
            _ => ("thread.deleted", json!({ "deletedAt": NOW })),
        };
        let event = domain_event(
            kind,
            &format!("bulk:{}", id_of(thread)),
            id_of(thread),
            merged(thread.clone(), change),
        );
        store.apply(&event);
        world.publish_event(event);
    }
    mark_delivery(world, &marker, "bulk-delivered").await;
    release_sweep.open();
    child_settled.wait().await;
    mark_delivery(world, &marker, "child-delivered").await;
    harness.service.drain().await;

    assert_eq!(
        *world.candidate_reads.lock().unwrap(),
        vec![None, None, None]
    );
    assert_eq!(world.settled_ids(), ids(&["bulk-child"]));
    assert_eq!(
        store.get_thread("bulk-child").unwrap()["settledOverride"],
        "settled"
    );
    assert!(world.branch_calls().is_empty());
    assert!(world.summary_calls().is_empty());
}
