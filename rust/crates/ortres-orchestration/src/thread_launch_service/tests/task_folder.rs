//! A launch whose worktrees are a task folder, which `TaskFolders` makes and removes.
//!
//! The folder of the TypeScript cases runs a project's layout command: `FakePlan` stands for it,
//! and records what the launch answered when asked whether the command may run.

use std::sync::{Arc, Mutex, OnceLock};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::fixture::{
    FakeGit, FakePlan, FakeTaskFolders, Harness, Options, WORKTREE, input, ok, send, worktree,
};
use crate::dispatch_mode_limit::RuntimeMode;
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::world::commands::{create, on};
use crate::thread_launch_service::*;
use crate::thread_management_service::ThreadManagementService;
use crate::worktree_setup_tracker::{WorktreeSetupStageId, WorktreeSetupStageStatus};

const FOLDER: &str = "/task-folders/feature-launch";
const FOLDER_PROJECT: &str = "/task-folders/feature-launch/shop";

const REFUSED: &str = "This project lays out its worktrees with its own command, \
    which this request is not permitted to run.";

/// What the launch answered, each time the layout command was about to run.
type Asked = Arc<Mutex<Vec<ProjectCommands>>>;

type Creating = BoxFuture<'static, Result<CreatedWorktree, WriteCause>>;

type Planned = BoxFuture<'static, Result<Option<Box<dyn PlannedTaskFolder>>, WriteCause>>;

fn planned(plan: FakePlan) -> Planned {
    ok(Some(Box::new(plan) as Box<dyn PlannedTaskFolder>))
}

/// The task folders of a project whose approved layout command makes its worktree.
fn layout_folders(asked: &Asked) -> FakeTaskFolders {
    let asked = Arc::clone(asked);
    FakeTaskFolders {
        plan: Box::new(move |_| {
            let asked = Arc::clone(&asked);
            planned(FakePlan {
                project_is_repository: true,
                create: Arc::new(move |input: CreateTaskFolder| -> Creating {
                    let asked = Arc::clone(&asked);
                    Box::pin(async move {
                        input
                            .progress
                            .on_task_folder_claimed(FOLDER, WORKTREE, &input.branch);
                        let commands = (input.project_commands)().await;
                        asked.lock().unwrap().push(commands);
                        if commands != ProjectCommands::Permitted {
                            return Err(REFUSED.into());
                        }
                        Ok(CreatedWorktree {
                            path: WORKTREE.to_owned(),
                            ref_name: input.branch,
                        })
                    })
                }),
            })
        }),
        remove: Box::new(|_, _, _| ok(Vec::new())),
        ..FakeTaskFolders::default()
    }
}

/// An agent's launch of a new worktree on `feature/<name>`.
fn agent_launch(name: &str) -> ThreadLaunchInput {
    ThreadLaunchInput {
        workspace_strategy: worktree("main", Some(&format!("feature/{name}"))),
        created_by: "agent".to_owned(),
        creation_source: "mcp".to_owned(),
        ..input(
            &format!("launch:{name}"),
            &format!("thread:{name}"),
            Some("Start"),
        )
    }
}

fn from_thread(launch: ThreadLaunchInput, sender: &str) -> ThreadLaunchInput {
    let mut message = launch.initial_message.clone().unwrap();
    message.sender_thread_id = Some(sender.to_owned());
    ThreadLaunchInput {
        initial_message: Some(message),
        ..launch
    }
}

/// Launches, and answers the run and the thread once the preparation has ended.
async fn prepared(harness: &Harness, launch: ThreadLaunchInput) -> (Value, Value) {
    let launched = harness.launch(launch).await.unwrap();
    harness.settled().await;
    let thread_id = &launched.thread_id;
    (
        harness.run(thread_id).await,
        harness.thread(thread_id).await,
    )
}

async fn retried(harness: &Harness, command_id: &str, thread_id: &str, run: &Value) -> Value {
    let retry = harness.preparation(command_id, thread_id, run);
    let retried = harness.launches.retry_preparation(retry);
    harness.world.ends(retried).await.unwrap();
    harness.settled().await;
    harness.run(thread_id).await
}

