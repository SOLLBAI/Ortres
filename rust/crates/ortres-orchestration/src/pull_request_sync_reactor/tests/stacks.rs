//! What a sweep makes of native stacks.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::FutureExt;
use serde_json::{Value, json};

use super::fixture::{
    GrowingStack, Harness, NOW, Options, SummaryHook, answers, each, make_link, make_summary,
    make_thread, missing_summary, operation_error, settled, sorted_numbers, stack_of, summary_in,
    synced_link, with, without_command_id,
};
use crate::orchestrator::helpers::spread;
use crate::provider_session_manager::test_fixture::clock::{Latch, TestClock, settle};

fn native(stack: &Value) -> Value {
    spread(&json!({ "kind": "native" }), stack.clone())
}

#[tokio::test]
async fn retries_a_failed_stack_read_after_the_summary_becomes_terminal() {
    let attempts = AtomicUsize::new(0);
    let stack = json!({
        "id": "stack",
        "number": 7,
        "url": "https://github.com/owner/repository/stacks/7",
        "base": "main",
        "layers": [{ "number": 7, "headBranch": "feature", "state": "merged" }],
    });
    let answer = stack.clone();
    let harness = Harness::started(Options {
        summary: answers(|input| Ok(summary_in(input, "merged"))),
        stack: Some(Arc::new(move |_| {
            if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(operation_error("stack", "temporary failure"));
            }
            Ok(Some(answer.clone()))
        })),
        ..with(vec![make_thread("one", vec![make_link(7)])])
    })
    .await;
    harness.world.apply_recorded_syncs();
    harness.sweep_again().await;
    assert_eq!(harness.world.stacks().len(), 2);
    assert_eq!(
        harness.world.synced().last().unwrap()["stack"],
        native(&stack)
    );
}

#[tokio::test]
async fn reads_a_member_a_sibling_flags_while_the_sweep_is_full() {
    // #50 is merged and not due until #1's stack read shows it a different layer list.
    let merged = spread(
        &synced_link(50, json!({ "state": "merged", "mergedAt": NOW })),
        json!({ "stack": native(&stack_of("9", 9, &[50])) }),
    );
    // Another host takes 24 of the 25 shared slots and #1 the last one.
    let mut threads: Vec<Value> = (2..26)
        .map(|number| {
            let link = spread(&make_link(number), json!({ "host": "gitlab.example.com" }));
            make_thread(&format!("thread-{number}"), vec![link])
        })
        .collect();
    threads.push(make_thread("thread-1", vec![make_link(1)]));
    threads.push(make_thread("thread-50", vec![merged]));
    let started = Arc::new(AtomicUsize::new(0));
    let (full, synced) = (Latch::default(), Latch::default());
    let on_sync = synced.clone();
    // #1 reads once all 25 slots are taken; the other 24 hold theirs until #1 has synced.
    let summary: SummaryHook = Arc::new(move |input: Value| {
        let (started, full, synced) = (Arc::clone(&started), full.clone(), synced.clone());
        async move {
            if started.fetch_add(1, Ordering::SeqCst) == 24 {
                let full = full.clone();
                // Forked, so #1 resumes only after the sweep has handed out its next slot.
                tokio::spawn(async move {
                    settle().await;
                    full.open();
                });
            }
            match input["number"].as_u64() {
                Some(1) => full.wait().await,
                Some(50) => {}
                _ => synced.wait().await,
            }
            Ok(make_summary(&input, json!({})))
        }
        .boxed()
    });
    let harness = Harness::started(Options {
        batches_reads: Some(|_| false),
        summary: Some(summary),
        stack: Some(Arc::new(|input| {
            Ok((input["number"] == 1).then(|| stack_of("9", 9, &[1, 50])))
        })),
        on_sync: Some(Arc::new(move |command| {
            if command["number"] == 1 {
                on_sync.open();
            }
        })),
        ..with(threads)
    })
    .await;
    assert_eq!(harness.world.reads_of(50), 1);
}

