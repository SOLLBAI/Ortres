#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_orchestration::provider_session_manager::RuntimeClock;
use ortres_orchestration::provider_turn_start_service::SetupScriptInput;
use ortres_protocol::Exit;
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::json;

use super::*;
use crate::owned_tables::testing::HEAD;
use crate::project::project_service::test_fixture::{TestSettings, native};
use crate::server_git_workflow::testkit::vcs_state;
use crate::source_control::source_control_services::tests::services;
use crate::source_control::thread_pull_requests::Hosts;
use crate::workspace::task_folders::testkit::{
    PROJECT, World, answer_as_node, exists, record_project, record_thread,
};

/// One database file for the ports and `OwnedTables`, as ortresd has it.
#[tokio::test]
async fn one_set_of_services_restores_a_thread_worktree() {
    let world = World::new();
    let shop = world.repository("shop");
    world.run(&shop, &["branch", "topic"]);
    let folder = tempfile::tempdir().unwrap();
    let database = folder.path().join("statev2.sqlite");
    let copy = database.to_str().unwrap().to_owned();
    (world.sql)
        .run(|connection| connection.execute("VACUUM INTO ?1", [copy]))
        .await
        .unwrap();
    let connection = Connection::open(&database).unwrap();
    (connection.execute_batch("PRAGMA journal_mode = WAL;")).unwrap();
    let sql = SqlClient::new(connection);
    let tables = Arc::new(OwnedTables::default());
    tables.set_location(database, HEAD);
    let vcs = vcs_state();
    answer_as_node(&vcs, |_, _| Exit::Success(Value::Null));
    let source_control = services(folder.path()).await;
    let hosts = Hosts(Arc::clone(&source_control.definitions));
    let clock = Arc::new(RuntimeClock(Arc::new(|| 1_782_000_000_000)));
    let ports = workspace_ports(WorkspaceInputs {
        vcs,
        source_control,
        tables,
        stores: RuntimeStores::open(sql.clone(), Arc::new(hosts), clock, false),
        settings: Arc::new(TestSettings::default()),
        git: "git".to_owned(),
        base_dir: folder.path().to_str().unwrap().to_owned(),
        worktrees_dir: world.worktrees_dir.clone(),
        home_directory: "/nonexistent".to_owned(),
    });

    record_project(&sql, &shop, &[]).await;
    let worktree = native(format!("{}/shop/topic", world.worktrees_dir));
    record_thread(&sql, "one", Some((&worktree, "topic"))).await;
    let project = ports.session_projects.get_by_id(PROJECT).await.unwrap();
    assert_eq!(project.unwrap()["workspaceRoot"], json!(shop));
    let root = ports.turn_start_projects.get_workspace_root(PROJECT).await;
    assert_eq!(root.unwrap(), Some(shop.clone()));
    assert!((ports.is_managed_worktree_path)(worktree.clone()).await);
    assert!(!(ports.is_managed_worktree_path)(shop.clone()).await);

    let shell = thread_shells(sql.clone());
    let read = shell("one".to_owned()).await.unwrap().unwrap();
    assert_eq!(read.worktree_path.as_deref(), Some(worktree.as_str()));
    assert_eq!(read.branch.as_deref(), Some("topic"));
    assert!(shell("none".to_owned()).await.unwrap().is_none());

    let thread = json!({
        "id": "one",
        "projectId": PROJECT,
        "worktreePath": worktree,
        "branch": "topic",
    });
    let restored = (ports.turn_start_worktrees)
        .restore_missing_worktree(&thread)
        .await
        .unwrap()
        .expect("the worktree was missing");
    assert_eq!(restored.worktree_path, worktree);
    assert!(exists(&native(format!("{worktree}/README.md"))));

    let workspace = ports.folders.for_thread(PROJECT, Some(&worktree)).await;
    assert_eq!(workspace.unwrap().extra_roots, Vec::<String>::new());
    let task_folder = ports.task_folders.find_containing(&worktree).await;
    assert_eq!(task_folder.unwrap(), None);
    let setup = ports.setup_scripts.run_for_thread(SetupScriptInput {
        thread_id: "one".to_owned(),
        project_id: PROJECT.to_owned(),
        project_cwd: shop.clone(),
        worktree_path: worktree,
        project: serde_json::to_value(ports.projects.get_by_id(PROJECT, false).await.unwrap())
            .unwrap(),
    });
    assert!(setup.await.unwrap().is_none());
}
