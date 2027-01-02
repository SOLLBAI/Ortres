//! The setup card of a preparation, and the setup script that it runs.

use std::sync::{Arc, Mutex, OnceLock};

use serde_json::json;
use tokio::sync::{Notify, mpsc, oneshot};

use super::fixture::{
    FakeGit, Harness, Options, WORKTREE, created, input, ok, send, started, worktree,
};
use crate::dispatch_mode_limit::RuntimeMode;
use crate::orchestrator::world::commands::on;
use crate::thread_launch_service::*;
use crate::thread_management_service::ThreadManagementService;
use crate::worktree_setup_tracker::{
    WorktreeSetupPhase, WorktreeSetupStageId, WorktreeSetupStageStatus,
};

/// A launch of a new worktree from `main`, whose first message is `message`.
fn worktree_launch(
    command: &str,
    thread: &str,
    message: &str,
    branch: Option<&str>,
) -> ThreadLaunchInput {
    ThreadLaunchInput {
        workspace_strategy: worktree("main", branch),
        ..input(command, thread, Some(message))
    }
}

fn by_an_agent(launch: ThreadLaunchInput) -> ThreadLaunchInput {
    ThreadLaunchInput {
        created_by: "agent".to_owned(),
        creation_source: "mcp".to_owned(),
        ..launch
    }
}

fn setup_script_status(harness: &Harness, thread_id: &str) -> WorktreeSetupStageStatus {
    harness
        .stage(thread_id, WorktreeSetupStageId::SetupScript)
        .status
}

/// The status and the detail of the submodule stage.
fn submodules(harness: &Harness, thread_id: &str) -> (WorktreeSetupStageStatus, Option<String>) {
    let stage = harness.stage(thread_id, WorktreeSetupStageId::Submodules);
    (stage.status, stage.detail)
}

