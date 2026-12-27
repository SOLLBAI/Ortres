//! A command that comes back: what a launch replays, and what it refuses to.

use std::future::ready;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::future::{BoxFuture, join};
use serde_json::{Value, json};
use tokio::sync::{Barrier, Notify};

use super::fixture::{
    FakeGit, FakeManagedFolders, FakePlan, FakeTaskFolders, Harness, Options, PROJECT, WORKTREE,
    held_setup, input, ok, send, worktree,
};
use crate::event_sink::stream::StreamInput;
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::prelude::list;
use crate::orchestrator::world::{codex, create};
use crate::thread_launch_service::*;
use crate::thread_management_service::ThreadManagementFailure;

/// An input without a thread id, for which the server allocates one.
fn allocated(command: &str, message: &str) -> ThreadLaunchInput {
    ThreadLaunchInput {
        thread_id: None,
        ..input(command, "unused", Some(message))
    }
}

fn launch_error(failure: ThreadLaunchFailure) -> ThreadLaunchError {
    let ThreadLaunchFailure::Launch(failure) = failure else {
        panic!("expected ThreadLaunchError, got {failure:?}");
    };
    failure
}

fn setups(harness: &Harness) -> usize {
    harness.calls.setups.lock().unwrap().len()
}

async fn assert_one_listed_thread(harness: &Harness) {
    let listed = harness.threads.list_project_threads(Some(PROJECT), false);
    assert_eq!(listed.await.unwrap().len(), 1);
}

#[tokio::test]
async fn replays_a_server_allocated_launch() {
    let (entered, allow) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let harness = Harness::with(Options {
        run_setup: held_setup(&entered, &allow),
        ..Options::default()
    })
    .await;
    let command = "command:launch:allocated-retry";
    let rest = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..allocated(command, "Only once")
    };
    let first = harness.launch(rest.clone()).await.unwrap();
    // One commit holds the thread and its first run, so no client sees the thread idle between.
    let events = StreamInput {
        thread_id: Some(first.thread_id.clone()),
        ..StreamInput::default()
    };
    let launch_commits = harness
        .threads
        .stream_stored_events_from(events)
        .map(|stored| stored.unwrap())
        .filter(|stored| {
            let event_type = &stored["event"]["type"];
            ready(event_type == "thread.created" || event_type == "run.created")
        })
        .take(2)
        .collect::<Vec<_>>();
    let launch_commits = harness.world.ends(launch_commits).await;
    let commands: Vec<Value> = launch_commits
        .iter()
        .map(|stored| stored["commandId"].clone())
        .collect();
    assert_eq!(commands, [json!(command), json!(command)]);
    harness.world.ends(entered.notified()).await;
    let retry = harness.launch(rest.clone()).await.unwrap();
    assert_eq!(first.thread_id, retry.thread_id);
    assert!(!first.resumed);
    assert!(retry.resumed);
    // Clients drop their pending copy once the thread reaches the message's commit.
    assert!(first.sequence.is_some());
    assert_eq!(retry.sequence, first.sequence);
    assert_eq!(setups(&harness), 1);
    assert_eq!(list(&retry.projection, "messages").len(), 1);
    assert_eq!(list(&retry.projection, "runs").len(), 1);
    assert_eq!(
        retry.projection["messages"][0]["id"],
        first.projection["messages"][0]["id"]
    );
    assert_eq!(
        retry.projection["runs"][0]["id"],
        first.projection["runs"][0]["id"]
    );
    allow.notify_one();
    let release = format!("{command}:release");
    harness
        .stored(&first.thread_id, |stored| {
            stored["commandId"] == release.as_str() && stored["event"]["type"] == "run.updated"
        })
        .await;
    let settled = harness.launch(rest).await.unwrap();
    assert_eq!(settled.thread_id, first.thread_id);
    assert!(settled.resumed);
    assert_eq!(
        settled.projection["messages"][0]["id"],
        first.projection["messages"][0]["id"]
    );
    assert_eq!(
        settled.projection["runs"][0]["id"],
        first.projection["runs"][0]["id"]
    );
    assert_eq!(setups(&harness), 1);
}

#[tokio::test]
async fn replays_an_accepted_launch_after_the_project_disables_the_instance() {
    let harness = Harness::new().await;
    let launch = input(
        "command:launch:retry-after-disable",
        "thread:launch:retry-after-disable",
        Some("Hello"),
    );
    let first = harness.launch(launch.clone()).await.unwrap();

    harness.disable_codex();

    let retry = harness.launch(launch).await.unwrap();
    assert_eq!(retry.thread_id, first.thread_id);
    assert!(retry.resumed);

    let fresh = input(
        "command:launch:fresh-after-disable",
        "thread:launch:fresh-after-disable",
        Some("Hello"),
    );
    let fresh = harness.launch(fresh).await.unwrap_err();
    let ThreadLaunchFailure::Management(ThreadManagementFailure::Management(fresh)) = fresh else {
        panic!("expected ThreadManagementProviderInstanceDisabledError, got {fresh:?}");
    };
    assert_eq!(fresh.tag(), "ThreadManagementProviderInstanceDisabledError");
}

