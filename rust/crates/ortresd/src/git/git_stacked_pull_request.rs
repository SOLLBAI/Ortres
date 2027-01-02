//! The pull request step of `GitManager.runStackedAction`: `resolveBranchHeadContext`,
//! `findOpenPr`, `resolvePrBase`, `ensurePrHeadIsNotBase` and `runPrStep`. Node writes the title
//! and the body, with its providers and the thread's history.

use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use crate::forge::source_control_core::shared_definition::ChangeRequestTerminology;
use crate::forge::source_control_core::shared_definition::http_url::SourceControlDefinitionRegistry;
use crate::git_execute::GitRun;
use crate::git_run_stacked_action::{Progress, StepError};
use crate::git_stacked_push::{Details, StackedGit};
use crate::git_switch_ref::{parse_remote_names, parse_remote_ref_with_remote_names};
use crate::git_worktree_run::resolve_branch_base;
use crate::list_refs::{default_branch_from_head_ref, trim_ascii};
use crate::node_calls::NodeCalls;
use crate::server_source_control_provider::{
    ChangeRequest, CreateChangeRequestInput, GetDefaultBranchInput, HeadBranchProbeInput,
    HeadBranchProbeResult, ListChangeRequestsInput, SourceControlProvider,
    SourceControlProviderContext, SourceControlRefSelector, repository_path_from_remote_url,
};
use crate::source_control::source_control_provider_registry::SourceControlProviderRegistry;

/// `OrtresdStackedActions.ts`.
pub const PULL_REQUEST_TEXT: &str = "stackedActionPullRequestText";
/// The model has its own, shorter limit.
const TEXT_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const REMOTES_TIMEOUT: Duration = Duration::from_secs(5);
const OPERATION: &str = "runPrStep";

/// `BranchHeadContext`, without what only status reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeadContext {
    pub head_branch: String,
    pub head_selectors: Vec<String>,
    pub preferred_head_selector: String,
    pub remote_name: Option<String>,
    pub repository: Option<String>,
    pub owner: Option<String>,
    pub is_cross_repository: bool,
}

/// The branch a head context is asked for. `remote_name`: a push went there, not to the upstream.
pub struct HeadOf<'a> {
    pub branch: &'a str,
    pub upstream_ref: Option<&'a str>,
    pub remote_name: Option<&'a str>,
}

/// `resolveRemoteRepositoryContext`.
#[derive(Default)]
struct RemoteRepository {
    url: Option<String>,
    name_with_owner: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    pub branch: String,
    reference: String,
}

impl Base {
    fn same(branch: String) -> Self {
        Self {
            reference: format!("refs/heads/{branch}"),
            branch,
        }
    }
}

fn normalized(value: Option<&str>) -> Option<String> {
    value
        .map(js_trim)
        .filter(|value| !value.is_empty())
        .map(str::to_lowercase)
}

/// `parseRepositoryOwnerLogin`.
fn owner_of(name_with_owner: Option<&str>) -> Option<String> {
    let owner = js_trim(js_trim(name_with_owner?).split('/').next()?);
    (!owner.is_empty()).then(|| owner.to_owned())
}

fn is_nested_http(url: &str, name_with_owner: Option<&str>) -> bool {
    let scheme = url.split_once("://").map(|(scheme, _)| scheme);
    scheme.is_some_and(|scheme| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    }) && name_with_owner.is_some_and(|name| name.split('/').count() > 2)
}

fn append_unique(values: &mut Vec<String>, next: Option<&str>) {
    let next = js_trim(next.unwrap_or_default());
    if !next.is_empty() && !values.iter().any(|value| value == next) {
        values.push(next.to_owned());
    }
}

/// `extractBranchNameFromRemoteRef`.
fn branch_of_remote_ref(reference: &str, remote: Option<&str>) -> String {
    let reference = trim_ascii(reference);
    let reference = reference.strip_prefix("refs/remotes/").unwrap_or(reference);
    let remotes: Vec<String> = remote.map(str::to_owned).into_iter().collect();
    parse_remote_ref_with_remote_names(reference, &remotes).unwrap_or_else(|| {
        let rest = reference.split_once('/').map(|(_, rest)| rest);
        rest.unwrap_or(reference).to_owned()
    })
}

