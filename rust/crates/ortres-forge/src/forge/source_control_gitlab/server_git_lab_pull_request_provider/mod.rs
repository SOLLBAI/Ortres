#![allow(dead_code)]
// The errors carry the whole TS error value.
#![allow(clippy::result_large_err)]

//! Port of `packages/source-control-gitlab/src/server/GitLabPullRequestProvider.ts`.
//!
//! `PullRequestProviderApi` in Rust is synchronous and the CLI is not, so, as for the other
//! hosts, the operations are inherent methods. The CLI module declares its own contract types,
//! which have the same JSON as the provider's; they cross over as JSON. The service layer's span
//! annotations are not ported.

use std::sync::Arc;

use futures::FutureExt;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::forge::source_control_cursor_origin::server_origin_pull_request_provider::lookup_cache::{
    Clock, LookupCache,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::GitLabCliError;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::GitLabMergeRequestDetail;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::merge_messages_graphql_query::GitLabMergeRequestListState;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_conversation_thread::PullRequestConversationThread;
use crate::forge::source_control_gitlab::server_git_lab_pull_request_cli::execute_mr::SubmitReviewInput;
use crate::forge::source_control_gitlab::server_git_lab_pull_request_cli::git_lab_unknown_label_error::{
    GitLabPullRequestCli, GitLabPullRequestCliError,
};
use crate::forge::source_control_gitlab::server_git_lab_pull_request_cli::query::{
    ListPageInput, MergeRequestInput,
};
use crate::forge::source_control_gitlab::server_git_lab_pull_request_cli::section::ListMergeRequestsInput;
use crate::forge::source_control_gitlab::server_git_lab_pull_request_cli::stages::{
    ActionInput, DiffFileContentsInput, DiffInput,
};
use crate::forge::source_control_core::server_merge_message::remove_agent_credits;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderDiffFileContents,
    ProviderFileRevisions, ProviderFileStat, ProviderFileStats, ProviderFilterOptionPage,
    ProviderRepositoryRef, PullRequestAction, PullRequestCapabilities, PullRequestChecks,
    PullRequestEditCapabilities, PullRequestInvolvement, PullRequestLabelCandidateList,
    PullRequestListFilters, PullRequestMergeMethod, PullRequestPreview,
    PullRequestReferenceCandidate, PullRequestReferenceSigil, PullRequestReviewCapabilities,
    PullRequestReviewCommentDraft, PullRequestReviewVerdict, PullRequestReviewerCandidateList,
    PullRequestReviewerCapabilities, PullRequestUpdateMethod, UnavailableRequirement,
};
use crate::server_pull_request_provider::{
    ProviderCheckLog, ProviderCheckReference, ProviderCheckRerun,
    ProviderChangeRequestActivity, ProviderChangeRequestDetail,
    ProviderChangeRequestPage, ProviderChangeRequestStat, ProviderChangeRequestSummary,
    ProviderChangeRequestWatchFingerprint, ProviderDiffSlice, ProviderListCursor,
    PullRequestActor, PullRequestLabel, PullRequestProviderError,
    PullRequestViewerPermissions,
};

const KIND: &str = "gitlab";

/// `definition.changeRequestActions`, in its order.
const ACTIONS: [(PullRequestAction, &str); 10] = [
    (PullRequestAction::Merge, "merge"),
    (PullRequestAction::Ready, "ready"),
    (PullRequestAction::Draft, "draft"),
    (PullRequestAction::Close, "close"),
    (PullRequestAction::Reopen, "reopen"),
    (PullRequestAction::UpdateBranch, "update-branch"),
    (PullRequestAction::EnableAutoMerge, "enable-auto-merge"),
    (PullRequestAction::DisableAutoMerge, "disable-auto-merge"),
    (PullRequestAction::Revert, "revert"),
    (PullRequestAction::DeleteBranch, "delete-branch"),
];

/// The actions `user.can_merge` answers for. Rebasing writes to the source branch rather than to
/// the target, so it is not literally the same permission — but GitLab reports nothing narrower,
/// and someone it will not let land this change has no business rewriting its branch either.
/// Reverting pushes a branch to the target project, which the same permission covers.
const MERGE_ACTIONS: [&str; 5] = [
    "merge",
    "update-branch",
    "enable-auto-merge",
    "disable-auto-merge",
    "revert",
];

const VERDICTS: [&str; 3] = ["comment", "approve", "request-changes"];

const MINUTE_MS: i64 = 60_000;
/// One page view asks for the detail and then its checks within a second, and the poll that
/// follows asks again. A minute keeps those to one `glab` call without hiding a pipeline for long;
/// a refresh or a finished turn drops it sooner through `forget_change_request_reads`.
const MERGE_REQUEST_DETAIL_TTL_MS: i64 = MINUTE_MS;
/// A project's merge methods change in its settings, which nobody does between page views.
const PROJECT_MERGE_CAPABILITIES_TTL_MS: i64 = 15 * MINUTE_MS;
const READ_CACHE_CAPACITY: usize = 256;
/// A host's GitLab version only changes on upgrade.
const GRAPHQL_LIST_SUPPORT_TTL_MS: i64 = 60 * MINUTE_MS;

type Outcome<A> = Result<A, PullRequestProviderError>;
type CliOutcome<A> = Result<A, GitLabPullRequestCliError>;