#[tokio::test]
async fn rejects_a_server_allocated_launch_replay_with_a_mismatching_thread_id() {
    let harness = Harness::new().await;
    let rest = allocated("command:launch:allocated-mismatch", "Mismatch");
    let first = harness.launch(rest.clone()).await.unwrap();
    let failed = harness.launch(ThreadLaunchInput {
        thread_id: Some("thread:launch:allocated-mismatch".to_owned()),
        ..rest
    });
    let failed = failed.await.unwrap_err();
    assert_ne!(first.thread_id, "thread:launch:allocated-mismatch");
    let failed = launch_error(failed);
    assert_eq!(failed.operation, ThreadLaunchOperation::CreateThread);
    let cause = failed.cause.to_string();
    assert!(cause.contains("cannot be replayed"), "{cause}");
}

#[tokio::test]
async fn does_not_treat_an_unrelated_accepted_command_receipt_as_a_launch() {
    let harness = Harness::new().await;
    let thread_id = "thread:launch:unrelated-receipt";
    let existing = json!({
        "commandId": "command:launch:unrelated-receipt:create",
        "title": "Existing",
    });
    harness.dispatch(&create(thread_id, existing)).await;
    harness
        .dispatch(&json!({
            "type": "thread.metadata.update",
            "commandId": "command:launch:unrelated-receipt",
            "threadId": thread_id,
            "expectedEmpty": true,
        }))
        .await;
    let rest = allocated(
        "command:launch:unrelated-receipt",
        "Should not become a launch",
    );
    let failed = launch_error(harness.launch(rest).await.unwrap_err());
    assert_eq!(failed.operation, ThreadLaunchOperation::CreateThread);
    let cause = failed.cause.to_string();
    assert!(cause.contains("cannot be replayed"), "{cause}");
    let projection = harness.world.projection(thread_id).await;
    assert!(list(&projection, "messages").is_empty());
    assert!(list(&projection, "runs").is_empty());
}

#[tokio::test]
async fn bounds_concurrent_first_launches_to_one_thread_per_command() {
    let (entered, allow) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let harness = Harness::with(Options {
        run_setup: held_setup(&entered, &allow),
        ..Options::default()
    })
    .await;
    let rest = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..allocated("command:launch:concurrent-allocated", "Race me")
    };
    let both = join(harness.launch(rest.clone()), harness.launch(rest.clone()));
    let (first, second) = both.await;
    let results = [first, second];
    let winner = results.iter().find_map(|result| result.as_ref().ok());
    let thread_id = winner.expect("one launch succeeds").thread_id.clone();
    for result in results {
        match result {
            Ok(launched) => assert_eq!(launched.thread_id, thread_id),
            Err(failure) => {
                let error = launch_error(failure);
                assert_eq!(error.operation, ThreadLaunchOperation::CreateThread);
                let cause = error.cause.to_string();
                assert!(cause.contains("cannot be replayed"), "{cause}");
                let retried = harness.launch(rest.clone()).await.unwrap();
                assert_eq!(retried.thread_id, thread_id);
            }
        }
    }
    assert_one_listed_thread(&harness).await;
    let projection = harness.world.projection(&thread_id).await;
    assert_eq!(list(&projection, "messages").len(), 1);
    assert_eq!(list(&projection, "runs").len(), 1);
    harness.world.ends(entered.notified()).await;
    assert_eq!(setups(&harness), 1);
    allow.notify_one();
}

#[tokio::test]
async fn does_not_let_a_failing_same_command_caller_strand_a_concurrent_durable_launch() {
    let (entered, allow) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let harness = Harness::with(Options {
        run_setup: held_setup(&entered, &allow),
        ..Options::default()
    })
    .await;
    let command = "command:launch:failed-owner-race";
    let invalid = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        reuse_existing_thread: true,
        ..input(
            command,
            "thread:launch:failed-owner-race",
            Some("This invalid reuse fails"),
        )
    };
    let peer = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..input(
            command,
            "thread:launch:successful-peer",
            Some("This peer persists"),
        )
    };
    let (failed, launched) = join(harness.launch(invalid), harness.launch(peer)).await;
    let launched = launched.unwrap();
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(launched.projection["runs"][0]["status"], json!("preparing"));
    harness.world.ends(entered.notified()).await;
    assert_eq!(setups(&harness), 1);
    allow.notify_one();
}

