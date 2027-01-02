//! The Git part of what ortresd asks of Node (`apps/server/src/ortresd`), answered by ortresd
//! itself on a server that runs without Node. Each caller asks as it always does; only where a
//! server gives [`answer_here`] to its `NodeCalls` does the question end here.

mod branch_pull_request;
mod checkout;
mod cleanup;
mod isolated_fetch;
mod leases;
mod pull_request_lookup;
mod pull_request_status;
pub mod refusals;
mod status;
mod status_fetch;
mod worktree_plans;

use std::sync::Arc;

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_protocol::CauseReason;
use serde_json::{Value, json};

use self::leases::{Lock, WriteLeases};
use self::pull_request_status::PullRequestStatuses;
use self::status_fetch::StatusFetches;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::git_execute::{GitFailure, GitResult, GitRun, execute_git};
use crate::list_refs::{common_dir, trim_ascii};
use crate::node_calls::AnswerHere;
use crate::node_dispatch;
use crate::orchestrator_host_ports::background::BRANCH_PULL_REQUEST;
use crate::orchestrator_runtime::run::made_services;
use crate::owned_tables::OwnedTables;
use crate::source_control::source_control_provider_registry::SourceControlProviderRegistry;
use crate::usage::usage_limit_sources::ShouldRunScopeWork;
use crate::vcs_branch::{VcsState, stream_branch_changes};
use crate::vcs_driver_registry::{self, VcsDriverHandle, VcsDriverRegistry, VcsDriverResolveInput};
use crate::vcs_status::PULL_REQUEST_STATUS;
use crate::vcs_status::owner::{AUTO_PULL, FETCH_FOR_STATUS, INVALIDATE_STATUS, STATUS_POLICY};
use crate::vcs_write::{
    CHECKOUT_IDLE, CLEAR_CACHES, CREATE_WORKTREE_PLAN, REMOVE_WORKTREE_PLAN, SHARE_BRANCH_BASE,
    WRITE_LEASE, WRITE_LEASE_RENEW, WRITE_RELEASE,
};
use crate::without_node::feeds::{self, Events, heard};

/// The settings in force, or `None` when they cannot be read.
pub type ReadSettings = Arc<dyn Fn() -> BoxFuture<'static, Option<Arc<Value>>> + Send + Sync>;

/// The hosts with their pull requests.
#[derive(Clone)]
pub struct Hosts {
    pub providers: Arc<SourceControlProviderRegistry>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
}

/// `None` until they are made, which is after this server starts to answer.
pub type ReadHosts = Arc<dyn Fn() -> Option<Hosts> + Send + Sync>;

pub fn made_hosts() -> Option<Hosts> {
    let services = made_services()?;
    Some(Hosts {
        providers: Arc::clone(&services.source_control.providers),
        definitions: Arc::clone(&services.source_control.definitions),
    })
}

pub struct Inputs {
    pub vcs: Arc<VcsState>,
    pub tables: Arc<OwnedTables>,
    pub settings: ReadSettings,
    pub should_run_scope_work: ShouldRunScopeWork,
    pub hosts: ReadHosts,
    pub base_dir: String,
    pub home: String,
}

/// `BRANCH_PR_LOOKUP_CONCURRENCY`.
const BRANCH_LOOKUPS: usize = 4;

/// A failure is a defect to whoever asks, as every failure of these requests in Node is.
type Answer = Result<Value, String>;

/// Which repository a folder is in.
#[derive(Clone)]
struct Repositories {
    vcs: Arc<VcsState>,
    drivers: Arc<VcsDriverRegistry>,
}

impl Repositories {
    fn new(vcs: Arc<VcsState>) -> Self {
        Self {
            vcs,
            drivers: Arc::new(vcs_driver_registry::layer()),
        }
    }

    fn git(&self) -> Result<String, String> {
        let git = self.vcs.git();
        git.ok_or_else(|| "Git is not available".to_owned())
    }

