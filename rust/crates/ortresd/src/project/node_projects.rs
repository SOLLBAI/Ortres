//! `projects.ensureScratch`, `projects.createNew` and `projects.createFromThread` while Node runs
//! orchestration: folders and Git here, the rows read here, and every command dispatched by Node.
#![allow(clippy::result_large_err)]

use std::path::Path;
use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::orchestrator::OrchestratorError;
use ortres_orchestration::thread_management_inputs::ThreadRecordReads;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use ortres_store::project_store::{find_active_project_by_workspace_root, get_project};
use ortres_store::shell_snapshot::{get_thread_shell, read_shell_snapshot};
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use rusqlite::Connection;
use serde_json::{Value, json};

use super::managed_project_folders::{
    ManagedProjectFolders, ManagedProjectFoldersDeps, ProjectRepositoryGit, Projects,
    RepositoryRoot, make, rpc,
};
use super::project_service::{
    ProjectBootstrapInput, ProjectConflictError, ProjectCreateInput, ProjectOperation,
    ProjectOperationCause, ProjectOperationError, ProjectServiceError, ProjectUpdateInput,
    blocking,
};
use super::scratch_thread_promotion::{
    FolderAdoption, ScratchThreadPromotion, ShellSnapshotReads, ThreadShells, ThreadTaskMoves,
};
use super::scratch_thread_promotion_rpc;
use crate::db::Store;
use crate::git_command_error::context_error;
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::methods::{HandBack, hand_back_because};
use crate::node_calls::NodeCalls;
use crate::node_dispatch::{NodeRefusal, dispatch, ready};
use crate::scheduled_tasks::host::SCHEDULED_TASKS;
use crate::vcs_driver_registry::VcsDriverRegistry;
use crate::vcs_project_config::VcsProjectConfigResolveInput;

/// `ProjectService` as Node runs it, its reads answered from the database.
struct NodeProjects {
    node: Arc<NodeCalls>,
    db: Arc<Store>,
}

fn refused(input: &ProjectCreateInput, refusal: NodeRefusal) -> ProjectServiceError {
    match refusal.conflicting_project_id {
        Some(conflicting_project_id) => ProjectServiceError::Conflict(ProjectConflictError {
            project_id: input.project_id.clone(),
            workspace_root: input.workspace_root.clone(),
            conflicting_project_id,
        }),
        None => ProjectServiceError::Node(refusal),
    }
}

fn project_payload(input: &ProjectCreateInput) -> Value {
    json!({
        "commandId": input.command_id,
        "projectId": input.project_id,
        "title": input.title,
        "workspaceRoot": input.workspace_root,
    })
}

fn project_id(answer: &Value) -> Result<String, ProjectServiceError> {
    let id = answer["projectId"].as_str().map(str::to_owned);
    id.ok_or_else(|| {
        ProjectServiceError::Operation(ProjectOperationError {
            operation: ProjectOperation::DispatchProjectCommand,
            project_id: None,
            workspace_root: None,
            cause: ProjectOperationCause::Message("The server answered no project.".to_owned()),
        })
    })
}

/// Runs a read off the runtime's thread; `None` when the database could not answer.
async fn read<T: Send + 'static>(
    db: &Arc<Store>,
    query: impl FnOnce(&Connection) -> Option<T> + Send + 'static,
) -> Option<T> {
    let db = Arc::clone(db);
    blocking(move || db.read(query)).await
}

fn unread(project_id: Option<&str>) -> ProjectServiceError {
    ProjectServiceError::Operation(ProjectOperationError {
        operation: ProjectOperation::ReadProject,
        project_id: project_id.map(str::to_owned),
        workspace_root: None,
        cause: ProjectOperationCause::Message("The database could not be read.".to_owned()),
    })
}

impl Projects for NodeProjects {
    fn bootstrap_project(
        &self,
        input: ProjectBootstrapInput,
    ) -> BoxFuture<'_, Result<(String, bool), ProjectServiceError>> {
        Box::pin(async move {
            let answer = dispatch(&self.node, "projectBootstrap", project_payload(&input)).await;
            let answer = answer.map_err(|refusal| refused(&input, refusal))?;
            Ok((project_id(&answer)?, answer["created"] == true))
        })
    }

    fn create_project(
        &self,
        input: ProjectCreateInput,
    ) -> BoxFuture<'_, Result<String, ProjectServiceError>> {
        Box::pin(async move {
            let answer = dispatch(&self.node, "projectCreate", project_payload(&input)).await;
            project_id(&answer.map_err(|refusal| refused(&input, refusal))?)
        })
    }

    /// Only the icon, which is all `ensureScratchProject` sets.
    fn update_project(
        &self,
        input: ProjectUpdateInput,
    ) -> BoxFuture<'_, Result<(), ProjectServiceError>> {
        Box::pin(async move {
            let mut payload = json!({
                "commandId": input.command_id,
                "projectId": input.project_id,
            });
            if let Some(icon) = input.project_icon {
                payload["projectIcon"] = json!(icon);
            }
            let answer = dispatch(&self.node, "projectUpdate", payload).await;
            answer.map(drop).map_err(ProjectServiceError::Node)
        })
    }

    fn root_of<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectServiceError>> {
        Box::pin(async move {
            let id = project_id.to_owned();
            let row = read(&self.db, move |connection| {
                let row = get_project(connection, &id, false).ok()?;
                Some(row.map(|row| row.workspace_root))
            });
            row.await.ok_or_else(|| unread(Some(project_id)))
        })
    }

    fn owner_of<'a>(
        &'a self,
        root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, ProjectServiceError>> {
        Box::pin(async move {
            let root = root.to_owned();
            let owned = read(&self.db, move |connection| {
                let project = find_active_project_by_workspace_root(connection, &root).ok()?;
                Some(project.map(|project| project.project_id))
            });
            owned.await.ok_or_else(|| unread(None))
        })
    }
}

