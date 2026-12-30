//! What the discovery reads and writes, on the services of this process.

use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::pull_request_sync_reactor::{PullRequestSummaries as _, SummaryOptions};
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use serde_json::{Value, json};

use super::{Answer, BranchOptions, ChangedRepository, Host};
use crate::orchestrator_host_ports::background::BRANCH_PULL_REQUEST;
use crate::orchestrator_runtime::run::RunningThreads;
use crate::owned_tables::now_millis;
use crate::pull_request::pull_request_service::live::background::{
    BackgroundPullRequests, message_of,
};
use crate::server_source_control_provider::RepositoryIdentity;
use crate::source_control::server_source_control_host::git::HostGit;
use crate::vcs_branch::VcsState;
use crate::vcs_status::local::read_local_status;

pub struct Live {
    pub threads: Arc<RunningThreads>,
    pub vcs: Arc<VcsState>,
    pub pull_requests: BackgroundPullRequests,
}

fn error_text(error: &Value) -> String {
    let message = error["message"].as_str().map(str::to_owned);
    message.unwrap_or_else(|| message_of(error))
}

impl Host for Live {
    fn now_ms(&self) -> i64 {
        now_millis()
    }

    fn uuid(&self) -> String {
        random_uuid_v4()
    }

    fn snapshot<'a>(
        &'a self,
        thread_id: Option<&'a str>,
        unsettled_only: bool,
    ) -> BoxFuture<'a, Answer<Value>> {
        async move {
            let threads = &self.threads.runtime.orchestrator;
            let snapshot = threads.get_pull_request_snapshot(thread_id, unsettled_only);
            snapshot.await.map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn changed_repositories<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Answer<Vec<ChangedRepository>>> {
        async move {
            let threads = &self.threads.runtime.orchestrator;
            let context = threads.get_checkpoint_context(thread_id).await;
            let scopes = context
                .map_err(|error| error.to_string())?
                .checkpoint_scopes;
            Ok((scopes.into_iter())
                .filter_map(|scope| {
                    Some(ChangedRepository {
                        path: scope.repository_path?,
                        cwd: scope.cwd,
                    })
                })
                .collect())
        }
        .boxed()
    }

    fn projects(&self) -> BoxFuture<'_, Answer<Vec<Value>>> {
        async move {
            let shells = self.threads.projects.list_shells(None).await;
            shells.map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Answer<Option<Value>>> {
        async move {
            let shell = self.threads.projects.get_shell(project_id).await;
            shell.map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn identity<'a>(
        &'a self,
        workspace_root: &'a str,
        refresh: bool,
    ) -> BoxFuture<'a, Option<RepositoryIdentity>> {
        let identities = &self.threads.source_control().repository_identities;
        identities.resolve(workspace_root, refresh).boxed()
    }

    fn has_git<'a>(&'a self, worktree: &'a str) -> BoxFuture<'a, bool> {
        let git = Path::new(worktree).join(".git");
        async move {
            let exists = tokio::task::spawn_blocking(move || git.try_exists().unwrap_or(true));
            exists.await.unwrap_or(true)
        }
        .boxed()
    }

    fn local_status<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Answer<Value>> {
        async move {
            let unread = || format!("The Git status of {cwd} could not be read.");
            let git = self.vcs.status_git().ok_or_else(unread)?;
            let status = read_local_status(self.vcs.status_caches(), &git, cwd, false);
            status.await.ok_or_else(unread)
        }
        .boxed()
    }

    fn branch_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
        options: BranchOptions,
    ) -> BoxFuture<'a, Answer<Option<Value>>> {
        async move {
            let input = json!({
                "cwd": cwd,
                "branch": branch,
                "refresh": options.refresh,
                "freshGitState": options.fresh_git_state,
                "confirmTerminal": options.confirm_terminal,
            });
            // Without a time limit, as in Node: it can wait long for its turn among the branches.
            let asked = self.vcs.node().ask_here(BRANCH_PULL_REQUEST, &input);
            let asked = asked.ok_or("Nothing here looks up the pull request of a branch.")?;
            let mut answer = asked
                .await
                .map_err(|_| "The pull request of the branch could not be looked up.")?;
            match answer.get_mut("value") {
                Some(found) => Ok(Some(found.take()).filter(|found| !found.is_null())),
                None => Err(error_text(&answer["error"])),
            }
        }
        .boxed()
    }

    fn checked_out_pull_request<'a>(
        &'a self,
        cwd: &'a str,
        branch: &'a str,
    ) -> BoxFuture<'a, Option<String>> {
        async move {
            let definitions = Arc::clone(&self.threads.source_control().definitions);
            let git = HostGit::new(self.vcs.git()?, definitions);
            let key = format!("branch.{branch}.t3-pull-request");
            git.read_config_value(cwd, &key).await.ok().flatten()
        }
        .boxed()
    }

    fn summary<'a>(&'a self, reference: &'a Value) -> BoxFuture<'a, Answer<Value>> {
        async move {
            let options = SummaryOptions {
                recover_transient_failure: false,
                bypass_cache: false,
            };
            let summary = self.pull_requests.summary(reference.clone(), options);
            summary.await.map_err(|error| error_text(&error))
        }
        .boxed()
    }

    fn dispatch(&self, command: Value) -> BoxFuture<'_, Answer<()>> {
        async move {
            let dispatched = self.threads.runtime.orchestrator.dispatch(&command).await;
            dispatched.map(drop).map_err(|error| error.to_string())
        }
        .boxed()
    }
}
