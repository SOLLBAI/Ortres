#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `ScratchThreadPromotion.ts` has no test of its own.

use std::sync::Mutex;

use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use ortres_protocol::Failure;
use ortres_store::thread_records::records::ThreadRecords;
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::super::managed_project_folders::{
    ManagedProjectFoldersDeps, ProjectRepositoryGit, make as make_folders,
};
use super::super::project_service::ProjectCreateInput;
use super::super::project_service::test_fixture::{Fixture, native, temp_directory};
use super::*;
use crate::git_execute::{GitResult, GitRun};
use crate::project::project_service::ProjectService;
use crate::test_git_workflow::TestGitWorkflow;
use crate::vcs_driver_registry::vcs_process;

const ONLY_OWN_FOLDER: &str = "Only a No project thread with its own folder can become a project.";

/// Promotion makes no repository.
struct NoGit;

impl ProjectRepositoryGit for NoGit {
    fn read_config_value<'a>(
        &'a self,
        _cwd: &'a str,
        _key: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        unreachable!("no repository is made")
    }

    fn execute<'a>(&'a self, _run: GitRun<'a>) -> BoxFuture<'a, Result<GitResult, Value>> {
        unreachable!("no repository is made")
    }
}

/// The threads, the orchestrator and the scheduled tasks, as far as a promotion sees them.
#[derive(Default)]
struct Threads {
    active: Mutex<Vec<Value>>,
    archived: Mutex<Vec<Value>>,
    /// The thread with a running run.
    working: Mutex<Option<&'static str>>,
    /// The thread whose adoption is rejected.
    rejected: Mutex<Option<&'static str>>,
    /// Holds the first adoption until `release`.
    hold: Mutex<bool>,
    entered: Notify,
    release: Notify,
    adopted: Notify,
    /// What was written, in order.
    writes: Mutex<Vec<String>>,
    commands: Mutex<Vec<Value>>,
}

impl Threads {
    fn all(&self) -> Vec<Value> {
        let mut all = self.active.lock().unwrap().clone();
        all.extend(self.archived.lock().unwrap().iter().cloned());
        all
    }

    fn get(&self, thread_id: &str) -> Option<Value> {
        self.all()
            .into_iter()
            .find(|thread| thread["id"] == thread_id)
    }

    fn writes(&self) -> Vec<String> {
        self.writes.lock().unwrap().clone()
    }
}

impl ThreadShells for Threads {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>> {
        Box::pin(async move { Ok(self.get(thread_id)) })
    }
}

impl ShellSnapshotReads for Threads {
    fn read_shell_snapshot<'a>(
        &'a self,
        options: &'a ShellRowOptions,
    ) -> BoxFuture<'a, Result<Value, WriteCause>> {
        Box::pin(async move {
            let in_folder = |list: &Mutex<Vec<Value>>| -> Vec<Value> {
                (list.lock().unwrap().iter())
                    .filter(|thread| {
                        thread["worktreePath"].as_str() == options.worktree_path.as_deref()
                    })
                    .cloned()
                    .collect()
            };
            Ok(json!({
                "threads": in_folder(&self.active),
                "archivedThreads": in_folder(&self.archived),
            }))
        })
    }
}

impl ThreadRecordReads for Threads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        Box::pin(async move {
            let mut records = ThreadRecords::default();
            if *self.working.lock().unwrap() == Some(thread_id) {
                records.runs.push(json!({ "status": "running" }));
            }
            Ok(records)
        })
    }
}

impl ThreadDispatch for Threads {
    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        Box::pin(async move {
            assert_eq!(command["type"], "thread.project.adopt-folder");
            let thread_id = command["threadId"].as_str().unwrap();
            let held = std::mem::take(&mut *self.hold.lock().unwrap());
            if held {
                self.entered.notify_one();
                self.release.notified().await;
            }
            if *self.rejected.lock().unwrap() == Some(thread_id) {
                return Err(OrchestratorError::Dispatch {
                    command_id: command["commandId"].as_str().unwrap().to_owned(),
                    command_type: "thread.project.adopt-folder".to_owned(),
                    cause: None,
                }
                .into());
            }
            for list in [&self.active, &self.archived] {
                for thread in list.lock().unwrap().iter_mut() {
                    if thread["id"] == thread_id {
                        thread["projectId"] = command["projectId"].clone();
                        thread["worktreePath"] = Value::Null;
                    }
                }
            }
            self.commands.lock().unwrap().push(command.clone());
            self.writes
                .lock()
                .unwrap()
                .push(format!("adopt:{thread_id}"));
            self.adopted.notify_one();
            Ok(OrchestratorV2DispatchResult::default())
        })
    }
}

impl ThreadTaskMoves for Threads {
    fn move_thread_tasks<'a>(
        &'a self,
        thread_ids: &'a [String],
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        self.writes
            .lock()
            .unwrap()
            .push(format!("tasks:{}", thread_ids.join(",")));
        Box::pin(async { Ok(()) })
    }
}

