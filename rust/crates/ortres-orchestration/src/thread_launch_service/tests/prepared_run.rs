//! A run that waits for its workspace: its retry, its failure, and what is queued behind it.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use tokio::sync::Notify;

use super::fixture::{
    FakeGit, Harness, Options, fails, held_setup, input, ok, send, send_input, worktree,
    worktree_from_origin,
};
use crate::orchestrator::OrchestratorError;
use crate::orchestrator::prelude::list;
use crate::thread_launch_service::*;
use crate::thread_management_service::{
    SendDelivery, ThreadManagementFailure, ThreadManagementSendMode as Mode,
};

const UNREACHABLE: &str = "Git could not reach the remote.";

fn remote_main() -> WorktreeBaseCommit {
    WorktreeBaseCommit {
        commit_sha: "remote-main-sha".to_owned(),
        remote_ref_name: "origin/main".to_owned(),
    }
}

fn last_run(projection: &Value) -> Value {
    list(projection, "runs").last().unwrap().clone()
}

/// Sends a user's message and tells how it was delivered.
async fn sent(
    harness: &Harness,
    command: &str,
    thread: &str,
    message: &str,
    text: &str,
    mode: Mode,
) {
    let input = send_input(command, thread, message, text, mode);
    let sent = harness.world.ends(harness.threads.send_to_thread(&input));
    assert_eq!(sent.await.unwrap().delivery, SendDelivery::Queued);
}

