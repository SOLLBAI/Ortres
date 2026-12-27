//! A preparation that is cancelled, and what it leaves behind.

use std::sync::Arc;

use serde_json::json;
use tokio::sync::Notify;

use super::fixture::{FakeGit, Harness, Options, ROOT, input, ok, worktree};
use crate::thread_launch_service::*;
use crate::worktree_setup_tracker::WorktreeSetupPhase;

#[tokio::test]
async fn cancels_tracked_setup_before_provider_work_is_released() {
    let (entered, renamed) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let harness = Harness::with(Options {
        git: FakeGit {
            rename_branch: Box::new({
                let renamed = Arc::clone(&renamed);
                move |input| {
                    renamed.notify_one();
                    ok(input.new_branch)
                }
            }),
            delete_local_branch: Box::new(|cwd, _| {
                assert_eq!(cwd, ROOT);
                ok(())
            }),
            ..FakeGit::default()
        },
        run_setup: Box::new({
            let entered = Arc::clone(&entered);
            move |_| {
                let (entered, renamed) = (Arc::clone(&entered), Arc::clone(&renamed));
                Box::pin(async move {
                    renamed.notified().await;
                    entered.notify_one();
                    std::future::pending().await
                })
            }
        }),
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..input(
            "launch:cancel-tracked",
            "thread:cancel-tracked",
            Some("Start"),
        )
    };
    let launched = harness.launch(launch).await.unwrap();
    let thread_id = &launched.thread_id;
    harness.world.ends(entered.notified()).await;
    assert_eq!(
        harness.setup(thread_id).unwrap().phase,
        WorktreeSetupPhase::Running
    );
    assert!(harness.cancel(thread_id).await);
    assert_eq!(
        harness.setup(thread_id).unwrap().phase,
        WorktreeSetupPhase::Cancelled
    );
    assert_eq!(harness.run(thread_id).await["status"], json!("failed"));
    assert!(harness.thread(thread_id).await["worktreePath"].is_null());
    assert_eq!(
        *harness.calls.deleted_branches.lock().unwrap(),
        ["generated-branch"]
    );
    let released = harness.world.effects("launch:cancel-tracked:release").await;
    assert!(released.is_empty());
}