/// `matchesBranchHeadContext`.
pub(crate) fn is_from(pr: &ChangeRequest, head: &HeadContext) -> bool {
    if pr.head_ref_name != head.head_branch {
        return false;
    }
    let repository = normalized(head.repository.as_deref());
    let owner = normalized(head.owner.as_deref()).or_else(|| owner_of(repository.as_deref()));
    let nested = |value: &Option<Option<String>>| normalized(value.as_ref()?.as_deref());
    let pr_repository = nested(&pr.head_repository_name_with_owner);
    let pr_owner =
        nested(&pr.head_repository_owner_login).or_else(|| owner_of(pr_repository.as_deref()));
    let differs = |left: &Option<String>, right: &Option<String>| {
        left.is_some() && right.is_some() && left != right
    };
    if differs(&repository, &pr_repository) || differs(&owner, &pr_owner) {
        return false;
    }
    let is_expected_known = repository.is_some() || owner.is_some();
    let is_pr_known = pr_repository.is_some() || pr_owner.is_some();
    if head.is_cross_repository {
        return pr.is_cross_repository != Some(false) && (!is_expected_known || is_pr_known);
    }
    pr.is_cross_repository != Some(true) || (is_expected_known && is_pr_known)
}

/// `GitRunStackedActionResult.pr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedPullRequest {
    pub created: bool,
    pub url: Option<String>,
    pub number: Option<u64>,
    pub base_branch: String,
    pub head_branch: String,
    pub title: String,
}

impl OpenedPullRequest {
    fn of(pr: ChangeRequest, created: bool) -> Self {
        Self {
            created,
            url: Some(pr.url),
            number: Some(pr.number),
            base_branch: pr.base_ref_name,
            head_branch: pr.head_ref_name,
            title: pr.title,
        }
    }

    pub fn encode(&self) -> Value {
        let mut value = json!({
            "status": if self.created { "created" } else { "opened_existing" },
            "baseBranch": self.base_branch,
            "headBranch": self.head_branch,
            "title": self.title,
        });
        if let Some(url) = &self.url {
            value["url"] = json!(url);
        }
        if let Some(number) = self.number {
            value["number"] = json!(number);
        }
        value
    }
}

/// Whose thread and project decide how the text is written.
pub struct Asker<'a> {
    pub thread_id: Option<&'a str>,
    pub project_id: Option<&'a str>,
}

impl Asker<'_> {
    /// Has Node's model write a text (`OrtresdStackedActions.ts`). `None`: Node did not answer.
    pub async fn ask(
        &self,
        node: &NodeCalls,
        tag: &str,
        mut request: Value,
    ) -> Result<Option<Value>, StepError> {
        if let Some(thread_id) = self.thread_id {
            request["threadId"] = json!(thread_id);
        }
        if let Some(project_id) = self.project_id {
            request["projectId"] = json!(project_id);
        }
        let answer = node.call(tag, request, TEXT_TIMEOUT).await;
        let mut answer = answer.unwrap_or_default();
        if let Some(message) = answer["message"].as_str() {
            let message = message.to_owned();
            return Err(StepError {
                error: answer["error"].take(),
                message,
            });
        }
        Ok(answer.get_mut("value").map(Value::take))
    }
}

pub struct PullRequests {
    pub git: StackedGit,
    pub providers: Arc<SourceControlProviderRegistry>,
    pub definitions: Arc<SourceControlDefinitionRegistry>,
}

type Provider = Arc<dyn SourceControlProvider>;

impl PullRequests {
    fn cwd(&self) -> &str {
        &self.git.cwd
    }

    async fn provider(&self) -> Result<Provider, StepError> {
        Ok(self.providers.resolve(self.cwd()).await?)
    }

    /// `changeRequestTermsFor`.
    pub async fn terms(&self) -> ChangeRequestTerminology {
        let provider = self.providers.resolve(self.cwd()).await;
        let kind = provider
            .as_ref()
            .map_or("unknown", |provider| provider.kind());
        self.terms_of(kind)
    }