#[tokio::test]
async fn reports_one_concurrent_same_command_launch_as_new_and_the_rest_as_resumed() {
    // Both launches read no receipt before either one claims the thread.
    let both_read = Arc::new(Barrier::new(2));
    let harness = Harness::with(Options {
        managed_folders: FakeManagedFolders {
            folder_for_thread: Box::new(move |_, _| {
                let both_read = Arc::clone(&both_read);
                Box::pin(async move {
                    both_read.wait().await;
                    Ok(None)
                })
            }),
            ..FakeManagedFolders::default()
        },
        ..Options::default()
    })
    .await;
    let launch = input(
        "command:launch:concurrent-resumed",
        "thread:launch:concurrent-resumed",
        None,
    );
    let both = join(harness.launch(launch.clone()), harness.launch(launch));
    let (first, second) = both.await;
    let mut resumed = [first.unwrap().resumed, second.unwrap().resumed];
    resumed.sort_unstable();
    assert_eq!(resumed, [false, true]);
}

#[tokio::test]
async fn does_not_report_a_retry_as_resumed_when_the_earlier_attempt_only_claimed_the_thread() {
    let harness = Harness::new().await;
    let launch = input(
        "command:launch:claimed-only",
        "thread:launch:claimed-only",
        Some("Counted once"),
    );
    let claim = json!({"commandId": "command:launch:claimed-only", "title": "New thread"});
    harness
        .dispatch(&create("thread:launch:claimed-only", claim))
        .await;
    let retried = harness.launch(launch.clone()).await.unwrap();
    assert!(!retried.resumed);
    assert!(harness.launch(launch).await.unwrap().resumed);
}

#[tokio::test]
async fn schedules_an_accepted_preparing_message_exactly_once_from_its_accepted_worktree_base() {
    let (entered, allow) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let fetched = Arc::new(Mutex::new(Vec::<String>::new()));
    let harness = Harness::with(Options {
        git: FakeGit {
            fetch_worktree_base_commit: Box::new({
                let fetched = Arc::clone(&fetched);
                move |ref_name: &str, _: &WorktreeBaseRemote| {
                    fetched.lock().unwrap().push(ref_name.to_owned());
                    ok(None)
                }
            }),
            has_commit: Box::new(|_, ref_name| ok(ref_name == "main")),
            ..FakeGit::default()
        },
        run_setup: held_setup(&entered, &allow),
        ..Options::default()
    })
    .await;
    let command = "command:launch:accepted-before-fork";
    let thread_id = "thread:launch:accepted-before-fork";
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..input(command, thread_id, Some("Resume preparation"))
    };

    let claim = json!({"commandId": command, "title": "New thread"});
    harness.dispatch(&create(thread_id, claim)).await;
    harness
        .dispatch(&json!({
            "type": "message.dispatch",
            "commandId": format!("{command}:initial-message"),
            "threadId": thread_id,
            "messageId": "message:launch:accepted-before-fork",
            "text": "Resume preparation",
            "attachments": [],
            "modelSelection": codex(),
            "dispatchMode": {
                "type": "defer_start",
                "workspaceStrategy": {
                    "type": "worktree",
                    "baseRef": "main",
                    "startFromOrigin": true,
                },
            },
            "createdBy": "user",
            "creationSource": "web",
        }))
        .await;
    let preparing = harness.world.projection(thread_id).await;
    assert_eq!(preparing["runs"][0]["status"], json!("preparing"));

    let both = join(harness.launch(launch.clone()), harness.launch(launch));
    let (first, second) = both.await;
    harness.world.ends(entered.notified()).await;
    assert!(first.unwrap().resumed);
    assert!(second.unwrap().resumed);
    assert_eq!(setups(&harness), 1);
    assert_eq!(*fetched.lock().unwrap(), ["main"]);
    allow.notify_one();
}

