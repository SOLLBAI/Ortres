//! Endings of a launch that TypeScript has no case for: what is left when a step fails, when the
//! service closes, and when a cancel comes at the worst moment.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Notify;

use super::fixture::{
    FakeGit, Harness, Options, PROJECT, WORKTREE, fails, hangs, input, now, ok, started, worktree,
};
use crate::orchestrator::prelude::{list, text};
use crate::thread_launch_service::*;
use crate::worktree_setup_tracker::WorktreeSetupPhase;

const THREAD: &str = "thread:ending";

fn worktree_launch(branch: Option<&str>) -> ThreadLaunchInput {
    ThreadLaunchInput {
        workspace_strategy: worktree("main", branch),
        ..input("launch:ending", THREAD, Some("Start"))
    }
}

/// Launches with a setup script that hangs, and answers once it runs.
async fn launched_into_setup(git: FakeGit, branch: Option<&str>) -> Harness {
    let entered = Arc::new(Notify::new());
    let harness = Harness::with(Options {
        git,
        run_setup: Box::new({
            let entered = Arc::clone(&entered);
            move |_| {
                entered.notify_one();
                hangs()
            }
        }),
        ..Options::default()
    })
    .await;
    harness.launch(worktree_launch(branch)).await.unwrap();
    harness.world.ends(entered.notified()).await;
    harness
}

fn failure_message(projection: &Value) -> String {
    let mut items = list(projection, "turnItems").iter();
    let error = items.find(|item| text(item, "type") == Some("error"));
    let failure = &error.unwrap()["failure"];
    text(failure, "message").unwrap().to_owned()
}

#[tokio::test]
async fn closing_the_service_ends_a_preparation_and_takes_its_worktree_back() {
    let harness = launched_into_setup(FakeGit::default(), Some("feature")).await;
    harness.world.ends(harness.launches.close()).await;
    assert_eq!(*harness.calls.removed_worktrees.lock().unwrap(), [WORKTREE]);
    assert_eq!(*harness.calls.deleted_branches.lock().unwrap(), ["feature"]);
    let projection = harness.world.projection(THREAD).await;
    assert_eq!(projection["runs"][0]["status"], json!("failed"));
    assert_eq!(projection["thread"].get("worktreePath"), Some(&Value::Null));
    assert!(failure_message(&projection).contains("Worktree setup cancelled."));
}

#[tokio::test]
async fn a_launch_that_comes_after_the_close_stores_nothing_and_its_retry_runs_once() {
    let harness = Harness::new().await;
    harness.world.ends(harness.launches.close()).await;
    let refused = harness.launch(worktree_launch(None)).await;
    let ThreadLaunchFailure::Launch(refused) = refused.unwrap_err() else {
        panic!("expected ThreadLaunchError");
    };
    assert_eq!(refused.cause.to_string(), "The launch was interrupted.");
    let listed = harness.threads.list_project_threads(Some(PROJECT), false);
    assert!(listed.await.unwrap().is_empty());

    let harness = harness.restarted(Options::default());
    let launched = harness.launch(worktree_launch(None)).await.unwrap();
    assert!(!launched.resumed);
    harness.settled().await;
    harness.run(THREAD).await;
}