/// The `VcsDriverRegistry` detection behind `repositoryRoot`.
struct DetectedRoot(Arc<VcsDriverRegistry>);

impl RepositoryRoot for DetectedRoot {
    fn repository_root_of<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        Box::pin(async move {
            let input = VcsProjectConfigResolveInput {
                cwd: cwd.to_owned(),
                requested_kind: None,
            };
            let detected = self
                .0
                .detect(&input)
                .await
                .map_err(|cause| json!({ "_tag": cause.tag(), "message": cause.message() }))?;
            Ok(detected
                .filter(|handle| handle.kind == "git")
                .map(|handle| handle.repository.root_path))
        })
    }
}

/// `GitVcsDriver` over the server's Git.
pub struct ServerGit(pub String);

impl ProjectRepositoryGit for ServerGit {
    fn read_config_value<'a>(
        &'a self,
        cwd: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Value>> {
        Box::pin(async move {
            let args = ["config", "--get", key].map(str::to_owned).to_vec();
            let mut run = GitRun::new("GitVcsDriver.readConfigValue", cwd, args);
            run.allow_non_zero_exit = true;
            let value = self.execute(run).await?.stdout.trim().to_owned();
            Ok((!value.is_empty()).then_some(value))
        })
    }

    fn execute<'a>(&'a self, run: GitRun<'a>) -> BoxFuture<'a, Result<GitResult, Value>> {
        Box::pin(async move {
            execute_git(&self.0, &run)
                .await
                .map_err(|failure| match failure {
                    GitFailure::Error(error) => error,
                    GitFailure::HandBack => context_error(
                        run.operation,
                        run.cwd,
                        &run.args,
                        "Git could not be started.",
                    ),
                })
        })
    }
}

fn unreadable(thread_id: &str) -> OrchestratorError {
    OrchestratorError::Projection {
        thread_id: thread_id.to_owned(),
        cause: None,
    }
}

/// The threads of a promotion: read here, moved by Node.
struct NodeThreads {
    node: Arc<NodeCalls>,
    db: Arc<Store>,
}

impl ThreadShells for NodeThreads {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, WriteCause>> {
        Box::pin(async move {
            let id = thread_id.to_owned();
            let shell = read(&self.db, move |connection| {
                get_thread_shell(connection, &id)
            });
            shell.await.ok_or_else(|| unreadable(thread_id).into())
        })
    }
}

impl ShellSnapshotReads for NodeThreads {
    fn read_shell_snapshot<'a>(
        &'a self,
        options: &'a ShellRowOptions,
    ) -> BoxFuture<'a, Result<Value, WriteCause>> {
        Box::pin(async move {
            let options = options.clone();
            let snapshot = read(&self.db, move |connection| {
                read_shell_snapshot(connection, &options)?.decode()
            });
            snapshot.await.ok_or_else(|| unreadable("").into())
        })
    }
}

impl ThreadRecordReads for NodeThreads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, OrchestratorError>> {
        Box::pin(async move {
            let (id, fields) = (thread_id.to_owned(), fields.to_vec());
            let records = read(&self.db, move |connection| {
                get_thread_records(connection, &id, &fields, &filter).ok()
            });
            records.await.ok_or_else(|| unreadable(thread_id))
        })
    }
}

impl FolderAdoption for NodeThreads {
    fn adopt_folder<'a>(&'a self, command: &'a Value) -> BoxFuture<'a, Result<(), WriteCause>> {
        Box::pin(async move {
            let input = json!({
                "commandId": command["commandId"],
                "threadId": command["threadId"],
                "projectId": command["projectId"],
            });
            let adopted = dispatch(&self.node, "adoptFolder", input).await;
            adopted.map(drop).map_err(WriteCause::from)
        })
    }
}