#[tokio::test]
async fn skips_the_stack_read_for_a_pull_request_the_summary_places_in_no_stack() {
    let harness = Harness::started(Options {
        summary: answers(|input| {
            let stack = match input["number"].as_u64() {
                Some(1) => json!({ "stack": null }),
                Some(2) => {
                    json!({ "stack": { "number": 9, "position": 1, "size": 2, "base": "main" } })
                }
                _ => json!({}),
            };
            Ok(make_summary(input, stack))
        }),
        ..with(vec![
            make_thread("unstacked", vec![make_link(1)]),
            make_thread("stacked", vec![make_link(2)]),
            make_thread("unknown", vec![make_link(3)]),
        ])
    })
    .await;
    assert_eq!(sorted_numbers(&harness.world.stacks()), [2, 3]);
    assert_eq!(sorted_numbers(&harness.world.synced()), [1, 2, 3]);
}

#[tokio::test]
async fn auto_links_missing_native_stack_layers_on_active_threads_only() {
    let stack = json!({
        "id": "stack-1",
        "number": 42,
        "url": "https://github.com/owner/repository/stack/1",
        "base": "main",
        "layers": [
            { "number": 41, "headBranch": "layer-1", "state": "merged" },
            { "number": 42, "headBranch": "layer-2", "state": "open" },
            { "number": 43, "headBranch": "layer-3", "state": "open" },
        ],
    });
    let dismissed = spread(
        &synced_link(41, json!({ "state": "merged" })),
        json!({ "source": "stack-dismissed" }),
    );
    let answer = stack.clone();
    let harness = Harness::started(Options {
        stack: Some(Arc::new(move |_| Ok(Some(answer.clone())))),
        ..with(vec![
            make_thread("one", vec![make_link(42), dismissed]),
            settled(&make_thread("settled", vec![make_link(42)])),
        ])
    })
    .await;
    let world = &harness.world;
    assert_eq!(each(&world.synced(), "threadId"), ["one", "settled"]);
    assert_eq!(
        each(&world.synced(), "stack"),
        [native(&stack), native(&stack)]
    );
    let links: Vec<Value> = world.linked().iter().map(without_command_id).collect();
    let link = json!({
        "type": "thread.pull-request.link",
        "threadId": "one",
        "host": "github.com",
        "repository": "owner/repository",
        "number": 43,
        "url": "https://github.com/owner/repository/pull/43",
        "source": "stack",
    });
    assert_eq!(links, [link]);
    let id = "server:pr-stack-link:one:01010101-0101-4101-8101-010101010101";
    assert_eq!(world.linked()[0]["commandId"], id);
}

#[tokio::test]
async fn re_reads_every_members_layers_once_a_new_layer_joins_the_stack() {
    let stack = Arc::new(GrowingStack::default());
    let answer = Arc::clone(&stack);
    let links = vec![make_link(18), make_link(20)];
    let harness = Harness::started(Options {
        stack: Some(Arc::new(move |_| Ok(Some(answer.read())))),
        ..with(vec![make_thread("one", links)])
    })
    .await;
    let world = &harness.world;
    world.apply_recorded_syncs();
    let before = [(18, vec![18, 20]), (20, vec![18, 20])];
    assert_eq!(world.stored_stack_layers(), before);
    let reads_before_growth = world.stacks().len();

    // #83 is pushed on top and linked; only its own link starts without a snapshot.
    stack.grow();
    world.link_pull_request_83();
    for _ in 0..2 {
        harness.sweep_again().await;
        world.apply_recorded_syncs();
    }
    let grown = [18, 20, 83].map(|number| (number, vec![18, 20, 83]));
    assert_eq!(world.stored_stack_layers(), grown);
    let reads_after_growth = &world.stacks()[reads_before_growth..];
    assert_eq!(sorted_numbers(reads_after_growth), [18, 20, 83]);

    // Every member agrees now, so a further sweep reads no stack.
    harness.sweep_again().await;
    assert_eq!(world.stacks().len(), reads_before_growth + 3);
}

