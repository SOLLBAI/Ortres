//! Port of `packages/source-control-github/src/server/GitHubPullRequestProvider.ts`.
//! This file is lines 1â€“544; `thread_read.rs` is the rest.
//!
//! Like the other hosts, the provider answers with async methods of its own:
//! `PullRequestProviderApi` is synchronous.

// Nothing calls the provider until the GitHub driver builds one.
#![allow(dead_code)]
#![allow(clippy::result_large_err)]

mod thread_read;

#[allow(unused_imports)]
pub use thread_read::RunActionInput;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::stream::{self, BoxStream, StreamExt};
use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde_json::Value;

use crate::forge::source_control_core::server_merge_message::remove_agent_credits;
use crate::forge::source_control_github::server_git_hub_conditional_checks::{
    ChecksRead, KnownWorkflowRuns, RevalidateChecksInput,
};
use crate::forge::source_control_github::server_git_hub_credentials::GitHubCredentialSource;
use crate::forge::source_control_github::server_git_hub_pull_request_events::PullRequestEventsInput;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::server_git_hub_pull_request_api::{
    ChangeRequestKey, GitHubPullRequestApi, GitHubPullRequestApiError,
    GitHubPullRequestSearchBatch, ListPullRequestsInput, PullRequestInput, SearchPullRequestsInput,
    VerifiedIdentity, WorkflowRunsInput,
};
use crate::server_git_hub_pull_request_json::rollup_states::GitHubPullRequestCore;
use crate::server_git_hub_pull_request_json::{GitHubPullRequestPreview, GitHubViewerAccess};
use crate::server_git_hub_pull_request_json_review_events::GitHubWorkflowRunApproval;
use crate::server_git_hub_pull_request_json_unset_timestamp as unset_timestamp;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderRepositoryRef, PullRequestAction, PullRequestCapabilities, PullRequestChecks,
    PullRequestEditCapabilities, PullRequestInvolvement, PullRequestListFilters,
    PullRequestMergeMethod, PullRequestReferenceSigil, PullRequestReviewCapabilities,
    PullRequestReviewVerdict, PullRequestReviewerCapabilities, PullRequestUpdateMethod,
    UnavailableRequirement, VerifiedCredentialIdentity,
};
use crate::server_pull_request_provider::{
    ProviderAcrossListCursor, ProviderBatchedChangeRequest, ProviderBatchedChangeRequestPage,
    ProviderChangeRequest, ProviderChangeRequestDetail, ProviderChangeRequestPage,
    ProviderChangeRequestStack, ProviderChangeRequestStat, ProviderChangeRequestSummary,
    ProviderChangeRequestWatchFingerprint, ProviderListCursor, ProviderRepositoryNumber,
    PullRequestActor, PullRequestCheck, PullRequestLabel, PullRequestProviderError,
    PullRequestProviderFailure, PullRequestViewerPermissions,
};

const KIND: &str = "github";

/// `CAPABILITIES`.
pub fn capabilities() -> PullRequestCapabilities {
    use PullRequestAction as Action;
    PullRequestCapabilities {
        diff: true,
        comment: true,
        // `definition.changeRequestActions`, in the order the definition lists them.
        actions: vec![
            Action::Merge,
            Action::Ready,
            Action::Draft,
            Action::Close,
            Action::Reopen,
            Action::DeleteBranch,
            Action::UpdateBranch,
            Action::EnableAutoMerge,
            Action::DisableAutoMerge,
            Action::Revert,
            Action::ApproveWorkflows,
        ],
        merge_methods: vec![
            PullRequestMergeMethod::Merge,
            PullRequestMergeMethod::Squash,
            PullRequestMergeMethod::Rebase,
        ],
        delete_branch: Some(true),
        update_methods: Some(vec![
            PullRequestUpdateMethod::Merge,
            PullRequestUpdateMethod::Rebase,
        ]),
        search: true,
        reactions: Some(true),
        mentions: Some(true),
        reference_sigils: Some(vec![PullRequestReferenceSigil::Hash]),
        viewed_files: Some("host".to_string()),
        review: PullRequestReviewCapabilities {
            inline_comment: true,
            range_comment: Some(true),
            reply: true,
            resolve: true,
            verdicts: vec![
                PullRequestReviewVerdict::Comment,
                PullRequestReviewVerdict::Approve,
                PullRequestReviewVerdict::RequestChanges,
            ],
        },
        reviewers: PullRequestReviewerCapabilities {
            request: true,
            list_candidates: true,
            search_candidates: Some(true),
        },
        edit: Some(PullRequestEditCapabilities {
            change_request: true,
            comment: true,
            maintainer_edits: Some(true),
        }),
        stacks: Some(true),
        stack_actions: Some(true),
        stack_auto_merge: Some(true),
        labels: Some(true),
        // Statuses and check runs land on the head commit itself and are read whole, so an empty
        // list after a push is CI that never started rather than a read that saw nothing.
        checks_always_report: Some(true),
        withheld_file_diff: Some(true),
    }
}

