//! The name of a new worktree's branch: written from the first message, and renamed before the
//! setup script and agent start.

use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use super::fixture::{FakeGit, Harness, Options, PROJECT, created, fails, input, ok, worktree};
use crate::effect_outbox::EffectOutboxV2Shape;
use crate::event_sink::sql_context::SqlEventSink;
use crate::orchestrator::prelude::{list, text};
use crate::provider_commit_batch::BoxError;
use crate::thread_launch_service::*;
use crate::worktree_setup_tracker::WorktreeSetupPhase;

/// A launch of a new worktree from `main`, whose first message is `message`.
fn worktree_launch(command: &str, thread: &str, message: &str) -> ThreadLaunchInput {
    ThreadLaunchInput {
        workspace_strategy: worktree("main", None),
        ..input(command, thread, Some(message))
    }
}

/// `^<prefix>[0-9a-f]{8}$`.
fn is_temporary_under(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix).is_some_and(|token| {
        token.len() == 8
            && token
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn turn_item<'a>(projection: &'a Value, kind: &str) -> Option<&'a Value> {
    let mut items = list(projection, "turnItems").iter();
    items.find(|item| text(item, "type") == Some(kind))
}

fn asked_branch(harness: &Harness) -> String {
    let created = harness.calls.created_worktrees.lock().unwrap();
    created[0].new_ref_name.clone()
}

fn renames(harness: &Harness) -> Vec<RenameBranchInput> {
    harness.calls.renamed_branches.lock().unwrap().clone()
}

/// Says that the future which holds it was dropped before it disarmed it.
struct NotifyIfDropped(Option<Arc<Notify>>);

