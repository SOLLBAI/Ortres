//! Which pull requests a sweep reads, and how often.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::{Value, json};

use super::fixture::{
    Harness, MINUTE_MS, NOW, Options, PROJECT_ID, SummaryHook, answers, each, in_project, key,
    make_link, make_summary, make_thread, missing_summary, now_ms, operation_error, settled,
    sorted_numbers, summary_in, synced_link, with, without_command_id,
};
use crate::orchestrator::helpers::spread;
use crate::provider_session_manager::test_fixture::clock::{Latch, Queue};

#[tokio::test]
async fn explicit_refresh_reads_a_changed_stack_even_when_its_pr_summary_is_unchanged() {
    let links = vec![synced_link(7, json!({}))];
    let harness = Harness::started(with(vec![make_thread("one", links)])).await;
    assert_eq!(harness.world.stacks().len(), 0);
    harness.request(&key(7)).await;
    assert_eq!(harness.world.stacks().len(), 1);
}

#[tokio::test]
async fn syncs_a_rebase_blocker_even_when_the_pr_timestamp_is_unchanged() {
    let required = Arc::new(AtomicBool::new(false));
    let answer = Arc::clone(&required);
    let harness = Harness::started(Options {
        summary: answers(move |input| {
            let rebase_required = answer.load(Ordering::SeqCst);
            Ok(make_summary(
                input,
                json!({ "rebaseRequired": rebase_required }),
            ))
        }),
        ..with(vec![make_thread("rebase", vec![make_link(7)])])
    })
    .await;
    harness.world.apply_recorded_syncs();
    required.store(true, Ordering::SeqCst);
    harness.request(&key(7)).await;
    let snapshots = each(&harness.world.synced(), "snapshot");
    assert_eq!(
        each(&snapshots, "rebaseRequired"),
        [json!(false), json!(true)]
    );
    assert_eq!(snapshots[0]["updatedAt"], snapshots[1]["updatedAt"]);
}

#[tokio::test]
async fn snapshots_an_unsynced_link_once_and_writes_it_to_the_thread() {
    let harness = Harness::started(Options {
        summary: answers(|input| {
            Ok(make_summary(
                input,
                json!({ "title": "Ship it", "isDraft": true }),
            ))
        }),
        ..with(vec![make_thread("one", vec![make_link(42)])])
    })
    .await;
    let world = &harness.world;
    let reference = json!({
        "projectId": PROJECT_ID,
        "host": "github.com",
        "repository": "owner/repository",
        "number": 42,
    });
    assert_eq!(world.summaries(), [reference]);
    let commands: Vec<Value> = world.synced().iter().map(without_command_id).collect();
    let command = json!({
        "type": "thread.pull-request-link.sync",
        "threadId": "one",
        "host": "github.com",
        "repository": "owner/repository",
        "number": 42,
        "snapshot": {
            "state": "open",
            "title": "Ship it",
            "headBranch": "feature",
            "baseBranch": "main",
            "isDraft": true,
            "updatedAt": "2026-08-27T00:00:00.000Z",
            "syncedAt": NOW,
            "closedAt": null,
            "mergedAt": null,
        },
        "stack": null,
    });
    assert_eq!(commands, [command]);
    let id = "server:pr-sync:one:01010101-0101-4101-8101-010101010101";
    assert_eq!(world.synced()[0]["commandId"], id);
    assert_eq!(world.stacks().len(), 1);
}

#[tokio::test]
async fn asks_the_host_once_for_a_pull_request_shared_by_two_threads_in_one_project() {
    let renamed = spread(&make_link(42), json!({ "repository": "Owner/Repository" }));
    let harness = Harness::started(with(vec![
        make_thread("one", vec![make_link(42)]),
        make_thread("two", vec![renamed]),
    ]))
    .await;
    let world = &harness.world;
    assert_eq!(world.summaries().len(), 1);
    assert_eq!(world.stacks().len(), 1);
    assert_eq!(each(&world.synced(), "threadId"), ["one", "two"]);
    assert_eq!(
        each(&world.synced(), "repository"),
        ["owner/repository", "Owner/Repository"]
    );
}