/// `UNAVAILABLE_REQUIREMENT`.
pub fn unavailable_requirement() -> UnavailableRequirement {
    UnavailableRequirement {
        missing: "No GitHub credential on the server. Set GH_TOKEN, or install the GitHub CLI (https://cli.github.com/) and run `gh auth login`.".to_string(),
        unauthenticated: "GitHub has no working credential for this host. Run `gh auth login`, or check the account and hosts in Settings â†’ Source control & issues.".to_string(),
    }
}

/// Asking somebody else for a review needs write access, which is the one thing here an author
/// cannot do on their own pull request: GitHub shows an outside contributor the reviewer control
/// and refuses the request behind it.
pub fn git_hub_viewer_permissions(
    access: &GitHubViewerAccess,
    auto_merge_allowed: bool,
) -> PullRequestViewerPermissions {
    let can_update_branch = access.can_update_branch == Some(true);
    let mut actions: Vec<&str> = Vec::new();
    if access.can_delete_branch == Some(true) {
        actions.push("delete-branch");
    }
    // Keep disabling available if the repository has since turned auto-merge off.
    if access.can_write {
        actions.push("merge");
        if auto_merge_allowed && access.can_merge_now != Some(true) {
            actions.push("enable-auto-merge");
        }
        actions.extend(["disable-auto-merge", "revert", "approve-workflows"]);
    }
    if access.can_update {
        actions.extend(["ready", "draft", "close", "reopen"]);
    }
    if can_update_branch {
        actions.push("update-branch");
    }
    // Authors may comment on their own PRs, but GitHub rejects their approvals and change requests.
    let verdicts: &[&str] = if access.did_author {
        &["comment"]
    } else {
        &["comment", "approve", "request-changes"]
    };
    let strings = |values: &[&str]| values.iter().map(ToString::to_string).collect::<Vec<_>>();
    PullRequestViewerPermissions {
        stack_rebase: access.can_write.then_some(true),
        actions: strings(&actions),
        comment: true,
        resolve: access.can_write || access.did_author,
        verdicts: strings(verdicts),
        request_reviewers: access.can_write,
        update_methods: can_update_branch.then(|| strings(&["merge", "rebase"])),
        labels: Some(access.can_triage),
        edit_change_request: None,
        maintainer_edits: None,
    }
}

/// `REPOSITORY_ACCESS_HINTS`.
fn repository_access_hint(source: GitHubCredentialSource) -> Option<&'static str> {
    match source {
        GitHubCredentialSource::App => None,
        GitHubCredentialSource::Settings => Some(
            "Your saved GitHub token can't see it. Give it access, or change it in Settings â†’ Source control & issues.",
        ),
        GitHubCredentialSource::Env => {
            Some("The server's environment token can't see it. Give it access, or unset it.")
        }
        GitHubCredentialSource::Gh => Some(
            "Your gh login can't see it. Give it access, or save a token in Settings â†’ Source control & issues.",
        ),
    }
}

/// `gitHubProviderFailure`.
fn git_hub_provider_failure(error: &GitHubPullRequestApiError) -> PullRequestProviderFailure {
    let failure = |reason: &str| PullRequestProviderFailure {
        reason: reason.to_string(),
        retry_at: None,
        access_hint: None,
    };
    match error {
        GitHubPullRequestApiError::Api(GitHubApiError::RateLimit(error)) => {
            PullRequestProviderFailure {
                retry_at: error.retry_at.map(|at| at as f64),
                ..failure("rate-limited")
            }
        }
        GitHubPullRequestApiError::Api(GitHubApiError::RateLimitPaused(error)) => {
            PullRequestProviderFailure {
                retry_at: Some(error.retry_at as f64),
                ..failure("rate-limited")
            }
        }
        GitHubPullRequestApiError::Api(GitHubApiError::Response(error)) => {
            let refused = error.github_error_types.as_ref().is_some_and(|types| {
                let is = |kind: &Option<String>, name: &str| kind.as_deref() == Some(name);
                types.iter().any(|kind| is(kind, "FORBIDDEN"))
                    && types
                        .iter()
                        .all(|kind| is(kind, "FORBIDDEN") || is(kind, "NOT_FOUND"))
            });
            failure(if error.status == 403 || refused {
                "forbidden"
            } else {
                "failed"
            })
        }
        GitHubPullRequestApiError::Api(GitHubApiError::NotFound(error)) => {
            PullRequestProviderFailure {
                access_hint: error
                    .credential
                    .and_then(repository_access_hint)
                    .map(str::to_string),
                ..failure("not-found")
            }
        }
        _ => failure(match error.tag() {
            "GitHubCliMissingError" => "missing-tool",
            "GitHubNotSignedInError"
            | "GitHubHostDisabledError"
            | "SettingsSecretUnresolvedError"
            | "GitHubApiAuthenticationError" => "unauthenticated",
            _ => "failed",
        }),
    }
}