#[tokio::test]
async fn an_agent_s_launch_leaves_the_project_s_setup_script_unrun_when_its_thread_leaves_full_access_while_the_worktree_is_made()
 {
    let threads: Arc<OnceLock<Arc<ThreadManagementService>>> = Arc::default();
    let harness = Harness::with(Options {
        git: FakeGit {
            create_worktree: Box::new({
                let threads = Arc::clone(&threads);
                move |input, _| {
                    let threads = Arc::clone(&threads);
                    Box::pin(async move {
                        let lower = on(
                            "thread:lowered",
                            "thread.runtime-mode.set",
                            json!({
                                "commandId": "launch:lowered:lower",
                                "runtimeMode": "approval-required",
                            }),
                        );
                        send(lower, Arc::clone(threads.get().unwrap()))
                            .await
                            .unwrap();
                        Ok(created(&input))
                    })
                }
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    assert!(threads.set(Arc::clone(&harness.threads)).is_ok());
    let launch = by_an_agent(worktree_launch(
        "launch:lowered",
        "thread:lowered",
        "Start",
        Some("feature/lowered"),
    ));
    let launched = harness.launch(launch).await.unwrap();

    harness.settled().await;
    assert_eq!(
        setup_script_status(&harness, &launched.thread_id),
        WorktreeSetupStageStatus::Skipped
    );
    assert!(harness.calls.setups.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_agent_s_launch_from_a_thread_below_full_access_leaves_the_project_s_setup_script_unrun()
{
    let harness = Harness::new().await;
    let launch = async |name: &str, runtime_mode: RuntimeMode| {
        let launch = by_an_agent(worktree_launch(
            &format!("launch:{name}"),
            &format!("thread:{name}"),
            "Start",
            Some(&format!("feature/{name}")),
        ));
        let launch = ThreadLaunchInput {
            runtime_mode,
            ..launch
        };
        let launched = harness.launch(launch).await.unwrap();
        harness.settled().await;
        setup_script_status(&harness, &launched.thread_id)
    };

    assert_eq!(
        launch("supervised", RuntimeMode::ApprovalRequired).await,
        WorktreeSetupStageStatus::Skipped
    );
    assert!(harness.calls.setups.lock().unwrap().is_empty());

    launch("full", RuntimeMode::FullAccess).await;
    assert_eq!(harness.calls.setups.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn deletes_a_claimed_worktree_s_branch_when_setup_is_cancelled_before_checkout_returns() {
    let claimed = Arc::new(Notify::new());
    let harness = Harness::with(Options {
        git: FakeGit {
            create_worktree: Box::new({
                let claimed = Arc::clone(&claimed);
                move |_, progress| {
                    let claimed = Arc::clone(&claimed);
                    Box::pin(async move {
                        progress.on_worktree_claimed(WORKTREE);
                        claimed.notify_one();
                        std::future::pending().await
                    })
                }
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(
        "launch:cancel-claimed",
        "thread:cancel-claimed",
        "Start",
        None,
    );
    let launched = harness.launch(launch).await.unwrap();
    harness.world.ends(claimed.notified()).await;
    assert!(harness.cancel(&launched.thread_id).await);
    assert_eq!(*harness.calls.removed_worktrees.lock().unwrap(), [WORKTREE]);
    let asked = harness.calls.created_worktrees.lock().unwrap()[0]
        .new_ref_name
        .clone();
    assert_eq!(*harness.calls.deleted_branches.lock().unwrap(), [asked]);
}

#[tokio::test]
async fn reports_submodule_downloads_as_their_own_setup_step() {
    let (progress_ready, mut progress) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let harness = Harness::with(Options {
        git: FakeGit {
            create_worktree: Box::new({
                let release = Arc::clone(&release);
                move |input, progress| {
                    let (progress_ready, release) = (progress_ready.clone(), Arc::clone(&release));
                    Box::pin(async move {
                        let _ = progress_ready.send(progress);
                        release.notified().await;
                        Ok(created(&input))
                    })
                }
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(
        "launch:submodule-progress",
        "thread:submodule-progress",
        "Start",
        None,
    );
    let launched = harness.launch(launch).await.unwrap();
    let thread_id = launched.thread_id.as_str();
    let progress = harness.world.ends(progress.recv()).await.unwrap();

    progress.on_submodules_started();
    progress.on_submodule_line("Receiving objects:  20% (2/10), 4.00 MiB | 1.50 MiB/s");
    progress.on_submodule_line("Receiving objects:  30% (3/10), 6.00 MiB | 1.50 MiB/s");
    assert_eq!(
        harness
            .stage(thread_id, WorktreeSetupStageId::Checkout)
            .status,
        WorktreeSetupStageStatus::Done
    );
    assert_eq!(
        submodules(&harness, thread_id),
        (
            WorktreeSetupStageStatus::Running,
            Some("Receiving objects: 20% (2/10), 4.00 MiB | 1.50 MiB/s".to_owned())
        )
    );

    harness.advance(1000).await;
    progress.on_submodule_line("Receiving objects:  60% (6/10), 12.00 MiB | 1.50 MiB/s");
    assert_eq!(
        submodules(&harness, thread_id).1.as_deref(),
        Some("Receiving objects: 60% (6/10), 12.00 MiB | 1.50 MiB/s")
    );

    progress.on_submodule_line("Submodule path 'vendor/o'hare': checked out 'abc'");
    progress.on_submodules_finished(true, None);
    release.notify_one();
    harness
        .setup_reaches(thread_id, |setup| {
            setup.phase != WorktreeSetupPhase::Running
        })
        .await;
    assert_eq!(
        submodules(&harness, thread_id),
        (
            WorktreeSetupStageStatus::Done,
            Some("vendor/o'hare".to_owned())
        )
    );
}

#[tokio::test]
async fn releases_an_async_setup_before_its_completion_with_exit() {
    for exit_code in [0, 1] {
        let (completion, completed) = oneshot::channel::<i64>();
        let completed = Mutex::new(Some(completed));
        let harness = Harness::with(Options {
            run_setup: Box::new(move |_| {
                let completed = completed.lock().unwrap().take().unwrap();
                ok(Some(started(
                    true,
                    Some(Box::pin(async move { completed.await.ok() })),
                )))
            }),
            ..Options::default()
        })
        .await;
        let launch = worktree_launch(
            &format!("command:launch:async-{exit_code}"),
            &format!("thread:launch:async-{exit_code}"),
            "Start during setup",
            None,
        );
        let launched = harness.launch(launch).await.unwrap();
        let thread_id = launched.thread_id.as_str();
        harness
            .setup_reaches(thread_id, |setup| {
                setup.stages.iter().any(|stage| {
                    stage.id == WorktreeSetupStageId::Agent
                        && stage.status == WorktreeSetupStageStatus::Done
                })
            })
            .await;
        assert_eq!(
            harness.run(thread_id).await["status"],
            json!("starting"),
            "exit {exit_code}"
        );
        assert_eq!(
            harness.setup(thread_id).unwrap().phase,
            WorktreeSetupPhase::Running,
            "exit {exit_code}"
        );
        completion.send(exit_code).unwrap();
        harness
            .setup_reaches(thread_id, |setup| setup.phase == WorktreeSetupPhase::Done)
            .await;
        let expected = if exit_code == 0 {
            WorktreeSetupStageStatus::Done
        } else {
            WorktreeSetupStageStatus::Failed
        };
        assert_eq!(
            setup_script_status(&harness, thread_id),
            expected,
            "exit {exit_code}"
        );
        assert_eq!(
            submodules(&harness, thread_id),
            (WorktreeSetupStageStatus::Skipped, Some("none".to_owned())),
            "exit {exit_code}"
        );
        assert_eq!(
            harness.run(thread_id).await["status"],
            json!("starting"),
            "exit {exit_code}"
        );
    }
}