#[tokio::test]
async fn rejects_a_preparation_retry_after_the_project_disables_its_provider() {
    let fetch_attempts = Arc::new(AtomicUsize::new(0));
    let harness = Harness::with(Options {
        git: FakeGit {
            fetch_worktree_base_commit: Box::new({
                let fetch_attempts = Arc::clone(&fetch_attempts);
                move |_: &str, _: &WorktreeBaseRemote| {
                    if fetch_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        fails(UNREACHABLE)
                    } else {
                        ok(Some(remote_main()))
                    }
                }
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree_from_origin("main", None),
        ..input(
            "command:launch:disabled-preparation-retry",
            "thread:launch:disabled-preparation-retry",
            Some("Start from origin"),
        )
    };
    let launched = harness.launch(launch).await.unwrap();
    harness.preparation_settled(&launched.thread_id).await;
    harness.disable_codex();

    let retry = harness.preparation(
        "command:launch:disabled-preparation-retry:retry",
        &launched.thread_id,
        &launched.projection["runs"][0],
    );
    let error = harness
        .world
        .ends(harness.launches.retry_preparation(retry));
    let error = error.await.unwrap_err();

    let ThreadManagementFailure::Management(error) = error else {
        panic!("{error:?}");
    };
    assert_eq!(error.tag(), "ThreadManagementProviderInstanceDisabledError");
    let projection = harness.world.projection(&launched.thread_id).await;
    assert_eq!(projection["runs"][0]["status"], json!("failed"));
    assert_eq!(fetch_attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn does_not_release_a_prepared_run_after_the_project_disables_its_provider() {
    let (entered, allow) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let harness = Harness::with(Options {
        run_setup: held_setup(&entered, &allow),
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..input(
            "command:launch:disable-during-preparation",
            "thread:launch:disable-during-preparation",
            Some("Prepare a worktree"),
        )
    };
    let launched = harness.launch(launch).await.unwrap();
    harness.world.ends(entered.notified()).await;
    harness.disable_codex();
    allow.notify_one();
    let projection = harness.preparation_settled(&launched.thread_id).await;
    assert_eq!(projection["runs"][0]["status"], json!("failed"));
    let effects = harness
        .world
        .effects("command:launch:disable-during-preparation:release")
        .await;
    let run_id = &launched.projection["runs"][0]["id"];
    let starts_the_run = effects.iter().any(|effect| {
        let request = serde_json::to_value(&effect.request).unwrap();
        request["type"] == "provider-turn.start" && request["runId"] == *run_id
    });
    assert!(!starts_the_run);
}

async fn holds_a_message_queued_during_setup(ending: &str) {
    let (entered, allow) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let fetches = Arc::new(AtomicUsize::new(0));
    let harness = Harness::with(Options {
        git: FakeGit {
            fetch_worktree_base_commit: Box::new({
                let (entered, allow) = (Arc::clone(&entered), Arc::clone(&allow));
                move |_: &str, _: &WorktreeBaseRemote| {
                    if fetches.fetch_add(1, Ordering::SeqCst) > 0 {
                        return ok(Some(remote_main()));
                    }
                    let (entered, allow) = (Arc::clone(&entered), Arc::clone(&allow));
                    Box::pin(async move {
                        entered.notify_one();
                        allow.notified().await;
                        Err(UNREACHABLE.into())
                    })
                }
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let command = format!("command:launch:queued-setup-{ending}");
    let thread = format!("thread:launch:queued-setup-{ending}");
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree_from_origin("main", None),
        ..input(&command, &thread, Some("First message"))
    };
    let launched = harness.launch(launch).await.unwrap();
    harness.world.ends(entered.notified()).await;
    sent(
        &harness,
        &format!("command:launch:queued-setup-{ending}:follow-up"),
        &launched.thread_id,
        &format!("message:launch:queued-setup-{ending}:follow-up"),
        "Sent during setup",
        Mode::Queue,
    )
    .await;
    if ending == "fails" {
        allow.notify_one();
    } else {
        harness
            .dispatch(&json!({
                "type": "run.interrupt",
                "commandId": "command:launch:queued-setup-interrupt",
                "threadId": launched.thread_id,
                "runId": launched.projection["runs"][0]["id"],
            }))
            .await;
    }

    harness
        .stored(&launched.thread_id, |stored| {
            stored["event"]["type"] == "run.updated"
                && stored["event"]["payload"]["queueHeld"] == true
        })
        .await;
    let projection = harness.world.projection(&launched.thread_id).await;
    assert_eq!(last_run(&projection)["status"], json!("queued"), "{ending}");
    assert!(projection["thread"]["worktreePath"].is_null(), "{ending}");

    if ending == "fails" {
        let retry = harness.preparation(
            "command:launch:queued-setup-retry",
            &launched.thread_id,
            &launched.projection["runs"][0],
        );
        let retried = harness
            .world
            .ends(harness.launches.retry_preparation(retry));
        retried.await.unwrap();
        let retried = harness.world.projection(&launched.thread_id).await;
        assert_eq!(last_run(&retried)["queueHeld"], json!(false));
    }
}

#[tokio::test]
async fn holds_a_message_queued_during_setup_when_the_workspace_preparation_fails() {
    holds_a_message_queued_during_setup("fails").await;
}

#[tokio::test]
async fn holds_a_message_queued_during_setup_when_the_workspace_preparation_is_interrupted() {
    holds_a_message_queued_during_setup("is interrupted").await;
}

#[tokio::test]
async fn returns_from_prepare_run_without_retrying_a_scheduling_failure() {
    let rejected = Arc::new(Notify::new());
    let rejected_writes = Arc::new(AtomicUsize::new(0));
    let harness = Harness::with(Options {
        dispatch: Some(Box::new({
            let (rejected, writes) = (Arc::clone(&rejected), Arc::clone(&rejected_writes));
            move |command, threads| {
                if command["type"] != "prepared-run.fail" {
                    return send(command, threads);
                }
                writes.fetch_add(1, Ordering::SeqCst);
                rejected.notify_one();
                let full = std::io::Error::other("SQLITE_FULL: database or disk is full");
                let defect = ThreadManagementFailure::Defect(Arc::new(full));
                Box::pin(async move { Err(defect) })
            }
        })),
        ..Options::default()
    })
    .await;
    let missing = ThreadLaunchPreparationInput {
        command_id: "command:prepare:missing-thread".to_owned(),
        thread_id: "thread:prepare:missing-thread".to_owned(),
        run_id: "run:prepare:missing-thread".to_owned(),
    };
    harness
        .world
        .ends(harness.launches.prepare_run(missing))
        .await;
    harness.world.ends(rejected.notified()).await;
    harness.advance(1000).await;
    assert_eq!(rejected_writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn fails_a_run_whose_preparation_failure_could_not_be_stored_until_storage_recovers() {
    let storage_full = Arc::new(Notify::new());
    let rejected_writes = Arc::new(AtomicUsize::new(0));
    let preparations = Arc::new(AtomicUsize::new(0));
    let harness = Harness::with(Options {
        git: FakeGit {
            fetch_worktree_base_commit: Box::new({
                let preparations = Arc::clone(&preparations);
                move |_: &str, _: &WorktreeBaseRemote| {
                    preparations.fetch_add(1, Ordering::SeqCst);
                    fails(UNREACHABLE)
                }
            }),
            ..FakeGit::default()
        },
        dispatch: Some(Box::new({
            let (full, writes) = (Arc::clone(&storage_full), Arc::clone(&rejected_writes));
            move |command, threads| {
                if command["type"] != "prepared-run.fail" || writes.load(Ordering::SeqCst) >= 2 {
                    return send(command, threads);
                }
                writes.fetch_add(1, Ordering::SeqCst);
                full.notify_one();
                let error = OrchestratorError::Dispatch {
                    command_id: command["commandId"].as_str().unwrap().to_owned(),
                    command_type: "prepared-run.fail".to_owned(),
                    cause: Some("SQLITE_FULL: database or disk is full".into()),
                };
                let failure = ThreadManagementFailure::from(error);
                Box::pin(async move { Err(failure) })
            }
        })),
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree_from_origin("main", None),
        ..input(
            "command:launch:storage-full",
            "thread:launch:storage-full",
            Some("First message"),
        )
    };
    let launched = harness.launch(launch.clone()).await.unwrap();
    harness.world.ends(storage_full.notified()).await;
    harness.advance(0).await;
    harness.launch(launch).await.unwrap();
    harness.advance(0).await;
    assert_eq!(preparations.load(Ordering::SeqCst), 1);
    harness.advance(1000).await;
    harness
        .stored(&launched.thread_id, |stored| {
            stored["event"]["type"] == "run.updated"
                && stored["event"]["payload"]["status"] == "failed"
        })
        .await;
    assert_eq!(rejected_writes.load(Ordering::SeqCst), 2);
}

async fn holds_every_message_after_the_setup(ending: &str) {
    let entered = Arc::new(Notify::new());
    let harness = Harness::with(Options {
        git: FakeGit {
            fetch_worktree_base_commit: Box::new({
                let entered = Arc::clone(&entered);
                let interrupted = ending == "interrupted";
                move |_: &str, _: &WorktreeBaseRemote| {
                    if !interrupted {
                        return fails(UNREACHABLE);
                    }
                    let entered = Arc::clone(&entered);
                    Box::pin(async move {
                        entered.notify_one();
                        std::future::pending().await
                    })
                }
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree_from_origin("main", None),
        ..input(
            &format!("command:launch:late-queued-follow-up-{ending}"),
            &format!("thread:launch:late-queued-follow-up-{ending}"),
            Some("First message"),
        )
    };
    let launched = harness.launch(launch).await.unwrap();
    let thread_id = launched.thread_id.as_str();
    if ending == "interrupted" {
        harness.world.ends(entered.notified()).await;
        harness
            .dispatch(&json!({
                "type": "run.interrupt",
                "commandId": "command:launch:late-queued-follow-up:interrupt",
                "threadId": thread_id,
                "runId": launched.projection["runs"][0]["id"],
            }))
            .await;
    }
    harness
        .stored(thread_id, |stored| {
            stored["event"]["type"] == "run.updated"
                && stored["event"]["payload"]["status"] == ending
        })
        .await;

    let command = |name: &str| format!("command:launch:late-queued-follow-up-{ending}:{name}");
    let message = |name: &str| format!("message:launch:late-queued-follow-up-{ending}:{name}");
    let queued = (command("send"), message("send"));
    sent(
        &harness,
        &queued.0,
        thread_id,
        &queued.1,
        "Sent during setup",
        Mode::Queue,
    )
    .await;
    let projection = harness.world.projection(thread_id).await;
    let held = last_run(&projection);
    assert_eq!(held["status"], json!("queued"), "{ending}");
    assert_eq!(held["queueHeld"], json!(true), "{ending}");

    // A message sent fresh after the setup ended waits behind it too, rather than starting in the
    // project checkout with no worktree.
    let after_setup = (command("start"), message("start"));
    sent(
        &harness,
        &after_setup.0,
        thread_id,
        &after_setup.1,
        "Sent after setup",
        Mode::Auto,
    )
    .await;
    harness
        .dispatch(&json!({
            "type": "message.dispatch",
            "commandId": command("wake"),
            "threadId": thread_id,
            "messageId": message("wake"),
            "text": "Background task completed.",
            "attachments": [],
            "dispatchMode": {"type": "queue_after_active"},
            "createdBy": "agent",
            "creationSource": "provider",
        }))
        .await;
    let wake = last_run(&harness.world.projection(thread_id).await);
    assert_eq!(wake["status"], json!("queued"), "{ending}");
    assert_eq!(wake["queueHeld"], json!(true), "{ending}");

    let again = (command("again"), message("again"));
    sent(
        &harness,
        &again.0,
        thread_id,
        &again.1,
        "Sent after that",
        Mode::Auto,
    )
    .await;
    let after = harness.world.projection(thread_id).await;
    let runs = list(&after, "runs");
    let still_held = runs.iter().find(|run| run["id"] == held["id"]).unwrap();
    assert_eq!(still_held["queueHeld"], json!(true), "{ending}");
    let waiting: Vec<(&str, bool)> = runs[1..]
        .iter()
        .map(|run| (run["status"].as_str().unwrap(), run["queueHeld"] == true))
        .collect();
    assert_eq!(waiting, [("queued", true); 4], "{ending}");
    let worktree_path = after["thread"].get("worktreePath");
    assert_eq!(worktree_path, Some(&json!(null)), "{ending}");
}

#[tokio::test]
async fn holds_every_message_that_arrives_after_the_setup_failed_without_a_worktree() {
    holds_every_message_after_the_setup("failed").await;
}

#[tokio::test]
async fn holds_every_message_that_arrives_after_the_setup_interrupted_without_a_worktree() {
    holds_every_message_after_the_setup("interrupted").await;
}