/// `[threadId, snapshot.title, stack.id]` of each command, sorted.
fn synced_projects(commands: &[Value]) -> Vec<String> {
    let mut synced: Vec<String> = commands
        .iter()
        .map(|command| {
            let (title, stack) = (&command["snapshot"]["title"], &command["stack"]["id"]);
            format!("{} {title} {stack}", command["threadId"])
        })
        .collect();
    synced.sort();
    synced
}

/// The `projectId` of each call, sorted.
fn projects_of(calls: &[Value]) -> Vec<String> {
    let projects = each(calls, "projectId").into_iter();
    let mut projects: Vec<String> = projects
        .map(|project| project.as_str().unwrap().to_owned())
        .collect();
    projects.sort();
    projects
}

async fn isolates_a_failed_project_refresh_and_retries_it(operation: &'static str) {
    let other = "other-project";
    let link = synced_link(42, json!({ "state": "merged", "mergedAt": NOW }));
    let failing = Arc::new(AtomicBool::new(true));
    let fails = {
        let failing = Arc::clone(&failing);
        move |input: &Value, asked: &str| {
            failing.load(Ordering::SeqCst) && input["projectId"] == PROJECT_ID && asked == operation
        }
    };
    let fails_too = fails.clone();
    let harness = Harness::started(Options {
        summary: answers(move |input| {
            if fails(input, "summary") {
                return Err(operation_error("summary", "checkout missing"));
            }
            let title = json!({ "title": input["projectId"] });
            Ok(spread(&summary_in(input, "merged"), title))
        }),
        stack: Some(Arc::new(move |input| {
            if fails_too(input, "stack") {
                return Err(operation_error("stack", "checkout missing"));
            }
            Ok(Some(json!({
                "id": input["projectId"],
                "number": 42,
                "url": "https://github.com/owner/repository/stacks/42",
                "base": "main",
                "layers": [{ "number": 42, "headBranch": "feature", "state": "merged" }],
            })))
        })),
        ..with(vec![
            make_thread("failing", vec![link.clone()]),
            in_project(other, &make_thread("healthy", vec![link.clone()])),
            in_project(other, &make_thread("same-project", vec![link.clone()])),
        ])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.summaries(), Vec::<Value>::new());
    harness.request(&link).await;
    assert_eq!(
        synced_projects(&world.synced()),
        [
            r#""healthy" "other-project" "other-project""#,
            r#""same-project" "other-project" "other-project""#,
        ]
    );
    assert_eq!(projects_of(&world.summaries()), [other, PROJECT_ID]);
    let stack_projects = projects_of(&world.stacks());
    if operation == "stack" {
        assert_eq!(stack_projects, [other, PROJECT_ID]);
    } else {
        assert_eq!(stack_projects, [other]);
    }
    world.apply_recorded_syncs();
    failing.store(false, Ordering::SeqCst);
    harness.sweep_again().await;
    assert_eq!(world.summaries().len(), 3);
    assert_eq!(world.summaries()[2]["projectId"], PROJECT_ID);
    assert_eq!(
        synced_projects(&world.synced()[2..]),
        [r#""failing" "sync-project" "sync-project""#]
    );
}

#[tokio::test]
async fn isolates_a_failed_project_summary_refresh_and_retries_it_after_the_other_project_succeeds()
{
    isolates_a_failed_project_refresh_and_retries_it("summary").await;
}

#[tokio::test]
async fn isolates_a_failed_project_stack_refresh_and_retries_it_after_the_other_project_succeeds() {
    isolates_a_failed_project_refresh_and_retries_it("stack").await;
}

#[tokio::test]
async fn recovers_the_http_port_when_syncing_an_older_forgejo_link() {
    let link = json!({
        "host": "forge.example",
        "url": "http://forge.example:3000/owner/repository/pulls/42",
    });
    let links = vec![spread(&make_link(42), link)];
    let harness = Harness::started(with(vec![make_thread("one", links)])).await;
    assert_eq!(harness.world.summaries()[0]["host"], "forge.example:3000");
    assert_eq!(harness.world.synced()[0]["host"], "forge.example:3000");
}

#[tokio::test]
async fn dispatches_nothing_when_the_host_snapshot_is_unchanged() {
    let harness = Harness::started(Options {
        summary: answers(|input| Ok(make_summary(input, json!({ "updatedAt": NOW })))),
        ..with(vec![make_thread("one", vec![make_link(42)])])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.synced().len(), 1);
    world.apply_recorded_syncs();
    harness.sweep_again().await;
    assert_eq!(world.summaries().len(), 2);
    assert_eq!(world.stacks().len(), 1);
    assert_eq!(world.synced().len(), 1);
}

#[tokio::test]
async fn keeps_the_known_mergeability_while_the_host_recomputes_it() {
    let reads = AtomicUsize::new(0);
    let link = synced_link(42, json!({ "mergeability": "conflicting" }));
    let harness = Harness::started(Options {
        summary: answers(move |input| {
            let is_first = reads.fetch_add(1, Ordering::SeqCst) == 0;
            let mergeability = if is_first { "unknown" } else { "mergeable" };
            Ok(make_summary(input, json!({ "mergeability": mergeability })))
        }),
        ..with(vec![make_thread("one", vec![link])])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.synced(), Vec::<Value>::new());
    // An unchanged old pull request has the five-minute quiet cadence.
    harness.sweep_for(5).await;
    assert_eq!(world.summaries().len(), 2);
    let snapshots = each(&world.synced(), "snapshot");
    assert_eq!(each(&snapshots, "mergeability"), ["mergeable"]);
}

#[tokio::test]
async fn persists_unknown_mergeability_of_a_changed_pull_request_and_of_another_provider() {
    for (provider, updated_at) in [
        ("github", "2026-08-28T00:00:00.000Z"),
        ("forgejo", "2026-08-27T00:00:00.000Z"),
    ] {
        let link = synced_link(42, json!({ "mergeability": "mergeable" }));
        let harness = Harness::started(Options {
            summary: answers(move |input| {
                Ok(make_summary(
                    input,
                    json!({
                        "provider": provider,
                        "updatedAt": updated_at,
                        "mergeability": "unknown",
                    }),
                ))
            }),
            ..with(vec![make_thread("one", vec![link])])
        })
        .await;
        let snapshots = each(&harness.world.synced(), "snapshot");
        assert_eq!(each(&snapshots, "mergeability"), ["unknown"], "{provider}");
    }
}

#[tokio::test]
async fn refreshes_closed_links_through_each_project_after_reopening_elsewhere() {
    let second = "second-project";
    let invalidated: Arc<Mutex<Vec<Value>>> = Arc::default();
    let reopened = Arc::clone(&invalidated);
    let closed = synced_link(42, json!({ "state": "closed" }));
    let harness = Harness::started(Options {
        invalidate: Some(Arc::new(move |reference| {
            let mut projects = invalidated.lock().unwrap();
            projects.push(reference["projectId"].clone());
        })),
        summary: answers(move |input| {
            let is_open = reopened.lock().unwrap().contains(&input["projectId"]);
            Ok(summary_in(input, if is_open { "open" } else { "closed" }))
        }),
        ..with(vec![
            make_thread("first", vec![closed.clone()]),
            in_project(second, &make_thread("second", vec![closed])),
        ])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.summaries().len(), 2);
    harness.request(&key(42)).await;
    let both = [second, PROJECT_ID];
    assert_eq!(projects_of(&world.invalidated.lock().unwrap()), both);
    assert_eq!(projects_of(&world.stacks()), both);
    world.apply_recorded_syncs();
    for thread in world.threads.lock().unwrap().iter() {
        assert_eq!(thread["pullRequests"][0]["snapshot"]["state"], "open");
    }
}

#[tokio::test]
async fn stops_asking_the_host_once_a_pull_request_is_merged() {
    let merged = json!({ "state": "merged", "mergedAt": "2026-08-27T00:00:00.000Z" });
    let links = vec![synced_link(1, merged)];
    let harness = Harness::started(with(vec![make_thread("merged", links)])).await;
    let world = &harness.world;
    harness.sweep_again().await;
    assert_eq!(world.summaries(), Vec::<Value>::new());
    assert_eq!(world.synced(), Vec::<Value>::new());
    harness.request(&key(1)).await;
    assert_eq!(sorted_numbers(&world.summaries()), [1]);
}

#[tokio::test]
async fn stops_reading_a_pull_request_a_day_after_it_closed_until_a_refresh_asks() {
    let closed = |number: u64, closed_at: Value| {
        synced_link(number, json!({ "state": "closed", "closedAt": closed_at }))
    };
    let links = vec![
        closed(1, json!("2026-08-20T00:00:00.000Z")),
        closed(2, json!("2026-08-26T00:00:00.000Z")),
        closed(3, json!("2026-08-28T11:00:00.000Z")),
        closed(4, Value::Null),
    ];
    let harness = Harness::started(Options {
        summary: answers(|input| {
            Ok(make_summary(
                input,
                json!({ "state": "closed", "closedAt": NOW }),
            ))
        }),
        ..with(vec![make_thread("closed", links)])
    })
    .await;
    let world = &harness.world;
    // Closed within the day, or with no close time, keeps the fifteen-minute cadence.
    assert_eq!(sorted_numbers(&world.summaries()), [3, 4]);
    harness.sweep_for(15).await;
    assert_eq!(sorted_numbers(&world.summaries()), [3, 3, 4, 4]);
    harness.request(&key(1)).await;
    assert_eq!(sorted_numbers(&world.summaries()), [1, 3, 3, 4, 4]);
}

#[tokio::test]
async fn re_reads_a_merged_pull_request_until_the_host_supplies_its_merge_time() {
    let merged_at = "2026-08-27T00:00:00.000Z";
    let links = vec![synced_link(1, json!({ "state": "merged" }))];
    let harness = Harness::started(Options {
        summary: answers(move |input| {
            let merged = json!({ "state": "merged", "mergedAt": merged_at });
            Ok(make_summary(input, merged))
        }),
        ..with(vec![make_thread("merged", links)])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.invalidated_numbers(), [1]);
    assert_eq!(world.synced()[0]["snapshot"]["mergedAt"], merged_at);
    world.apply_recorded_syncs();
    harness.sweep_for(15).await;
    assert_eq!(world.summaries().len(), 1);
}

#[tokio::test]
async fn syncs_a_pull_request_a_reader_saw_merge_without_waiting_for_the_sweep() {
    let state = Arc::new(Mutex::new("open"));
    let current = Arc::clone(&state);
    let harness = Harness::started(Options {
        summary: answers(move |input| Ok(summary_in(input, *current.lock().unwrap()))),
        ..with(vec![make_thread("agent", vec![synced_link(7, json!({}))])])
    })
    .await;
    *state.lock().unwrap() = "merged";
    harness.world.change_state(key(7));
    harness.next_sweep().await;
    assert_eq!(harness.world.invalidated_numbers(), [7]);
    let snapshots = each(&harness.world.synced(), "snapshot");
    assert_eq!(each(&snapshots, "state"), ["merged"]);
}

#[tokio::test]
async fn syncs_a_linked_draft_status_as_soon_as_a_reader_reports_a_change() {
    for is_draft in [true, false] {
        let draft = Arc::new(AtomicBool::new(!is_draft));
        let current = Arc::clone(&draft);
        let links = vec![synced_link(7, json!({ "isDraft": !is_draft }))];
        let harness = Harness::started(Options {
            summary: answers(move |input| {
                let is_draft = current.load(Ordering::SeqCst);
                Ok(make_summary(input, json!({ "isDraft": is_draft })))
            }),
            ..with(vec![make_thread("agent", links)])
        })
        .await;
        draft.store(is_draft, Ordering::SeqCst);
        harness.world.change_state(key(7));
        harness.next_sweep().await;
        assert_eq!(harness.world.invalidated_numbers(), [7]);
        let snapshots = each(&harness.world.synced(), "snapshot");
        assert_eq!(each(&snapshots, "isDraft"), [json!(is_draft)]);
    }
}

#[tokio::test]
async fn preserves_a_refresh_requested_while_an_older_host_read_is_in_flight() {
    let (reading, release) = (Latch::default(), Latch::default());
    let calls = Arc::new(AtomicUsize::new(0));
    let summary: SummaryHook = {
        let (reading, release) = (reading.clone(), release.clone());
        Arc::new(move |input: Value| {
            let is_first = calls.fetch_add(1, Ordering::SeqCst) == 0;
            let (reading, release) = (reading.clone(), release.clone());
            async move {
                if !is_first {
                    return Ok(summary_in(&input, "open"));
                }
                reading.open();
                release.wait().await;
                Ok(summary_in(&input, "closed"))
            }
            .boxed()
        })
    };
    let harness = Harness::started(Options {
        summary: Some(summary),
        ..with(Vec::new())
    })
    .await;
    let world = &harness.world;
    let links = vec![synced_link(2, json!({ "state": "closed" }))];
    world.set_threads(vec![make_thread("closed", links)]);
    harness.reactor.request_sync(&key(2));
    reading.wait().await;
    harness.reactor.request_sync(&key(2));
    release.open();
    harness.reactor.drain().await;
    assert_eq!(world.summaries().len(), 2);
    assert_eq!(world.synced().last().unwrap()["snapshot"]["state"], "open");
}

#[tokio::test]
async fn reads_a_burst_of_requested_links_in_one_sweep() {
    let (reading, release) = (Latch::default(), Latch::default());
    let summary: SummaryHook = {
        let (reading, release) = (reading.clone(), release.clone());
        Arc::new(move |input: Value| {
            let (reading, release) = (reading.clone(), release.clone());
            async move {
                if input["number"] == 1 {
                    reading.open();
                    release.wait().await;
                }
                Ok(make_summary(&input, json!({})))
            }
            .boxed()
        })
    };
    let harness = Harness::started(Options {
        summary: Some(summary),
        ..with(Vec::new())
    })
    .await;
    let threads = (1..=4).map(|n| make_thread(&format!("thread-{n}"), vec![make_link(n)]));
    harness.world.set_threads(threads.collect());
    harness.reactor.request_sync(&key(1));
    reading.wait().await;
    for number in 2..=4 {
        harness.reactor.request_sync(&key(number));
    }
    release.open();
    harness.reactor.drain().await;
    assert_eq!(harness.world.snapshot_reads.take_all().len(), 2);
    assert_eq!(sorted_numbers(&harness.world.summaries()), [1, 2, 3, 4]);
}

#[tokio::test]
async fn reads_hosts_that_batch_all_at_once_and_other_hosts_at_the_old_sweep_width() {
    let batches = |input: &Value| input["host"] == "github.com";
    let in_flight = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let (started, release) = (Queue::default(), Latch::default());
    let summary: SummaryHook = {
        let (in_flight, started, release) =
            (Arc::clone(&in_flight), started.clone(), release.clone());
        Arc::new(move |input: Value| {
            let (in_flight, started, release) =
                (Arc::clone(&in_flight), started.clone(), release.clone());
            async move {
                let pool = &in_flight[usize::from(batches(&input))];
                pool.fetch_add(1, Ordering::SeqCst);
                started.offer(());
                release.wait().await;
                pool.fetch_sub(1, Ordering::SeqCst);
                Ok(make_summary(&input, json!({})))
            }
            .boxed()
        })
    };
    let threads = (1..=60).map(|number| {
        let host = if number <= 30 {
            "github.com"
        } else {
            "gitlab.example.com"
        };
        let link = spread(&make_link(number), json!({ "host": host }));
        make_thread(&format!("thread-{number}"), vec![link])
    });
    let harness = Harness::new(Options {
        batches_reads: Some(batches),
        summary: Some(summary),
        ..with(threads.collect())
    })
    .await;
    harness.reactor.start();
    harness.world.activation.open();
    for _ in 0..55 {
        started.take().await;
    }
    let [unbatched, batched] = &*in_flight;
    assert_eq!(batched.load(Ordering::SeqCst), 30);
    assert_eq!(unbatched.load(Ordering::SeqCst), 25);
    release.open();
    harness.reactor.drain().await;
    assert_eq!(harness.world.summaries().len(), 60);
}

#[tokio::test]
async fn reads_a_settled_threads_links_once_when_it_settles_then_until_unsettled() {
    let links = vec![
        synced_link(5, json!({ "state": "open" })),
        synced_link(6, json!({ "state": "closed" })),
        make_link(7),
    ];
    let thread = make_thread("settled", links);
    let harness = Harness::started(with(vec![settled(&thread)])).await;
    let world = &harness.world;
    assert_eq!(world.summaries(), Vec::<Value>::new());
    world.publish(json!({
        "type": "thread.settled",
        "id": "event:settled",
        "threadId": "settled",
        "occurredAt": NOW,
        "payload": settled(&thread),
    }));
    harness.next_reaction().await;
    assert_eq!(sorted_numbers(&world.summaries()), [5, 6]);
    harness.sweep_for(15).await;
    assert_eq!(sorted_numbers(&world.summaries()), [5, 6]);
    world.set_threads(vec![thread]);
    harness.sweep_again().await;
    assert_eq!(sorted_numbers(&world.summaries()), [5, 5, 6, 6, 7]);
}

#[tokio::test]
async fn keeps_existing_snapshots_and_continues_when_the_host_fails() {
    let harness = Harness::started(Options {
        summary: answers(|input| {
            if input["number"] == 7 {
                return Err(operation_error("summary", "host down"));
            }
            Ok(make_summary(input, json!({})))
        }),
        ..with(vec![
            make_thread("failing", vec![synced_link(7, json!({}))]),
            make_thread("fine", vec![make_link(8)]),
        ])
    })
    .await;
    assert_eq!(sorted_numbers(&harness.world.synced()), [8]);
}

#[tokio::test]
async fn retries_missing_links_every_fifteen_minutes_and_resumes_normal_reads_after_recovery() {
    let found = Arc::new(AtomicBool::new(false));
    let is_found = Arc::clone(&found);
    let links = vec![make_link(9), synced_link(10, json!({}))];
    let harness = Harness::started(Options {
        summary: answers(move |input| {
            let is_found = is_found.load(Ordering::SeqCst);
            let summary = is_found.then(|| make_summary(input, json!({})));
            summary.ok_or_else(missing_summary)
        }),
        ..with(vec![make_thread("missing", links)])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.summaries().len(), 2);
    harness.sweep_for(14).await;
    assert_eq!(world.summaries().len(), 2);
    harness.sweep_again().await;
    assert_eq!(world.summaries().len(), 4);
    assert_eq!(world.synced(), Vec::<Value>::new());

    found.store(true, Ordering::SeqCst);
    harness.sweep_for(14).await;
    assert_eq!(world.summaries().len(), 4);
    harness.sweep_again().await;
    assert_eq!(sorted_numbers(&world.synced()), [9]);
    world.apply_recorded_syncs();
    // Recovered quiet open pull requests return to the five-minute cadence.
    harness.sweep_for(5).await;
    let reads = [9, 9, 9, 9, 10, 10, 10, 10];
    assert_eq!(sorted_numbers(&world.summaries()), reads);
}

#[tokio::test]
async fn stops_reading_a_pull_request_on_a_host_it_cannot_browse_each_sweep() {
    let harness = Harness::started(Options {
        summary: answers(|input| {
            if input["number"] == 9 {
                return Err(json!({
                    "_tag": "PullRequestUnavailableError",
                    "reason": "provider-unsupported",
                }));
            }
            Ok(make_summary(input, json!({})))
        }),
        ..with(vec![
            make_thread("unsupported", vec![synced_link(9, json!({}))]),
            make_thread("fine", vec![synced_link(8, json!({}))]),
        ])
    })
    .await;
    harness.sweep_for(5).await;
    assert_eq!(harness.world.reads_of(9), 1);
    harness.request(&make_link(9)).await;
    assert_eq!(harness.world.reads_of(9), 2);
    // A refresh another link asks for must not re-read the unsupported one as well.
    for _ in 0..3 {
        harness.request(&make_link(8)).await;
    }
    assert_eq!(harness.world.reads_of(9), 2);
}

#[tokio::test]
async fn reads_a_relinked_pull_request_again_on_a_settled_thread() {
    let old = synced_link(7, json!({ "state": "open", "title": "Old title" }));
    let thread = settled(&make_thread("settled", vec![old]));
    let harness = Harness::started(Options {
        summary: answers(|input| {
            Ok(make_summary(
                input,
                json!({ "state": "closed", "closedAt": NOW }),
            ))
        }),
        ..with(vec![thread.clone()])
    })
    .await;
    assert_eq!(harness.world.reads_of(7), 0);

    harness.world.publish(json!({
        "type": "thread.pull-request-synced",
        "id": "relink-event",
        "threadId": "settled",
        "occurredAt": NOW,
        "payload": thread,
    }));
    harness.next_sweep().await;

    assert_eq!(harness.world.reads_of(7), 1);
    harness.world.apply_recorded_syncs();
    let threads = harness.world.threads.lock().unwrap().clone();
    let stored = &threads[0];
    assert_eq!(stored["pullRequests"][0]["snapshot"]["state"], "closed");
    assert_eq!(stored["settledOverride"], "settled");
    assert_eq!(stored["settledAt"], "2026-08-21T00:00:00.000Z");
}

#[tokio::test]
async fn holds_missing_links_through_sibling_and_link_updates_but_honors_a_reader_refresh() {
    let harness = Harness::started(Options {
        summary: answers(|input| {
            if input["number"] == 9 {
                return Err(missing_summary());
            }
            Ok(make_summary(input, json!({})))
        }),
        ..with(vec![make_thread("missing", vec![make_link(9)])])
    })
    .await;
    let world = &harness.world;
    let linked = make_thread("missing", vec![make_link(9), make_link(8)]);
    world.set_threads(vec![linked.clone()]);
    world.publish(json!({
        "type": "thread.pull-request-synced",
        "id": "sibling-synced",
        "threadId": "missing",
        "occurredAt": NOW,
        "payload": linked,
    }));
    harness.next_sweep().await;
    assert_eq!(world.reads_of(9), 1, "after the sibling's sync");
    assert_eq!(sorted_numbers(&world.synced()), [8]);

    world.publish(json!({
        "type": "thread.pull-request-link-updated",
        "id": "missing-link-updated",
        "threadId": "missing",
        "occurredAt": NOW,
        "payload": make_link(9),
    }));
    // Lets the event consumer finish even when it correctly queues no sweep.
    harness.clock.adjust(0).await;
    harness.reactor.drain().await;
    assert_eq!(world.reads_of(9), 1, "after the link's update");

    world.change_state(make_link(9));
    harness.clock.adjust(0).await;
    harness.reactor.drain().await;
    assert_eq!(world.reads_of(9), 2, "after the reader's refresh");
    harness.sweep_again().await;
    assert_eq!(world.reads_of(9), 2, "after a sweep");
}

fn failing_git_lab_link() -> Value {
    let url = "https://gitlab.com/owner/repository/-/merge_requests/13";
    spread(&make_link(13), json!({ "host": "gitlab.com", "url": url }))
}

fn git_lab_cli_failure() -> Value {
    operation_error("summary", "GitLab CLI command failed")
}

#[tokio::test]
async fn caps_the_failed_read_backoff_at_the_slow_cadence_and_restarts_it_after_a_success() {
    let failing = Arc::new(AtomicBool::new(true));
    let fails = Arc::clone(&failing);
    let harness = Harness::started(Options {
        summary: answers(move |input| {
            if fails.load(Ordering::SeqCst) {
                return Err(git_lab_cli_failure());
            }
            Ok(make_summary(input, json!({})))
        }),
        ..with(vec![make_thread("one", vec![failing_git_lab_link()])])
    })
    .await;
    let read_minutes = async |minutes: std::ops::RangeInclusive<u32>| {
        let mut read = Vec::new();
        for minute in minutes {
            let before = harness.world.summaries().len();
            harness.sweep_again().await;
            if harness.world.summaries().len() > before {
                read.push(minute);
            }
        }
        read
    };
    assert_eq!(read_minutes(1..=60).await, [1, 3, 7, 15, 30, 45, 60]);
    failing.store(false, Ordering::SeqCst);
    read_minutes(61..=75).await;
    failing.store(true, Ordering::SeqCst);
    assert_eq!(read_minutes(76..=80).await, [76, 77, 79]);
}

#[tokio::test]
async fn reads_a_backed_off_link_at_once_when_a_refresh_asks_then_keeps_backing_off() {
    let harness = Harness::started(Options {
        summary: answers(|_| Err(git_lab_cli_failure())),
        ..with(vec![make_thread("one", vec![failing_git_lab_link()])])
    })
    .await;
    harness.sweep_for(4).await;
    let backed_off_reads = harness.world.summaries().len();
    harness.request(&failing_git_lab_link()).await;
    assert_eq!(harness.world.summaries().len(), backed_off_reads + 1);
    // The refresh failed at minute 4 with the backoff doubled to 8 minutes.
    harness.sweep_for(7).await;
    assert_eq!(harness.world.summaries().len(), backed_off_reads + 1);
    harness.sweep_again().await;
    assert_eq!(harness.world.summaries().len(), backed_off_reads + 2);
}

/// Not in the TypeScript cases: what a rate limit pauses, and for how long.
#[tokio::test]
async fn leaves_a_rate_limited_host_alone_until_its_pause_ends_and_reads_the_others() {
    let is_limited = Arc::new(AtomicBool::new(true));
    let limits = Arc::clone(&is_limited);
    let retry_at = now_ms() + 3 * MINUTE_MS;
    let harness = Harness::started(Options {
        summary: answers(move |input| {
            if input["host"] == "github.com" && limits.load(Ordering::SeqCst) {
                let cause = json!({
                    "_tag": "PullRequestProviderError",
                    "reason": "rate-limited",
                    "retryAt": retry_at,
                });
                let error = operation_error("summary", "rate limited");
                return Err(spread(&error, json!({ "cause": cause })));
            }
            Ok(make_summary(input, json!({})))
        }),
        ..with(vec![
            make_thread("one", vec![make_link(1)]),
            make_thread("two", vec![make_link(2)]),
            in_project("other", &make_thread("three", vec![failing_git_lab_link()])),
        ])
    })
    .await;
    let world = &harness.world;
    // The first answer pauses the host, so the sweep does not even ask for the second link.
    assert_eq!((world.reads_of(1), world.reads_of(2)), (1, 0));
    is_limited.store(false, Ordering::SeqCst);
    harness.request(&key(1)).await;
    harness.sweep_for(2).await;
    assert_eq!((world.reads_of(1), world.reads_of(2)), (1, 0));
    assert_eq!(world.reads_of(13), 3);
    harness.sweep_again().await;
    assert_eq!((world.reads_of(1), world.reads_of(2)), (2, 1));
    // The refresh that came during the pause still reads past the cache.
    assert_eq!(world.invalidated_numbers(), [1]);
}