/// `CAPABILITIES`.
pub fn capabilities() -> PullRequestCapabilities {
    PullRequestCapabilities {
        diff: true,
        comment: true,
        actions: ACTIONS.iter().map(|(action, _)| *action).collect(),
        merge_methods: vec![
            PullRequestMergeMethod::Merge,
            PullRequestMergeMethod::Squash,
            PullRequestMergeMethod::Rebase,
        ],
        delete_branch: Some(true),
        // GitLab has no merge-target-into-source operation.
        update_methods: Some(vec![PullRequestUpdateMethod::Rebase]),
        search: true,
        reactions: Some(true),
        // GitLab's viewed marks live in browser-local storage.
        viewed_files: Some("environment".to_owned()),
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
        stacks: None,
        stack_actions: None,
        stack_auto_merge: None,
        labels: Some(true),
        mentions: Some(true),
        reference_sigils: Some(vec![
            PullRequestReferenceSigil::Hash,
            PullRequestReferenceSigil::Bang,
        ]),
        checks_always_report: None,
        withheld_file_diff: Some(true),
    }
}

/// `UNAVAILABLE_REQUIREMENT`.
pub fn unavailable_requirement() -> UnavailableRequirement {
    UnavailableRequirement {
        missing: Some("GitLab CLI (`glab`) is required to browse change requests on this host. Install it from https://gitlab.com/gitlab-org/cli and reload.".to_owned()),
        unauthenticated: Some("GitLab CLI is not authenticated. Run `glab auth login` and retry.".to_owned()),
    }
}

/// `mergeMessageRewrite`.
pub fn merge_message_rewrite(message: &str) -> String {
    remove_agent_credits(message)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GitLabViewerPermissionsInput {
    pub viewer_can_merge: bool,
    pub viewer_can_edit_maintainer_edits: Option<bool>,
    pub viewer_can_delete_branch: Option<bool>,
    pub viewer_can_edit_labels: Option<bool>,
}

impl From<&GitLabMergeRequestDetail> for GitLabViewerPermissionsInput {
    fn from(detail: &GitLabMergeRequestDetail) -> Self {
        Self {
            viewer_can_merge: detail.viewer_can_merge,
            viewer_can_edit_maintainer_edits: detail.viewer_can_edit_maintainer_edits,
            viewer_can_delete_branch: detail.viewer_can_delete_branch,
            viewer_can_edit_labels: detail.viewer_can_edit_labels,
        }
    }
}

/// Authors may close/reopen/change draft state regardless of role; REST omits authorship.
pub fn git_lab_viewer_permissions(
    input: GitLabViewerPermissionsInput,
) -> PullRequestViewerPermissions {
    let actions = (ACTIONS.iter())
        .map(|(_, action)| *action)
        .filter(|action| {
            if *action == "delete-branch" {
                input.viewer_can_delete_branch == Some(true)
            } else {
                !MERGE_ACTIONS.contains(action) || input.viewer_can_merge
            }
        })
        .map(str::to_owned)
        .collect();
    PullRequestViewerPermissions {
        stack_rebase: None,
        actions,
        comment: true,
        resolve: true,
        verdicts: VERDICTS.map(str::to_owned).to_vec(),
        request_reviewers: true,
        update_methods: input.viewer_can_merge.then(|| vec!["rebase".to_owned()]),
        labels: Some(input.viewer_can_edit_labels == Some(true)),
        edit_change_request: None,
        maintainer_edits: Some(input.viewer_can_edit_maintainer_edits == Some(true)),
    }
}

/// `gitLabProviderFailure`.
fn failure_reason(error: &GitLabPullRequestCliError) -> &'static str {
    let GitLabPullRequestCliError::Cli(error) = error else {
        return "failed";
    };
    match error {
        GitLabCliError::Unavailable(_) => "missing-tool",
        GitLabCliError::Authentication(_) => "unauthenticated",
        GitLabCliError::RateLimit(_) => "rate-limited",
        GitLabCliError::NotFound(_) => "not-found",
        _ => "failed",
    }
}

fn unusable(error: &GitLabPullRequestCliError) -> bool {
    matches!(
        failure_reason(error),
        "rate-limited" | "unauthenticated" | "missing-tool"
    )
}

fn provider_error(
    operation: &str,
    reason: &str,
    detail: String,
    cause: Option<String>,
) -> PullRequestProviderError {
    PullRequestProviderError {
        provider: KIND.to_owned(),
        operation: operation.to_owned(),
        reason: reason.to_owned(),
        detail,
        retry_at: None,
        access_hint: None,
        cause,
    }
}

fn fail(operation: &str) -> impl Fn(GitLabPullRequestCliError) -> PullRequestProviderError + '_ {
    move |error| {
        provider_error(
            operation,
            failure_reason(&error),
            error.detail(),
            Some(error.message()),
        )
    }
}

/// Carries a value of the CLI's types over to the provider's.
fn contract<B: DeserializeOwned>(operation: &str, value: &impl Serialize) -> Outcome<B> {
    serde_json::to_value(value)
        .and_then(serde_json::from_value)
        .map_err(|cause| {
            let detail = "GitLab returned a value the change request could not hold.";
            provider_error(
                operation,
                "failed",
                detail.to_owned(),
                Some(cause.to_string()),
            )
        })
}