#[tokio::test]
async fn a_launch_that_the_close_ended_is_replayed_and_goes_on_when_it_is_retried() {
    let harness = launched_into_setup(FakeGit::default(), None).await;
    harness.world.ends(harness.launches.close()).await;
    let ended = harness.run(THREAD).await;
    assert_eq!(ended["status"], json!("failed"));

    let harness = harness.restarted(Options::default());
    let replayed = harness.launch(worktree_launch(None)).await.unwrap();
    assert!(replayed.resumed);
    harness.settled().await;
    // `run` fails when there is a second one.
    assert_eq!(harness.run(THREAD).await, ended);
    assert!(harness.calls.setups.lock().unwrap().is_empty());

    let retry = harness.preparation("command:retry", THREAD, &ended);
    let retried = harness.launches.retry_preparation(retry);
    harness.world.ends(retried).await.unwrap();
    harness.settled().await;
    let run = harness.run(THREAD).await;
    assert_eq!(run["id"], ended["id"]);
    assert!(
        !["failed", "preparing"].contains(&text(&run, "status").unwrap()),
        "{run}"
    );
    assert_eq!(harness.calls.setups.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_launch_whose_caller_went_away_goes_on_and_is_not_repeated() {
    let (claiming, allow) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let harness = Harness::with(Options {
        dispatch: Some(Box::new({
            let (claiming, allow) = (Arc::clone(&claiming), Arc::clone(&allow));
            move |command, threads| {
                let (claiming, allow) = (Arc::clone(&claiming), Arc::clone(&allow));
                Box::pin(async move {
                    if command["type"] == "thread.create" {
                        claiming.notify_one();
                        allow.notified().await;
                    }
                    threads.dispatch(&command).await
                })
            }
        })),
        ..Options::default()
    })
    .await;
    {
        let mut launch = Box::pin(harness.launches.launch(worktree_launch(None)));
        let claimed = async {
            tokio::select! {
                _ = &mut launch => panic!("the launch did not wait"),
                () = claiming.notified() => {}
            }
        };
        harness.world.ends(claimed).await;
    }
    allow.notify_one();
    harness.settled().await;
    let first = harness.run(THREAD).await;
    assert_eq!(harness.calls.setups.lock().unwrap().len(), 1);

    allow.notify_one();
    let retried = harness.launch(worktree_launch(None)).await.unwrap();
    assert!(retried.resumed);
    harness.settled().await;
    assert_eq!(harness.run(THREAD).await["id"], first["id"]);
    assert_eq!(harness.calls.setups.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_cancel_during_the_rename_deletes_the_branch_under_its_new_name() {
    let (renaming, allow_rename) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let harness = Harness::with(Options {
        git: FakeGit {
            rename_branch: Box::new({
                let (renaming, allow_rename) = (Arc::clone(&renaming), Arc::clone(&allow_rename));
                move |input| {
                    let (renaming, allow_rename) =
                        (Arc::clone(&renaming), Arc::clone(&allow_rename));
                    Box::pin(async move {
                        renaming.notify_one();
                        allow_rename.notified().await;
                        Ok(input.new_branch)
                    })
                }
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    harness.launch(worktree_launch(None)).await.unwrap();
    harness.world.ends(renaming.notified()).await;
    assert!(harness.calls.setups.lock().unwrap().is_empty());
    let cancelled = async {
        harness.turns().await;
        // Git still renames, so the clean-up has to wait for the name.
        assert!(harness.calls.removed_worktrees.lock().unwrap().is_empty());
        allow_rename.notify_one();
    };
    let (cancelled, ()) = futures::future::join(harness.cancel(THREAD), cancelled).await;
    assert!(cancelled);
    assert_eq!(
        *harness.calls.deleted_branches.lock().unwrap(),
        ["generated-branch"]
    );
    assert!(harness.thread(THREAD).await["branch"].is_null());
}

#[tokio::test]
async fn a_worktree_that_cannot_be_removed_stays_with_its_thread() {
    let git = FakeGit {
        remove_worktree: Box::new(|_, _| fails("The folder is in use.")),
        ..FakeGit::default()
    };
    let harness = launched_into_setup(git, Some("feature")).await;
    assert!(harness.cancel(THREAD).await);
    assert!(harness.calls.deleted_branches.lock().unwrap().is_empty());
    let thread = harness.thread(THREAD).await;
    assert_eq!(thread["worktreePath"], json!(WORKTREE));
    assert_eq!(thread["branch"], json!("feature"));
    assert_eq!(harness.run(THREAD).await["status"], json!("failed"));
}

#[tokio::test]
async fn a_worktree_that_git_could_not_finish_is_taken_back() {
    let harness = Harness::with(Options {
        git: FakeGit {
            create_worktree: Box::new(|_, progress| {
                progress.on_worktree_claimed(WORKTREE);
                now(Err(CreateWorktreeError::Other("The disk is full.".into())))
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(Some("feature"));
    harness.launch(launch).await.unwrap();
    harness.settled().await;
    assert_eq!(*harness.calls.removed_worktrees.lock().unwrap(), [WORKTREE]);
    assert_eq!(*harness.calls.deleted_branches.lock().unwrap(), ["feature"]);
    assert!(harness.calls.setups.lock().unwrap().is_empty());
    let projection = harness.world.projection(THREAD).await;
    assert_eq!(projection["runs"][0]["status"], json!("failed"));
    assert!(failure_message(&projection).contains("The disk is full."));
}

#[tokio::test]
async fn a_preparation_that_panics_fails_its_run_and_takes_its_worktree_back() {
    let harness = Harness::with(Options {
        git: FakeGit {
            create_worktree: Box::new(|_, progress| {
                progress.on_worktree_claimed(WORKTREE);
                panic!("Git is broken.")
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(Some("feature"));
    harness.launch(launch).await.unwrap();
    harness.settled().await;
    assert_eq!(*harness.calls.removed_worktrees.lock().unwrap(), [WORKTREE]);
    assert_eq!(*harness.calls.deleted_branches.lock().unwrap(), ["feature"]);
    assert_eq!(
        harness.setup(THREAD).unwrap().phase,
        WorktreeSetupPhase::Failed
    );
    let projection = harness.world.projection(THREAD).await;
    assert_eq!(projection["runs"][0]["status"], json!("failed"));
    assert_eq!(
        failure_message(&projection),
        "Workspace preparation failed: Git is broken."
    );
}

#[tokio::test]
async fn a_clean_up_that_panics_still_fails_the_run() {
    let git = FakeGit {
        remove_worktree: Box::new(|_, _| panic!("Git is broken.")),
        ..FakeGit::default()
    };
    let harness = launched_into_setup(git, Some("feature")).await;
    assert!(harness.cancel(THREAD).await);
    assert_eq!(harness.run(THREAD).await["status"], json!("failed"));
}

#[tokio::test]
async fn a_cancel_while_the_setup_script_runs_closes_its_terminal() {
    let waited_for = Arc::new(Notify::new());
    let harness = Harness::with(Options {
        run_setup: Box::new({
            let waited_for = Arc::clone(&waited_for);
            move |_| {
                let waited_for = Arc::clone(&waited_for);
                let completion = Box::pin(async move {
                    waited_for.notify_one();
                    std::future::pending().await
                });
                ok(Some(started(false, Some(completion))))
            }
        }),
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(Some("feature"));
    harness.launch(launch).await.unwrap();
    harness.world.ends(waited_for.notified()).await;
    assert!(harness.calls.closed_terminals.lock().unwrap().is_empty());
    assert!(harness.cancel(THREAD).await);
    assert_eq!(
        *harness.calls.closed_terminals.lock().unwrap(),
        [(THREAD.to_owned(), "setup-setup".to_owned())]
    );
    assert_eq!(*harness.calls.removed_worktrees.lock().unwrap(), [WORKTREE]);
    assert_eq!(harness.run(THREAD).await["status"], json!("failed"));
}

#[tokio::test]
async fn a_failed_setup_script_keeps_the_worktree_and_a_retry_reuses_it() {
    let exits = std::sync::Mutex::new(vec![0, 1]);
    let harness = Harness::with(Options {
        run_setup: Box::new(move |_| {
            let exit = exits.lock().unwrap().pop().unwrap();
            ok(Some(started(false, Some(now(Some(exit))))))
        }),
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(Some("feature"));
    harness.launch(launch).await.unwrap();
    harness.settled().await;
    assert_eq!(
        harness.setup(THREAD).unwrap().phase,
        WorktreeSetupPhase::Failed
    );
    let failed = harness.run(THREAD).await;
    assert_eq!(failed["status"], json!("failed"));
    assert_eq!(
        harness.thread(THREAD).await["worktreePath"],
        json!(WORKTREE)
    );
    assert!(harness.calls.removed_worktrees.lock().unwrap().is_empty());
    // The user reads there why it failed.
    assert!(harness.calls.closed_terminals.lock().unwrap().is_empty());

    let retry = harness.preparation("launch:ending:retry", THREAD, &failed);
    let retried = harness.launches.retry_preparation(retry);
    harness.world.ends(retried).await.unwrap();
    harness.settled().await;
    assert_eq!(harness.run(THREAD).await["status"], json!("starting"));
    assert_eq!(harness.calls.created_worktrees.lock().unwrap().len(), 1);
    assert_eq!(harness.calls.setups.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_cancel_after_the_release_leaves_the_worktree_to_the_agent() {
    let harness = Harness::with(Options {
        run_setup: Box::new(|_| ok(Some(started(true, Some(hangs()))))),
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(Some("feature"));
    harness.launch(launch).await.unwrap();
    harness.preparation_settled(THREAD).await;
    harness.turns().await;
    assert!(!harness.cancel(THREAD).await);
    harness.world.ends(harness.launches.close()).await;
    assert!(harness.calls.removed_worktrees.lock().unwrap().is_empty());
    assert_eq!(harness.run(THREAD).await["status"], json!("starting"));
    assert_eq!(
        harness.thread(THREAD).await["worktreePath"],
        json!(WORKTREE)
    );
}

#[tokio::test]
async fn a_launch_into_a_project_that_is_missing_or_still_cloned_stores_nothing() {
    let harness = Harness::new().await;
    let missing = ThreadLaunchInput {
        project_id: "gone".to_owned(),
        ..worktree_launch(None)
    };
    *harness.clones.0.lock().unwrap() = None;
    let missing = harness.launch(missing).await.unwrap_err();
    *harness.clones.0.lock().unwrap() = Some("The project is still being cloned.");
    let cloning = harness.launch(worktree_launch(None)).await.unwrap_err();
    for (failure, cause) in [
        (missing, "Project not found."),
        (cloning, "The project is still being cloned."),
    ] {
        let ThreadLaunchFailure::Launch(failure) = failure else {
            panic!("expected ThreadLaunchError, got {failure:?}");
        };
        assert_eq!(failure.operation, ThreadLaunchOperation::ResolveProject);
        assert_eq!(failure.cause.to_string(), cause);
    }
    assert_eq!(harness.world.shell(THREAD).await, None);
    let listed = harness.threads.list_project_threads(Some(PROJECT), true);
    assert!(listed.await.unwrap().is_empty());
}