/// `fail`.
fn fail(operation: &str) -> impl Fn(GitHubPullRequestApiError) -> PullRequestProviderError + '_ {
    move |error| {
        let failure = git_hub_provider_failure(&error);
        PullRequestProviderError {
            provider: KIND.to_string(),
            operation: operation.to_string(),
            reason: failure.reason,
            detail: error.message(),
            retry_at: failure.retry_at,
            access_hint: failure.access_hint,
            cause: Some(error.to_string()),
        }
    }
}

fn is_rate_limited(error: &GitHubPullRequestApiError) -> bool {
    matches!(
        error.tag(),
        "GitHubApiRateLimitError" | "SourceControlRateLimitPausedError"
    )
}

fn with_avatar(
    actor: Option<PullRequestActor>,
    avatars_by_login: &HashMap<String, String>,
    host: &str,
    bot_logins: Option<&HashSet<String>>,
) -> Option<PullRequestActor> {
    let mut actor = actor?;
    if bot_logins.is_some_and(|logins| logins.contains(&actor.login)) {
        actor.is_bot = Some(true);
    }
    if actor.avatar_url.is_none() {
        actor.avatar_url = avatars_by_login
            .get(&actor.login)
            .cloned()
            .or_else(|| login_avatar_url(&actor.login, host));
    }
    Some(actor)
}

fn listed_avatar(actor: Option<PullRequestActor>, host: &str) -> Option<PullRequestActor> {
    with_avatar(actor, &HashMap::new(), host, None)
}

static WORKFLOW_RUN_ID: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"/actions/runs/([0-9]+)(?:/|$)").ok());

fn workflow_run_id_of(url: Option<&str>) -> Option<u64> {
    WORKFLOW_RUN_ID
        .as_ref()?
        .captures(url?)?
        .get(1)?
        .as_str()
        .parse()
        .ok()
}

fn check(name: &str, status: &str, description: &str, url: Option<String>) -> PullRequestCheck {
    PullRequestCheck {
        name: name.to_string(),
        status: status.to_string(),
        description: Some(description.to_string()),
        url,
        required: None,
        placeholder: None,
    }
}

fn with_workflow_approvals(
    mut checks: Vec<PullRequestCheck>,
    runs: &[GitHubWorkflowRunApproval],
    unavailable: bool,
) -> Vec<PullRequestCheck> {
    let represented_run_ids: HashSet<u64> = checks
        .iter()
        .filter(|check| check.status == "action-required")
        .filter_map(|check| workflow_run_id_of(check.url.as_deref()))
        .collect();
    checks.extend(
        runs.iter()
            .filter(|run| !represented_run_ids.contains(&run.id))
            .map(|run| {
                check(
                    &run.name,
                    "action-required",
                    "A maintainer must approve this workflow before it can run.",
                    run.url.clone(),
                )
            }),
    );
    if unavailable {
        checks.push(PullRequestCheck {
            placeholder: Some(true),
            ..check(
                "Workflow approval status",
                "action-required",
                "GitHub could not determine whether workflows are awaiting approval.",
                None,
            )
        });
    }
    checks
}

// GitHub adds a run's check runs only as its jobs start, so a queued run can have none yet.
fn with_unfinished_workflow_runs(
    mut checks: Vec<PullRequestCheck>,
    runs: &[GitHubWorkflowRunApproval],
) -> Vec<PullRequestCheck> {
    let running_run_ids: HashSet<u64> = checks
        .iter()
        .filter(|check| check.status == "pending" || check.status == "action-required")
        .filter_map(|check| workflow_run_id_of(check.url.as_deref()))
        .collect();
    checks.extend(
        runs.iter()
            .filter(|run| !running_run_ids.contains(&run.id))
            .map(|run| {
                check(
                    &run.name,
                    "pending",
                    "This workflow run has not finished.",
                    run.url.clone(),
                )
            }),
    );
    checks
}

static LOGIN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)^[a-z0-9][a-z0-9-]{0,38}$").ok());