    async fn run(&self, run: GitRun<'_>) -> Result<GitResult, String> {
        (execute_git(&self.git()?, &run).await).map_err(|failure| match failure {
            GitFailure::Error(error) => crate::git_command_error::message_of(&error),
            GitFailure::Deferred => format!("Git could not be started for {}", run.operation),
        })
    }

    async fn detect(&self, cwd: &str) -> Result<Option<VcsDriverHandle>, String> {
        let input = VcsDriverResolveInput {
            cwd: cwd.to_owned(),
            requested_kind: None,
        };
        let detected = self.drivers.detect(&input).await;
        detected.map_err(|error| error.message())
    }

    /// `VcsDriverRegistry.resolve(…).repository.rootPath`.
    async fn root(&self, cwd: &str) -> Result<String, String> {
        let input = VcsDriverResolveInput {
            cwd: cwd.to_owned(),
            requested_kind: None,
        };
        let resolved = self.drivers.resolve(&input).await;
        Ok(resolved
            .map_err(|error| error.message())?
            .repository
            .root_path)
    }

    /// `resolveGitCommonDir`: one path for all worktrees of a repository.
    async fn common_dir(&self, cwd: &str) -> Option<String> {
        let args = vec!["rev-parse".to_owned(), "--git-common-dir".to_owned()];
        let run = GitRun::new("GitVcsDriver.resolveRepositoryPaths.commonDir", cwd, args);
        let output = self.run(run).await.ok()?;
        let output = output.stdout.strip_suffix('\n').unwrap_or(&output.stdout);
        (!trim_ascii(output).is_empty()).then(|| common_dir(cwd, output))
    }
}

struct Server {
    inputs: Inputs,
    repositories: Repositories,
    leases: Arc<WriteLeases>,
    fetches: Arc<StatusFetches>,
    pull_requests: PullRequestStatuses,
    /// `branchPrLookups`, shared by all that asks in the background, so that it cannot take every
    /// place that somebody who waits needs too.
    branch_lookups: tokio::sync::Semaphore,
}

impl Server {
    fn new(inputs: Inputs) -> Arc<Self> {
        let repositories = Repositories::new(Arc::clone(&inputs.vcs));
        let fetches = StatusFetches::new(repositories.clone());
        let leases = WriteLeases::new(
            Arc::clone(&inputs.vcs),
            repositories.clone(),
            Arc::clone(&fetches),
        );
        Arc::new(Self {
            inputs,
            repositories,
            leases,
            fetches,
            pull_requests: PullRequestStatuses::default(),
            branch_lookups: tokio::sync::Semaphore::new(BRANCH_LOOKUPS),
        })
    }

    async fn settings(&self) -> Result<Arc<Value>, String> {
        let settings = (self.inputs.settings)().await;
        settings.ok_or_else(|| "The server settings could not be read".to_owned())
    }

    fn hosts(&self) -> Result<Hosts, String> {
        (self.inputs.hosts)().ok_or_else(|| "The Git hosts are not ready yet".to_owned())
    }

