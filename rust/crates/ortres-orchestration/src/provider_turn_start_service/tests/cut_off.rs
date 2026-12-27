//! Starts cut off at each of their steps, by an interrupt or by a failure of the step. No turn may
//! reach the provider twice, and the leases must be free again.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::poll;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::delivery_session::DeliverySession;
use super::super::*;
use super::fakes::FakeSession;
use super::harness::*;

/// Its first turn, on a new native thread.
fn first_turn() -> Arc<World> {
    World::new(Options {
        text: "Continue".to_owned(),
        runs_turns: true,
        ..Options::default()
    })
}

fn previous(run_status: &'static str, turn_status: &'static str) -> Option<PreviousTurn> {
    Some(PreviousTurn {
        run_status,
        turn_status,
        ..PreviousTurn::default()
    })
}

/// The native thread is gone, so a new one gets the thread's history.
fn lost_native_thread() -> Arc<World> {
    let item = json!({
        "type": "user_message",
        "id": "previous-item",
        "threadId": THREAD,
        "runId": "previous-failed-run",
        "nodeId": null,
        "providerThreadId": PROVIDER_THREAD,
        "providerTurnId": null,
        "nativeItemRef": null,
        "parentItemId": null,
        "ordinal": 0,
        "status": "completed",
        "title": null,
        "startedAt": AT,
        "completedAt": AT,
        "updatedAt": AT,
        "createdBy": "user",
        "creationSource": "web",
        "messageId": "previous-message",
        "text": "Earlier request",
        "inputIntent": "turn_start",
        "attachments": [],
    });
    World::new(Options {
        text: "Continue".to_owned(),
        runs_turns: true,
        previous_turn: previous("completed", "completed"),
        history: Some(vec![item]),
        ..Options::default()
    })
}

/// The previous run failed and its turn still runs at the provider.
fn abandoned_turn() -> Arc<World> {
    World::new(Options {
        text: "Continue".to_owned(),
        runs_turns: true,
        previous_turn: previous("failed", "running"),
        ..Options::default()
    })
}

fn forked_side_chat() -> Arc<World> {
    World::new(Options {
        text: "What is the main thread doing?".to_owned(),
        side_chat: Some(SideChat {
            context_run: "current",
            native_fork_from: Some("idle"),
            ..SideChat::default()
        }),
        ..Options::default()
    })
}

/// The worktree is gone, and its setup script ends at once.
fn missing_worktree() -> Arc<World> {
    let world = World::new(Options {
        text: "Continue".to_owned(),
        runs_turns: true,
        worktree_path: Some("/tmp/managed-worktrees/project/restore"),
        worktree_missing: true,
        setup_script: Some(false),
        ..Options::default()
    });
    let completion = SetupScriptCompletion { exit_code: Some(0) };
    world.setup_done.send_replace(Some(completion));
    world
}