#[tokio::test]
async fn reads_past_the_cache_when_a_sibling_flags_a_member_during_its_summary_read() {
    let clock = Arc::new(TestClock::default());
    let stack = Arc::new(GrowingStack::default());
    let synced = Latch::default();
    let holds_summary = Arc::new(AtomicBool::new(false));
    // #18's summary stays in flight until #83 has read its stack, flagged #18 and synced.
    let summary: SummaryHook = {
        let (synced, holds_summary) = (synced.clone(), Arc::clone(&holds_summary));
        Arc::new(move |input: Value| {
            let is_held = input["number"] == 18 && holds_summary.load(Ordering::SeqCst);
            let synced = synced.clone();
            async move {
                if is_held {
                    synced.wait().await;
                }
                Ok(make_summary(&input, json!({ "updatedAt": NOW })))
            }
            .boxed()
        })
    };
    let harness = Harness::started(Options {
        clock: Arc::clone(&clock),
        invalidate: Some({
            let stack = Arc::clone(&stack);
            Arc::new(move |reference| stack.invalidate(reference))
        }),
        summary: Some(summary),
        stack: Some({
            let stack = Arc::clone(&stack);
            Arc::new(move |reference| Ok(Some(stack.cached_read(reference, clock.now()))))
        }),
        on_sync: Some(Arc::new(move |command| {
            if command["number"] == 83 {
                synced.open();
            }
        })),
        ..with(vec![make_thread("one", vec![make_link(18)])])
    })
    .await;
    let world = &harness.world;
    world.apply_recorded_syncs();

    // 30 s later a state change refreshes #18, which caches its two-layer read until 90 s.
    harness.clock.adjust(30_000).await;
    harness.request(&make_link(18)).await;
    world.apply_recorded_syncs();

    // #83 is pushed on top and linked as the scheduled sweep at 60 s starts, so that sweep reads
    // #83 for the first time while #18's summary is still in flight.
    stack.grow();
    world.link_pull_request_83();
    holds_summary.store(true, Ordering::SeqCst);
    let invalidated_before = world.invalidated_numbers().len();
    harness.clock.adjust(30_000).await;
    harness.next_sweep().await;
    world.apply_recorded_syncs();
    let grown = [18, 83].map(|number| (number, vec![18, 20, 83]));
    assert_eq!(world.stored_stack_layers(), grown);
    assert_eq!(world.invalidated_numbers()[invalidated_before..], [18]);
}

#[tokio::test]
async fn leaves_stacks_in_other_repositories_alone_when_their_ids_match() {
    // Without a host id the GitHub decoder falls back to the stack number, so two repositories can
    // both report stack "3".
    let other = json!({
        "repository": "owner/other",
        "url": "https://github.com/owner/other/pull/7",
    });
    let links = vec![make_link(1), spread(&make_link(7), other)];
    let harness = Harness::started(Options {
        stack: Some(Arc::new(|input| {
            let number = input["number"].as_u64().unwrap();
            let url = format!(
                "https://github.com/{}/stack/3",
                input["repository"].as_str().unwrap()
            );
            let stack = stack_of("3", 3, &[number, number + 1]);
            Ok(Some(spread(&stack, json!({ "url": url }))))
        })),
        ..with(vec![make_thread("one", links)])
    })
    .await;
    harness.world.apply_recorded_syncs();
    assert_eq!(harness.world.stacks().len(), 2);
    harness.sweep_for(2).await;
    assert_eq!(harness.world.stacks().len(), 2);
}

#[tokio::test]
async fn a_pending_stack_retry_respects_the_missing_summary_backoff() {
    let found = Arc::new(AtomicBool::new(true));
    let is_found = Arc::clone(&found);
    let harness = Harness::started(Options {
        summary: answers(move |input| {
            let is_found = is_found.load(Ordering::SeqCst);
            let summary = is_found.then(|| make_summary(input, json!({})));
            summary.ok_or_else(missing_summary)
        }),
        stack: Some(Arc::new(|_| Err(operation_error("stack", "host down")))),
        ..with(vec![make_thread("missing", vec![make_link(4)])])
    })
    .await;
    let world = &harness.world;
    assert_eq!(world.stacks().len(), 1);
    found.store(false, Ordering::SeqCst);
    harness.sweep_again().await;
    assert_eq!(world.summaries().len(), 2);
    harness.sweep_for(14).await;
    assert_eq!(world.summaries().len(), 2);
    harness.sweep_again().await;
    assert_eq!(world.summaries().len(), 3);
    assert_eq!(world.stacks().len(), 1);
}