fn linked(access: &str) -> Value {
    json!({ "sessionId": "mcp-session:linked", "label": "Linked laptop", "access": access })
}

#[tokio::test]
async fn a_thread_started_through_a_link_below_full_access_gets_no_worktree_from_a_project_s_layout_command()
 {
    use ProjectCommands::{Permitted, RequestNotPermitted};

    let asked = Asked::default();
    let harness = Harness::with(Options {
        task_folders: layout_folders(&asked),
        ..Options::default()
    })
    .await;
    let launch = |name: &str, access: &str| ThreadLaunchInput {
        link_origin: Some(linked(access)),
        ..agent_launch(name)
    };

    let (limited_run, limited) = prepared(&harness, launch("limited", "auto-accept-edits")).await;
    assert_eq!(limited_run["status"], json!("failed"));
    assert_eq!(limited.get("worktreePath"), Some(&Value::Null));
    assert_eq!(*asked.lock().unwrap(), [RequestNotPermitted]);

    // Preparing the same run again reads the link from the thread, not from a request.
    let again = retried(
        &harness,
        "launch:limited:retry",
        "thread:limited",
        &limited_run,
    )
    .await;
    assert_eq!(again["status"], json!("failed"));
    assert_eq!(*asked.lock().unwrap(), [RequestNotPermitted; 2]);

    // A first message sent into an empty thread the link started names no link; the thread's
    // own link still decides.
    let empty = create(
        "thread:limited-empty",
        json!({
            "commandId": "launch:limited-empty:create",
            "title": "Linked",
            "createdBy": "agent",
            "creationSource": "mcp",
            "linkOrigin": linked("auto-accept-edits"),
        }),
    );
    send(empty, Arc::clone(&harness.threads)).await.unwrap();
    let reusing = ThreadLaunchInput {
        workspace_strategy: worktree("main", Some("feature/limited-empty")),
        reuse_existing_thread: true,
        ..input(
            "launch:limited-empty",
            "thread:limited-empty",
            Some("Start"),
        )
    };
    let (reused_run, reused) = prepared(&harness, reusing).await;
    assert_eq!(reused_run["status"], json!("failed"));
    assert_eq!(reused.get("worktreePath"), Some(&Value::Null));
    assert_eq!(*asked.lock().unwrap(), [RequestNotPermitted; 3]);

    let (full_run, _) = prepared(&harness, launch("full", "full-access")).await;
    assert_eq!(full_run["status"], json!("starting"));
    assert_eq!(
        *asked.lock().unwrap(),
        [
            RequestNotPermitted,
            RequestNotPermitted,
            RequestNotPermitted,
            Permitted
        ]
    );
}

