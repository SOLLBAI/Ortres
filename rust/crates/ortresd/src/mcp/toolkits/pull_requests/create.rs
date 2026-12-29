//! `GitManager.createPullRequest`: pushes a checkout's branch and opens its pull request with a
//! given title and body, over the parts of the stacked action that do the same.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::git_execute::GitRun;
use crate::git_run_stacked_action::StepError;
use crate::git_stacked_pull_request::{
    HeadContext, HeadOf, OpenedPullRequest, PullRequests, write_body,
};
use crate::git_stacked_push::{Details, Pushed, StackedGit};
use crate::orchestrator_runtime::run::ServerServices;
use crate::pull_request::pull_request_tools::Stop;
use crate::server_source_control_host::SourceControlGitRemoteBranch;
use crate::server_source_control_provider::{
    ChangeRequest, CreateChangeRequestInput, ListChangeRequestsInput,
    PrivateChangeRequestRemoteInput, SourceControlProvider, SourceControlProviderError,
    SourceControlRefSelector,
};
use crate::source_control::server_source_control_host::git::HostGit;
use crate::source_control::source_control_services::SourceControlServices;
use crate::vcs_branch::VcsState;
use crate::vcs_status::owner::INVALIDATE_STATUS;
use crate::vcs_write::{refresh_status_after, share_branch_base};

/// The operation Node's errors of this method name.
pub(super) const OPERATION: &str = "createPullRequest";
const OPEN_STEP: &str = "runPrStep";
const INVALIDATE_TIMEOUT: Duration = Duration::from_secs(10);

/// The input of `createPullRequest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NewPullRequest {
    pub cwd: String,
    pub title: String,
    pub body: String,
    pub base: Option<String>,
    pub draft: bool,
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Opened {
    pub pull_request: OpenedPullRequest,
    /// Whether the host opens a pull request as the draft it was asked for.
    pub creates_drafts: bool,
}

/// `GitManager.createPullRequest` up to its draft step. `Stop::ToNode` only before the first write.
pub(super) trait OpensPullRequests: Send + Sync {
    fn open<'a>(&'a self, input: &'a NewPullRequest) -> BoxFuture<'a, Result<Opened, Stop>>;
}

/// The Git and the hosts of this server.
pub(super) struct ServerPullRequests {
    pub vcs: Arc<VcsState>,
    pub git: String,
    pub source_control: Arc<SourceControlServices>,
}

impl From<ServerServices> for ServerPullRequests {
    fn from(services: ServerServices) -> Self {
        Self {
            vcs: services.vcs,
            git: services.git,
            source_control: services.source_control,
        }
    }
}

impl OpensPullRequests for ServerPullRequests {
    fn open<'a>(&'a self, input: &'a NewPullRequest) -> BoxFuture<'a, Result<Opened, Stop>> {
        async move {
            let (opening, details) = self.prepare(input).await.ok_or(Stop::ToNode)?;
            let opened = if input.private {
                opening.open_private(&details).await
            } else {
                opening.push_and_open(&details).await
            };
            Ok(Opened {
                pull_request: opened.map_err(|error| Stop::Error(error.message))?,
                creates_drafts: opening.provider.creates_draft_change_requests(),
            })
        }
        .boxed()
    }
}

impl ServerPullRequests {
    /// What the steps depend on, read before anything is written; `None` where only Node can
    /// answer.
    async fn prepare<'a>(&self, input: &'a NewPullRequest) -> Option<(Opening<'a>, Details)> {
        let services = &self.source_control;
        crate::node_dispatch::ready(self.vcs.node()).await.ok()?;
        let handle = services.providers.resolve_handle(&input.cwd, None).await;
        let handle = handle.ok()?;
        // A rescan of the hosts may still name it, and Node answers those.
        if (handle.context.as_ref()).is_some_and(|context| context.provider.kind == "unknown") {
            return None;
        }
        let host = HostGit::new(self.git.clone(), Arc::clone(&services.definitions))
            .locked_by(Arc::clone(self.vcs.node()));
        let git = StackedGit {
            vcs: Arc::clone(&self.vcs),
            host,
            cwd: input.cwd.clone(),
        };
        git.refresh_upstream().await;
        let details = git.details().await.filter(|details| details.is_repo)?;
        let opening = Opening {
            input,
            provider: handle.provider,
            pull_requests: PullRequests {
                git,
                providers: Arc::clone(&services.providers),
                definitions: Arc::clone(&services.definitions),
            },
        };
        Some((opening, details))
    }
}

