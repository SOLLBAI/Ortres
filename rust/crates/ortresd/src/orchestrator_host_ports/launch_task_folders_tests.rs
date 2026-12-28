#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_orchestration::dispatch_mode_limit::ProviderInteractionMode;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::launch_testkit::Reported;
use super::*;
use crate::server_git_workflow::testkit::vcs_state;
use crate::workspace::task_folders::testkit::{PROJECT, World, exists};

fn permitted() -> ProjectCommandsNow {
    Arc::new(|| Box::pin(async { ProjectCommands::Permitted }))
}

fn creating(progress: Arc<Reported>) -> CreateTaskFolder {
    CreateTaskFolder {
        branch: "topic".to_owned(),
        start_ref_name: "main".to_owned(),
        start_base_ref_name: "main".to_owned(),
        base_branch: "main".to_owned(),
        start_from_origin: false,
        project_commands: permitted(),
        progress,
    }
}

#[tokio::test]
async fn makes_renames_and_removes_the_task_folder_of_a_launch() {
    let world = World::over_server_git(&vcs_state());
    let shop = world.repository("shop");
    let api = world.repository("api");
    world.set_project(&shop, &[&api]).await;
    let folders = LaunchedTaskFolders::new(Arc::clone(&world.service));
    let plan = folders.plan(PROJECT, None).await.unwrap();
    let plan = plan.expect("a plan");
    assert!(plan.project_is_repository());
    let reported = Arc::new(Reported::default());
    let created = plan.create(creating(Arc::clone(&reported))).await.unwrap();
    assert_eq!(created.ref_name, "topic");
    let root = world.find(&created.path).await.expect("a folder").root;
    let mut told = reported.take();
    told.dedup();
    let path = &created.path;
    let expected = [
        format!("folder {root} {path} topic"),
        "checkout 100".to_owned(),
        format!("claimed {path}"),
        "api 1 of 1".to_owned(),
    ];
    assert_eq!(told, expected);

    let renamed = folders.rename_branch(RenameBranchInput {
        cwd: root.clone(),
        old_branch: "topic".to_owned(),
        new_branch: "main".to_owned(),
        exact_name: false,
    });
    let renamed = renamed.await.unwrap();
    assert_eq!(renamed, "main-2");
    let removed = folders.remove(RemoveTaskFolder {
        root: &root,
        project_commands: permitted(),
        delete_branch: Some(&renamed),
    });
    assert_eq!(removed.await.unwrap(), Vec::<String>::new());
    assert!(!exists(&root));
    assert_eq!(world.worktree_count(&api), 1);
}

#[tokio::test]
async fn an_agent_below_full_access_runs_none_of_the_projects_commands() {
    let world = World::new();
    let folders = LaunchedTaskFolders::new(Arc::clone(&world.service));
    let modes = |runtime_mode| DispatchModesImpl {
        runtime_mode,
        interaction_mode: ProviderInteractionMode::Default,
    };
    let full = modes(RuntimeMode::FullAccess);
    let agent =
        |modes: &DispatchModesImpl, limit| folders.project_commands_for_agent(None, modes, limit);
    assert_eq!(agent(&full, None), ProjectCommands::Permitted);
    let limited = agent(&full, Some(RuntimeMode::ApprovalRequired));
    assert_eq!(limited, ProjectCommands::AgentBelowFullAccess);
    let asking = agent(&modes(RuntimeMode::ApprovalRequired), None);
    assert_eq!(asking, ProjectCommands::AgentBelowFullAccess);
    let fenced = json!({ "access": "tools" });
    let link = folders.project_commands_for_link(Some(&fenced));
    assert_eq!(link, ProjectCommands::RequestNotPermitted);
}