    fn terms_of(&self, kind: &str) -> ChangeRequestTerminology {
        let host = self.definitions.get(Some(kind));
        host.definition().change_request.clone()
    }

    /// `readRemoteUrl`: Git fetches from a remote's first URL.
    pub(crate) async fn remote_url(&self, remote: &str) -> Option<String> {
        let key = format!("remote.{remote}.url");
        let args = ["config", "--get-all", &key];
        let urls = self.git.read("GitManager.readRemoteUrl", &args, true).await;
        let urls = urls.ok()?;
        let url = js_trim(urls.split('\n').next()?);
        (!url.is_empty()).then(|| url.to_owned())
    }

    async fn remote_repository(&self, remote: Option<&str>) -> RemoteRepository {
        let url = match remote {
            Some(remote) => self.remote_url(remote).await,
            None => None,
        };
        let Some(url) = url else {
            return RemoteRepository::default();
        };
        let mut name_with_owner = repository_path_from_remote_url(Some(&url));
        if is_nested_http(&url, name_with_owner.as_deref())
            && let Some(info) = self.definitions.recognize_remote(&url)
        {
            let provider = if info.kind == "unknown" {
                self.providers.resolve(self.cwd()).await.ok()
            } else {
                Some(self.providers.get(&info.kind))
            };
            let named =
                provider.and_then(|provider| provider.repository_name_from_remote_url(&url));
            if let Some(Some(named)) = named {
                name_with_owner = Some(named);
            }
        }
        RemoteRepository {
            url: Some(url),
            name_with_owner,
        }
    }

    /// `targetsRemote`: whether the remote's host opens pull requests in the remote's repository.
    async fn targets_remote(
        &self,
        remote_name: &str,
        remote: &RemoteRepository,
    ) -> Result<bool, StepError> {
        let Some(remote_url) = remote.url.clone() else {
            return Ok(true);
        };
        let Some(provider) = self.definitions.recognize_remote(&remote_url) else {
            return Ok(true);
        };
        let context = SourceControlProviderContext {
            provider,
            remote_name: remote_name.to_owned(),
            remote_url,
            requested_host: None,
        };
        let handle = self
            .providers
            .resolve_handle(self.cwd(), Some(context.clone()));
        let Ok(handle) = handle.await else {
            return Ok(true);
        };
        let context = handle.context.unwrap_or(context);
        let repository = remote.name_with_owner.clone();
        let asked =
            handle
                .provider
                .creates_change_requests_in(self.cwd().to_owned(), context, repository);
        Ok(asked.await?)
    }

    async fn remote_count(&self) -> usize {
        let args = vec!["remote".to_owned()];
        let mut run = GitRun::new(
            "GitManager.resolveBranchHeadContext.remotes",
            self.cwd(),
            args,
        );
        run.timeout = Some(REMOTES_TIMEOUT);
        let listed = self.git.host.run(run).await;
        listed.map_or(0, |listed| parse_remote_names(&listed.stdout).len())
    }