/// App logins have no profile page; guessed avatar URLs 404.
pub fn login_avatar_url(login: &str, host: &str) -> Option<String> {
    LOGIN
        .as_ref()?
        .is_match(login)
        .then(|| format!("https://{host}/{login}.png?size=80"))
}

// Whether search covers a repository changes only when the repository is renamed or moved.
const SEARCH_COVERAGE_TTL: Duration = Duration::from_secs(60 * 60);
const SEARCH_COVERAGE_CAPACITY: usize = 4096;
const SEARCH_COVERAGE_CONCURRENCY: usize = 4;

/// `SearchCoverage`'s key. `cwd` only says where to ask, so it is not part of it.
fn search_coverage_key(host: &str, repository: &str) -> String {
    format!(
        "{}\n{}",
        host.to_lowercase(),
        js_trim(repository).to_lowercase()
    )
}

/// One repository's answer and when it stops being believed. Held while it is being asked.
type Coverage = Arc<tokio::sync::Mutex<Option<(i64, bool)>>>;

fn actor_of(actor: unset_timestamp::PullRequestActor) -> PullRequestActor {
    PullRequestActor {
        is_bot: actor.is_bot,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    }
}

fn count(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// A listed item as the provider answers it, its author given an avatar.
fn change_request(
    item: unset_timestamp::GitHubPullRequestListItem,
    host: &str,
) -> ProviderChangeRequest {
    ProviderChangeRequest {
        stack: item.stack,
        number: count(item.number),
        title: item.title,
        url: item.url,
        author: listed_avatar(item.author.map(actor_of), host),
        head_branch: item.head_branch,
        head_repository_name_with_owner: None,
        base_branch: item.base_branch,
        state: item.state,
        is_draft: item.is_draft,
        mergeability: item.mergeability,
        rebase_required: None,
        additions: count(item.additions),
        deletions: count(item.deletions),
        created_at: item.created_at,
        closed_at: None,
        merged_at: None,
        updated_at: item.updated_at,
        review_request_logins: item.review_request_logins,
        assignees: item
            .assignees
            .map(|assignees| assignees.into_iter().map(actor_of).collect()),
        labels: item
            .labels
            .into_iter()
            .map(|label| PullRequestLabel {
                name: label.name,
                color: label.color,
                description: label.description,
            })
            .collect(),
        review_decision: item.review_decision,
        checks_state: item.checks_state,
        visibility: None,
    }
}

/// The input of `listChangeRequests`.
#[derive(Debug, Clone)]
pub struct ListChangeRequestsInput {
    pub repository: ProviderRepositoryRef,
    pub state: String,
    pub involvement: PullRequestInvolvement,
    pub viewer: String,
    pub limit: usize,
    pub query: Option<String>,
    pub cursor: Option<ProviderListCursor>,
    pub filters: Option<PullRequestListFilters>,
}

/// The input of `listChangeRequestsAcross`.
#[derive(Debug, Clone)]
pub struct ListChangeRequestsAcrossInput {
    pub cwd: String,
    pub host: String,
    pub repositories: Vec<String>,
    pub state: String,
    pub involvement: PullRequestInvolvement,
    pub viewer: String,
    pub limit: usize,
    pub query: Option<String>,
    pub cursor: Option<ProviderAcrossListCursor>,
    pub filters: Option<PullRequestListFilters>,
}

/// What `readChecks` reads: the pull request with its workflow runs folded into the checks.
struct ReadChecks {
    core: GitHubPullRequestCore,
    checks: Vec<PullRequestCheck>,
    workflow_approvals_required: Option<i64>,
}

fn pull_request(repository: &ProviderRepositoryRef, number: i64) -> PullRequestInput {
    PullRequestInput {
        cwd: repository.cwd.clone(),
        repository: repository.repository.clone(),
        host: repository.host.clone(),
        // Numbers are positive; anything else names no pull request, as 0 does.
        number: u64::try_from(number).unwrap_or_default(),
    }
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub struct GitHubPullRequestProvider {
    cli: Arc<GitHubPullRequestApi>,
    search_coverage: Mutex<IndexMap<String, Coverage>>,
    now: Clock,
}

impl GitHubPullRequestProvider {
    pub const KIND: &'static str = KIND;
    pub const READS_PUBLIC_HOST_WITHOUT_CHECKOUT: bool = true;
    pub const BATCHES_READS: bool = true;

    /// `make`.
    pub fn make(cli: Arc<GitHubPullRequestApi>) -> Self {
        Self::make_with_clock(
            cli,
            Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| {
                        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
                    })
            }),
        )
    }

    fn make_with_clock(cli: Arc<GitHubPullRequestApi>, now: Clock) -> Self {
        Self {
            cli,
            search_coverage: Mutex::new(IndexMap::new()),
            now,
        }
    }

    /// `mergeMessageRewrite`.
    pub fn merge_message_rewrite(&self, message: &str) -> String {
        remove_agent_credits(message)
    }

    fn coverage(&self, host: &str, repository: &str) -> Coverage {
        let key = search_coverage_key(host, repository);
        let mut entries = self
            .search_coverage
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // The most recently asked about is last, so the first is the one to drop.
        let entry = entries.shift_remove(&key).unwrap_or_default();
        entries.insert(key, Arc::clone(&entry));
        if entries.len() > SEARCH_COVERAGE_CAPACITY {
            entries.shift_remove_index(0);
        }
        entry
    }

    async fn search_covers(
        &self,
        context: &GitHubRequestContext,
        input: &ListChangeRequestsAcrossInput,
        repository: &str,
    ) -> Result<bool, GitHubPullRequestApiError> {
        let entry = self.coverage(&input.host, repository);
        let mut held = entry.lock().await;
        if let Some((until, covered)) = *held
            && (self.now)() < until
        {
            return Ok(covered);
        }
        let request = SearchPullRequestsInput {
            cwd: input.cwd.clone(),
            host: input.host.clone(),
            repositories: vec![repository.to_string()],
            state: "all".to_string(),
            involvement: PullRequestInvolvement::All,
            viewer: input.viewer.clone(),
            limit: 1,
            query: None,
            cursor: None,
            filters: None,
        };
        // A failed check is not kept.
        let batch = self.cli.search_pull_requests(context, &request).await?;
        let covered = !batch.items.is_empty();
        *held = Some((self.covered_until(), covered));
        Ok(covered)
    }

    fn covered_until(&self) -> i64 {
        let ttl = i64::try_from(SEARCH_COVERAGE_TTL.as_millis()).unwrap_or(i64::MAX);
        (self.now)().saturating_add(ttl)
    }

    // GitHub does not index every repository for search: a renamed one answers for its old name
    // with silence rather than with an error. Where search has any pull request for a repository
    // it covers it, so its silence on a page is a real empty answer; any other the caller reads on
    // its own.
    async fn unresolved_by_search(
        &self,
        context: &GitHubRequestContext,
        input: &ListChangeRequestsAcrossInput,
        batch: &GitHubPullRequestSearchBatch,
    ) -> Vec<String> {
        let normalized = |repository: &str| js_trim(repository).to_lowercase();
        // A repository a page has rows for is covered without asking.
        for item in &batch.items {
            let entry = self.coverage(&input.host, &item.repository);
            *entry.lock().await = Some((self.covered_until(), true));
        }
        let answered: HashSet<String> = batch
            .items
            .iter()
            .map(|item| normalized(&item.repository))
            .collect();
        let silent: Vec<String> = input
            .repositories
            .iter()
            .filter(|repository| !answered.contains(&normalized(repository)))
            .cloned()
            .collect();
        // A truncated first slice can be silent about a covered repository whose rows are just
        // older than the cut, so it vouches for none. Past the first slice silence from a covered
        // repository means its rows are older rather than absent.
        if input.cursor.is_none() && batch.truncated {
            return silent;
        }
        stream::iter(silent)
            .map(|repository| async move {
                let covered = self.search_covers(context, input, &repository).await;
                (!covered.unwrap_or(false)).then_some(repository)
            })
            .buffered(SEARCH_COVERAGE_CONCURRENCY)
            .filter_map(std::future::ready)
            .collect()
            .await
    }

    async fn read_checks(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        known: Option<KnownWorkflowRuns>,
    ) -> Result<ReadChecks, GitHubPullRequestApiError> {
        let core = self.cli.get_pull_request_detail(context, input).await?;
        let detail = &core.detail;
        let open = detail.list_item.state == "open";
        let head_sha = detail.head_sha.clone().flatten();
        let approvals = async {
            if !open || detail.is_cross_repository != Some(true) {
                return Ok((Vec::new(), false));
            }
            let (Some(head_sha), Some(head_repository_owner)) =
                (head_sha.clone(), detail.head_repository_owner.clone())
            else {
                return Ok((Vec::new(), true));
            };
            let request = WorkflowRunsInput {
                pull_request: input.clone(),
                head_sha,
                head_branch: detail.list_item.head_branch.clone(),
                head_repository_owner,
            };
            match self
                .cli
                .list_workflow_runs_requiring_approval(context, &request, known.as_ref())
                .await
            {
                Ok(runs) => Ok((runs, false)),
                Err(error) if is_rate_limited(&error) => Err(error),
                Err(_) => Ok((Vec::new(), true)),
            }
        };
        let unfinished = async {
            let Some(head_sha) = head_sha.as_deref().filter(|_| open) else {
                return Ok(Vec::new());
            };
            match self
                .cli
                .list_unfinished_workflow_runs(context, input, head_sha)
                .await
            {
                Err(error) if !is_rate_limited(&error) => Ok(Vec::new()),
                answer => answer,
            }
        };
        let ((runs, unavailable), unfinished) = futures::try_join!(approvals, unfinished)?;
        let listed = detail
            .checks
            .iter()
            .map(|check| PullRequestCheck {
                name: check.name.clone(),
                status: check.status.clone(),
                description: check.description.clone(),
                url: check.url.clone(),
                required: check.required,
                placeholder: None,
            })
            .collect();
        let checks = with_workflow_approvals(
            with_unfinished_workflow_runs(listed, &unfinished),
            &runs,
            unavailable,
        );
        Ok(ReadChecks {
            workflow_approvals_required: (!unavailable)
                .then(|| i64::try_from(runs.len()).unwrap_or(i64::MAX)),
            checks,
            core,
        })
    }

    pub async fn get_routing_identity(
        &self,
        context: &GitHubRequestContext,
        cwd: &str,
        host: &str,
    ) -> Result<(String, String), PullRequestProviderError> {
        self.cli
            .get_routing_identity(context, cwd, host)
            .await
            .map(|identity| (identity.account_id, identity.viewer))
            .map_err(fail("routeIdentity"))
    }

    /// Runs `run` on one verified credential. Its own failure comes back as it was.
    pub async fn with_verified_credential<A, E, Using>(
        &self,
        context: &GitHubRequestContext,
        cwd: &str,
        host: &str,
        repository: Option<&str>,
        run: impl FnOnce(VerifiedCredentialIdentity, GitHubRequestContext) -> Using,
    ) -> Result<A, E>
    where
        E: From<PullRequestProviderError>,
        Using: Future<Output = Result<A, E>>,
    {
        let answered: Result<Result<A, E>, GitHubPullRequestApiError> = self
            .cli
            .with_verified_credential(
                context,
                cwd,
                host,
                repository,
                |identity: VerifiedIdentity, context| async move {
                    let identity = VerifiedCredentialIdentity {
                        account_id: identity.account_id,
                        viewer: identity.viewer,
                        credential_fingerprint: identity.credential_fingerprint,
                    };
                    Ok(run(identity, context).await)
                },
            )
            .await;
        answered.map_err(|error| E::from(fail("routeIdentity")(error)))?
    }

    pub async fn get_viewer(
        &self,
        context: &GitHubRequestContext,
        cwd: &str,
        host: Option<&str>,
    ) -> Result<String, PullRequestProviderError> {
        self.cli
            .get_viewer_login(context, cwd, host.unwrap_or("github.com"))
            .await
            .map_err(fail("getViewer"))
    }

    pub async fn list_change_requests(
        &self,
        context: &GitHubRequestContext,
        input: ListChangeRequestsInput,
    ) -> Result<ProviderChangeRequestPage, PullRequestProviderError> {
        let host = input.repository.host.clone();
        let request = ListPullRequestsInput {
            cwd: input.repository.cwd,
            repository: input.repository.repository,
            host: input.repository.host,
            state: input.state,
            involvement: input.involvement,
            viewer: input.viewer,
            limit: input.limit,
            query: input.query,
            cursor: input.cursor,
            filters: input.filters,
        };
        let page = self
            .cli
            .list_pull_requests(context, &request)
            .await
            .map_err(fail("listChangeRequests"))?;
        Ok(ProviderChangeRequestPage {
            items: page
                .items
                .into_iter()
                .map(|item| change_request(item, &host))
                .collect(),
            truncated: page.truncated,
            cursor_advance: None,
            resume_after: None,
            continues: page.continues,
        })
    }

    pub async fn list_change_requests_across(
        &self,
        context: &GitHubRequestContext,
        input: ListChangeRequestsAcrossInput,
    ) -> Result<ProviderBatchedChangeRequestPage, PullRequestProviderError> {
        let request = SearchPullRequestsInput {
            cwd: input.cwd.clone(),
            host: input.host.clone(),
            repositories: input.repositories.clone(),
            state: input.state.clone(),
            involvement: input.involvement,
            viewer: input.viewer.clone(),
            limit: input.limit,
            query: input.query.clone(),
            cursor: input.cursor.clone(),
            filters: input.filters.clone(),
        };
        let batch = self
            .cli
            .search_pull_requests(context, &request)
            .await
            .map_err(fail("listChangeRequestsAcross"))?;
        let unresolved = self.unresolved_by_search(context, &input, &batch).await;
        Ok(ProviderBatchedChangeRequestPage {
            truncated: batch.truncated,
            items: batch
                .items
                .into_iter()
                .map(|found| {
                    let row = change_request(found.item, &input.host);
                    ProviderBatchedChangeRequest {
                        stack: row.stack,
                        number: row.number,
                        title: row.title,
                        url: row.url,
                        author: row.author,
                        head_branch: row.head_branch,
                        head_repository_name_with_owner: row.head_repository_name_with_owner,
                        base_branch: row.base_branch,
                        state: row.state,
                        is_draft: row.is_draft,
                        mergeability: row.mergeability,
                        rebase_required: row.rebase_required,
                        additions: row.additions,
                        deletions: row.deletions,
                        created_at: row.created_at,
                        closed_at: row.closed_at,
                        merged_at: row.merged_at,
                        updated_at: row.updated_at,
                        review_request_logins: row.review_request_logins,
                        assignees: row.assignees,
                        labels: row.labels,
                        review_decision: row.review_decision,
                        checks_state: row.checks_state,
                        visibility: row.visibility,
                        repository: found.repository,
                    }
                })
                .collect(),
            unresolved: Some(unresolved),
        })
    }

    pub async fn list_change_request_stats(
        &self,
        context: &GitHubRequestContext,
        cwd: &str,
        host: &str,
        change_requests: &[ProviderRepositoryNumber],
    ) -> Result<Vec<ProviderChangeRequestStat>, PullRequestProviderError> {
        let keys: Vec<ChangeRequestKey> = change_requests
            .iter()
            .map(|key| ChangeRequestKey {
                repository: key.repository.clone(),
                number: u64::try_from(key.number).unwrap_or_default(),
            })
            .collect();
        let stats = self
            .cli
            .list_pull_request_stats(context, cwd, host, &keys)
            .await
            .map_err(fail("listChangeRequestStats"))?;
        Ok(stats
            .into_iter()
            .map(|stat| ProviderChangeRequestStat {
                repository: stat.repository,
                number: count(stat.number),
                additions: stat.additions,
                deletions: stat.deletions,
            })
            .collect())
    }

    pub async fn get_change_request_summary(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<ProviderChangeRequestSummary, PullRequestProviderError> {
        let summary = self
            .cli
            .get_pull_request_summary(context, &pull_request(repository, number))
            .await
            .map_err(fail("getChangeRequestSummary"))?;
        Ok(ProviderChangeRequestSummary {
            number: count(summary.number),
            title: summary.title,
            url: summary.url,
            head_branch: summary.head_branch,
            base_branch: summary.base_branch,
            state: summary.state,
            is_draft: Some(summary.is_draft),
            closed_at: summary.closed_at,
            merged_at: summary.merged_at,
            updated_at: summary.updated_at,
            author: listed_avatar(summary.author, &repository.host),
            additions: Some(summary.additions),
            deletions: Some(summary.deletions),
            changed_files: Some(summary.changed_files),
            review_decision: summary.review_decision,
            checks_state: summary.checks_state,
            mergeability: Some(summary.mergeability),
            rebase_required: None,
            stack: summary.stack.flatten(),
            head_sha: None,
            auto_merge_enabled: summary.auto_merge_enabled,
            auto_merge_method: summary.auto_merge_method,
            merge_queue: summary.merge_queue,
        })
    }

    pub async fn get_change_request_stack(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
        include_details: bool,
    ) -> Result<Option<ProviderChangeRequestStack>, PullRequestProviderError> {
        self.cli
            .get_pull_request_stack(context, &pull_request(repository, number), include_details)
            .await
            .map_err(fail("getChangeRequestStack"))
    }

    pub async fn get_change_request_watch_fingerprint(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<Option<ProviderChangeRequestWatchFingerprint>, PullRequestProviderError> {
        let fingerprint = self
            .cli
            .get_pull_request_watch_fingerprint(context, &pull_request(repository, number))
            .await
            .map_err(fail("getChangeRequestWatchFingerprint"))?;
        Ok(
            fingerprint.map(|fingerprint| ProviderChangeRequestWatchFingerprint {
                status: fingerprint.status,
                remarks: fingerprint.remarks,
                covers_detail: None,
            }),
        )
    }

    pub fn change_request_events(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> BoxStream<'static, ()> {
        let input = pull_request(repository, number);
        self.cli.pull_request_events.events(
            context,
            &PullRequestEventsInput {
                host: input.host,
                repository: input.repository,
                number: input.number,
            },
        )
    }

    /// Without `projectId` and `repository`, which the caller knows.
    pub async fn get_change_request_preview(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<GitHubPullRequestPreview, PullRequestProviderError> {
        self.cli
            .get_pull_request_preview(context, &pull_request(repository, number))
            .await
            .map_err(fail("getChangeRequestPreview"))
    }

    pub async fn get_change_request_checks(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<PullRequestChecks, PullRequestProviderError> {
        let input = pull_request(repository, number);
        let revalidated = self
            .cli
            .revalidate_checks
            .revalidate_checks(
                context,
                &RevalidateChecksInput {
                    host: input.host.clone(),
                    repository: input.repository.clone(),
                    number: input.number,
                },
                |known| async {
                    let read = self.read_checks(context, &input, known).await?;
                    Ok::<_, GitHubPullRequestApiError>(ChecksRead {
                        state: read.core.detail.list_item.state,
                        checks: read
                            .checks
                            .iter()
                            .filter_map(|check| serde_json::to_value(check).ok())
                            .collect::<Vec<Value>>(),
                        head_sha: read.core.detail.head_sha.flatten(),
                        workflow_approvals_required: read
                            .workflow_approvals_required
                            .and_then(|required| u64::try_from(required).ok()),
                    })
                },
            )
            .await
            .map_err(fail("getChangeRequestChecks"))?;
        Ok(PullRequestChecks {
            observed_at: None,
            state: revalidated.state,
            // Each was written from a `PullRequestCheck` above.
            checks: revalidated
                .checks
                .into_iter()
                .filter_map(|check| serde_json::from_value(check).ok())
                .collect(),
        })
    }

    pub async fn get_change_request(
        &self,
        context: &GitHubRequestContext,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<ProviderChangeRequestDetail, PullRequestProviderError> {
        let read = self
            .read_checks(context, &pull_request(repository, number), None)
            .await
            .map_err(fail("getChangeRequest"))?;
        let core = read.core;
        let item = core.detail.list_item;
        let mut viewer_access = core.viewer_access;
        viewer_access.can_update_branch = Some(
            core.comparison
                .as_ref()
                .is_some_and(|comparison| comparison.viewer_can_update),
        );
        let viewer_permissions = PullRequestViewerPermissions {
            maintainer_edits: Some(core.can_edit_maintainer_edits),
            ..git_hub_viewer_permissions(&viewer_access, core.repository_access.auto_merge_allowed)
        };
        let behind_by = core
            .comparison
            .as_ref()
            .and_then(|comparison| comparison.behind_by);
        let base_comparison = match behind_by {
            None => "unknown",
            Some(behind) if behind > 0 => "behind",
            Some(_) => "up-to-date",
        };
        let reviewers = item
            .review_request_logins
            .iter()
            .map(|login| PullRequestActor {
                is_bot: None,
                login: login.clone(),
                name: None,
                avatar_url: None,
            })
            .chain(core.review_request_teams)
            .collect();
        Ok(ProviderChangeRequestDetail {
            stack: item.stack,
            number: count(item.number),
            title: item.title,
            url: item.url,
            author: listed_avatar(item.author.map(actor_of), &repository.host),
            head_branch: item.head_branch,
            head_repository_name_with_owner: core.detail.head_repository_name_with_owner.flatten(),
            base_branch: item.base_branch,
            state: item.state,
            is_draft: item.is_draft,
            mergeability: item.mergeability,
            rebase_required: None,
            additions: count(item.additions),
            deletions: count(item.deletions),
            created_at: item.created_at,
            updated_at: item.updated_at,
            review_request_logins: item.review_request_logins,
            labels: item
                .labels
                .into_iter()
                .map(|label| PullRequestLabel {
                    name: label.name,
                    color: label.color,
                    description: label.description,
                })
                .collect(),
            review_decision: item.review_decision,
            checks_state: item.checks_state,
            visibility: None,
            maintainer_can_modify: Some(core.maintainer_can_modify),
            head_sha: core.detail.head_sha.flatten(),
            body: core.detail.body,
            changed_files: count(core.detail.changed_files),
            merged_at: core.detail.merged_at,
            merge_commit_sha: core.merge_commit_sha,
            merged_by: core.merged_by,
            closed_at: core.detail.closed_at,
            reviewers,
            checks: read.checks,
            merge_capabilities: core.repository_access.merge_capabilities,
            viewer_permissions,
            base_comparison: Some(base_comparison.to_string()),
            behind_by,
            auto_merge_enabled: core.detail.auto_merge_enabled,
            auto_merge_method: core.detail.auto_merge_method,
            merge_queue: core.detail.merge_queue,
            workflow_approvals_required: read.workflow_approvals_required,
            merge_queue_removal: core.merge_queue_removal,
        })
    }
}

#[cfg(test)]
#[path = "provider_tests.rs"]
mod tests;
