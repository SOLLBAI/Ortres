//! Starts of a thread whose folder is missing, being restored or in use by something else.

use std::sync::Arc;

use futures::poll;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::super::*;
use super::harness::*;

const WORKTREE: &str = "/tmp/managed-worktrees/project/restore";

fn in_worktree() -> Options {
    Options {
        text: "Continue".to_owned(),
        worktree_path: Some(WORKTREE),
        fail_reads_after_running: true,
        ..Options::default()
    }
}

fn fork_start(world: &Arc<World>) -> JoinHandle<Result<(), ProviderTurnStartExit>> {
    let world = Arc::clone(world);
    tokio::spawn(async move { world.start().await })
}

#[tokio::test]
async fn restored_setup_respects_async_and_exit_code() {
    for (r#async, exit_code) in [(false, 0), (false, 1), (true, 0)] {
        let name = format!("async={async}, exitCode={exit_code}");
        let world = World::new(Options {
            worktree_missing: true,
            setup_script: Some(r#async),
            ..in_worktree()
        });
        {
            let mut startup = Box::pin(world.start());
            let started = poll!(&mut startup);
            assert_eq!(world.count("runSetup"), 1, "{name}");
            assert_eq!(started.is_ready(), r#async, "{name}");
            if !r#async {
                assert_eq!(world.count("open"), 0, "{name}");
                assert!(world.leases.are_free(), "{name}");
            }
            let completion = SetupScriptCompletion {
                exit_code: Some(exit_code),
            };
            world.setup_done.send_replace(Some(completion));
            if !r#async {
                assert_eq!(startup.await, Ok(()), "{name}");
            }
            world.setup_observed.wait().await;
        }

        let failed = !r#async && exit_code != 0;
        assert_eq!(
            world.run_status(),
            if failed { "failed" } else { "running" },
            "{name}"
        );
        assert_eq!(world.count("open"), usize::from(!failed), "{name}");
        if failed {
            let message = format!("Setup script exited with {exit_code} in '{WORKTREE}'.");
            let item = json!([{
                "type": "error",
                "title": "Couldn't set up restored workspace",
                "failure": { "message": message },
            }]);
            assert_matches(&json!(world.turn_items()), &item);
        }
    }
}

#[tokio::test]
async fn runs_setup_for_a_worktree_a_send_recreated_before_dispatch() {
    let world = World::new(Options {
        recreated_before_dispatch: true,
        ..in_worktree()
    });
    assert_eq!(world.start().await, Ok(()));
    assert_eq!(world.count("createWorktree"), 0);
    let setups = world.state().setups.clone();
    assert_eq!(setups.len(), 1);
    assert_eq!(setups[0].worktree_path, WORKTREE);
    assert_eq!(setups[0].project_cwd, PROJECT_ROOT);
    assert_eq!(world.count("open"), 1);
}

#[tokio::test]
async fn preserves_recreation_interrupts_and_retries_then_fails_the_final_attempt_before_provider_start()
 {
    let world = World::new(Options {
        worktree_missing: true,
        ..in_worktree()
    });
    world.on("createWorktree", |_, nth| async move {
        if nth == 1 { Go::Interrupt } else { Go::Fail }
    });

    let interrupted = world.start().await;
    assert_eq!(interrupted, Err(ProviderTurnStartExit::Interrupted));
    assert_eq!(world.events(), Vec::<Value>::new());
    assert_eq!(world.run_status(), "starting");

    let retry = world.start_with_retry().await;
    assert!(
        matches!(retry, Err(ProviderTurnStartExit::Failed(_))),
        "{retry:?}"
    );
    assert_eq!(world.events(), Vec::<Value>::new());
    assert_eq!(world.run_status(), "starting");

    assert_eq!(world.start().await, Ok(()));
    assert_eq!(world.count("createWorktree"), 3);
    assert_eq!(world.count("writeIfRunCurrent"), 1);
    assert_eq!(world.count("open"), 0);
    assert_eq!(world.count("startRootRun"), 0);
    assert_never_started(&world, "failed");
    let message =
        format!("Could not recreate the worktree for branch 'feature/restore' at {WORKTREE}.");
    let item = json!([{ "type": "error", "failure": { "message": message } }]);
    assert_matches(&json!(world.turn_items()), &item);
    let events = json!(world.events()).to_string();
    assert!(!events.contains("private git diagnostic"), "{events}");
}

/// What the provider work of a start in [`WORKTREE`] was given.
#[track_caller]
fn assert_worked_in_worktree(world: &World) {
    let state = world.state();
    assert_eq!(state.policies[0].worktree_path.as_deref(), Some(WORKTREE));
    assert_eq!(state.opens[0].1.cwd.as_deref(), Some(WORKTREE));
    let root_run = &state.root_runs[0];
    assert_eq!(root_run.app_thread["worktreePath"], WORKTREE);
    assert_eq!(root_run.runtime_policy.cwd.as_deref(), Some(WORKTREE));
}

#[tokio::test]
async fn coordinates_provider_startup_with_cleanup_first() {
    let world = World::new(in_worktree());
    let cleanup = world.leases.hold(WORKTREE).await;
    let mut startup = Box::pin(world.start());
    assert!(poll!(&mut startup).is_pending());
    assert_eq!(world.count("getTurnStartContext"), 0);
    assert_eq!(world.count("open"), 0);

    world.state().worktree_missing = true;
    drop(cleanup);
    assert_eq!(startup.await, Ok(()));
    assert_eq!(world.count("createWorktree"), 1);
    assert_worked_in_worktree(&world);
}