    /// `resolveBranchHeadContext`.
    pub async fn head_context(&self, of: &HeadOf<'_>) -> Result<HeadContext, StepError> {
        let branch = of.branch;
        let branch_remote = match of.remote_name {
            Some(remote) => Some(remote.to_owned()),
            None => {
                let key = format!("branch.{branch}.remote");
                self.git.config(&key).await.unwrap_or(None)
            }
        };
        let is_local = branch_remote.as_deref() == Some(".");
        let remote_name = branch_remote.filter(|_| !is_local);
        let remote = remote_name.as_deref();
        let upstream_branch = (of.upstream_ref.filter(|_| !is_local))
            .map(|upstream| branch_of_remote_ref(upstream, remote))
            .filter(|branch| !branch.is_empty());
        let head_branch = upstream_branch.as_deref().unwrap_or(branch);
        let probes_local_branch = upstream_branch.is_none() || head_branch == branch;

        let origin = self.remote_repository(Some("origin")).await;
        let other = match remote {
            Some("origin") => None,
            remote => Some(self.remote_repository(remote).await),
        };
        let repository = other.as_ref().unwrap_or(&origin);
        let foreign = remote.filter(|remote| *remote != "origin");
        // The only remote is where pull requests are opened, unless the host's own configuration
        // names another repository.
        let mut is_only_remote = false;
        if let Some(remote) = foreign
            && origin.url.is_none()
            && self.remote_count().await == 1
        {
            is_only_remote = self.targets_remote(remote, repository).await?;
        }
        let is_foreign = foreign.is_some() && !is_only_remote;
        let named = repository.name_with_owner.as_deref();
        let mut is_cross_repository = match (named, origin.name_with_owner.as_deref()) {
            (Some(named), Some(origin)) => named.to_lowercase() != origin.to_lowercase(),
            (named, _) => is_foreign && named.is_some(),
        };
        if !is_cross_repository
            && !is_only_remote
            && named.is_some()
            && let Some(remote) = remote
        {
            // A fork as origin, with the host opening pull requests in another remote.
            is_cross_repository = !self.targets_remote(remote, repository).await?;
        }

        let owner = owner_of(named);
        let owner_selector = owner.as_ref().map(|owner| format!("{owner}:{head_branch}"));
        let alias_selector = remote.map(|remote| format!("{remote}:{head_branch}"));
        let mut head_selectors = Vec::new();
        if is_cross_repository {
            append_unique(&mut head_selectors, owner_selector.as_deref());
            append_unique(&mut head_selectors, alias_selector.as_deref());
        }
        if probes_local_branch {
            append_unique(&mut head_selectors, Some(branch));
        }
        append_unique(&mut head_selectors, Some(head_branch));
        if !is_cross_repository && is_foreign {
            append_unique(&mut head_selectors, owner_selector.as_deref());
            append_unique(&mut head_selectors, alias_selector.as_deref());
        }
        Ok(HeadContext {
            preferred_head_selector: owner_selector
                .filter(|_| is_cross_repository)
                .unwrap_or_else(|| head_branch.to_owned()),
            head_branch: head_branch.to_owned(),
            head_selectors,
            repository: repository.name_with_owner.clone(),
            owner,
            is_cross_repository,
            remote_name,
        })
    }