    /// `None` for what is not about Git.
    fn answer(self: &Arc<Self>, tag: &str, payload: &Value) -> Option<BoxFuture<'static, Answer>> {
        let server = Arc::clone(self);
        let input = payload.clone();
        Some(match tag {
            WRITE_LEASE => async move { server.lease(&input).await }.boxed(),
            WRITE_LEASE_RENEW => {
                async move { Ok(json!(server.leases.renew(text(&input, "leaseId")?))) }.boxed()
            }
            WRITE_RELEASE => async move {
                let fetched_all = input["ok"] == true && input["fetchedUpstreamOnly"] == false;
                let id = text(&input, "leaseId")?;
                server.leases.release(id, fetched_all).await;
                Ok(Value::Null)
            }
            .boxed(),
            STATUS_POLICY => async move { server.status_policy(&input).await }.boxed(),
            FETCH_FOR_STATUS => {
                async move { server.fetch_for_status(text(&input, "cwd")?).await }.boxed()
            }
            AUTO_PULL => async move { server.auto_pull(&input).await }.boxed(),
            // A published repository has a remote, which its pull requests are looked up at.
            INVALIDATE_STATUS | "sourceControlPublished" => async move {
                server.pull_requests.forget(text(&input, "cwd")?).await;
                Ok(Value::Null)
            }
            .boxed(),
            PULL_REQUEST_STATUS => async move { server.pull_request_status(&input).await }.boxed(),
            CHECKOUT_IDLE => async move { server.checkout_idle(&input).await }.boxed(),
            CLEAR_CACHES => async move { server.clear_caches(text(&input, "cwd")?).await }.boxed(),
            "taskFolderContext" => async move { server.task_folder_context().await }.boxed(),
            CREATE_WORKTREE_PLAN => {
                async move { server.create_worktree_plan(&input).await }.boxed()
            }
            REMOVE_WORKTREE_PLAN => {
                async move { server.remove_worktree_plan(text(&input, "path")?).await }.boxed()
            }
            SHARE_BRANCH_BASE => async move {
                let (cwd, branch) = (text(&input, "cwd")?, text(&input, "branch")?);
                server.share_branch_base(cwd, branch).await;
                Ok(Value::Null)
            }
            .boxed(),
            "storageCleanupPaths" => async move { Ok(server.cleanup_paths()) }.boxed(),
            "storageCleanupIsLive" => {
                async move { cleanup::is_live(text(&input, "providerSessionId")?) }.boxed()
            }
            "storageCleanupPullRequest" => async move {
                let (cwd, branch) = (text(&input, "cwd")?, text(&input, "branch")?);
                server.branch_to_clean_up(cwd, branch).await
            }
            .boxed(),
            BRANCH_PULL_REQUEST => async move { server.branch_pull_request(&input).await }.boxed(),
            "storageCleanupReconcileBranch" => async move {
                let cwd = text(&input, "cwd")?;
                server
                    .reconcile_branch(cwd, input["refName"].as_str())
                    .await
            }
            .boxed(),
            node_dispatch::TAG if node_dispatch::is_ready_for_git(payload) => {
                async { Ok(json!({ "ok": null })) }.boxed()
            }
            _ => return None,
        })
    }

    /// The feeds of `OrtresdHostFeeds` that are about Git.
    fn feed(&self, topic: &str) -> Option<Events> {
        Some(match topic {
            "gitPullRequestStates" => heard(self.pull_requests.state_changes()),
            "branches" => stream_branch_changes(Arc::clone(&self.inputs.vcs))
                .filter_map(|moves| std::future::ready(moves.ok()))
                .flat_map(stream::iter)
                .boxed(),
            _ => return None,
        })
    }

    async fn lease(&self, input: &Value) -> Answer {
        let (id, cwd) = (text(input, "leaseId")?, text(input, "cwd")?);
        let lock = Lock::read(input)?;
        self.leases.acquire(id, cwd, lock).await?;
        Ok(Value::Null)
    }
}

fn text<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    let text = input[key].as_str();
    text.ok_or_else(|| format!("Expected {key}"))
}

/// For [`crate::node_calls::NodeCalls::answer_here`] of the same `vcs`.
pub fn answer_here(inputs: Inputs) -> AnswerHere {
    answers_of(Server::new(inputs))
}

fn answers_of(server: Arc<Server>) -> AnswerHere {
    let told = Arc::clone(&server);
    let feeds = feeds::answer_here(Box::new(move |feed| told.feed(feed["topic"].as_str()?)));
    Box::new(move |tag, payload| {
        let Some(answer) = server.answer(tag, payload) else {
            return feeds(tag, payload);
        };
        let answer =
            answer.map(|answer| answer.map_err(|message| vec![CauseReason::Die(json!(message))]));
        Some(answer.boxed())
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