#[tokio::test]
async fn coordinates_provider_startup_with_startup_first() {
    let world = World::new(in_worktree());
    let release = Latch::new();
    world.on("open", {
        let release = release.clone();
        move |_, _| {
            let released = release.wait();
            async move {
                released.await;
                Go::On
            }
        }
    });
    let mut startup = Box::pin(world.start());
    assert!(poll!(&mut startup).is_pending());
    assert_eq!(world.count("open"), 1);
    let mut cleanup = Box::pin(world.leases.hold(WORKTREE));
    assert!(poll!(&mut cleanup).is_pending());

    release.open();
    assert_eq!(startup.await, Ok(()));
    drop(cleanup.await);
    let projection = world.projection();
    assert_eq!(projection.provider_sessions.len(), 1);
    assert_eq!(world.run_status(), "running");
    assert_worked_in_worktree(&world);
}

/// Which folders overlap is up to the lease, whose own tests are in ortresd. What the service
/// owes it is the folder the provider will work in.
#[tokio::test]
async fn does_not_start_provider_work_in_the_restoring_checkout_until_the_restore_finishes() {
    for (worktree_path, folder) in [(None, PROJECT_ROOT), (Some(WORKTREE), WORKTREE)] {
        let world = World::new(Options {
            worktree_path,
            ..in_worktree()
        });
        let restore = world.leases.restore(folder).await;
        let mut startup = Box::pin(world.start());
        assert!(poll!(&mut startup).is_pending(), "{folder}");
        assert_eq!(world.count("getTurnStartContext"), 0, "{folder}");
        assert_eq!(world.count("open"), 0, "{folder}");
        drop(restore);
        assert_eq!(startup.await, Ok(()), "{folder}");
        assert_eq!(world.count("open"), 1, "{folder}");
        assert_eq!(world.count("startRootRun"), 1, "{folder}");
    }
}

#[tokio::test]
async fn reads_current_startup_state_after_waiting_for_the_workspace_lease() {
    let world = World::new(in_worktree());
    let holder = world.leases.hold(WORKTREE).await;
    let mut startup = Box::pin(world.start());
    assert!(poll!(&mut startup).is_pending());
    assert_eq!(world.count("getThreadRecords"), 1);
    assert_eq!(world.count("getTurnStartContext"), 0);
    world.change_run(&json!({ "status": "running" }));
    drop(holder);
    assert_eq!(startup.await, Ok(()));
    assert_eq!(world.count("open"), 0);
    assert_eq!(world.count("startRootRun"), 0);
}

#[tokio::test]
async fn starts_another_provider_in_the_same_checkout_while_a_turn_is_pending() {
    let leases = Arc::<Leases>::default();
    let first = World::on_leases(in_worktree(), Arc::clone(&leases));
    let second = World::on_leases(in_worktree(), leases);
    let release_turn = Latch::new();
    first.on("startRootRun", {
        let release_turn = release_turn.clone();
        move |_, _| {
            let released = release_turn.wait();
            async move {
                released.await;
                Go::On
            }
        }
    });
    let mut pending = Box::pin(first.start());
    assert!(poll!(&mut pending).is_pending());
    assert_eq!(first.count("startRootRun"), 1);
    assert_eq!(second.start().await, Ok(()));
    assert_eq!(second.count("startRootRun"), 1);
    assert_eq!(second.run_status(), "running");
    release_turn.open();
    assert_eq!(pending.await, Ok(()));
}

/// Holds `step` until the answered latch opens. The other one opens once the step is reached.
fn gate(world: &World, step: &'static str) -> (Latch, Latch) {
    let (entered, release) = (Latch::new(), Latch::new());
    let gate = (entered.clone(), release.clone());
    world.on(step, move |_, _| {
        gate.0.open();
        let released = gate.1.wait();
        async move {
            released.await;
            Go::On
        }
    });
    (entered, release)
}

#[tokio::test]
async fn does_not_continue_startup_when_replaced_or_interrupted_during_a_boundary() {
    for (boundary, loss) in [
        ("resolveRuntimePolicy", "replaced"),
        ("open", "interrupted"),
        // Not in TypeScript: the other loss at each boundary.
        ("resolveRuntimePolicy", "interrupted"),
        ("open", "replaced"),
    ] {
        let name = format!("{loss} during {boundary}");
        let world = World::new(Options {
            text: "Continue".to_owned(),
            runs_turns: true,
            ..Options::default()
        });
        let (entered, release) = gate(&world, boundary);
        let startup = fork_start(&world);
        entered.wait().await;
        if loss == "replaced" {
            world.change_run(&json!({ "activeAttemptId": "replacement-attempt" }));
            let attempts = &mut world.state().projection.attempts;
            let mut replacement = attempts[0].clone();
            replacement["id"] = json!("replacement-attempt");
            replacement["attemptOrdinal"] = json!(2);
            attempts.push(replacement);
        } else {
            world.interrupt_run();
        }
        let updated = world.projection();
        release.open();
        assert_eq!(startup.await.unwrap(), Ok(()), "{name}");

        assert_eq!(
            world.count("open"),
            usize::from(boundary == "open"),
            "{name}"
        );
        for step in [
            "ensureThread",
            "resumeThread",
            "forkThread",
            "startRootRun",
            "writeIfRunCurrent",
        ] {
            assert_eq!(world.count(step), 0, "{name}: {step}");
        }
        assert_eq!(world.events(), Vec::<Value>::new(), "{name}");
        assert_eq!(world.projection(), updated, "{name}");
        assert!(world.leases.are_free(), "{name}");
    }
}