struct Harness {
    _folder: tempfile::TempDir,
    base_dir: String,
    scratch_project_id: String,
    projects: Arc<ProjectService>,
    threads: Arc<Threads>,
    promotion: Arc<ScratchThreadPromotion>,
}

impl Harness {
    async fn new() -> Self {
        let (folder, base_dir) = temp_directory("t3-scratch-promotion-");
        let fixture = Fixture::new();
        let projects = Arc::new(fixture.service());
        let worktrees_dir = native(format!("{base_dir}/worktrees"));
        let managed_folders = Arc::new(make_folders(ManagedProjectFoldersDeps {
            base_dir: base_dir.clone(),
            git_workflow: Arc::new(TestGitWorkflow::over(vcs_process(), &worktrees_dir)),
            git: Arc::new(NoGit),
            projects: projects.clone(),
            now: Arc::clone(&fixture.deps.now),
        }));
        let scratch = managed_folders.ensure_scratch_project().await.unwrap();
        let threads = Arc::new(Threads::default());
        let promotion = Arc::new(ScratchThreadPromotion {
            managed_folders,
            projects: projects.clone(),
            shells: Arc::clone(&threads) as Arc<dyn ThreadShells>,
            snapshots: Arc::clone(&threads) as Arc<dyn ShellSnapshotReads>,
            records: Arc::clone(&threads) as Arc<dyn ThreadRecordReads>,
            threads: threads.clone(),
            tasks: Arc::clone(&threads) as Arc<dyn ThreadTaskMoves>,
        });
        Self {
            _folder: folder,
            base_dir,
            scratch_project_id: scratch.project_id,
            projects,
            threads,
            promotion,
        }
    }