impl NotifyIfDropped {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for NotifyIfDropped {
    fn drop(&mut self) {
        if let Some(dropped) = self.0.take() {
            dropped.notify_one();
        }
    }
}

#[tokio::test]
async fn names_the_branch_from_the_task_text_under_prefix_with_collision_when_naming_fails() {
    for (prefix, collision, temporary, expected) in [
        ("my-prefix", None, "my-prefix/", "my-prefix/fix-the-parser"),
        (
            "my-prefix",
            Some("my-prefix"),
            "my-prefix-",
            "my-prefix/fix-the-parser",
        ),
        (
            "team/topic",
            Some("team"),
            "team-topic-",
            "team/topic/fix-the-parser",
        ),
    ] {
        let scenario = format!("prefix '{prefix}' with collision '{collision:?}'");
        let taken = collision.map(|collision| format!("refs/heads/{collision}"));
        let harness = Harness::with(Options {
            settings: json!({
                "branchNamePrefix": "global-prefix",
                "projectSettingsOverrides": {
                    PROJECT: { "branchNamingMode": "static", "branchNamePrefix": prefix },
                },
            }),
            git: FakeGit {
                has_commit: Box::new(move |_, ref_name| ok(taken.as_deref() == Some(ref_name))),
                ..FakeGit::default()
            },
            generate_branch_name: Box::new(|_| fails("Unavailable")),
            ..Options::default()
        })
        .await;
        let launch = worktree_launch("prefix-launch", "prefix-thread", "Fix the parser");
        let launched = harness.launch(launch).await.unwrap();
        harness.settled().await;
        let projection = harness.world.projection(&launched.thread_id).await;
        assert_eq!(
            projection["thread"]["branch"],
            json!(expected),
            "{scenario}"
        );
        assert!(
            !harness.calls.generated_names.lock().unwrap().is_empty(),
            "{scenario}"
        );
        assert_eq!(
            projection["runs"][0]["status"],
            json!("starting"),
            "{scenario}"
        );
        let asked = asked_branch(&harness);
        assert!(is_temporary_under(&asked, temporary), "{scenario}: {asked}");
        let renamed = renames(&harness);
        assert_eq!(renamed.len(), 1, "{scenario}");
        assert_eq!(renamed[0].old_branch, asked, "{scenario}");
        assert_eq!(renamed[0].new_branch, expected, "{scenario}");
        assert!(turn_item(&projection, "error").is_none(), "{scenario}");
        assert!(
            turn_item(&projection, "system_notice").is_none(),
            "{scenario}"
        );
    }
}

#[tokio::test]
async fn starts_a_worktree_with_the_default_temporary_name_when_settings_secrets_cannot_be_read() {
    let harness = Harness::with(Options {
        launch_settings: Some(Box::new(|| {
            Box::pin(async { Err(Arc::new(std::io::Error::other("read-secret")) as BoxError) })
        })),
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(
        "settings-fallback",
        "settings-fallback-thread",
        "Fix the parser",
    );
    let launched = harness.launch(launch).await.unwrap();
    harness.settled().await;
    let projection = harness.world.projection(&launched.thread_id).await;
    assert_eq!(projection["runs"][0]["status"], json!("starting"));
    let branch = text(&projection["thread"], "branch").unwrap();
    assert!(is_temporary_under(branch, "ortres/"), "{branch}");
    assert_eq!(asked_branch(&harness), branch);
    assert_eq!(harness.calls.setups.lock().unwrap().len(), 1);
    assert!(renames(&harness).is_empty());
    assert!(turn_item(&projection, "error").is_none());
}

#[tokio::test]
async fn renames_a_temporary_branch_with_a_configured_prefix_when_generation_succeeds() {
    let harness = Harness::with(Options {
        settings: json!({ "branchNamingMode": "static", "branchNamePrefix": "my-prefix" }),
        generate_branch_name: Box::new(|_| ok("my-prefix/fix-parser".to_owned())),
        ..Options::default()
    })
    .await;
    let launch = worktree_launch("prefix-rename", "prefix-rename-thread", "Fix the parser");
    let launched = harness.launch(launch).await.unwrap();
    harness.settled().await;
    let thread = harness.thread(&launched.thread_id).await;
    assert_eq!(thread["branch"], json!("my-prefix/fix-parser"));
    let old_branch = renames(&harness)[0].old_branch.clone();
    assert!(
        is_temporary_under(&old_branch, "my-prefix/"),
        "{old_branch}"
    );
}

#[tokio::test]
async fn stops_an_in_flight_branch_rename_when_tracked_setup_is_cancelled() {
    let name_started = Arc::new(Notify::new());
    let allow_name = Arc::new(Notify::new());
    let name_interrupted = Arc::new(Notify::new());
    let rename_attempted = Arc::new(Notify::new());
    let harness = Harness::with(Options {
        git: FakeGit {
            rename_branch: Box::new({
                let rename_attempted = Arc::clone(&rename_attempted);
                move |input| {
                    rename_attempted.notify_one();
                    ok(input.new_branch)
                }
            }),
            ..FakeGit::default()
        },
        generate_branch_name: Box::new({
            let name_started = Arc::clone(&name_started);
            let allow_name = Arc::clone(&allow_name);
            let name_interrupted = Arc::clone(&name_interrupted);
            move |_| {
                let name_started = Arc::clone(&name_started);
                let allow_name = Arc::clone(&allow_name);
                let mut interrupted = NotifyIfDropped(Some(Arc::clone(&name_interrupted)));
                Box::pin(async move {
                    name_started.notify_one();
                    allow_name.notified().await;
                    interrupted.disarm();
                    Ok("generated-branch".to_owned())
                })
            }
        }),
        ..Options::default()
    })
    .await;
    let launch = worktree_launch("launch:cancel-renaming", "thread:cancel-renaming", "Start");
    let launched = harness.launch(launch).await.unwrap();
    harness.world.ends(name_started.notified()).await;
    harness
        .stored(&launched.thread_id, |stored| {
            text(stored, "commandId") == Some("launch:cancel-renaming:progress:setup")
        })
        .await;
    assert!(harness.calls.setups.lock().unwrap().is_empty());
    assert!(harness.cancel(&launched.thread_id).await);
    allow_name.notify_one();
    let interrupted = harness
        .world
        .ends(async {
            tokio::select! {
                () = name_interrupted.notified() => true,
                () = rename_attempted.notified() => false,
            }
        })
        .await;
    assert!(
        interrupted,
        "the cancelled setup's branch rename kept running"
    );
    assert!(renames(&harness).is_empty());
    let thread = harness.thread(&launched.thread_id).await;
    assert_eq!(thread.get("worktreePath"), Some(&Value::Null));
    let asked = asked_branch(&harness);
    assert_eq!(harness.calls.deleted_branches.lock().unwrap()[0], asked);
}

#[tokio::test]
async fn starts_the_agent_of_a_new_worktree_thread_only_after_its_branch_is_renamed() {
    let (name_started, allow_name) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let sink: Arc<OnceLock<Arc<SqlEventSink>>> = Arc::default();
    let (released_at_rename, mut released) = mpsc::unbounded_channel();
    let harness = Harness::with(Options {
        generate_branch_name: Box::new({
            let (name_started, allow_name) = (Arc::clone(&name_started), Arc::clone(&allow_name));
            move |_| {
                let (name_started, allow_name) =
                    (Arc::clone(&name_started), Arc::clone(&allow_name));
                Box::pin(async move {
                    name_started.notify_one();
                    allow_name.notified().await;
                    Ok("generated-branch".to_owned())
                })
            }
        }),
        git: FakeGit {
            rename_branch: Box::new({
                let sink = Arc::clone(&sink);
                move |input| {
                    let sink = Arc::clone(&sink);
                    let released_at_rename = released_at_rename.clone();
                    Box::pin(async move {
                        let outbox = &sink.get().unwrap().effect_outbox;
                        let command = "launch:release-after-rename:release".to_owned();
                        let effects = outbox.list_by_command_id(command).await.unwrap();
                        released_at_rename.send(!effects.is_empty()).unwrap();
                        Ok(input.new_branch)
                    })
                }
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    assert!(sink.set(Arc::clone(&harness.world.sink)).is_ok());
    let launch = worktree_launch(
        "launch:release-after-rename",
        "thread:release-after-rename",
        "Start",
    );
    let launched = harness.launch(launch).await.unwrap();
    harness.world.ends(name_started.notified()).await;
    assert!(harness.calls.setups.lock().unwrap().is_empty());
    allow_name.notify_one();
    let released_before_rename = harness.world.ends(released.recv()).await.unwrap();
    assert!(
        !released_before_rename,
        "the agent's run was released while its branch still had the temporary name"
    );
    harness.settled().await;
    assert_eq!(harness.calls.setups.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_setup_script_sees_the_final_branch_name_after_a_slow_rename() {
    let (renaming, allow_rename) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let branch = Arc::new(Mutex::new("temporary-branch".to_owned()));
    let setup_branch = Arc::clone(&branch);
    let (setup_saw, mut saw) = mpsc::unbounded_channel();
    let harness = Harness::with(Options {
        generate_branch_name: Box::new(|_| ok("generated-branch".to_owned())),
        git: FakeGit {
            rename_branch: Box::new({
                let (renaming, allow_rename) = (Arc::clone(&renaming), Arc::clone(&allow_rename));
                let branch = Arc::clone(&branch);
                move |input| {
                    let (renaming, allow_rename) =
                        (Arc::clone(&renaming), Arc::clone(&allow_rename));
                    let branch = Arc::clone(&branch);
                    Box::pin(async move {
                        renaming.notify_one();
                        allow_rename.notified().await;
                        *branch.lock().unwrap() = input.new_branch.clone();
                        Ok(input.new_branch)
                    })
                }
            }),
            ..FakeGit::default()
        },
        run_setup: Box::new(move |_| {
            setup_saw
                .send(setup_branch.lock().unwrap().clone())
                .unwrap();
            ok(None)
        }),
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(
        "launch:setup-after-rename",
        "thread:setup-after-rename",
        "Start",
    );
    harness.launch(launch).await.unwrap();
    harness.world.ends(renaming.notified()).await;
    assert!(harness.calls.setups.lock().unwrap().is_empty());
    allow_rename.notify_one();
    assert_eq!(
        harness.world.ends(saw.recv()).await.as_deref(),
        Some("generated-branch")
    );
    harness.settled().await;
}

#[tokio::test]
async fn names_a_new_worktree_thread_s_branch_while_its_worktree_is_being_created() {
    let name_started = Arc::new(Notify::new());
    let (renamed_to, mut renamed) = mpsc::unbounded_channel();
    let harness = Harness::with(Options {
        generate_branch_name: Box::new({
            let name_started = Arc::clone(&name_started);
            move |_| {
                name_started.notify_one();
                ok("generated-branch".to_owned())
            }
        }),
        git: FakeGit {
            create_worktree: Box::new({
                let name_started = Arc::clone(&name_started);
                move |input, _| {
                    let name_started = Arc::clone(&name_started);
                    Box::pin(async move {
                        name_started.notified().await;
                        Ok(created(&input))
                    })
                }
            }),
            rename_branch: Box::new(move |input| {
                renamed_to.send(input.new_branch.clone()).unwrap();
                ok(input.new_branch)
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(
        "launch:name-during-checkout",
        "thread:name-during-checkout",
        "Start",
    );
    harness.launch(launch).await.unwrap();
    assert_eq!(
        harness.world.ends(renamed.recv()).await.as_deref(),
        Some("generated-branch")
    );
}

#[tokio::test]
async fn names_a_worktree_branch_from_the_task_text_when_text_generation_fails() {
    let harness = Harness::with(Options {
        generate_branch_name: Box::new(|_| fails("Failed to spawn Codex CLI process")),
        ..Options::default()
    })
    .await;
    let launch = worktree_launch(
        "launch:rename-fallback",
        "thread:rename-fallback",
        "Fix the flaky parser",
    );
    let launched = harness.launch(launch).await.unwrap();
    harness
        .setup_reaches(&launched.thread_id, |setup| {
            setup.phase == WorktreeSetupPhase::Done
        })
        .await;
    let projection = harness.world.projection(&launched.thread_id).await;
    assert_eq!(
        projection["thread"]["branch"],
        json!("ortres/fix-the-flaky-parser")
    );
    let renamed = renames(&harness);
    assert_eq!(renamed.len(), 1);
    let old_branch = &renamed[0].old_branch;
    assert!(is_temporary_under(old_branch, "ortres/"), "{old_branch}");
    assert_eq!(renamed[0].new_branch, "ortres/fix-the-flaky-parser");
    assert!(turn_item(&projection, "system_notice").is_none());
}

#[tokio::test]
async fn tells_the_thread_when_its_worktree_branch_could_not_be_renamed() {
    let harness = Harness::with(Options {
        git: FakeGit {
            rename_branch: Box::new(|_| {
                fails("Git manager failed in renameBranch: Rename refused")
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = worktree_launch("launch:rename-fails", "thread:rename-fails", "Start");
    let launched = harness.launch(launch).await.unwrap();
    harness
        .setup_reaches(&launched.thread_id, |setup| {
            setup.phase == WorktreeSetupPhase::Done
        })
        .await;
    let projection = harness.world.projection(&launched.thread_id).await;
    let notice = turn_item(&projection, "system_notice").unwrap();
    assert_eq!(notice["runId"], projection["runs"][0]["id"]);
    let branch = text(&projection["thread"], "branch").unwrap();
    let message = text(notice, "message").unwrap();
    let expected = format!("stays {branch}. Git manager failed in renameBranch: Rename refused");
    assert!(message.contains(&expected), "{message}");
    assert!(is_temporary_under(branch, "ortres/"), "{branch}");
}

#[tokio::test]
async fn names_the_branch_from_the_task_text_when_branch_naming_hangs() {
    let name_started = Arc::new(Notify::new());
    let harness = Harness::with(Options {
        // A rate-limited provider retries until the CLI's own timeout, minutes later.
        generate_branch_name: Box::new({
            let name_started = Arc::clone(&name_started);
            move |_| {
                let name_started = Arc::clone(&name_started);
                Box::pin(async move {
                    name_started.notify_one();
                    std::future::pending().await
                })
            }
        }),
        ..Options::default()
    })
    .await;
    let launch = worktree_launch("launch:rename-hangs", "thread:rename-hangs", "Start");
    let launched = harness.launch(launch).await.unwrap();
    harness.world.ends(name_started.notified()).await;
    harness.advance(20_000).await;
    harness
        .setup_reaches(&launched.thread_id, |setup| {
            setup.phase == WorktreeSetupPhase::Done
        })
        .await;
    let projection = harness.world.projection(&launched.thread_id).await;
    assert_eq!(projection["thread"]["branch"], json!("ortres/start"));
    let renamed = renames(&harness);
    assert_eq!(renamed.len(), 1);
    assert_eq!(renamed[0].new_branch, "ortres/start");
    assert!(turn_item(&projection, "system_notice").is_none());
}
