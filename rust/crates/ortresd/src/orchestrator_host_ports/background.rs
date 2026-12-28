#![allow(dead_code)]

//! What the background services of the orchestrator ask of the server besides pull requests: the
//! settings as they change, checkouts, terminals and settle scripts.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_orchestration::event_sink::write_effect::WriteCause;
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2};
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::pull_request_sync_reactor::SyncGit;
use ortres_orchestration::run_execution_service::RunExecutionServerSettings;
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_settlement_service::{
    BranchPullRequestOptions, SettleScriptInput, SettleScripts, SettlementGit, SettlementProjects,
    SettlementServerSettings, SettlementTerminals,
};
use ortres_orchestration::worktree_branch_sync::{BranchChange, WorktreeBranchSyncInputs};
use ortres_shared::server_settings::ServerSettings;
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_lookups::thread_worktree_paths;
use serde_json::{Value, json};

use super::host_events::follow;
use super::workspace::terminals;
use crate::git_execute::GitFailure;
use crate::git_worktree_base_run::current_branch;
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::node_settings::NodeServerSettings;
use crate::project::project_service::ProjectService;
use crate::project::project_setup_script_runner::{
    ObserveCompletion, ProjectSetupScriptRunner, ProjectSetupScriptRunnerInput,
    ProjectSetupScriptRunnerResult, ProjectSetupScriptTrigger,
};
use crate::pull_request::pull_request_service::live::background::read_of_node;
use crate::vcs_branch::VcsState;
use crate::vcs_write::refresh_status_after_removal;

const BRANCH_PULL_REQUEST: &str = "orchestrationBranchPullRequest";
const INVALIDATE_STATUS: &str = "invalidateStatus";
const INVALIDATE_TIMEOUT: Duration = Duration::from_secs(10);

/// Node tells of each change. Whoever reads the settings still reads them of Node.
pub struct FollowedSettings(pub Arc<NodeCalls>);

impl RunExecutionServerSettings for FollowedSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async move {
            let settings = NodeServerSettings(Arc::clone(&self.0));
            settings.get_settings().await
        })
    }
}

impl SettlementServerSettings for FollowedSettings {
    fn subscribe_changes(&self) -> BoxStream<'static, ServerSettings> {
        follow(&self.0, json!({ "topic": "settings" }))
            .filter_map(|settings| async move {
                match settings {
                    Value::Object(settings) => Some(settings),
                    _ => None,
                }
            })
            .boxed()
    }
}

/// `GitManager`. Node holds the lookups of a branch's pull request and their cache.
pub struct BranchStatuses(pub Arc<VcsState>);

impl SyncGit for BranchStatuses {
    fn subscribe_pull_request_state_changes(&self) -> BoxStream<'static, Value> {
        follow(self.0.node(), json!({ "topic": "gitPullRequestStates" }))
    }
}

impl SettlementGit for BranchStatuses {
    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
        options: BranchPullRequestOptions,
    ) -> BoxFuture<'a, Result<Option<Value>, Value>> {
        Box::pin(async move {
            let input = json!({
                "cwd": cwd,
                "branch": branch,
                "refresh": options.refresh,
                "freshGitState": options.fresh_git_state,
                "confirmTerminal": options.confirm_terminal,
            });
            let found = read_of_node(self.0.node(), BRANCH_PULL_REQUEST, input).await?;
            Ok(Some(found).filter(|found| !found.is_null()))
        })
    }

    fn invalidate_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            refresh_status_after_removal(&self.0, cwd, cwd);
            let payload = json!({ "cwd": cwd });
            let node = self.0.node();
            // Unheard, Node's next poll reads the status again.
            let _ = node
                .call(INVALIDATE_STATUS, payload, INVALIDATE_TIMEOUT)
                .await;
        })
    }
}

/// The terminals of this process. Before they start no thread has one.
pub struct ThreadTerminals;

impl SettlementTerminals for ThreadTerminals {
    fn has_active_subprocess<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match terminals() {
                Ok(terminals) => terminals.has_active_subprocess(thread_id).await,
                Err(_) => false,
            }
        })
    }

    fn close_on_settle<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Ok(terminals) = terminals() {
                terminals.close_on_settle(thread_id).await;
            }
        })
    }
}