/// `GitLab` keeps a thread on the latest diff while its line survives, so older refs mean the
/// code moved.
fn is_outdated(thread: Option<&Value>, current: Option<&Value>) -> bool {
    matches!((thread, current), (Some(thread), Some(current)) if thread != current)
}

/// Optional endpoints may lose part of the activity, but an unusable CLI or account must reach
/// the caller so it can report authentication failures and pause a throttled host.
fn recover_read<A>(read: CliOutcome<A>, fallback: impl FnOnce() -> A) -> CliOutcome<A> {
    match read {
        Err(error) if !unusable(&error) => Ok(fallback()),
        read => read,
    }
}

/// `withListState`.
fn with_list_state(item: &mut Value, state: Option<&GitLabMergeRequestListState>) {
    let Some(state) = state else { return };
    if let Some(decision) = state.review_decision {
        item["reviewDecision"] = json!(decision);
    }
    item["checksState"] = json!(state.checks_state);
}

/// One merge request, as the provider's read operations name it.
#[derive(Clone, Copy)]
struct Reference<'a> {
    cwd: &'a str,
    host: &'a str,
    repository: &'a str,
    number: i64,
}

impl<'a> Reference<'a> {
    fn of(input: &'a ProviderRepositoryRef, number: i64) -> Self {
        Self {
            cwd: &input.cwd,
            host: &input.host,
            repository: &input.repository,
            number,
        }
    }

    fn input(self) -> MergeRequestInput<'a> {
        MergeRequestInput {
            cwd: self.cwd,
            host: Some(self.host),
            repository: self.repository,
            number: self.number,
        }
    }

    /// Keyed on the checkout as well: `glab` picks the host and the account to answer as from the
    /// checkout's remote and config, so two checkouts may read the same project as different
    /// people.
    fn detail_key(self) -> String {
        json!([self.cwd, self.repository, self.number, self.host]).to_string()
    }
}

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

pub struct GitLabPullRequestProvider {
    cli: Arc<GitLabPullRequestCli>,
    merge_request_details: LookupCache<CliOutcome<GitLabMergeRequestDetail>>,
    graphql_list_support: LookupCache<CliOutcome<bool>>,
    project_merge_capabilities: LookupCache<CliOutcome<Value>>,
}

/// `make`.
pub fn make(cli: Arc<GitLabPullRequestCli>, now: Clock) -> GitLabPullRequestProvider {
    GitLabPullRequestProvider {
        cli,
        merge_request_details: LookupCache::new(READ_CACHE_CAPACITY, now.clone(), |read| {
            if read.is_ok() {
                MERGE_REQUEST_DETAIL_TTL_MS
            } else {
                0
            }
        }),
        graphql_list_support: LookupCache::new(READ_CACHE_CAPACITY, now.clone(), |read| {
            if read.is_ok() {
                GRAPHQL_LIST_SUPPORT_TTL_MS
            } else {
                0
            }
        }),
        project_merge_capabilities: LookupCache::new(READ_CACHE_CAPACITY, now, |read| {
            if read.is_ok() {
                PROJECT_MERGE_CAPABILITIES_TTL_MS
            } else {
                0
            }
        }),
    }
}

