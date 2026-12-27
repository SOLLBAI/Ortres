//! Scratch and other folders that are not Git repositories: a thread there gets no worktree.

use std::sync::{Arc, Mutex};

use serde_json::json;

use super::fixture::{
    FakeGit, FakeManagedFolders, Harness, OTHER_PROJECT, Options, PROJECT, ROOT, created, fails,
    input, now, ok, worktree_from_origin,
};
use crate::orchestrator::prelude::text;
use crate::thread_launch_service::*;

/// `scratchHarness`: [`PROJECT`] stands for a plain folder, not a Git repository, so Git fails
/// there with the error a real one raises. It is the Scratch project unless `scratch` is false.
/// Answers the threads that got a folder of their own.
async fn scratch_harness(scratch: bool) -> (Harness, Arc<Mutex<Vec<String>>>) {
    let claimed = Arc::new(Mutex::new(Vec::<String>::new()));
    let harness = Harness::with(Options {
        managed_folders: FakeManagedFolders {
            is_scratch: scratch,
            // Only a root launch asks, and in these tests only the Scratch project has one.
            folder_for_thread: Box::new({
                let claimed = Arc::clone(&claimed);
                move |thread_id: &str, _: &str| {
                    if !scratch {
                        return ok(None);
                    }
                    let mut claimed = claimed.lock().unwrap();
                    claimed.push(thread_id.to_owned());
                    ok(Some(format!("/scratch/folder-{}", claimed.len())))
                }
            }),
        },
        git: FakeGit {
            repository_root: Box::new(|cwd| ok((cwd != ROOT).then(|| cwd.to_owned()))),
            // The other project is a repository Git cannot read, which must not count as none.
            is_git_repository: Box::new(|cwd| {
                if cwd == ROOT {
                    ok(false)
                } else {
                    fails("fatal: bad config line 1")
                }
            }),
            create_worktree: Box::new(|input, _| {
                let answer = if input.cwd == ROOT {
                    Err(CreateWorktreeError::Other(
                        "Failed to resolve the VCS driver for this Git command.".into(),
                    ))
                } else {
                    Ok(CreatedWorktree {
                        path: "/other-repo-worktrees/feature".to_owned(),
                        ..created(&input)
                    })
                };
                now(answer)
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    (harness, claimed)
}

fn setup_path(harness: &Harness) -> String {
    harness.calls.setups.lock().unwrap()[0].1.clone()
}

/// The launch of a thread in Scratch, released past preparation in its own folder.
async fn assert_released_in_scratch_folder(harness: &Harness, thread_id: &str) {
    let scratch = harness.preparation_settled(thread_id).await;
    assert_eq!(
        scratch["thread"]["worktreePath"],
        json!("/scratch/folder-1")
    );
    // Released past preparation; provider execution is disabled here.
    assert_eq!(scratch["runs"][0]["status"], json!("starting"));
    assert_eq!(
        scratch["runs"][0]["workspacePreparation"],
        json!({"type": "existing_worktree", "worktreePath": "/scratch/folder-1"})
    );
    assert_eq!(setup_path(harness), "/scratch/folder-1");
    assert!(harness.calls.created_worktrees.lock().unwrap().is_empty());
}

#[tokio::test]
async fn launches_a_worktree_request_for_scratch_at_the_root_in_its_own_folder() {
    let (harness, claimed) = scratch_harness(true).await;
    let strategy = worktree_from_origin("main", None);
    let check = CheckWorktreeBaseInput {
        project_id: PROJECT.to_owned(),
        workspace_strategy: strategy.clone(),
        command_id: None,
    };
    let checked = harness.launches.check_worktree_base(&check);
    harness.world.ends(checked).await.unwrap();
    let launch = ThreadLaunchInput {
        workspace_strategy: strategy.clone(),
        ..input(
            "command:launch:scratch-worktree",
            "thread:launch:scratch-worktree",
            Some("Tidy my notes"),
        )
    };
    let launched = harness.launch(launch).await.unwrap();
    assert_released_in_scratch_folder(&harness, &launched.thread_id).await;

    // A Git project still gets the worktree it asked for.
    let other = ThreadLaunchInput {
        workspace_strategy: strategy,
        project_id: OTHER_PROJECT.to_owned(),
        ..input(
            "command:launch:git-worktree",
            "thread:launch:git-worktree",
            Some("Build the feature"),
        )
    };
    let other = harness.launch(other).await.unwrap();
    let git = harness.preparation_settled(&other.thread_id).await;
    assert_eq!(git["runs"][0]["status"], json!("starting"));
    assert_eq!(
        text(&git["runs"][0]["workspacePreparation"], "type"),
        Some("worktree")
    );
    assert_eq!(
        git["thread"]["worktreePath"],
        json!("/other-repo-worktrees/feature")
    );
    assert_eq!(
        harness.calls.created_worktrees.lock().unwrap()[0].cwd,
        "/other-repo"
    );
    assert_eq!(*claimed.lock().unwrap(), [launched.thread_id]);
}

/// The launch's part of "stores a non-Git scheduled task at the root and keeps worktrees
/// elsewhere": what `upsert` of a scheduled task asks it.
async fn knows_which_project_is_not_a_git_repository(scratch: bool) {
    let (harness, _) = scratch_harness(scratch).await;
    let plain = harness.launches.is_non_git_project(PROJECT);
    assert!(harness.world.ends(plain).await, "Scratch: {scratch}");
    let git = harness.launches.is_non_git_project(OTHER_PROJECT);
    assert!(!harness.world.ends(git).await, "Scratch: {scratch}");
}

#[tokio::test]
async fn stores_a_non_git_scheduled_task_at_the_root_and_keeps_worktrees_elsewhere_scratch_true() {
    knows_which_project_is_not_a_git_repository(true).await;
}

#[tokio::test]
async fn stores_a_non_git_scheduled_task_at_the_root_and_keeps_worktrees_elsewhere_scratch_false() {
    knows_which_project_is_not_a_git_repository(false).await;
}

#[tokio::test]
async fn runs_a_scratch_scheduled_task_saved_with_a_worktree_in_its_own_folder() {
    let (harness, _) = scratch_harness(true).await;
    // What `runNow` of a scheduled task without a thread launches. Tasks saved before Scratch was
    // coerced still hold a worktree strategy.
    let task = "scheduled-task:scratch-stored";
    let fire_key = format!("{task}:{}:manual", harness.world.clock_millis());
    let launch = ThreadLaunchInput {
        thread_id: None,
        title: "Daily summary".to_owned(),
        workspace_strategy: worktree_from_origin("main", None),
        initial_message: Some(ThreadLaunchInitialMessage {
            message_id: Some(format!("scheduled-task-message:{fire_key}")),
            scheduled_task_id: Some(task.to_owned()),
            text: "Summarize the day.".to_owned(),
            ..ThreadLaunchInitialMessage::default()
        }),
        ..input(&format!("scheduled-task:{fire_key}"), "unused", None)
    };
    harness.launch(launch).await.unwrap();
    let listed = harness.threads.list_project_threads(Some(PROJECT), false);
    let listed = listed.await.unwrap();
    let thread = listed.first().expect("the launch made a thread");
    assert_released_in_scratch_folder(&harness, &thread.id).await;
}