pub struct ProjectSettleScripts(pub Arc<ProjectSetupScriptRunner>);

impl SettleScripts for ProjectSettleScripts {
    fn run_for_thread(
        &self,
        input: SettleScriptInput,
    ) -> BoxFuture<'_, Result<Option<BoxFuture<'static, ()>>, BoxError>> {
        Box::pin(async move {
            let started = self.0.run_for_thread(ProjectSetupScriptRunnerInput {
                thread_id: input.thread_id,
                project_id: Some(input.project_id),
                worktree_path: input.worktree_path,
                trigger: ProjectSetupScriptTrigger::Settle,
                observe_completion: Some(ObserveCompletion::default()),
                ..ProjectSetupScriptRunnerInput::default()
            });
            match started.await {
                Ok(ProjectSetupScriptRunnerResult::Started(started)) => {
                    let completion = started.completion;
                    Ok(completion.map(|completion| {
                        Box::pin(async move {
                            completion.await;
                        }) as BoxFuture<'static, ()>
                    }))
                }
                Ok(_) => Ok(None),
                Err(error) => Err(Arc::new(std::io::Error::other(error.message())) as BoxError),
            }
        })
    }
}

pub struct ProjectShells(pub Arc<ProjectService>);

impl SettlementProjects for ProjectShells {
    fn list_shells(&self) -> BoxFuture<'_, Result<Vec<Value>, BoxError>> {
        Box::pin(async move {
            let shells = self.0.list_shells(None).await;
            shells.map_err(|error| Arc::new(error) as BoxError)
        })
    }

    fn get_shell<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        Box::pin(async move {
            let shell = self.0.get_shell(project_id).await;
            shell.map_err(|error| Arc::new(error) as BoxError)
        })
    }
}

pub struct SharedWorktrees {
    pub sql: SqlClient,
    pub orchestrator: Arc<OrchestratorV2>,
    /// The Git executable.
    pub git: String,
}

impl WorktreeBranchSyncInputs for SharedWorktrees {
    fn get_thread_worktree_paths(
        &self,
        include_archived: bool,
    ) -> BoxFuture<'_, Result<Vec<(String, String)>, WriteCause>> {
        Box::pin(async move {
            let paths = self
                .sql
                .read(|connection| thread_worktree_paths(connection, include_archived))
                .await;
            paths.ok_or_else(|| WriteCause::from("The worktrees of the threads could not be read."))
        })
    }

    fn real_path<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Option<String>> {
        let path = path.to_owned();
        Box::pin(async move {
            let real = tokio::task::spawn_blocking(move || {
                ortres_fs::read_file::node_realpath(&path).ok()
            });
            real.await.ok().flatten()
        })
    }

    fn current_branch<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, WriteCause>> {
        Box::pin(async move {
            let branch = current_branch(&self.git, cwd).await;
            branch.map_err(|error| match error {
                GitFailure::Error(error) => {
                    WriteCause::from(error["detail"].as_str().unwrap_or("Git failed."))
                }
                GitFailure::HandBack => WriteCause::from("Git could not be started."),
            })
        })
    }

    fn get_shell_snapshot<'a>(
        &'a self,
        options: &'a ShellRowOptions,
    ) -> BoxFuture<'a, Result<Value, OrchestratorError>> {
        Box::pin(self.orchestrator.get_shell_snapshot(options))
    }
}

/// `VcsStatusBroadcaster.streamBranchChanges` of Node, which holds ortresd's own moves too.
pub fn branch_changes(node: &Arc<NodeCalls>) -> BoxStream<'static, BranchChange> {
    follow(node, json!({ "topic": "branches" }))
        .filter_map(|change| async move {
            Some(BranchChange {
                cwd: change["cwd"].as_str()?.to_owned(),
                ref_name: change["refName"].as_str().map(str::to_owned),
            })
        })
        .boxed()
}

#[cfg(test)]
#[path = "background_tests.rs"]
mod tests;