impl GitLabPullRequestProvider {
    pub fn kind(&self) -> &'static str {
        KIND
    }

    async fn merge_request_detail(
        &self,
        reference: Reference<'_>,
    ) -> CliOutcome<GitLabMergeRequestDetail> {
        let cli = Arc::clone(&self.cli);
        let (cwd, host) = (reference.cwd.to_owned(), reference.host.to_owned());
        let (repository, number) = (reference.repository.to_owned(), reference.number);
        self.merge_request_details
            .get(reference.detail_key(), move || {
                async move {
                    let input = MergeRequestInput {
                        cwd: &cwd,
                        host: Some(&host),
                        repository: &repository,
                        number,
                    };
                    cli.get_merge_request_detail(input, true, true).await
                }
                .boxed()
            })
            .await
    }

    async fn graphql_supported(&self, cwd: &str, host: &str) -> CliOutcome<bool> {
        let cli = Arc::clone(&self.cli);
        let (owned_cwd, owned_host) = (cwd.to_owned(), host.to_owned());
        self.graphql_list_support
            .get(json!([cwd, host]).to_string(), move || {
                async move {
                    // A host whose version read fails keeps failing it; remember REST rather than
                    // ask each poll.
                    match cli
                        .supports_graphql_list(&owned_cwd, Some(&owned_host))
                        .await
                    {
                        Err(error) if !unusable(&error) => Ok(false),
                        read => read,
                    }
                }
                .boxed()
            })
            .await
    }

    async fn project_capabilities(&self, reference: Reference<'_>) -> CliOutcome<Value> {
        let cli = Arc::clone(&self.cli);
        let (cwd, host) = (reference.cwd.to_owned(), reference.host.to_owned());
        let repository = reference.repository.to_owned();
        let key = json!([reference.cwd, reference.repository, reference.host]).to_string();
        self.project_merge_capabilities
            .get(key, move || {
                async move {
                    let read = cli
                        .get_project_merge_capabilities(&cwd, Some(&host), &repository)
                        .await?;
                    Ok(json!(read))
                }
                .boxed()
            })
            .await
    }

    // Dropped on both sides, as the service does with its own reads: a read that starts while the
    // write is in flight must not outlive it.
    async fn writing<A>(
        &self,
        operation: &str,
        reference: Reference<'_>,
        write: impl Future<Output = CliOutcome<A>>,
    ) -> Outcome<A> {
        let after = Invalidate {
            cache: &self.merge_request_details,
            key: reference.detail_key(),
        };
        self.merge_request_details.invalidate(&after.key);
        write.await.map_err(fail(operation))
    }

    // The rows were already read, so even a rate limit only leaves their states unknown.
    async fn list_states(
        &self,
        cwd: &str,
        host: &str,
        repository: &str,
        numbers: &[i64],
    ) -> indexmap::IndexMap<i64, GitLabMergeRequestListState> {
        self.cli
            .get_list_states(cwd, Some(host), repository, numbers)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    repository,
                    reason = %error,
                    "GitLab merge request approval and pipeline read failed"
                );
                Default::default()
            })
    }

    /// Adds the merge train car of an armed merge request on a project that has merge trains on.
    async fn with_merge_train(
        &self,
        reference: Reference<'_>,
        mut detail: Value,
        merge_trains_enabled: Option<bool>,
    ) -> Value {
        if detail["state"] != "open" || detail["autoMergeEnabled"] != json!(true) {
            return detail;
        }
        let enabled = match merge_trains_enabled {
            Some(enabled) => enabled,
            None => self
                .project_capabilities(reference)
                .await
                .ok()
                .and_then(|capabilities| capabilities["mergeTrainsEnabled"].as_bool())
                .unwrap_or(false),
        };
        if !enabled {
            return detail;
        }
        let Some(branch) = detail["baseBranch"].as_str().map(str::to_owned) else {
            return detail;
        };
        if let Ok(Some(entry)) = self
            .cli
            .get_merge_train_entry(reference.input(), &branch)
            .await
        {
            detail["mergeQueue"] = entry;
            detail["autoMergeEnabled"] = json!(true);
        }
        detail
    }

    /// REST omits line counts; the CLI recovers optional stats failures per batch.
    async fn merge_request_with_stats(
        &self,
        reference: Reference<'_>,
        detail: impl Future<Output = CliOutcome<GitLabMergeRequestDetail>>,
    ) -> CliOutcome<GitLabMergeRequestDetail> {
        let changes = [(reference.repository.to_owned(), reference.number)];
        let (mut merge_request, stats) = futures::try_join!(
            detail,
            self.cli
                .list_merge_request_stats(reference.cwd, Some(reference.host), &changes)
        )?;
        if let Some(stat) = stats.first() {
            merge_request.list_item.additions = stat.additions;
            merge_request.list_item.deletions = stat.deletions;
        }
        Ok(merge_request)
    }

    pub async fn get_viewer(&self, cwd: &str, host: Option<&str>) -> Outcome<String> {
        self.cli
            .get_viewer_username(cwd, host)
            .await
            .map_err(fail("getViewer"))
    }

    pub async fn list_change_requests(
        &self,
        input: &ListChangeRequestsInput,
    ) -> Outcome<ProviderChangeRequestPage> {
        let page = self.list_change_requests_json(input).await?;
        contract("listChangeRequests", &page)
    }

    /// As Node answers it: a state that was read and is `null` is there, one that was not is absent.
    pub async fn list_change_requests_json(
        &self,
        input: &ListChangeRequestsInput,
    ) -> Outcome<Value> {
        const OPERATION: &str = "listChangeRequests";
        let ProviderRepositoryRef {
            cwd,
            repository,
            host,
        } = &input.repository;
        // Without a known version the REST list still answers, only with fewer filters.
        let graphql = self.graphql_supported(cwd, host).await.unwrap_or(false);
        let batch = self
            .cli
            .list_merge_requests(ListMergeRequestsInput {
                page: ListPageInput {
                    cwd,
                    host: Some(host),
                    repository,
                    state: &input.state,
                    involvement: input.involvement,
                    viewer: &input.viewer,
                    limit: input.limit,
                    query: input.query.as_deref(),
                    cursor: input.cursor.as_ref(),
                    filters: input.filters.as_ref(),
                },
                graphql,
            })
            .await
            .map_err(fail(OPERATION))?;
        let states = match batch.list_states {
            Some(carried) => carried,
            None => {
                let numbers: Vec<i64> = batch.items.iter().map(|item| item.number).collect();
                self.list_states(cwd, host, repository, &numbers).await
            }
        };
        let items = (batch.items.iter())
            .map(|item| {
                let mut row = contract::<Value>(OPERATION, item)?;
                with_list_state(&mut row, states.get(&item.number));
                Ok(row)
            })
            .collect::<Outcome<Vec<_>>>()?;
        let mut page = json!({
            "items": items,
            "truncated": batch.truncated,
            "cursorAdvance": batch.cursor_advance,
            "continues": true,
        });
        if let Some(after) = batch.resume_after {
            page["resumeAfter"] = json!(after);
        }
        Ok(page)
    }

    pub async fn get_file_stats(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<ProviderFileStats> {
        let stats = self
            .cli
            .get_merge_request_file_stats(Reference::of(input, number).input())
            .await
            .map_err(fail("getFileStats"))?;
        Ok(ProviderFileStats {
            files: (stats.files.into_iter())
                .map(|file| ProviderFileStat {
                    path: file.path,
                    additions: file.additions,
                    deletions: file.deletions,
                })
                .collect(),
            truncated: stats.truncated,
        })
    }

    pub async fn list_change_request_stats(
        &self,
        cwd: &str,
        host: &str,
        change_requests: &[(String, i64)],
    ) -> Outcome<Vec<ProviderChangeRequestStat>> {
        let stats = self
            .cli
            .list_merge_request_stats(cwd, Some(host), change_requests)
            .await
            .map_err(fail("listChangeRequestStats"))?;
        Ok((stats.into_iter())
            .map(|stat| ProviderChangeRequestStat {
                repository: stat.repository,
                number: stat.number,
                additions: stat.additions,
                deletions: stat.deletions,
            })
            .collect())
    }

    pub async fn get_change_request_checks(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<PullRequestChecks> {
        const OPERATION: &str = "getChangeRequestChecks";
        let detail = self
            .merge_request_detail(Reference::of(input, number))
            .await
            .map_err(fail(OPERATION))?;
        contract(
            OPERATION,
            &json!({ "state": detail.list_item.state, "checks": detail.checks }),
        )
    }

    pub async fn get_check_logs(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
        tail_lines: usize,
    ) -> Outcome<Vec<ProviderCheckLog>> {
        self.cli
            .read_check_logs(&input.cwd, Some(input.host.as_str()), checks, tail_lines)
            .await
            .map_err(fail("getCheckLogs"))
    }

    pub async fn rerun_checks(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
    ) -> Outcome<Vec<ProviderCheckRerun>> {
        self.cli
            .rerun_checks(&input.cwd, Some(input.host.as_str()), checks)
            .await
            .map_err(fail("rerunChecks"))
    }

    /// Merge settings only affect the detail panel's actions. The preview's `projectId` and
    /// `repository` are the service's to fill in.
    pub async fn get_change_request_preview(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<PullRequestPreview> {
        const OPERATION: &str = "getChangeRequestPreview";
        let reference = Reference::of(input, number);
        let detail = self
            .cli
            .get_merge_request_detail(reference.input(), true, false)
            .await
            .map_err(fail(OPERATION))?;
        let mut preview = contract::<Value>(OPERATION, &detail)?;
        preview["projectId"] = json!("");
        preview["repository"] = json!(input.repository);
        contract(OPERATION, &preview)
    }

    pub async fn get_change_request_summary(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<ProviderChangeRequestSummary> {
        let summary = self.get_change_request_summary_json(input, number).await?;
        contract("getChangeRequestSummary", &summary)
    }

    /// As Node answers it, with every `null`.
    pub async fn get_change_request_summary_json(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<Value> {
        const OPERATION: &str = "getChangeRequestSummary";
        let reference = Reference::of(input, number);
        let numbers = [number];
        let (merge_request, states) = futures::join!(
            self.merge_request_with_stats(
                reference,
                self.cli
                    .get_merge_request_detail(reference.input(), true, false),
            ),
            self.list_states(&input.cwd, &input.host, &input.repository, &numbers)
        );
        let mut summary = contract::<Value>(OPERATION, &merge_request.map_err(fail(OPERATION))?)?;
        with_list_state(&mut summary, states.get(&number));
        Ok(summary)
    }

    pub async fn get_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<ProviderChangeRequestDetail> {
        let detail = self.get_change_request_json(input, number).await?;
        contract("getChangeRequest", &detail)
    }

    /// As Node answers it, with every `null`.
    pub async fn get_change_request_json(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<Value> {
        const OPERATION: &str = "getChangeRequest";
        let reference = Reference::of(input, number);
        let (merge_request, merge_capabilities) = futures::try_join!(
            self.merge_request_with_stats(reference, self.merge_request_detail(reference)),
            self.project_capabilities(reference)
        )
        .map_err(fail(OPERATION))?;
        let mut detail = contract::<Value>(OPERATION, &merge_request)?;
        let merge_trains_enabled = merge_capabilities["mergeTrainsEnabled"].as_bool();
        let mut capabilities = merge_capabilities;
        if let Some(fields) = capabilities.as_object_mut() {
            fields.remove("mergeTrainsEnabled");
        }
        detail["mergeCapabilities"] = capabilities;
        detail = self
            .with_merge_train(reference, detail, merge_trains_enabled)
            .await;
        detail["viewerPermissions"] = json!(git_lab_viewer_permissions((&merge_request).into()));
        // Missing divergence counts mean unknown, not up to date.
        detail["baseComparison"] = json!(match merge_request.diverged_commits {
            None => "unknown",
            Some(count) if count > 0 => "behind",
            Some(_) => "up-to-date",
        });
        if let Some(count) = merge_request.diverged_commits {
            detail["behindBy"] = json!(count);
        }
        Ok(detail)
    }

    pub async fn get_change_request_watch_fingerprint(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<Option<ProviderChangeRequestWatchFingerprint>> {
        const OPERATION: &str = "getChangeRequestWatchFingerprint";
        let read = self
            .cli
            .get_merge_request_watch_fingerprint(Reference::of(input, number).input())
            .await
            .map_err(fail(OPERATION))?;
        contract(OPERATION, &read)
    }

    pub async fn get_change_request_activity(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<ProviderChangeRequestActivity> {
        const OPERATION: &str = "getChangeRequestActivity";
        let reference = Reference::of(input, number);
        let notes = async {
            let read = self.cli.list_notes(reference.input()).await;
            recover_read(read.map(|read| (read.comments, read.truncated)), || {
                (Vec::new(), true)
            })
        };
        let commits =
            async { recover_read(self.cli.list_commits(reference.input()).await, Vec::new) };
        let discussions = async {
            let read = self.cli.list_discussions(reference.input()).await;
            recover_read(read.map(Some), || None)
        };
        let awards = async {
            let read = self.cli.list_reactions(reference.input()).await;
            recover_read(read.map(Some), || None)
        };
        // Fresh, not the cached detail: refs from before a push would mark every thread outdated.
        let detail = async {
            let read = self
                .cli
                .get_merge_request_detail(reference.input(), false, true)
                .await;
            recover_read(read.map(Some), || None)
        };
        let ((comments, notes_truncated), commits, discussions, awards, detail) =
            futures::try_join!(notes, commits, discussions, awards, detail)
                .map_err(fail(OPERATION))?;

        let note_url = |id: &str| {
            json!(
                detail
                    .as_ref()
                    .map(|detail| format!("{}#note_{id}", detail.list_item.url))
            )
        };
        let bot_logins: Vec<String> = (awards.iter())
            .flat_map(|awards| awards.bot_logins.iter())
            .map(|login| login.to_lowercase())
            .collect();
        // What TS spreads over a note, whether it sits in the conversation or in a thread.
        let note_details = |comment: &mut Value| {
            let id = comment["id"].as_str().unwrap_or_default().to_owned();
            if let Some(edited_at) =
                (awards.as_ref()).and_then(|awards| awards.edited_at_by_note_id.get(&id))
            {
                comment["editedAt"] = json!(edited_at);
            }
            let is_bot = (comment["author"]["login"].as_str())
                .is_some_and(|login| bot_logins.contains(&login.to_lowercase()));
            if is_bot {
                comment["author"]["isBot"] = json!(true);
            }
            comment["url"] = note_url(&id);
            comment["reactions"] = (awards.as_ref())
                .and_then(|awards| awards.reactions_by_note_id.get(&id))
                .map_or_else(|| json!([]), |reactions| json!(reactions));
        };

        let findings: &[String] = discussions
            .as_ref()
            .map_or(&[], |read| &read.overview_finding_ids);
        let comment_count = comments.len();
        let comments = (comments.iter())
            .map(|comment| {
                let mut comment = contract::<Value>(OPERATION, comment)?;
                let finding = comment["id"]
                    .as_str()
                    .is_some_and(|id| findings.iter().any(|found| found == id));
                if finding {
                    comment["kind"] = json!("review-comment");
                }
                note_details(&mut comment);
                Ok(comment)
            })
            .collect::<Outcome<Vec<Value>>>()?;

        let current = match detail.as_ref().and_then(|detail| detail.diff_refs.as_ref()) {
            Some(refs) => Some(contract::<Value>(OPERATION, refs)?),
            None => None,
        };
        let mut review_threads = Vec::new();
        let mut overview_threads = Vec::new();
        for read in discussions.iter() {
            for thread in &read.threads {
                let (target, value, id) = match thread {
                    PullRequestConversationThread::Review(thread) => (
                        &mut review_threads,
                        contract::<Value>(OPERATION, thread)?,
                        Some(&thread.id),
                    ),
                    PullRequestConversationThread::Overview(thread) => (
                        &mut overview_threads,
                        contract::<Value>(OPERATION, thread)?,
                        None,
                    ),
                };
                let mut value = value;
                if let Some(notes) = value["comments"].as_array_mut() {
                    notes.iter_mut().for_each(&note_details);
                }
                if let Some(id) = id {
                    let anchored = match read.diff_refs_by_thread_id.get(id) {
                        Some(refs) => Some(contract::<Value>(OPERATION, refs)?),
                        None => None,
                    };
                    value["isOutdated"] = json!(is_outdated(anchored.as_ref(), current.as_ref()));
                }
                target.push(value);
            }
        }
        let discussions_truncated = discussions.as_ref().is_none_or(|read| read.truncated);
        let activity = json!({
            "reactions": awards.as_ref().map_or_else(|| json!([]), |awards| json!(awards.reactions)),
            "comments": comments,
            "commentCount": comment_count,
            "commentsTruncated": notes_truncated || discussions_truncated,
            "reviewThreads": review_threads,
            "overviewThreads": overview_threads,
            "commits": contract::<Value>(OPERATION, &commits)?,
        });
        contract(OPERATION, &activity)
    }

    /// Straight from the host, never the shared read: this is what a write is refused or let
    /// through on, and access granted or withdrawn within the minute must count.
    pub async fn get_viewer_permissions(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<PullRequestViewerPermissions> {
        let detail = self
            .cli
            .get_merge_request_detail(Reference::of(input, number).input(), false, true)
            .await
            .map_err(fail("getViewerPermissions"))?;
        Ok(git_lab_viewer_permissions((&detail).into()))
    }

    /// `forgetChangeRequestReads`; a scope names a repository and possibly one number in it.
    pub fn forget_change_request_reads(&self, repository: Option<&str>, number: Option<i64>) {
        let Some(repository) = repository else {
            self.merge_request_details.invalidate_all();
            return;
        };
        let wanted = repository.to_lowercase();
        self.merge_request_details.invalidate_where(|key| {
            let Ok((_, repository, found, _)) =
                serde_json::from_str::<(String, String, i64, String)>(key)
            else {
                return false;
            };
            repository.to_lowercase() == wanted && number.is_none_or(|number| number == found)
        });
    }

    pub async fn get_diff(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        cursor: Option<&str>,
        commit: Option<&str>,
        path: Option<&str>,
    ) -> Outcome<ProviderDiffSlice> {
        let slice = self
            .cli
            .get_merge_request_diff(DiffInput {
                target: Reference::of(input, number).input(),
                commit,
                cursor,
                path,
            })
            .await
            .map_err(fail("getDiff"))?;
        Ok(ProviderDiffSlice {
            patch: slice.patch,
            truncated: slice.truncated,
            next_cursor: slice.next_cursor,
            omitted_file_stats: slice.omitted_file_stats,
            withheld_files_readable: slice.withheld_files_readable,
        })
    }

    pub async fn get_diff_file_contents(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        commit: Option<&str>,
        change_type: &str,
        old_path: &str,
        new_path: &str,
    ) -> Outcome<ProviderDiffFileContents> {
        let contents = self
            .cli
            .get_merge_request_diff_file_contents(DiffFileContentsInput {
                target: Reference::of(input, number).input(),
                commit,
                change_type,
                old_path,
                new_path,
            })
            .await
            .map_err(fail("getDiffFileContents"))?;
        Ok(ProviderDiffFileContents {
            old_contents: contents.old_contents,
            new_contents: contents.new_contents,
        })
    }

    pub async fn get_file_revisions(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        paths: &[String],
    ) -> Outcome<ProviderFileRevisions> {
        let revisions = self
            .cli
            .get_file_revisions(Reference::of(input, number).input(), paths)
            .await
            .map_err(fail("getFileRevisions"))?;
        Ok(ProviderFileRevisions {
            revisions: revisions.into_iter().collect(),
            complete: None,
        })
    }

    /// MR reviewers are users; groups belong to approval rules.
    pub async fn list_reviewer_candidates(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        query: Option<&str>,
    ) -> Outcome<PullRequestReviewerCandidateList> {
        const OPERATION: &str = "listReviewerCandidates";
        let read = self
            .cli
            .list_reviewer_candidates(Reference::of(input, number).input(), query)
            .await
            .map_err(fail(OPERATION))?;
        Ok(PullRequestReviewerCandidateList {
            candidates: contract(OPERATION, &read.candidates)?,
            truncated: read.truncated,
        })
    }

    pub async fn list_label_candidates(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<PullRequestLabelCandidateList> {
        const OPERATION: &str = "listLabelCandidates";
        let read = self
            .cli
            .list_label_candidates(Reference::of(input, number).input())
            .await
            .map_err(fail(OPERATION))?;
        contract(OPERATION, &read)
    }

    pub async fn set_labels(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        labels: &[String],
        applied: bool,
    ) -> Outcome<()> {
        let reference = Reference::of(input, number);
        let write = self.cli.set_labels(reference.input(), labels, applied);
        self.writing("setLabels", reference, write).await
    }

    pub async fn list_repository_labels(
        &self,
        input: &ProviderRepositoryRef,
        query: Option<&str>,
    ) -> Outcome<ProviderFilterOptionPage<PullRequestLabel>> {
        let read = self
            .cli
            .list_project_labels(&input.cwd, Some(&input.host), &input.repository, query)
            .await
            .map_err(fail("listRepositoryLabels"))?;
        Ok(ProviderFilterOptionPage {
            items: (read.items.into_iter())
                .map(|label| PullRequestLabel {
                    name: label.name,
                    color: label.color,
                    description: None,
                })
                .collect(),
            truncated: read.truncated,
        })
    }

    pub async fn search_repository_authors(
        &self,
        input: &ProviderRepositoryRef,
        query: Option<&str>,
    ) -> Outcome<ProviderFilterOptionPage<PullRequestActor>> {
        let read = self
            .cli
            .list_project_users(&input.cwd, Some(&input.host), &input.repository, query)
            .await
            .map_err(fail("searchRepositoryAuthors"))?;
        Ok(ProviderFilterOptionPage {
            items: (read.items.into_iter())
                .map(|user| PullRequestActor {
                    is_bot: None,
                    login: user.login,
                    name: user.name,
                    avatar_url: user.avatar_url,
                })
                .collect(),
            truncated: read.truncated,
        })
    }

    pub async fn search_repository_references(
        &self,
        input: &ProviderRepositoryRef,
        query: Option<&str>,
        sigil: Option<PullRequestReferenceSigil>,
    ) -> Outcome<ProviderFilterOptionPage<PullRequestReferenceCandidate>> {
        const OPERATION: &str = "searchRepositoryReferences";
        let read = self
            .cli
            .search_project_references(
                &input.cwd,
                Some(&input.host),
                &input.repository,
                query,
                sigil,
            )
            .await
            .map_err(fail(OPERATION))?;
        Ok(ProviderFilterOptionPage {
            items: contract(OPERATION, &read.items)?,
            truncated: read.truncated,
        })
    }

    /// `reviewers` are the ids of the reviewers named.
    pub async fn set_reviewer_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        reviewers: &[String],
        requested: bool,
    ) -> Outcome<()> {
        let reference = Reference::of(input, number);
        let ids: Vec<&str> = reviewers.iter().map(String::as_str).collect();
        let write = self
            .cli
            .set_reviewer_request(reference.input(), &ids, requested);
        self.writing("setReviewerRequest", reference, write).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_action(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        action: PullRequestAction,
        merge_method: Option<PullRequestMergeMethod>,
        remove_agent_credits_on_merge: bool,
        expected_head_sha: Option<&str>,
    ) -> Outcome<Option<ProviderChangeRequestSummary>> {
        let summary = self
            .run_action_json(
                input,
                number,
                action,
                merge_method,
                remove_agent_credits_on_merge,
                expected_head_sha,
            )
            .await?;
        contract("runAction", &summary)
    }

    /// As Node answers it, with every `null`; `null` itself where GitLab says nothing back.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_action_json(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        action: PullRequestAction,
        merge_method: Option<PullRequestMergeMethod>,
        remove_agent_credits_on_merge: bool,
        expected_head_sha: Option<&str>,
    ) -> Outcome<Value> {
        const OPERATION: &str = "runAction";
        let reference = Reference::of(input, number);
        let merge_trains_enabled = if action == PullRequestAction::Merge {
            let key = json!([reference.cwd, reference.repository, reference.host]).to_string();
            self.project_merge_capabilities.invalidate(&key);
            self.project_capabilities(reference)
                .await
                .ok()
                .and_then(|capabilities| capabilities["mergeTrainsEnabled"].as_bool())
                .unwrap_or(false)
        } else {
            false
        };
        let write = self.cli.run_merge_request_action(ActionInput {
            target: reference.input(),
            action,
            merge_method,
            merge_trains_enabled,
            expected_head_sha,
            remove_agent_credits_on_merge,
        });
        let summary = self.writing(OPERATION, reference, write).await?;
        if let Some(detail) = summary {
            let mut summary = contract::<Value>(OPERATION, &detail)?;
            // GitLab leaves the counts out of this reply, so the decoder's zeros are guesses.
            if let Some(fields) = summary.as_object_mut() {
                for guess in ["additions", "deletions", "changedFiles"] {
                    fields.remove(guess);
                }
            }
            return Ok(summary);
        }
        if action == PullRequestAction::Merge
            && merge_trains_enabled
            && let Ok(detail) = self
                .cli
                .get_merge_request_detail(reference.input(), false, false)
                .await
        {
            let mut summary = contract::<Value>(OPERATION, &detail)?;
            summary = self.with_merge_train(reference, summary, Some(true)).await;
            if let Some(fields) = summary.as_object_mut() {
                for guess in ["additions", "deletions", "changedFiles"] {
                    fields.remove(guess);
                }
            }
            return Ok(summary);
        }
        Ok(Value::Null)
    }

    pub async fn update_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        maintainer_can_modify: Option<bool>,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Outcome<()> {
        let reference = Reference::of(input, number);
        let write =
            self.cli
                .update_merge_request(reference.input(), title, body, maintainer_can_modify);
        self.writing("updateChangeRequest", reference, write).await
    }

    pub async fn comment(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        body: &str,
    ) -> Outcome<()> {
        let reference = Reference::of(input, number);
        let write = self.cli.comment_on_merge_request(reference.input(), body);
        self.writing("comment", reference, write).await
    }

    pub async fn update_comment(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        comment_id: &str,
        body: &str,
    ) -> Outcome<()> {
        let reference = Reference::of(input, number);
        let write = self.cli.update_note(reference.input(), comment_id, body);
        self.writing("updateComment", reference, write).await
    }

    pub async fn submit_review(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        verdict: PullRequestReviewVerdict,
        body: &str,
        comments: &[PullRequestReviewCommentDraft],
        expected_head_sha: Option<&str>,
    ) -> Outcome<()> {
        let reference = Reference::of(input, number);
        let write = self.cli.submit_review(SubmitReviewInput {
            target: reference.input(),
            verdict,
            body,
            comments,
            expected_head_sha,
        });
        self.writing("submitReview", reference, write).await
    }

    pub async fn reply_to_thread(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        body: &str,
    ) -> Outcome<()> {
        let reference = Reference::of(input, number);
        let write = self
            .cli
            .reply_to_discussion(reference.input(), thread_id, body);
        self.writing("replyToThread", reference, write).await
    }

    pub async fn set_reaction(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        subject_id: Option<&str>,
        content: crate::server_pull_request_provider::provider_diff_file_contents::PullRequestReactionContent,
        reacted: bool,
    ) -> Outcome<()> {
        const OPERATION: &str = "setReaction";
        let reference = Reference::of(input, number);
        let content = contract(OPERATION, &content)?;
        let write = self
            .cli
            .set_reaction(reference.input(), subject_id, content, reacted);
        self.writing(OPERATION, reference, write).await
    }

    pub async fn set_thread_resolution(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        resolved: bool,
    ) -> Outcome<()> {
        let reference = Reference::of(input, number);
        let write = self
            .cli
            .set_discussion_resolution(reference.input(), thread_id, resolved);
        self.writing("setThreadResolution", reference, write).await
    }
}

/// Drops a cached read when a write ends, however it ends.
struct Invalidate<'a> {
    cache: &'a LookupCache<CliOutcome<GitLabMergeRequestDetail>>,
    key: String,
}

impl Drop for Invalidate<'_> {
    fn drop(&mut self) {
        self.cache.invalidate(&self.key);
    }
}

#[cfg(test)]
mod tests;