#[tokio::test]
async fn an_agent_s_launch_runs_a_project_s_approved_layout_command_only_when_the_thread_that_asked_is_in_full_access()
 {
    use ProjectCommands::{AgentBelowFullAccess as Below, Permitted};

    let asked = Asked::default();
    let harness = Harness::with(Options {
        task_folders: layout_folders(&asked),
        ..Options::default()
    })
    .await;
    let asker = async |name: &str, runtime_mode: &str| {
        let thread_id = format!("thread:asker-{name}");
        let command = create(
            &thread_id,
            json!({
                "commandId": format!("asker:{name}"),
                "title": "Asker",
                "runtimeMode": runtime_mode,
            }),
        );
        send(command, Arc::clone(&harness.threads)).await.unwrap();
        thread_id
    };
    let launch = |name: &str, runtime_mode: RuntimeMode| ThreadLaunchInput {
        runtime_mode,
        ..agent_launch(name)
    };

    // No thread asked, so the new thread's own modes stand in for whoever did.
    let (unnamed_run, unnamed) = prepared(&harness, launch("unnamed", RuntimeMode::Auto)).await;
    assert_eq!(unnamed_run["status"], json!("failed"));
    assert_eq!(unnamed.get("worktreePath"), Some(&Value::Null));
    assert_eq!(*asked.lock().unwrap(), [Below]);

    // The thread that asked decides, whatever modes it gave the new one.
    let below_asker = asker("below", "auto").await;
    let below = from_thread(launch("below", RuntimeMode::FullAccess), &below_asker);
    let (below_run, _) = prepared(&harness, below).await;
    assert_eq!(below_run["status"], json!("failed"));
    assert_eq!(*asked.lock().unwrap(), [Below; 2]);

    // Preparing the run again is still that thread's request.
    let again = retried(&harness, "launch:below:retry", "thread:below", &below_run).await;
    assert_eq!(again["status"], json!("failed"));
    assert_eq!(*asked.lock().unwrap(), [Below; 3]);

    // A thread that asked and can no longer be read is not replaced by the new one.
    let gone = from_thread(launch("gone", RuntimeMode::FullAccess), "thread:asker-gone");
    let (gone_run, _) = prepared(&harness, gone).await;
    assert_eq!(gone_run["status"], json!("failed"));
    assert_eq!(*asked.lock().unwrap(), [Below; 4]);

    // A Full access thread may start a narrower one in a worktree.
    let above_asker = asker("above", "full-access").await;
    let above = from_thread(launch("above", RuntimeMode::Auto), &above_asker);
    let (above_run, _) = prepared(&harness, above).await;
    assert_eq!(above_run["status"], json!("starting"));
    assert_eq!(
        *asked.lock().unwrap(),
        [Below, Below, Below, Below, Permitted]
    );
}

/// No TypeScript case has a thread and a first message of two different authors.
#[tokio::test]
async fn who_sent_the_first_message_asked_for_the_run_whoever_made_the_thread() {
    use ProjectCommands::{AgentBelowFullAccess as Below, Permitted};

    let asked = Asked::default();
    let harness = Harness::with(Options {
        task_folders: layout_folders(&asked),
        ..Options::default()
    })
    .await;
    let asker = create("thread:asker", json!({ "runtimeMode": "auto" }));
    send(asker, Arc::clone(&harness.threads)).await.unwrap();
    for thread_id in ["thread:of-user", "thread:of-agent"] {
        let author = thread_id.strip_prefix("thread:of-").unwrap();
        let empty = create(thread_id, json!({ "createdBy": author }));
        send(empty, Arc::clone(&harness.threads)).await.unwrap();
    }

    let by_agent = ThreadLaunchInput {
        reuse_existing_thread: true,
        ..from_thread(agent_launch("of-user"), "thread:asker")
    };
    let (run, _) = prepared(&harness, by_agent).await;
    assert_eq!(run["status"], json!("failed"));
    assert_eq!(*asked.lock().unwrap(), [Below]);
    let again = retried(&harness, "launch:of-user:retry", "thread:of-user", &run).await;
    assert_eq!(again["status"], json!("failed"));
    assert_eq!(*asked.lock().unwrap(), [Below; 2]);

    let by_user = ThreadLaunchInput {
        reuse_existing_thread: true,
        created_by: "user".to_owned(),
        creation_source: "web".to_owned(),
        ..agent_launch("of-agent")
    };
    let (run, _) = prepared(&harness, by_user).await;
    assert_eq!(run["status"], json!("starting"));
    assert_eq!(*asked.lock().unwrap(), [Below, Below, Permitted]);
}

