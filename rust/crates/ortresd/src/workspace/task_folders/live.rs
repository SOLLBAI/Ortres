//! `TaskFolders` for a client's request: over this server's Git and its writer of the table, with
//! the settings Node reads for the request. Each call hands back before it writes anything.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_orchestration::sql_client::SqlClient;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use serde_json::{Value, json};

use super::rpc::{self, RemoveWorktree};
use super::store::TaskFolderStore;
use super::{AddRepository, ProjectFolderWorktree, TaskFolderService, TaskFolderServiceDeps};
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::layout_command_approvals::TaskFolderError;
use crate::methods::{HandBack, hand_back_because};
use crate::owned_tables::{Caller, OwnedTables, now_iso};
use crate::project::project_service::ServerSettingsService;
use crate::server_git_workflow::ServerGitWorkflow;
use crate::source_control::server_source_control_host::git::HostGit;
use crate::vcs_branch::VcsState;
use crate::vcs_driver_registry;
use crate::workspace::restore_missing_worktree::ProjectCommands;

/// `taskFolderContext` in OrtresdWorktreePlans.ts.
pub const TASK_FOLDER_CONTEXT: &str = "taskFolderContext";
const CONTEXT_TIMEOUT: Duration = Duration::from_secs(10);

/// What Node answers to [`TASK_FOLDER_CONTEXT`].
struct Context {
    settings: Value,
    worktrees_dir: String,
    home: String,
    layout_commands_off_by: Option<String>,
    full_access_off: Option<String>,
}

impl Context {
    fn read(answer: &Value) -> Option<Self> {
        let text = |key: &str| answer.get(key).and_then(Value::as_str).map(str::to_owned);
        let nullable = |key: &str| -> Option<Option<String>> {
            match answer.get(key)? {
                Value::Null => Some(None),
                Value::String(text) => Some(Some(text.clone())),
                _ => None,
            }
        };
        Some(Self {
            settings: answer.get("settings").filter(|it| it.is_object())?.clone(),
            worktrees_dir: text("worktreesDir")?,
            home: text("home")?,
            layout_commands_off_by: nullable("layoutCommandsOffBy")?,
            full_access_off: nullable("fullAccessOff")?,
        })
    }
}

/// The settings of one request. Only Node changes them.
struct ContextSettings(Value);

impl ServerSettingsService for ContextSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>> {
        let settings = self.0.clone();
        Box::pin(async move { Ok(settings) })
    }

    fn update_settings(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        let refused = error_defect("Error", "ortresd does not change settings.");
        Box::pin(async move { Err(refused) })
    }
}

/// A request the service says is Node's, or could not tell, goes back to Node, if there is one.
fn unless_nodes(asked: Result<bool, TaskFolderError>) -> Result<(), Failure> {
    match asked {
        _ if ortres_fs::collation::alone() => Ok(()),
        Ok(false) => Ok(()),
        Ok(true) | Err(_) => Err(hand_back_because(HandBack::Unsupported)),
    }
}

pub struct LiveTaskFolders {
    vcs: Arc<VcsState>,
    tables: Arc<OwnedTables>,
    git: String,
    sql: SqlClient,
    /// Whether `fastWorktreeCheckout` has Node clone a checkout here: on macOS only.
    clones_checkouts: bool,
}

impl LiveTaskFolders {
    /// Hands back while the table is not ortresd's to write.
    pub async fn open(
        vcs: &Arc<VcsState>,
        tables: &Arc<OwnedTables>,
        git: &str,
    ) -> Result<Self, Failure> {
        tables.ensure_owned(Caller::Client).await?;
        let sql = tables.reader().await;
        Ok(Self {
            vcs: Arc::clone(vcs),
            tables: Arc::clone(tables),
            git: git.to_owned(),
            sql: sql.ok_or_else(|| hand_back_because(HandBack::Db))?,
            clones_checkouts: cfg!(target_os = "macos"),
        })
    }

    async fn context(&self) -> Result<Context, Failure> {
        let node = self.vcs.node();
        let answer = node.call(TASK_FOLDER_CONTEXT, json!({}), CONTEXT_TIMEOUT);
        let answer = answer.await.ok();
        let context = answer.and_then(|answer| Context::read(&answer));
        context.ok_or_else(|| hand_back_because(HandBack::NodeCall))
    }

    /// The context of a request that checks out: the clone cache has no Rust version, so without
    /// Node the checkout is a plain one.
    async fn checkout_context(&self) -> Result<Context, Failure> {
        let context = self.context().await?;
        if self.clones_checkouts
            && !ortres_fs::collation::alone()
            && context.settings["fastWorktreeCheckout"] == true
        {
            return Err(hand_back_because(HandBack::Unsupported));
        }
        Ok(context)
    }

    /// One per request is enough: what holds the runs of a layout command apart is the process's.
    fn service(&self, context: Context) -> Result<Arc<TaskFolderService>, Failure> {
        let definitions = built_in_source_control_definitions()
            .map_err(|_| hand_back_because(HandBack::Unsupported))?;
        let server_settings: Arc<dyn ServerSettingsService> =
            Arc::new(ContextSettings(context.settings));
        let host = HostGit::new(self.git.clone(), Arc::new(definitions))
            .locked_by(Arc::clone(self.vcs.node()));
        let git = ServerGitWorkflow {
            vcs: Arc::clone(&self.vcs),
            registry: Arc::new(vcs_driver_registry::layer()),
            git: self.git.clone(),
            host: Arc::new(host),
            sql: self.sql.clone(),
            server_settings: Arc::clone(&server_settings),
            worktrees_dir: context.worktrees_dir.clone(),
            home_directory: context.home.clone(),
        };
        Ok(Arc::new(TaskFolderService::new(TaskFolderServiceDeps {
            sql: self.sql.clone(),
            store: TaskFolderStore {
                sql: self.sql.clone(),
                owned: Some((Arc::clone(&self.tables), Caller::Client)),
                now: Arc::new(now_iso),
            },
            git: Arc::new(git),
            server_settings,
            worktrees_dir: context.worktrees_dir,
            home_directory: context.home,
            layout_commands_off_by: context.layout_commands_off_by,
            full_access_off: context.full_access_off,
        })))
    }

    /// The service storage cleanup finds and removes task folders with.
    pub async fn for_cleanup(&self) -> Result<Arc<TaskFolderService>, Failure> {
        self.service(self.context().await?)
    }

    /// `None` when the request stays a single worktree.
    pub async fn create(
        &self,
        input: &ProjectFolderWorktree,
        commands: ProjectCommands,
    ) -> Result<Option<Value>, Failure> {
        let service = self.service(self.checkout_context().await?)?;
        unless_nodes(service.create_is_nodes(input).await)?;
        rpc::create_worktree(&self.vcs, &service, input, commands.into()).await
    }

    /// Whether the worktree was a task folder, which is then gone.
    pub async fn remove(
        &self,
        input: &RemoveWorktree,
        commands: ProjectCommands,
    ) -> Result<bool, Failure> {
        let service = self.service(self.context().await?)?;
        unless_nodes(service.path_is_nodes(&input.path).await)?;
        rpc::remove_worktree(&self.vcs, &service, input, commands.into()).await
    }

    /// `workspace.addTaskFolderRepository`.
    pub async fn add(&self, input: AddRepository) -> Result<Value, Failure> {
        let service = self.service(self.checkout_context().await?)?;
        unless_nodes(service.thread_is_nodes(&input.thread_id).await)?;
        rpc::add_task_folder_repository(&self.vcs, &service, input).await
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