    /// A thread folder under the scratch root, made on disk.
    fn folder(&self, name: &str) -> String {
        let folder = native(format!("{}/scratch/{name}", self.base_dir));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn thread(&self, id: &str, project_id: &str, worktree_path: Option<&str>) -> Value {
        json!({
            "id": id,
            "projectId": project_id,
            "worktreePath": worktree_path,
            "title": format!("Title {id}"),
        })
    }

    fn scratch_thread(&self, id: &str, folder: &str) {
        let thread = self.thread(id, &self.scratch_project_id, Some(folder));
        self.threads.active.lock().unwrap().push(thread);
    }

    async fn project_at(&self, folder: &str) -> Option<String> {
        let project = self.projects.get_by_workspace_root(folder, false).await;
        project.unwrap().map(|project| project.id)
    }

    async fn refusal(&self, thread_id: &str) -> String {
        let refused = self.promotion.promote(thread_id).await;
        refused.unwrap_err().to_string()
    }
}

#[tokio::test]
async fn promotes_a_scratch_thread_in_place_and_moves_every_thread_of_the_folder() {
    let harness = Harness::new().await;
    let folder = harness.folder("work");
    harness.scratch_thread("a", &folder);
    harness.scratch_thread("b", &folder);
    let other = harness.thread("ordinary", "project:other", Some(&folder));
    harness.threads.active.lock().unwrap().push(other);
    let archived = harness.thread("c", &harness.scratch_project_id, Some(&folder));
    harness.threads.archived.lock().unwrap().push(archived);

    let promoted = harness.promotion.promote("b").await.unwrap();

    assert_eq!(
        harness.project_at(&folder).await,
        Some(promoted.project_id.clone())
    );
    let project = harness
        .projects
        .get_by_id(&promoted.project_id, false)
        .await;
    assert_eq!(project.unwrap().unwrap().title, "Title b");
    assert_eq!(
        harness.threads.writes(),
        ["tasks:b,a,c", "adopt:b", "adopt:a", "adopt:c"]
    );
    for command in harness.threads.commands.lock().unwrap().iter() {
        assert_eq!(command["projectId"], promoted.project_id.as_str());
        let command_id = command["commandId"].as_str().unwrap();
        assert!(command_id.starts_with("scratch-promotion:"));
    }
}

#[tokio::test]
async fn refuses_a_thread_in_an_ordinary_project() {
    let harness = Harness::new().await;
    let folder = harness.folder("work");
    let ordinary = native(format!("{}/ordinary", harness.base_dir));
    harness
        .projects
        .create(ProjectCreateInput {
            command_id: "create:ordinary".to_owned(),
            project_id: "project:ordinary".to_owned(),
            title: "Ordinary".to_owned(),
            workspace_root: ordinary,
            ..Default::default()
        })
        .await
        .unwrap();
    let thread = harness.thread("a", "project:ordinary", Some(&folder));
    harness.threads.active.lock().unwrap().push(thread);

    assert_eq!(harness.refusal("a").await, ONLY_OWN_FOLDER);
    assert_eq!(harness.project_at(&folder).await, None);
    assert_eq!(harness.threads.writes(), Vec::<String>::new());
}

#[tokio::test]
async fn refuses_a_thread_without_its_own_folder() {
    let harness = Harness::new().await;
    let thread = harness.thread("a", &harness.scratch_project_id, None);
    harness.threads.active.lock().unwrap().push(thread);

    assert_eq!(harness.refusal("a").await, ONLY_OWN_FOLDER);
    assert_eq!(harness.threads.writes(), Vec::<String>::new());
}

#[tokio::test]
async fn thread_not_found() {
    let harness = Harness::new().await;

    assert_eq!(harness.refusal("missing").await, "Thread not found.");
}

#[tokio::test]
async fn a_thread_still_working_blocks_and_nothing_is_written() {
    let harness = Harness::new().await;
    let folder = harness.folder("work");
    harness.scratch_thread("a", &folder);
    harness.scratch_thread("b", &folder);
    *harness.threads.working.lock().unwrap() = Some("b");

    assert_eq!(
        harness.refusal("a").await,
        "\"Title b\" is still working. Finish or stop it first."
    );
    assert_eq!(harness.project_at(&folder).await, None);
    assert_eq!(harness.threads.writes(), Vec::<String>::new());
}

#[tokio::test]
async fn a_second_promotion_answers_the_same_project_and_moves_only_what_is_left() {
    let harness = Harness::new().await;
    let folder = harness.folder("work");
    harness.scratch_thread("a", &folder);
    harness.scratch_thread("b", &folder);
    *harness.threads.rejected.lock().unwrap() = Some("b");
    harness.refusal("a").await;
    let project_id = harness.project_at(&folder).await.unwrap();
    *harness.threads.rejected.lock().unwrap() = None;
    harness.threads.writes.lock().unwrap().clear();

    let promoted = harness.promotion.promote("a").await.unwrap();

    assert_eq!(promoted.project_id, project_id);
    assert_eq!(harness.threads.writes(), ["tasks:b", "adopt:b"]);
}

#[tokio::test]
async fn two_promotions_at_once_end_in_one_project() {
    let harness = Harness::new().await;
    let folder = harness.folder("work");
    harness.scratch_thread("a", &folder);
    harness.scratch_thread("b", &folder);

    let (first, second) = futures::join!(
        harness.promotion.promote("a"),
        harness.promotion.promote("b")
    );

    let first = first.unwrap();
    assert_eq!(first, second.unwrap());
    assert_eq!(harness.project_at(&folder).await, Some(first.project_id));
}

#[tokio::test]
async fn the_caller_is_dropped_after_the_project_was_made_and_the_moves_still_finish() {
    let harness = Harness::new().await;
    let folder = harness.folder("work");
    harness.scratch_thread("a", &folder);
    harness.scratch_thread("b", &folder);
    *harness.threads.hold.lock().unwrap() = true;

    tokio::select! {
        _ = harness.promotion.promote("a") => panic!("the first adoption is held"),
        () = harness.threads.entered.notified() => {}
    }
    assert!(harness.project_at(&folder).await.is_some());
    harness.threads.release.notify_one();
    while harness.threads.writes().len() < 3 {
        harness.threads.adopted.notified().await;
    }

    assert_eq!(
        harness.threads.writes(),
        ["tasks:a,b", "adopt:a", "adopt:b"]
    );
}

#[tokio::test]
async fn an_adopt_that_fails_names_the_thread() {
    let harness = Harness::new().await;
    let folder = harness.folder("work");
    harness.scratch_thread("a", &folder);
    *harness.threads.rejected.lock().unwrap() = Some("a");

    assert_eq!(
        harness.refusal("a").await,
        "Could not move \"Title a\". Try again."
    );
}

/// The project id is Node's own random one, so only its shape is compared.
#[tokio::test]
async fn answers_what_node_was_recorded_to_answer() {
    let recorded =
        include_str!("../../../../../fixtures/golden/projects.createFromThread/node.ndjson");
    let harness = Harness::new().await;
    harness.scratch_thread("thread-own", &harness.folder("my-idea"));
    let bare = harness.thread("thread-bare", &harness.scratch_project_id, None);
    harness.threads.active.lock().unwrap().push(bare);

    let mut answered = 0;
    for line in recorded.lines() {
        let case: Value = serde_json::from_str(line).unwrap();
        let thread_id = case["payload"]["threadId"].as_str().unwrap();
        let answer = crate::project::scratch_thread_promotion_rpc::answer(
            harness.promotion.promote(thread_id).await,
        );
        match case["exit"].get("err") {
            Some(cause) => {
                let expected = Failure::Fail(cause["reasons"][0]["error"].clone());
                assert_eq!(answer, Err(expected), "{line}");
            }
            None => {
                let answer = answer.unwrap();
                let project_id = answer["projectId"].as_str().unwrap();
                assert!(case["exit"]["ok"]["projectId"].is_string(), "{line}");
                assert_eq!(answer, json!({ "projectId": project_id }), "{line}");
            }
        }
        answered += 1;
    }
    assert_eq!(answered, 3);
}