#[tokio::test]
async fn an_agent_s_launch_leaves_a_project_s_layout_command_unrun_when_the_thread_that_asked_leaves_full_access_before_the_worktree_is_made()
 {
    let asked = Asked::default();
    let threads: Arc<OnceLock<Arc<ThreadManagementService>>> = Arc::default();
    let harness = Harness::with(Options {
        task_folders: layout_folders(&asked),
        git: FakeGit {
            // Runs once the launch is being prepared, before its worktree is made.
            has_commit: Box::new({
                let threads = Arc::clone(&threads);
                move |_, _| {
                    let threads = Arc::clone(&threads);
                    Box::pin(async move {
                        let lower = on(
                            "thread:asker",
                            "thread.runtime-mode.set",
                            json!({ "commandId": "asker:lower", "runtimeMode": "auto" }),
                        );
                        send(lower, Arc::clone(threads.get().unwrap()))
                            .await
                            .unwrap();
                        Ok(false)
                    })
                }
            }),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    assert!(threads.set(Arc::clone(&harness.threads)).is_ok());
    let asker = create(
        "thread:asker",
        json!({ "commandId": "asker:create", "title": "Asker" }),
    );
    send(asker, Arc::clone(&harness.threads)).await.unwrap();

    let launch = from_thread(agent_launch("lowered"), "thread:asker");
    let (run, thread) = prepared(&harness, launch).await;
    assert_eq!(run["status"], json!("failed"));
    assert_eq!(thread.get("worktreePath"), Some(&Value::Null));
    assert_eq!(
        *asked.lock().unwrap(),
        [ProjectCommands::AgentBelowFullAccess]
    );
}

#[tokio::test]
async fn launches_into_a_task_folder_and_leaves_nothing_behind_when_its_setup_is_cancelled() {
    let entered = Arc::new(Notify::new());
    let removed = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
    let harness = Harness::with(Options {
        task_folders: FakeTaskFolders {
            // A project folder that is not a repository, holding two that are.
            plan: Box::new(|_| {
                planned(FakePlan {
                    project_is_repository: false,
                    create: Arc::new(|input: CreateTaskFolder| -> Creating {
                        Box::pin(async move {
                            let progress = &input.progress;
                            progress.on_task_folder_claimed(FOLDER, FOLDER_PROJECT, &input.branch);
                            progress.on_repository("api", 1, 2);
                            progress.on_repository("web", 2, 2);
                            Ok(CreatedWorktree {
                                path: FOLDER_PROJECT.to_owned(),
                                ref_name: input.branch,
                            })
                        })
                    }),
                })
            }),
            remove: Box::new({
                let removed = Arc::clone(&removed);
                move |root, branch, _| {
                    removed.lock().unwrap().push((root, branch));
                    ok(Vec::new())
                }
            }),
            ..FakeTaskFolders::default()
        },
        run_setup: Box::new({
            let entered = Arc::clone(&entered);
            move |_| {
                let entered = Arc::clone(&entered);
                Box::pin(async move {
                    entered.notify_one();
                    std::future::pending().await
                })
            }
        }),
        ..Options::default()
    })
    .await;
    let launch = ThreadLaunchInput {
        workspace_strategy: worktree("main", Some("feature/launch")),
        ..input("launch:task-folder", "thread:task-folder", Some("Start"))
    };
    let launched = harness.launch(launch).await.unwrap();
    let thread_id = launched.thread_id.as_str();
    harness.world.ends(entered.notified()).await;

    let thread = harness.thread(thread_id).await;
    assert_eq!(thread["worktreePath"], json!(FOLDER_PROJECT));
    assert_eq!(thread["branch"], json!("feature/launch"));
    let stages = harness.setup(thread_id).unwrap().stages;
    let statuses: Vec<_> = stages
        .iter()
        .map(|stage| (stage.id, stage.status))
        .collect();
    {
        use WorktreeSetupStageId::{Agent, Checkout, Fetch, SetupScript, Submodules};
        use WorktreeSetupStageStatus::{Done, Pending, Running, Skipped};
        assert_eq!(
            statuses,
            [
                (Fetch, Skipped),
                (Checkout, Done),
                (Submodules, Skipped),
                (SetupScript, Running),
                (Agent, Pending),
            ]
        );
    }
    let detail = stages[1].detail.as_deref().unwrap_or_default();
    assert!(detail.ends_with("(2 of 2)"), "{detail}");

    assert!(harness.cancel(thread_id).await);

    let thread = harness.thread(thread_id).await;
    assert_eq!(thread.get("worktreePath"), Some(&Value::Null));
    assert_eq!(
        *removed.lock().unwrap(),
        [(FOLDER.to_owned(), Some("feature/launch".to_owned()))]
    );
    // The folder removes its own worktrees and branches.
    assert!(harness.calls.removed_worktrees.lock().unwrap().is_empty());
    assert!(harness.calls.deleted_branches.lock().unwrap().is_empty());
}