type Flow = (&'static str, fn() -> Arc<World>);

const FLOWS: [Flow; 5] = [
    ("first turn", first_turn),
    ("lost native thread", lost_native_thread),
    ("abandoned turn", abandoned_turn),
    ("forked side chat", forked_side_chat),
    ("missing worktree", missing_worktree),
];

/// The calls of a start that nothing cuts off.
async fn calls(flow: fn() -> Arc<World>) -> Vec<Call> {
    let world = flow();
    assert_eq!(world.start().await, Ok(()));
    assert_eq!(world.run_status(), "running");
    assert_eq!(world.sent().len(), 1);
    world.state().calls.clone()
}

fn position(calls: &[Call], step: &str) -> usize {
    calls.iter().position(|call| call.step == step).unwrap()
}

#[tokio::test]
async fn a_start_dropped_at_any_step_frees_its_leases_and_never_sends_a_second_turn() {
    for (flow, make) in FLOWS {
        let uncut = make();
        assert_eq!(uncut.start().await, Ok(()));
        let calls = uncut.state().calls.clone();
        // The write that makes the run `running` is the last call before its execution.
        let running_from = position(&calls, "startRootRun") - 1;
        let sent_from = position(&calls, "startTurn");
        let first_written = position(&calls, "written");
        for (at, call) in calls.into_iter().enumerate() {
            let name = format!("{flow}, dropped at {at} {}", call.step);
            let world = make();
            world.state().cut = Some(Cut::Hold(at));
            {
                // This one task makes enough calls for tokio to make a free lock wait.
                let startup = tokio::task::unconstrained(world.start_with_retry());
                let mut startup = Box::pin(startup);
                assert!(poll!(&mut startup).is_pending(), "{name}");
                assert_eq!(world.state().calls.len(), at + 1, "{name}");
            }
            assert!(world.leases.are_free(), "{name}");
            let status = if at >= running_from {
                "running"
            } else {
                "starting"
            };
            assert_eq!(world.run_status(), status, "{name}");
            let sent = usize::from(at >= sent_from);
            assert_eq!(world.sent().len(), sent, "{name}");

            // The next start finds the run where this one left it. A run that is `running` is up
            // to restart recovery.
            world.state().cut = None;
            assert_eq!(world.start().await, Ok(()), "{name}");
            assert_eq!(world.run_status(), "running", "{name}");
            if at >= running_from {
                assert_eq!(world.sent().len(), sent, "{name}");
            } else if flow == "lost native thread" && at >= first_written {
                // As in Node, the recovery the dropped start recorded still waits for this run, and
                // a resume that fails again adds another.
                let texts = world.sent();
                assert_eq!(texts.len(), 1, "{name}");
                assert_eq!(texts[0].matches("PARENT_HISTORY").count(), 2, "{name}");
            } else {
                assert_eq!(world.sent(), uncut.sent(), "{name}");
            }
            assert!(world.leases.are_free(), "{name}");
        }
    }
}

/// What a start one of whose steps failed left: how its effect ended, the status of the run and
/// the turns that reached the provider.
async fn fail_at(make: fn() -> Arc<World>, at: usize, will_retry: bool, name: &str) -> String {
    let world = make();
    world.state().cut = Some(Cut::Fail(at));
    let result = world.start_effect(will_retry).await;
    assert!(world.leases.are_free(), "{name}");
    let (status, sent) = (world.run_status(), world.sent().len());

    world.state().cut = None;
    assert_eq!(world.start().await, Ok(()), "{name}");
    let sent_after = if status == "starting" { 1 } else { sent };
    assert_eq!(world.sent().len(), sent_after, "{name}");
    let ended = if result.is_ok() { "ok" } else { "error" };
    format!("{ended}/{status}/{sent}")
}

/// Per call: whether it held the leases, what its failure does to a start that will be retried,
/// and what it does to the last one.
async fn failures(flow: &str, make: fn() -> Arc<World>) -> Vec<String> {
    let mut rows = Vec::new();
    for (at, Call { step, leased }) in calls(make).await.into_iter().enumerate() {
        // A write whose answer is lost has no counterpart in Node.
        if step == "written" {
            continue;
        }
        let name = format!("{flow}, {at} {step} failed");
        let retried = fail_at(make, at, true, &name).await;
        let last = fail_at(make, at, false, &name).await;
        let leased = if leased { "leased" } else { "free" };
        rows.push(format!("{step} {leased} {retried} {last}"));
    }
    rows
}

/// Every start begins with these. Until the run is known, there is no attempt to settle.
const READS_RUN: [&str; 7] = [
    "getThreadRecords free error/starting/0 error/starting/0",
    "getWorkspaceRoot free error/starting/0 error/starting/0",
    "getTurnStartContext leased error/starting/0 error/starting/0",
    "getRuntimeRecoveryProjection leased error/starting/0 ok/failed/0",
    "resolveRuntimePolicy leased error/starting/0 ok/failed/0",
    "getRun leased error/starting/0 ok/failed/0",
    "open leased error/starting/0 ok/failed/0",
];

const STARTS_TURN: [&str; 4] = [
    "getRun leased error/starting/0 ok/failed/0",
    "writeIfRunCurrent leased error/starting/0 ok/failed/0",
    "startRootRun free ok/running/0 ok/running/0",
    "startTurn free ok/running/1 ok/running/1",
];

#[tokio::test]
async fn a_failed_step_leaves_a_first_turn_where_node_leaves_it() {
    let opened = [
        "getRun leased error/starting/0 ok/failed/0",
        "ensureThread leased error/starting/0 ok/failed/0",
    ];
    let expected = [&READS_RUN[..], &opened, &STARTS_TURN].concat();
    assert_eq!(failures("first turn", first_turn).await, expected);
}

#[tokio::test]
async fn a_failed_step_leaves_a_recovered_conversation_where_node_leaves_it() {
    let recovers = [
        "getRun leased error/starting/0 ok/failed/0",
        // The resume fails either way here.
        "resumeThread leased ok/running/1 ok/running/1",
        "getRun leased error/starting/0 ok/failed/0",
        "ensureThread leased error/starting/0 ok/failed/0",
        "getTurnStartHistory leased error/starting/0 ok/failed/0",
        "prepareProviderHandoff leased error/starting/0 ok/failed/0",
        "allocatePosition leased error/starting/0 ok/failed/0",
        "writeIfRunCurrent leased error/starting/0 ok/failed/0",
        "getRun leased error/starting/0 ok/failed/0",
        "writeIfRunCurrent leased error/starting/0 ok/failed/0",
        "startRootRun free ok/running/0 ok/running/0",
        // The delivery is noted as pending before the prompt goes out, and as accepted after it.
        "write free ok/running/0 ok/running/0",
        "getRun free ok/running/0 ok/running/0",
        "startTurn free ok/running/1 ok/running/1",
        "write free ok/running/1 ok/running/1",
    ];
    let expected = [&READS_RUN[..], &recovers].concat();
    let actual = failures("lost native thread", lost_native_thread).await;
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn a_failed_step_leaves_a_run_after_an_abandoned_turn_where_node_leaves_it() {
    let recovers = [
        "getSession leased error/starting/0 ok/failed/0",
        "interruptTurn leased error/starting/0 ok/failed/0",
        "writeIfRunCurrent leased error/starting/0 ok/failed/0",
        "open leased error/starting/0 ok/failed/0",
        "getRun leased error/starting/0 ok/failed/0",
        "getTurnStartHistory leased error/starting/0 ok/failed/0",
        // A lost native thread is replaced by one that gets the history.
        "resumeThread leased ok/running/1 ok/running/1",
    ];
    let expected = [&READS_RUN[..6], &recovers, &STARTS_TURN].concat();
    let actual = failures("abandoned turn", abandoned_turn).await;
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn a_failed_step_leaves_a_forked_side_chat_where_node_leaves_it() {
    let forks = [
        "getRun leased error/starting/0 ok/failed/0",
        "getThreadRecords leased error/starting/0 ok/failed/0",
        // The last start goes on without the native fork.
        "forkThread leased error/starting/0 ok/running/1",
        "getRun leased error/starting/0 ok/failed/0",
        "writeIfRunCurrent leased error/starting/0 ok/failed/0",
        "startRootRun free ok/running/0 ok/running/0",
        "getRun free ok/running/0 ok/running/0",
        "startTurn free ok/running/1 ok/running/1",
        "write free ok/running/1 ok/running/1",
    ];
    let expected = [&READS_RUN[..], &forks].concat();
    let actual = failures("forked side chat", forked_side_chat).await;
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn a_failed_step_leaves_a_run_in_a_recreated_worktree_where_node_leaves_it() {
    let recreates = [
        "getThreadRecords free error/starting/0 error/starting/0",
        "getTurnStartContext leased error/starting/0 error/starting/0",
        "createWorktree leased error/starting/0 ok/failed/0",
        // A setup script is not run a second time.
        "runSetup free ok/failed/0 ok/failed/0",
        // The start that begins anew after the setup fails as part of the first one, which knows
        // the attempt.
        "getThreadRecords free error/starting/0 ok/failed/0",
        "getTurnStartContext leased error/starting/0 ok/failed/0",
    ];
    let opened = [
        "getRun leased error/starting/0 ok/failed/0",
        "ensureThread leased error/starting/0 ok/failed/0",
    ];
    let expected = [&recreates[..], &READS_RUN[3..], &opened, &STARTS_TURN].concat();
    let actual = failures("missing worktree", missing_worktree).await;
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn a_settlement_dropped_at_its_write_leaves_the_run_for_the_next_one() {
    let settle = |world: Arc<World>| async move {
        let ids = (ATTEMPT.to_owned(), ROOT.to_owned());
        world.fail_starting_run(ids.0, ids.1).await
    };
    let world = first_turn();
    world.state().cut = Some(Cut::Hold(1));
    {
        let mut settlement = Box::pin(settle(Arc::clone(&world)));
        assert!(poll!(&mut settlement).is_pending());
    }
    assert_eq!(world.count("writeIfRunCurrent"), 1);
    assert_eq!(world.run_status(), "starting");
    world.state().cut = None;
    assert_eq!(settle(Arc::clone(&world)).await, Ok(()));
    assert_eq!(world.run_status(), "failed");
    // A start that comes after it has nothing left to do.
    assert_eq!(world.start().await, Ok(()));
    assert_eq!(world.sent(), Vec::<String>::new());
    assert_eq!(world.turn_items().len(), 1);
}

#[tokio::test]
async fn a_run_stopped_while_its_pending_context_goes_out_gets_no_prompt() {
    for (flow, world) in [
        ("lost native thread", lost_native_thread()),
        ("forked side chat", forked_side_chat()),
    ] {
        world.on("startRootRun", |world, _| async move {
            world.interrupt_run();
            Go::On
        });
        assert_eq!(world.start().await, Ok(()), "{flow}");
        assert_eq!(world.count("startRootRun"), 1, "{flow}");
        assert_eq!(world.sent(), Vec::<String>::new(), "{flow}");
        assert_eq!(world.run_status(), "interrupted", "{flow}");
    }
}

#[tokio::test]
async fn pending_context_goes_out_with_the_first_turn_only_even_when_that_start_is_dropped() {
    let world = first_turn();
    assert_eq!(world.start().await, Ok(()));
    let input = world.state().turns.remove(0);
    let deliveries = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&deliveries);
    let session = DeliverySession::new(
        FakeSession::open(&world),
        Box::new(move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(std::future::pending())
        }),
    );
    {
        let mut first = session.start_turn(input.clone());
        assert!(poll!(&mut first).is_pending());
    }
    assert_eq!(session.start_turn(input).await, Ok(()));
    assert_eq!(deliveries.load(Ordering::SeqCst), 1);
    assert_eq!(world.sent(), ["Continue"]);
}