/// One `createPullRequest`.
struct Opening<'a> {
    input: &'a NewPullRequest,
    provider: Arc<dyn SourceControlProvider>,
    pull_requests: PullRequests,
}

fn found(pr: ChangeRequest, created: bool) -> OpenedPullRequest {
    OpenedPullRequest {
        created,
        url: Some(pr.url),
        number: Some(pr.number),
        base_branch: pr.base_ref_name,
        head_branch: pr.head_ref_name,
        title: pr.title,
    }
}

fn detail_of(error: &Value) -> &str {
    error["detail"].as_str().unwrap_or_default()
}

impl Opening<'_> {
    fn git(&self) -> &StackedGit {
        &self.pull_requests.git
    }

    fn fail(&self, detail: &str) -> StepError {
        StepError::manager(OPERATION, &self.input.cwd, detail)
    }

    fn step_fail(&self, detail: &str) -> StepError {
        StepError::manager(OPEN_STEP, &self.input.cwd, detail)
    }

    /// `invalidateStatus`, here and in Node.
    async fn invalidate_status(&self) {
        let vcs = &self.git().vcs;
        let payload = json!({ "cwd": self.input.cwd });
        let asked = vcs
            .node()
            .call(INVALIDATE_STATUS, payload, INVALIDATE_TIMEOUT);
        let _ = asked.await;
        refresh_status_after(vcs, &self.input.cwd);
    }

    /// `createPrNeedsPush`.
    async fn needs_push(&self, details: &Details) -> bool {
        let Some(branch) = details.branch.as_deref() else {
            return false;
        };
        let Some(upstream_ref) = details.upstream_ref.as_deref() else {
            return true;
        };
        if details.ahead_count > 0 {
            return true;
        }
        // A current upstream says nothing about a separate push remote, which may lack HEAD.
        let destination = self.git().destination(branch, Some(upstream_ref)).await;
        matches!(destination, Ok(Some(to)) if to.via_push_remote)
    }

    async fn push(&self, details: &Details) -> Result<Pushed, StepError> {
        let branch = details.branch.as_deref();
        let pushed = self.git().push(branch).await.map_err(|cause| {
            let reason = cause["reason"].as_str();
            let reason = reason.map_or_else(String::new, |reason| format!(" ({reason})"));
            let detail = detail_of(&cause);
            let branch = branch.unwrap_or_default();
            self.fail(&format!("Could not push {branch}: {detail}{reason}"))
        })?;
        if pushed.is_pushed() {
            share_branch_base(self.git().vcs.node(), &self.input.cwd, &pushed.branch).await;
        }
        Ok(pushed)
    }

    /// `pushAndOpenPullRequest`.
    async fn push_and_open(&self, details: &Details) -> Result<OpenedPullRequest, StepError> {
        let pushed = if self.needs_push(details).await {
            self.pull_requests.ensure_head_is_not_base(details).await?;
            Some(self.push(details).await?)
        } else {
            None
        };
        let opened = self.open_pushed(details, pushed.as_ref()).await;
        // A push changes the ahead count, and a new pull request what the branch's lookup finds.
        if pushed.as_ref().is_some_and(Pushed::is_pushed)
            || opened.as_ref().is_ok_and(|opened| opened.created)
        {
            self.invalidate_status().await;
        }
        opened
    }

    async fn open_pushed(
        &self,
        before: &Details,
        pushed: Option<&Pushed>,
    ) -> Result<OpenedPullRequest, StepError> {
        if let Some(pushed) = pushed
            && before.upstream_ref.is_none()
            && pushed.set_upstream == Some(false)
        {
            let branch = before.branch.as_deref().unwrap_or_default();
            let upstream = pushed.upstream_branch.as_deref().unwrap_or("undefined");
            return Err(self.fail(&format!(
                "Pushed {branch} to {upstream}, but could not record it as the branch's upstream. Set the upstream, then try again."
            )));
        }
        let pushed_to = pushed.and_then(|pushed| {
            (pushed.push_remote.as_deref()).zip(pushed.upstream_branch.as_deref())
        });
        self.open_from_branch(pushed_to).await
    }

    /// `openPrFromBranch`. `pushed_to`: the push remote and the ref there the commits went to.
    async fn open_from_branch(
        &self,
        pushed_to: Option<(&str, &str)>,
    ) -> Result<OpenedPullRequest, StepError> {
        self.git().refresh_upstream().await;
        let details = self.git().details().await;
        let details = details.ok_or_else(|| self.step_fail("Could not read the pushed branch."))?;
        let Some(branch) = details.branch.as_deref() else {
            return Err(self.step_fail("Cannot create a pull request from detached HEAD."));
        };
        let Some(upstream_ref) = details.upstream_ref.as_deref() else {
            return Err(
                self.step_fail("Current branch has not been pushed. Push before creating a PR.")
            );
        };
        let head = self
            .pull_requests
            .head_context(&HeadOf {
                branch,
                upstream_ref: Some(pushed_to.map_or(upstream_ref, |(_, reference)| reference)),
                remote_name: pushed_to.map(|(remote, _)| remote),
            })
            .await?;
        if let Some(existing) = self.pull_requests.find_open(&head).await? {
            return Ok(found(existing, false));
        }
        // A pull request opened now would leave these commits out. The count is against the
        // upstream, which a push to a separate remote leaves behind.
        if pushed_to.is_none() && details.ahead_count > 0 {
            let count = details.ahead_count;
            let plural = if count == 1 { "" } else { "s" };
            return Err(self.step_fail(&format!(
                "The branch has {count} unpushed commit{plural}. Push before opening the PR."
            )));
        }
        let resolved = self
            .pull_requests
            .base(branch, Some(upstream_ref), &head)
            .await?;
        let base = self.input.base.clone().unwrap_or(resolved.branch);
        let source = (self.provider.kind() == "gitlab" && head.is_cross_repository)
            .then(|| head.repository.clone())
            .flatten()
            .map(|repository| SourceControlRefSelector {
                ref_name: head.head_branch.clone(),
                owner: None,
                repository: Some(repository),
            });
        let request = CreateChangeRequestInput {
            source,
            base_ref_name: base.clone(),
            head_selector: head.preferred_head_selector.clone(),
            ..CreateChangeRequestInput::default()
        };
        let unwritten = self.step_fail("Failed to write pull request body temp file.");
        self.create(request, unwritten).await?;
        // It exists by now, so a failed lookup only loses its number and address.
        let created = self.pull_requests.find_open(&head).await.unwrap_or(None);
        Ok(self.created(created, base, head.head_branch))
    }

    /// Opens the pull request `request` names the branches of.
    async fn create(
        &self,
        request: CreateChangeRequestInput,
        unwritten: StepError,
    ) -> Result<(), StepError> {
        let body_file = write_body(&self.input.body).map_err(|_| unwritten)?;
        let created = self
            .provider
            .create_change_request(CreateChangeRequestInput {
                cwd: self.input.cwd.clone(),
                title: self.input.title.clone(),
                body_file: body_file.to_string_lossy().into_owned(),
                draft: self.input.draft.then_some(true),
                ..request
            });
        created.await?;
        Ok(())
    }

    fn created(
        &self,
        listed: Option<ChangeRequest>,
        base_branch: String,
        head_branch: String,
    ) -> OpenedPullRequest {
        match listed {
            Some(pr) => found(pr, true),
            None => OpenedPullRequest {
                created: true,
                url: None,
                number: None,
                base_branch,
                head_branch,
                title: self.input.title.clone(),
            },
        }
    }

    /// `openPrivatePullRequest`.
    async fn open_private(&self, details: &Details) -> Result<OpenedPullRequest, StepError> {
        let cwd = self.input.cwd.as_str();
        let host = (self.pull_requests.definitions).get(Some(self.provider.kind()));
        let terms = &host.definition().change_request;
        let companion =
            self.provider
                .private_change_request_remote(PrivateChangeRequestRemoteInput {
                    cwd: cwd.to_owned(),
                    context: None,
                });
        let Some(companion) = companion else {
            return Err(self.fail(&format!(
                "{} has no private {}. Nothing was pushed. Leave out private to open a public one.",
                host.definition().label,
                terms.plural
            )));
        };
        let Some(branch) = details.branch.as_deref() else {
            return Err(self.fail("Cannot create a pull request from detached HEAD."));
        };
        let git = self.git();
        let remote = git.config(&format!("branch.{branch}.remote")).await;
        let head = HeadContext {
            remote_name: remote.unwrap_or(None).filter(|remote| remote != "."),
            ..HeadContext::default()
        };
        let upstream_ref = details.upstream_ref.as_deref();
        let resolved = self.pull_requests.base(branch, upstream_ref, &head).await?;
        let base = self.input.base.clone().unwrap_or(resolved.branch);
        if base == branch {
            return Err(self.fail(&format!(
                "{branch} is the base branch. Check out a feature branch to create {}.",
                terms.short_label_with_article
            )));
        }
        let companion = companion.await?;
        let owner = companion.repository.split('/').next();
        let owner = owner.filter(|owner| !owner.is_empty()).unwrap_or("private");
        let remote_name = git.host.ensure_remote(cwd, owner, &companion.url).await?;
        // Recorded before the push, so that a later push of this branch, also a plain `git push`,
        // never publishes it.
        let push_remote = format!("branch.{branch}.pushRemote");
        git.host
            .write_config_value(cwd, &push_remote, &remote_name)
            .await?;
        let pushed = self
            .push_private(&remote_name, branch, &companion.repository)
            .await;
        if let Err(error) = pushed {
            self.invalidate_status().await;
            return Err(error);
        }
        let opened = self
            .open_on_companion(&remote_name, branch, &companion.repository, base)
            .await;
        self.invalidate_status().await;
        opened
    }

    async fn push_private(
        &self,
        remote_name: &str,
        branch: &str,
        repository: &str,
    ) -> Result<(), StepError> {
        let args = vec![
            "push".to_owned(),
            "--".to_owned(),
            remote_name.to_owned(),
            format!("refs/heads/{branch}:refs/heads/{branch}"),
        ];
        let operation = "GitManager.openPrivatePullRequest.push";
        let mut run = GitRun::new(operation, &self.input.cwd, args);
        run.timeout = None;
        let pushed = self.git().host.run(run).await;
        pushed.map(|_| ()).map_err(|cause| {
            let detail = detail_of(&cause);
            self.fail(&format!(
                "Could not push {branch} to {repository}: {detail}"
            ))
        })
    }

    async fn open_on_companion(
        &self,
        remote_name: &str,
        branch: &str,
        repository: &str,
        base: String,
    ) -> Result<OpenedPullRequest, StepError> {
        // The companion's branch is the pull request's head, so status finds it by the upstream.
        let upstream = SourceControlGitRemoteBranch {
            cwd: self.input.cwd.clone(),
            remote_name: remote_name.to_owned(),
            remote_branch: branch.to_owned(),
        };
        let host = &self.git().host;
        host.set_branch_upstream(&upstream, branch).await?;
        if let Some(existing) = self.find_private(branch, repository).await? {
            return Ok(found(existing, false));
        }
        let request = CreateChangeRequestInput {
            base_ref_name: base.clone(),
            head_selector: branch.to_owned(),
            private: Some(true),
            ..CreateChangeRequestInput::default()
        };
        let unwritten = self.fail("Failed to write pull request body temp file.");
        self.create(request, unwritten).await?;
        // It exists by now, so a failed lookup only loses its number and address.
        let created = self.find_private(branch, repository).await.unwrap_or(None);
        Ok(self.created(created, base, branch.to_owned()))
    }

    async fn find_private(
        &self,
        branch: &str,
        repository: &str,
    ) -> Result<Option<ChangeRequest>, SourceControlProviderError> {
        let listed = self.provider.list_change_requests(ListChangeRequestsInput {
            cwd: self.input.cwd.clone(),
            head_selector: branch.to_owned(),
            state: "open".to_owned(),
            ..ListChangeRequestsInput::default()
        });
        let repository = repository.to_lowercase();
        Ok(listed.await?.into_iter().find(|pr| {
            let head = pr.head_repository_name_with_owner.as_ref();
            let head = head.and_then(|head| head.as_deref()).map(str::to_lowercase);
            pr.head_ref_name == branch && head.as_ref() == Some(&repository)
        }))
    }
}

// The hosts and remotes of the test are shell scripts.
#[cfg(all(test, unix))]
#[path = "create_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