    /// `findOpenPr`.
    pub async fn find_open(&self, head: &HeadContext) -> Result<Option<ChangeRequest>, StepError> {
        let provider = self.provider().await?;
        let probe = provider.head_branch_probe(HeadBranchProbeInput {
            head_selectors: head.head_selectors.clone(),
            state: "open".to_owned(),
            owner_head_selector: None,
        });
        let probe = probe.unwrap_or_else(|| HeadBranchProbeResult {
            head_selectors: head.head_selectors.clone(),
            limit: 1,
        });
        for head_selector in probe.head_selectors {
            let listed = provider.list_change_requests(ListChangeRequestsInput {
                cwd: self.cwd().to_owned(),
                head_selector,
                state: "open".to_owned(),
                limit: Some(probe.limit),
                ..ListChangeRequestsInput::default()
            });
            if let Some(found) = listed.await?.into_iter().find(|pr| is_from(pr, head)) {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    /// `resolveBranchName`.
    async fn branch_name(&self, reference: &str) -> Result<Option<String>, StepError> {
        let git = self.git.host.executable();
        let found = resolve_branch_base(git, self.cwd(), reference).await;
        let found = found.map_err(|failure| {
            StepError::of_git(failure, "GitVcsDriver.resolveBranchName", self.cwd())
        })?;
        Ok(found.map(|found| found.branch_name))
    }

    async fn configured_base(&self, branch: &str) -> Result<Option<Base>, StepError> {
        let key = format!("branch.{branch}.t3-merge-base-ref");
        let reference = self.git.config(&key).await?;
        if let Some(reference) = reference.filter(|reference| {
            reference.starts_with("refs/heads/") || reference.starts_with("refs/remotes/")
        }) && let Some(branch) = self.branch_name(&reference).await?
        {
            return Ok(Some(Base { branch, reference }));
        }
        let Some(configured) = self.git.branch_base(branch).await? else {
            return Ok(None);
        };
        let is_full = configured.starts_with("refs/");
        let remote_ref =
            (configured.contains('/') && !is_full).then(|| format!("refs/remotes/{configured}"));
        let local_ref = if is_full {
            configured.clone()
        } else {
            format!("refs/heads/{configured}")
        };
        if let Some(branch) = self.branch_name(&local_ref).await? {
            let shadows_remote = match &remote_ref {
                Some(remote_ref) => self.branch_name(remote_ref).await?.is_some(),
                None => false,
            };
            return Ok(Some(if is_full || shadows_remote {
                Base {
                    branch,
                    reference: local_ref,
                }
            } else {
                Base::same(branch)
            }));
        }
        if let Some(reference) = remote_ref
            && let Some(branch) = self.branch_name(&reference).await?
        {
            return Ok(Some(Base { branch, reference }));
        }
        Ok(self.branch_name(&configured).await?.map(Base::same))
    }

    /// `resolvePrBase`.
    pub async fn base(
        &self,
        branch: &str,
        upstream_ref: Option<&str>,
        head: &HeadContext,
    ) -> Result<Base, StepError> {
        if let Some(base) = self.configured_base(branch).await? {
            return Ok(base);
        }
        if let Some(upstream_ref) = upstream_ref.filter(|_| !head.is_cross_repository) {
            let upstream = branch_of_remote_ref(upstream_ref, head.remote_name.as_deref());
            if !upstream.is_empty() && upstream != branch {
                return Ok(Base::same(upstream));
            }
        }
        if let Ok(provider) = self.provider().await {
            let input = GetDefaultBranchInput {
                cwd: self.cwd().to_owned(),
                context: None,
            };
            let default = provider.get_default_branch(input).await.unwrap_or(None);
            if let Some(default) = default.filter(|default| !default.is_empty()) {
                return Ok(Base::same(default));
            }
        }
        let default = self.default_of_primary_remote().await;
        Ok(Base::same(default.unwrap_or_else(|| "main".to_owned())))
    }

    async fn default_of_primary_remote(&self) -> Option<String> {
        let remote = self.git.host.resolve_primary_remote_name(self.cwd()).await;
        let remote = remote.ok()?;
        let head = format!("refs/remotes/{remote}/HEAD");
        let args = [
            "rev-parse",
            "--verify",
            "--quiet",
            "--symbolic-full-name",
            &head,
        ];
        let found = self
            .git
            .read("GitVcsDriver.resolveDefaultBranchName", &args, false)
            .await;
        default_branch_from_head_ref(&found.ok()?, &remote)
    }

    /// `ensurePrHeadIsNotBase`: asked before anything is committed or pushed to the base.
    pub async fn ensure_head_is_not_base(&self, details: &Details) -> Result<(), StepError> {
        let Some(branch) = details.branch.as_deref() else {
            return Ok(());
        };
        let upstream_ref = details.upstream_ref.as_deref();
        let Some(to) = self.git.destination(branch, upstream_ref).await? else {
            return Ok(());
        };
        let published = format!("{}/{}", to.remote_name, to.branch_name);
        let head = self
            .head_context(&HeadOf {
                branch,
                upstream_ref: Some(&published),
                remote_name: Some(&to.remote_name),
            })
            .await?;
        if head.is_cross_repository {
            return Ok(());
        }
        let base = self.base(branch, upstream_ref, &head).await?.branch;
        if base != to.branch_name || self.find_open(&head).await?.is_some() {
            return Ok(());
        }
        let label = self.terms().await.short_label_with_article;
        let detail =
            format!("{base} is the base branch. Check out a feature branch to create {label}.");
        Err(StepError::manager("runStackedAction", self.cwd(), &detail))
    }

    /// `runPrStep`. `pushed_to`: the push remote and the ref there that the commits went to.
    pub async fn open(
        &self,
        fallback_branch: Option<&str>,
        pushed_to: Option<(&str, &str)>,
        asker: &Asker<'_>,
        progress: &Progress,
    ) -> Result<OpenedPullRequest, StepError> {
        let refuse = |detail: &str| StepError::manager(OPERATION, self.cwd(), detail);
        let provider = self.provider().await?;
        let terms = self.terms_of(provider.kind());
        self.git.refresh_upstream().await;
        let details = self.git.details().await;
        let details = details.ok_or_else(|| refuse("Could not read the pushed branch."))?;
        let branch = details.branch.as_deref().or(fallback_branch);
        let branch =
            branch.ok_or_else(|| refuse("Cannot create a pull request from detached HEAD."))?;
        let Some(upstream_ref) = details.upstream_ref.as_deref() else {
            return Err(refuse(
                "Current branch has not been pushed. Push before creating a PR.",
            ));
        };
        let head = self
            .head_context(&HeadOf {
                branch,
                upstream_ref: Some(pushed_to.map_or(upstream_ref, |(_, reference)| reference)),
                remote_name: pushed_to.map(|(remote, _)| remote),
            })
            .await?;
        if let Some(existing) = self.find_open(&head).await? {
            return Ok(OpenedPullRequest::of(existing, false));
        }
        if pushed_to.is_none() && details.ahead_count > 0 {
            let count = details.ahead_count;
            let plural = if count == 1 { "" } else { "s" };
            return Err(refuse(&format!(
                "The branch has {count} unpushed commit{plural}. Push before opening the PR."
            )));
        }
        let base = self.base(branch, Some(upstream_ref), &head).await?;
        progress.phase(
            "pr",
            &format!("Generating {} content...", terms.short_label),
        );
        let (title, body) = self.write_text(&base, &head, asker).await?;
        let body_file = write_body(&body)
            .map_err(|_| refuse("Failed to write pull request body temp file."))?;
        progress.phase("pr", &format!("Creating {}...", terms.singular));
        let source = (provider.kind() == "gitlab" && head.is_cross_repository)
            .then(|| head.repository.clone())
            .flatten()
            .map(|repository| SourceControlRefSelector {
                ref_name: head.head_branch.clone(),
                owner: None,
                repository: Some(repository),
            });
        let created = provider.create_change_request(CreateChangeRequestInput {
            cwd: self.cwd().to_owned(),
            source,
            base_ref_name: base.branch.clone(),
            head_selector: head.preferred_head_selector.clone(),
            title: title.clone(),
            body_file: body_file.to_string_lossy().into_owned(),
            ..CreateChangeRequestInput::default()
        });
        created.await?;
        // It exists by now, so a failed lookup only loses its number and address.
        Ok(match self.find_open(&head).await {
            Ok(Some(found)) => OpenedPullRequest::of(found, true),
            _ => OpenedPullRequest {
                created: true,
                url: None,
                number: None,
                base_branch: base.branch,
                head_branch: head.head_branch,
                title,
            },
        })
    }

    async fn write_text(
        &self,
        base: &Base,
        head: &HeadContext,
        asker: &Asker<'_>,
    ) -> Result<(String, String), StepError> {
        let request = json!({
            "cwd": self.cwd(),
            "baseBranch": base.branch,
            "baseRef": base.reference,
            "headBranch": head.head_branch,
        });
        let missing = "The server did not write the title and the body.";
        let missing = StepError::manager(OPERATION, self.cwd(), missing);
        let written = asker.ask(self.git.vcs.node(), PULL_REQUEST_TEXT, request);
        let written = written.await?.unwrap_or_default();
        match (written["title"].as_str(), written["body"].as_str()) {
            (Some(title), Some(body)) => Ok((title.to_owned(), body.to_owned())),
            _ => Err(missing),
        }
    }
}

/// Removed once it is dropped.
pub fn write_body(body: &str) -> std::io::Result<tempfile::TempPath> {
    let mut file = tempfile::Builder::new()
        .prefix("ortres-pr-body-")
        .suffix(".md")
        .tempfile()?;
    file.write_all(body.as_bytes())?;
    Ok(file.into_temp_path())
}

#[cfg(test)]
#[path = "git_stacked_pull_request_tests.rs"]
mod tests;