impl ThreadTaskMoves for NodeThreads {
    fn move_thread_tasks<'a>(
        &'a self,
        thread_ids: &'a [String],
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<(), WriteCause>> {
        Box::pin(async move {
            // Once ortresd writes these tables, asking Node would only send the move back here.
            if let Some(hosted) = SCHEDULED_TASKS.get() {
                let (ids, project) = (thread_ids.to_vec(), project_id.to_owned());
                let moved = hosted
                    .run(async move |tasks| tasks.move_thread_tasks(&ids, &project).await)
                    .await;
                return match moved {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error)) => Err(WriteCause::from(error.message)),
                    Err(_) => Err(WriteCause::from("Could not move the thread's tasks.")),
                };
            }
            let input = json!({ "threadIds": thread_ids, "projectId": project_id });
            let moved = dispatch(&self.node, "moveThreadTasks", input).await;
            moved.map(drop).map_err(WriteCause::from)
        })
    }
}

/// What a request brings; the folders themselves live as long as the process.
pub struct Sources {
    pub node: Arc<NodeCalls>,
    pub db: Arc<Store>,
    pub vcs: Arc<VcsDriverRegistry>,
    pub git: Arc<Option<String>>,
    pub state_dir: String,
}

#[derive(Default)]
pub struct NodeProjectFolders {
    folders: OnceLock<Arc<ManagedProjectFolders>>,
}

impl NodeProjectFolders {
    /// `scratchRoot` and `namedProjectsRoot`, which only read.
    pub async fn roots(&self, sources: &Sources) -> Result<(Option<String>, String), Failure> {
        let folders = self.folders_of(sources)?;
        let scratch = folders.scratch_root().await;
        Ok((scratch, folders.named_projects_root().to_owned()))
    }

    /// Hands the request back unless Node can dispatch it, before anything is written.
    async fn open(&self, sources: &Sources) -> Result<Arc<ManagedProjectFolders>, Failure> {
        let folders = self.folders_of(sources)?;
        ready(&sources.node).await?;
        Ok(folders)
    }

    fn folders_of(&self, sources: &Sources) -> Result<Arc<ManagedProjectFolders>, Failure> {
        let git = sources.git.as_deref();
        let git = git.map(str::to_owned);
        let git = git.ok_or_else(|| hand_back_because(HandBack::NoGit))?;
        let base_dir = Path::new(&sources.state_dir)
            .parent()
            .and_then(Path::to_str);
        let base_dir = base_dir.ok_or_else(|| hand_back_because(HandBack::Unsupported))?;
        let folders = self.folders.get_or_init(|| {
            Arc::new(make(ManagedProjectFoldersDeps {
                base_dir: base_dir.to_owned(),
                git_workflow: Arc::new(DetectedRoot(Arc::clone(&sources.vcs))),
                git: Arc::new(ServerGit(git)),
                projects: Arc::new(NodeProjects {
                    node: Arc::clone(&sources.node),
                    db: Arc::clone(&sources.db),
                }),
                now: Arc::new(crate::owned_tables::now_millis),
            }))
        });
        Ok(Arc::clone(folders))
    }
}

/// Runs a method to its end though the client may leave: nothing is left half made.
async fn to_the_end(
    work: impl Future<Output = Result<Value, Failure>> + Send + 'static,
) -> Result<Value, Failure> {
    tokio::spawn(work)
        .await
        .unwrap_or_else(|error| Err(Failure::Die(error_defect("Error", &error.to_string()))))
}

pub async fn ensure_scratch(host: &NodeProjectFolders, sources: Sources) -> Result<Value, Failure> {
    let folders = host.open(&sources).await?;
    to_the_end(async move { rpc::ensure_scratch(&folders).await }).await
}

pub async fn create_new(
    host: &NodeProjectFolders,
    sources: Sources,
    name: String,
) -> Result<Value, Failure> {
    let folders = host.open(&sources).await?;
    to_the_end(async move { rpc::create_new(&folders, name).await }).await
}

pub async fn create_from_thread(
    host: &NodeProjectFolders,
    sources: Sources,
    thread_id: String,
) -> Result<Value, Failure> {
    let managed_folders = host.open(&sources).await?;
    let projects = Arc::new(NodeProjects {
        node: Arc::clone(&sources.node),
        db: Arc::clone(&sources.db),
    });
    let threads = Arc::new(NodeThreads {
        node: sources.node,
        db: sources.db,
    });
    let promotion = ScratchThreadPromotion {
        managed_folders,
        projects,
        shells: threads.clone(),
        snapshots: threads.clone(),
        records: threads.clone(),
        threads: threads.clone(),
        tasks: threads,
    };
    // A read that failed happened before the first command, so Node can still answer.
    match promotion.promote(&thread_id).await {
        Err(error) if error.reason.starts_with("Could not read") => {
            Err(hand_back_because(HandBack::Db))
        }
        promoted => scratch_thread_promotion_rpc::answer(promoted),
    }
}

#[cfg(test)]
#[path = "node_projects_tests.rs"]
mod tests;