#[tokio::test]
async fn prepares_a_launch_whose_caller_goes_away_after_its_first_message_commits() {
    let committed = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let harness = Harness::with(Options {
        run_setup: Box::new({
            let entered = Arc::clone(&entered);
            move |_| {
                entered.notify_one();
                ok(None)
            }
        }),
        dispatch: Some(Box::new({
            let (committed, finish) = (Arc::clone(&committed), Arc::clone(&finish));
            move |command, threads| {
                let (committed, finish) = (Arc::clone(&committed), Arc::clone(&finish));
                Box::pin(async move {
                    let result = send(command, threads).await;
                    let created_run = result.as_ref().is_ok_and(|result| {
                        let mut events = result.stored_events.iter();
                        events.any(|stored| stored["event"]["type"] == "run.created")
                    });
                    if created_run {
                        committed.notify_one();
                        finish.notified().await;
                    }
                    result
                })
            }
        })),
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..input(
            "command:launch:caller-gone",
            "thread:launch:caller-gone",
            Some("Prepare without the caller"),
        )
    };
    let caller = harness.launches.launch(launch);
    // The caller is dropped once the message is committed.
    let gone = async {
        tokio::select! {
            biased;
            launched = caller => panic!("the launch answered: {launched:?}"),
            () = committed.notified() => {}
        }
    };
    harness.world.ends(gone).await;
    finish.notify_one();
    harness.world.ends(entered.notified()).await;
}

#[tokio::test]
async fn a_repeated_launch_is_prepared_for_the_thread_that_asked_for_the_accepted_one() {
    // The project's approved layout command, which leaves a line in `ran` each time it runs.
    let ran = Arc::new(Mutex::new(String::new()));
    let harness = Harness::with(Options {
        git: FakeGit {
            has_commit: Box::new(|_, _| ok(true)),
            ..FakeGit::default()
        },
        task_folders: FakeTaskFolders {
            plan: Box::new({
                let ran = Arc::clone(&ran);
                move |_: Option<&[String]>| {
                    let ran = Arc::clone(&ran);
                    let plan = FakePlan {
                        project_is_repository: true,
                        create: Arc::new(move |input: CreateTaskFolder| {
                            let ran = Arc::clone(&ran);
                            let created: BoxFuture<'static, Result<CreatedWorktree, WriteCause>> =
                                Box::pin(async move {
                                    let commands = (input.project_commands)().await;
                                    if commands != ProjectCommands::Permitted {
                                        return Err("The layout command is not permitted.".into());
                                    }
                                    ran.lock().unwrap().push_str("create\n");
                                    Ok(CreatedWorktree {
                                        path: WORKTREE.to_owned(),
                                        ref_name: input.branch,
                                    })
                                });
                            created
                        }),
                    };
                    ok(Some(Box::new(plan) as Box<dyn PlannedTaskFolder>))
                }
            }),
            ..FakeTaskFolders::default()
        },
        ..Options::default()
    })
    .await;
    for (name, runtime_mode) in [("below", "auto"), ("above", "full-access")] {
        let asker = json!({
            "commandId": format!("asker:{name}"),
            "title": "Asker",
            "runtimeMode": runtime_mode,
        });
        harness
            .dispatch(&create(&format!("thread:asker-{name}"), asker))
            .await;
    }
    let (below, above) = ("thread:asker-below", "thread:asker-above");
    let accepted = input("launch:repeated", "thread:repeated", Some("Start"));
    let strategy = worktree("main", Some("feature/repeated"));
    // The launch as it was accepted, its run still waiting to be prepared: what a server that
    // stopped before preparing it holds when it starts again.
    let claim = json!({
        "commandId": "launch:repeated",
        "title": "New thread",
        "branch": "feature/repeated",
        "createdBy": "agent",
        "creationSource": "mcp",
        "initialMessage": {
            "messageId": "Start:id",
            "text": "Start",
            "attachments": [],
            "senderThreadId": below,
            "workspaceStrategy": strategy,
        },
    });
    harness.dispatch(&create("thread:repeated", claim)).await;

    let mut repeated = ThreadLaunchInput {
        workspace_strategy: strategy,
        created_by: "agent".to_owned(),
        creation_source: "mcp".to_owned(),
        ..accepted
    };
    let message = repeated.initial_message.as_mut().unwrap();
    message.sender_thread_id = Some(above.to_owned());
    let repeated = harness.launch(repeated).await.unwrap();
    assert!(repeated.resumed);

    let settled = harness.preparation_settled(&repeated.thread_id).await;
    assert_eq!(settled["messages"][0]["senderThreadId"], json!(below));
    assert_eq!(settled["runs"][0]["status"], json!("failed"));
    assert!(settled["thread"]["worktreePath"].is_null());
    assert_eq!(*ran.lock().unwrap(), "");
}

#[tokio::test]
async fn relaunching_a_reused_empty_thread_without_a_profile_clears_the_old_one() {
    let harness = Harness::new().await;
    let thread_id = "thread:launch:clear-agent-profile";
    let profiled = json!({
        "commandId": "command:launch:clear-agent-profile:create",
        "title": "Profiled thread",
        "agentProfileId": "reviewer",
    });
    harness.dispatch(&create(thread_id, profiled)).await;

    let launch = ThreadLaunchInput {
        reuse_existing_thread: true,
        ..input(
            "command:launch:clear-agent-profile",
            thread_id,
            Some("Hello without a profile"),
        )
    };
    let launched = harness.launch(launch).await.unwrap();

    let thread = harness.thread(&launched.thread_id).await;
    assert_eq!(thread.get("agentProfileId"), None);
}
