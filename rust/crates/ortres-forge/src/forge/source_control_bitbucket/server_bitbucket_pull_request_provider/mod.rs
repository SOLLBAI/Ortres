//! Port of `packages/source-control-bitbucket/src/server/BitbucketPullRequestProvider.ts`.
//!
//! `PullRequestProviderApi` in Rust is synchronous and the API is not, so, as for the other
//! hosts, the operations are inherent methods.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use futures::try_join;
use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::js_text::{js_trim, locale_compare};
use regex::Regex;
use serde_json::Value;

use crate::forge::source_control_bitbucket::server_bitbucket_api::{
    BitbucketApiError, bitbucket_serves_host,
};
use crate::forge::source_control_bitbucket::server_bitbucket_api::origin_of::BitbucketRequestContext;
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_api::{
    BitbucketCommentList, BitbucketPullRequestApi, BitbucketPullRequestApiError, CommentInput,
    CommentOnCommentInput, GetFileRevisionsInput, GetPullRequestDiffInput, ListPullRequestsInput,
    MAX_STEP_LOGS, PipelineInput, PipelineRerunInput, PipelineStepLogInput, PipelineUuidInput,
    PullRequestInput, RepositoryInput, RunActionInput, SetCommentResolutionInput,
    SetReviewerRequestInput, SubmitReviewInput, UpdateChangeRequestInput, repository_segments,
};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::{
    self as bitbucket_json, BitbucketPullRequest,
};
use crate::forge::source_control_bitbucket::server_bitbucket_pull_request_json::decode_pipeline_json::BitbucketPipeline;
use crate::forge::source_control_bitbucket::server_bitbucket_source_control_provider::RequestContext;
use crate::forge::source_control_bitbucket::shared_definition::KIND;
use crate::server_pull_request_checks;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderCheckLog, ProviderCheckReference, ProviderCheckRerun, ProviderFileRevisions,
    ProviderRepositoryRef, PullRequestAction, PullRequestCapabilities, PullRequestChecks,
    PullRequestEditCapabilities, PullRequestListFilters, PullRequestListState,
    PullRequestMergeMethod, PullRequestPreview, PullRequestReviewCapabilities,
    PullRequestReviewCommentDraft, PullRequestReviewVerdict, PullRequestReviewerCandidateList,
    PullRequestReviewerCapabilities, UnavailableRequirement,
};
use crate::server_pull_request_provider::{
    ProviderChangeRequest, ProviderChangeRequestActivity, ProviderChangeRequestDetail,
    ProviderChangeRequestPage, ProviderChangeRequestSummary, ProviderDiffSlice, ProviderListCursor,
    PullRequestActor, PullRequestCheck, PullRequestComment, PullRequestMergeCapabilities,
    PullRequestProviderError, PullRequestProviderFailure, PullRequestViewerPermissions,
    tail_log_lines,
};

type Outcome<A> = Result<A, PullRequestProviderError>;
type ApiOutcome<A> = Result<A, BitbucketPullRequestApiError>;

/// `CAPABILITIES`; the actions are `definition.changeRequestActions`, in its order.
pub fn capabilities() -> PullRequestCapabilities {
    PullRequestCapabilities {
        diff: true,
        comment: true,
        actions: vec![PullRequestAction::Merge, PullRequestAction::Close],
        merge_methods: vec![
            PullRequestMergeMethod::Merge,
            PullRequestMergeMethod::Squash,
            PullRequestMergeMethod::Rebase,
        ],
        delete_branch: None,
        update_methods: None,
        search: true,
        reactions: Some(false),
        // Bitbucket PR properties are shared, not per-reader viewed marks.
        viewed_files: Some("environment".to_owned()),
        review: PullRequestReviewCapabilities {
            inline_comment: true,
            range_comment: None,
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
            search_candidates: Some(false),
        },
        edit: Some(PullRequestEditCapabilities {
            change_request: true,
            comment: true,
            maintainer_edits: None,
        }),
        stacks: None,
        stack_actions: None,
        stack_auto_merge: None,
        labels: None,
        mentions: Some(false),
        reference_sigils: Some(Vec::new()),
        checks_always_report: None,
        withheld_file_diff: None,
    }
}

/// `UNAVAILABLE_REQUIREMENT`.
pub fn unavailable_requirement() -> UnavailableRequirement {
    UnavailableRequirement {
        missing: Some("Bitbucket needs API credentials on the server. Add them in Settings → Source control & issues.".to_owned()),
        unauthenticated: Some("Bitbucket rejected the configured credentials. Check them in Settings → Source control & issues.".to_owned()),
    }
}

/// Bitbucket lets the author of a pull request decline their own with no more than read access,
/// and the permission response says nothing about who opened this one, so withholding the control
/// from the one person entitled to it is the worse of the two mistakes.
pub fn bitbucket_viewer_permissions(can_write: bool) -> PullRequestViewerPermissions {
    let strings = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
    PullRequestViewerPermissions {
        stack_rebase: None,
        actions: strings(if can_write {
            &["merge", "close"]
        } else {
            &["close"]
        }),
        comment: true,
        resolve: true,
        verdicts: strings(&["comment", "approve", "request-changes"]),
        request_reviewers: true,
        update_methods: None,
        labels: None,
        edit_change_request: None,
        maintainer_edits: None,
    }
}

pub fn bitbucket_provider_failure(
    error: &BitbucketPullRequestApiError,
) -> PullRequestProviderFailure {
    use BitbucketApiError::{
        BitbucketResponseBodyReadError, BitbucketResponseError, SettingsSecretUnresolvedError,
        SourceControlRateLimitPausedError,
    };
    let BitbucketPullRequestApiError::BitbucketApiError(error) = error else {
        return failure("failed", None);
    };
    match error {
        BitbucketResponseError { status: 401, .. } | SettingsSecretUnresolvedError(_) => {
            failure("unauthenticated", None)
        }
        SourceControlRateLimitPausedError(paused) => {
            failure("rate-limited", Some(paused.retry_at as f64))
        }
        BitbucketResponseError {
            status: 429,
            retry_at,
            ..
        }
        | BitbucketResponseBodyReadError {
            status: 429,
            retry_at,
            ..
        } => failure("rate-limited", *retry_at),
        BitbucketResponseError { status: 404, .. }
        | BitbucketResponseBodyReadError { status: 404, .. } => failure("not-found", None),
        _ => failure("failed", None),
    }
}

fn failure(reason: &str, retry_at: Option<f64>) -> PullRequestProviderFailure {
    PullRequestProviderFailure {
        reason: reason.to_owned(),
        retry_at,
        access_hint: None,
    }
}

fn fail(
    operation: &'static str,
) -> impl Fn(BitbucketPullRequestApiError) -> PullRequestProviderError {
    move |error| {
        let failure = bitbucket_provider_failure(&error);
        PullRequestProviderError {
            provider: KIND.to_owned(),
            operation: operation.to_owned(),
            reason: failure.reason,
            // The detail of an unresolved settings secret is its message.
            detail: error.detail(),
            retry_at: failure.retry_at,
            access_hint: failure.access_hint,
            cause: Some(error.message()),
        }
    }
}

/// An optional read falls back, except where Bitbucket asked for a pause or a saved secret could
/// not be read: those hold for every other read too.
fn recover_read<A>(read: ApiOutcome<A>, fallback: A) -> ApiOutcome<A> {
    use BitbucketApiError::{
        BitbucketResponseBodyReadError, BitbucketResponseError, SettingsSecretUnresolvedError,
        SourceControlRateLimitPausedError,
    };
    match read {
        Err(BitbucketPullRequestApiError::BitbucketApiError(
            error @ (BitbucketResponseError { status: 429, .. }
            | BitbucketResponseBodyReadError { status: 429, .. }
            | SourceControlRateLimitPausedError(_)
            | SettingsSecretUnresolvedError(_)),
        )) => Err(error.into()),
        Err(_) => Ok(fallback),
        answer => answer,
    }
}

const PIPELINE_RESULT_ORIGIN: &str = "bitbucket.org";
/// Bitbucket links a run by its path, or in the fragment of `addon/pipelines/home`.
static PIPELINE_RESULT_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^/([^/]+)/([^/]+)/(?:pipelines|addon/pipelines/home#!)/results/([1-9]\d*)(?:[/#]|$)",
    )
    .unwrap_or_else(|_| match Regex::new("$^") {
        Ok(regex) => regex,
        Err(_) => std::process::abort(),
    })
});
const NOT_A_PIPELINE: &str =
    "This check does not link to a Bitbucket Pipelines run in this repository.";
const NO_STEP_LOG: &str = "Bitbucket holds no log for this step.";
const PIPELINES_READ_DENIED: &str = "Your Bitbucket token can't read Pipelines. Use an API token with the read:pipeline:bitbucket scope, or an access token with Pipelines read access.";
const PIPELINES_WRITE_DENIED: &str = "Your Bitbucket token can't run Pipelines. Use an API token with the write:pipeline:bitbucket scope, or an access token with Pipelines write access.";

#[derive(Debug, Clone)]
struct PipelineRun {
    key: String,
    build_number: String,
    /// The commit the check's status is on.
    commit: String,
}

#[derive(Debug, Clone)]
struct CheckLogData {
    log: Option<String>,
    truncated: bool,
    detail: Option<String>,
}

fn no_log(detail: String) -> CheckLogData {
    CheckLogData {
        log: None,
        truncated: false,
        detail: Some(detail),
    }
}

/// The pipeline a check links to, when the link stays in this repository.
fn pipeline_run_of(
    check: &ProviderCheckReference,
    workspace: &str,
    slug: &str,
) -> Option<PipelineRun> {
    let commit = check.native_id.as_deref()?;
    let link = reqwest::Url::parse(check.url.as_deref()?).ok()?;
    if link.scheme() != "https" || link.host_str() != Some(PIPELINE_RESULT_ORIGIN) {
        return None;
    }
    let combined = match link.fragment() {
        Some(fragment) => format!("{}#{}", link.path(), fragment),
        None => link.path().to_owned(),
    };
    let captures = PIPELINE_RESULT_LINK.captures(&combined)?;
    let link_workspace = captures.get(1)?.as_str();
    let link_slug = captures.get(2)?.as_str();
    let build_number = captures.get(3)?.as_str();
    if !link_workspace.eq_ignore_ascii_case(workspace) || !link_slug.eq_ignore_ascii_case(slug) {
        return None;
    }
    Some(PipelineRun {
        key: format!("{build_number}:{commit}"),
        build_number: build_number.to_owned(),
        commit: commit.to_owned(),
    })
}

/// Sign-in and rate-limit failures fail the call; the rest are this check's.
fn or_check_detail<T>(
    read: ApiOutcome<T>,
    denied: &str,
    not_found: &str,
) -> ApiOutcome<Result<T, String>> {
    let error = match read {
        Ok(value) => return Ok(Ok(value)),
        Err(error) => error,
    };
    let propagate = matches!(
        &error,
        BitbucketPullRequestApiError::BitbucketApiError(api_error)
            if matches!(
                api_error,
                BitbucketApiError::BitbucketResponseError { status: 429, .. }
                    | BitbucketApiError::BitbucketResponseBodyReadError { status: 429, .. }
                    | BitbucketApiError::SourceControlRateLimitPausedError(_)
                    | BitbucketApiError::SettingsSecretUnresolvedError(_)
            )
    );
    if propagate {
        return Err(error);
    }
    let detail = match &error {
        BitbucketPullRequestApiError::BitbucketApiError(
            BitbucketApiError::BitbucketResponseError { status: 403, .. },
        ) => denied.to_owned(),
        BitbucketPullRequestApiError::BitbucketApiError(
            BitbucketApiError::BitbucketResponseError { status: 404, .. }
            | BitbucketApiError::BitbucketResponseBodyReadError { status: 404, .. },
        ) => not_found.to_owned(),
        _ => error.detail(),
    };
    Ok(Err(detail))
}

/// `resolvePullRequestAuthorFilter` from the contracts, which `ortres-types` does not carry.
fn resolve_pull_request_author_filter(author: &str, viewer: &str) -> String {
    let trimmed = js_trim(author);
    let is_me = trimmed.eq_ignore_ascii_case("me") || trimmed.eq_ignore_ascii_case("@me");
    if !is_me || js_trim(viewer).is_empty() {
        trimmed.to_owned()
    } else {
        viewer.to_owned()
    }
}

fn actor(actor: bitbucket_json::PullRequestActor) -> PullRequestActor {
    PullRequestActor {
        is_bot: None,
        login: actor.login,
        name: actor.name,
        avatar_url: actor.avatar_url,
    }
}

fn review(review: bitbucket_json::PullRequestReview) -> PullRequestComment {
    PullRequestComment {
        id: review.id,
        kind: review.kind,
        author: Some(actor(review.author)),
        body: review.body,
        created_at: review.created_at,
        edited_at: None,
        url: review.url,
        path: review.path,
        review_state: Some(review.review_state),
        reactions: None,
        can_edit: None,
    }
}

fn checks_of(checks: Vec<server_pull_request_checks::PullRequestCheck>) -> Vec<PullRequestCheck> {
    (checks.into_iter())
        .map(|check| PullRequestCheck {
            name: check.name,
            status: check.status,
            description: check.description,
            url: check.url,
            native_id: check.native_id,
            required: None,
            placeholder: None,
        })
        .collect()
}

fn to_change_request(pull_request: BitbucketPullRequest) -> ProviderChangeRequest {
    ProviderChangeRequest {
        stack: None,
        number: pull_request.number,
        title: pull_request.title,
        url: pull_request.url,
        author: pull_request.author.map(actor),
        head_branch: pull_request.head_branch,
        head_repository_name_with_owner: (pull_request.head_repository_name_with_owner)
            .filter(|repository| !repository.is_empty()),
        base_branch: pull_request.base_branch,
        state: pull_request.state,
        is_draft: pull_request.is_draft,
        mergeability: pull_request.mergeability,
        rebase_required: None,
        additions: 0,
        deletions: 0,
        created_at: pull_request.created_at,
        closed_at: None,
        merged_at: None,
        updated_at: pull_request.updated_at,
        review_request_logins: pull_request.review_request_logins,
        assignees: None,
        labels: Vec::new(),
        review_decision: None,
        checks_state: None,
        visibility: None,
    }
}

/// The write's reply has no `closed_on`, line counts, or conflict state, so those stay absent.
fn to_action_summary(pull_request: BitbucketPullRequest) -> ProviderChangeRequestSummary {
    ProviderChangeRequestSummary {
        number: pull_request.number,
        title: pull_request.title,
        url: pull_request.url,
        head_branch: pull_request.head_branch,
        base_branch: pull_request.base_branch,
        state: pull_request.state,
        is_draft: Some(pull_request.is_draft),
        closed_at: None,
        merged_at: None,
        updated_at: pull_request.updated_at,
        author: pull_request.author.map(actor),
        additions: None,
        deletions: None,
        changed_files: None,
        review_decision: None,
        checks_state: None,
        mergeability: None,
        rebase_required: None,
        stack: None,
        head_sha: pull_request.head_sha.filter(|sha| !sha.is_empty()),
        auto_merge_enabled: None,
        merge_queue: None,
        auto_merge_method: None,
    }
}

/// The input of `listChangeRequests`. Bitbucket lists by neither involvement nor the other
/// filters.
#[derive(Debug, Clone)]
pub struct ListChangeRequestsInput {
    pub repository: ProviderRepositoryRef,
    pub state: PullRequestListState,
    pub viewer: String,
    pub limit: usize,
    pub query: Option<String>,
    pub cursor: Option<ProviderListCursor>,
    pub filters: Option<PullRequestListFilters>,
}

pub struct BitbucketPullRequestProvider {
    api: Arc<dyn BitbucketPullRequestApi>,
    /// The server's environment, for `BitbucketServesHost`.
    environment: HashMap<String, String>,
    request_context: RequestContext,
}

fn target(input: &ProviderRepositoryRef, number: i64) -> PullRequestInput {
    PullRequestInput {
        repository: input.repository.clone(),
        number,
    }
}

impl BitbucketPullRequestProvider {
    /// `readsPublicHostWithoutCheckout`.
    pub const READS_PUBLIC_HOST_WITHOUT_CHECKOUT: bool = true;

    pub fn make(
        api: Arc<dyn BitbucketPullRequestApi>,
        environment: HashMap<String, String>,
        request_context: RequestContext,
    ) -> Self {
        Self {
            api,
            environment,
            request_context,
        }
    }

    pub fn serves_host(&self, host: &str) -> bool {
        bitbucket_serves_host(&self.environment, host)
    }

    pub async fn get_viewer(&self) -> Outcome<String> {
        let context = (self.request_context)();
        self.api
            .get_viewer(&context)
            .await
            .map_err(fail("getViewer"))
    }

    pub async fn list_change_requests(
        &self,
        input: &ListChangeRequestsInput,
    ) -> Outcome<ProviderChangeRequestPage> {
        let context = (self.request_context)();
        let filters = input.filters.as_ref();
        let author = filters
            .and_then(|filters| filters.author.as_deref())
            .map(|author| resolve_pull_request_author_filter(author, &input.viewer));
        let draft = filters
            .and_then(|filters| filters.draft.as_deref())
            .map(|draft| draft == "only");
        let batch = self
            .api
            .list_pull_requests(
                &context,
                ListPullRequestsInput {
                    repository: input.repository.repository.clone(),
                    state: input.state.clone(),
                    limit: input.limit,
                    query: input.query.clone(),
                    cursor: input.cursor.clone(),
                    author,
                    draft,
                },
            )
            .await
            .map_err(fail("listChangeRequests"))?;
        Ok(ProviderChangeRequestPage {
            items: batch.items.into_iter().map(to_change_request).collect(),
            truncated: batch.truncated,
            cursor_advance: None,
            resume_after: None,
            continues: true,
        })
    }

    pub async fn get_change_request_checks(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<PullRequestChecks> {
        let context = (self.request_context)();
        let (pull_request, checks) = try_join!(
            self.api.get_pull_request(&context, target(input, number)),
            self.api.list_checks(&context, target(input, number)),
        )
        .map_err(fail("getChangeRequestChecks"))?;
        Ok(PullRequestChecks {
            observed_at: None,
            state: pull_request.state,
            checks: checks_of(checks),
        })
    }

    async fn pipeline_of(
        &self,
        context: &BitbucketRequestContext,
        input: &ProviderRepositoryRef,
        run: &PipelineRun,
    ) -> ApiOutcome<Result<BitbucketPipeline, String>> {
        let read = self
            .api
            .get_pipeline(
                context,
                PipelineInput {
                    repository: input.repository.clone(),
                    build_number: run.build_number.clone(),
                },
            )
            .await;
        let pipeline = or_check_detail(
            read,
            PIPELINES_READ_DENIED,
            &format!(
                "Bitbucket has no pipeline {} in this repository.",
                run.build_number
            ),
        )?;
        let pipeline = match pipeline {
            Ok(pipeline) => pipeline,
            Err(detail) => return Ok(Err(detail)),
        };
        if !pipeline
            .commit
            .as_deref()
            .is_some_and(|commit| commit.eq_ignore_ascii_case(&run.commit))
        {
            return Ok(Err(
                "This check links to a pipeline that built another commit.".to_owned(),
            ));
        }
        Ok(Ok(pipeline))
    }

    async fn pipeline_log(
        &self,
        context: &BitbucketRequestContext,
        input: &ProviderRepositoryRef,
        run: Option<PipelineRun>,
        tail_lines: usize,
    ) -> ApiOutcome<CheckLogData> {
        let Some(run) = run else {
            return Ok(no_log(NOT_A_PIPELINE.to_owned()));
        };
        let pipeline = match self.pipeline_of(context, input, &run).await? {
            Ok(pipeline) => pipeline,
            Err(detail) => return Ok(no_log(detail)),
        };
        let listed = self
            .api
            .list_pipeline_steps(
                context,
                PipelineUuidInput {
                    repository: input.repository.clone(),
                    pipeline_uuid: pipeline.uuid.clone(),
                },
            )
            .await;
        let listed = match or_check_detail(
            listed,
            PIPELINES_READ_DENIED,
            "Bitbucket has no steps for this pipeline.",
        )? {
            Ok(listed) => listed,
            Err(detail) => return Ok(no_log(detail)),
        };
        let failed: Vec<_> = listed.iter().filter(|step| step.failed).collect();
        // A check that is not failing has no failed step, so its last step stands for it.
        let shown: Vec<_> = if !failed.is_empty() {
            failed
                .iter()
                .take(MAX_STEP_LOGS.min(tail_lines))
                .copied()
                .collect()
        } else {
            listed
                .iter()
                .filter(|step| step.ran)
                .next_back()
                .into_iter()
                .collect()
        };
        if shown.is_empty() {
            return Ok(no_log("No step of this pipeline has run.".to_owned()));
        }
        let lines = tail_lines / shown.len();
        let mut logs: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut truncated = false;
        for step in &shown {
            let read = self
                .api
                .read_pipeline_step_log(
                    context,
                    PipelineStepLogInput {
                        repository: input.repository.clone(),
                        pipeline_uuid: pipeline.uuid.clone(),
                        step_uuid: step.uuid.clone(),
                    },
                )
                .await;
            let read = or_check_detail(read, PIPELINES_READ_DENIED, NO_STEP_LOG)?;
            match read {
                Ok(step_log) if !step_log.body.is_empty() => {
                    // Bitbucket ends a finished step's log with a blank line, which would take a
                    // line of the tail.
                    let (tail, cut) = tail_log_lines(step_log.body.trim_end(), lines);
                    logs.push(format!("Step: {}\n{tail}", step.name));
                    truncated |= cut || step_log.truncated;
                    if step_log.truncated {
                        notes.push(format!(
                            "{}: The log is too large; this is from its start.",
                            step.name
                        ));
                    }
                }
                Ok(_) => notes.push(format!("{}: {NO_STEP_LOG}", step.name)),
                Err(detail) => notes.push(format!("{}: {detail}", step.name)),
            }
        }
        let unshown: Vec<&str> = failed
            .iter()
            .skip(shown.len())
            .map(|step| step.name.as_str())
            .collect();
        if !unshown.is_empty() {
            notes.push(format!("Failed steps not shown: {}.", unshown.join(", ")));
        }
        Ok(CheckLogData {
            log: (!logs.is_empty()).then(|| logs.join("\n\n")),
            truncated,
            detail: (!notes.is_empty()).then(|| notes.join(" ")),
        })
    }

    /// Null once the pipeline has started again, else why it did not.
    async fn rerun_pipeline(
        &self,
        context: &BitbucketRequestContext,
        input: &ProviderRepositoryRef,
        run: &PipelineRun,
    ) -> ApiOutcome<Option<String>> {
        let pipeline = match self.pipeline_of(context, input, run).await? {
            Ok(pipeline) => pipeline,
            Err(detail) => return Ok(Some(detail)),
        };
        if !pipeline.completed {
            return Ok(Some(
                "This pipeline has not finished, so there is nothing to re-run.".to_owned(),
            ));
        }
        let Some(rerun_body) = pipeline.rerun_body else {
            return Ok(Some(
                "Bitbucket's API cannot repeat this pipeline as it ran. Re-run it in Bitbucket."
                    .to_owned(),
            ));
        };
        let body: Value = match serde_json::from_str(&rerun_body) {
            Ok(body) => body,
            Err(error) => return Ok(Some(error.to_string())),
        };
        let started = self
            .api
            .rerun_pipeline(
                context,
                PipelineRerunInput {
                    repository: input.repository.clone(),
                    body,
                },
            )
            .await;
        let started = or_check_detail(
            started,
            PIPELINES_WRITE_DENIED,
            "Bitbucket has no Pipelines for this repository.",
        )?;
        Ok(started.err())
    }

    pub async fn get_check_logs(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
        tail_lines: usize,
    ) -> Outcome<Vec<ProviderCheckLog>> {
        let context = (self.request_context)();
        let segments = repository_segments(&input.repository).map_err(fail("getCheckLogs"))?;
        let mut logs = Vec::with_capacity(checks.len());
        for check in checks {
            let run = pipeline_run_of(check, &segments.workspace, &segments.slug);
            let data = self
                .pipeline_log(&context, input, run, tail_lines)
                .await
                .map_err(fail("getCheckLogs"))?;
            logs.push(ProviderCheckLog {
                name: check.name.clone(),
                url: check.url.clone(),
                log: data.log,
                truncated: data.truncated,
                detail: data.detail,
            });
        }
        Ok(logs)
    }

    pub async fn rerun_checks(
        &self,
        input: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
    ) -> Outcome<Vec<ProviderCheckRerun>> {
        let context = (self.request_context)();
        let segments = repository_segments(&input.repository).map_err(fail("rerunChecks"))?;
        let located: Vec<(&ProviderCheckReference, Option<PipelineRun>)> = checks
            .iter()
            .map(|check| {
                (
                    check,
                    pipeline_run_of(check, &segments.workspace, &segments.slug),
                )
            })
            .collect();
        // Checks that share a pipeline start it again once.
        let mut runs: Vec<PipelineRun> = Vec::new();
        for (_, run) in &located {
            if let Some(run) = run
                && !runs.iter().any(|seen| seen.key == run.key)
            {
                runs.push(run.clone());
            }
        }
        let mut outcomes: HashMap<String, Option<String>> = HashMap::new();
        for run in &runs {
            let detail = self
                .rerun_pipeline(&context, input, run)
                .await
                .map_err(fail("rerunChecks"))?;
            outcomes.insert(run.key.clone(), detail);
        }
        Ok(located
            .into_iter()
            .map(|(check, run)| {
                let detail = match run {
                    None => Some(NOT_A_PIPELINE.to_owned()),
                    Some(run) => outcomes.get(&run.key).cloned().unwrap_or(None),
                };
                ProviderCheckRerun {
                    name: check.name.clone(),
                    rerun: detail.is_none(),
                    detail,
                }
            })
            .collect())
    }

    /// The preview's `projectId` and `repository` are the service's to fill in.
    pub async fn get_change_request_preview(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<PullRequestPreview> {
        let context = (self.request_context)();
        let pull_request = self
            .api
            .get_pull_request(&context, target(input, number))
            .await
            .map_err(fail("getChangeRequestPreview"))?;
        Ok(PullRequestPreview {
            project_id: String::new(),
            repository: input.repository.clone(),
            number: pull_request.number,
            title: pull_request.title,
            url: pull_request.url,
            author: pull_request.author.map(actor),
            state: pull_request.state,
            is_draft: pull_request.is_draft,
            created_at: pull_request.created_at,
            updated_at: None,
            observed_at: None,
        })
    }

    pub async fn get_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<ProviderChangeRequestDetail> {
        let context = (self.request_context)();
        let (api, context) = (self.api.as_ref(), &context);
        let (pull_request, diff_stat, mergeability, checks, can_write) = try_join!(
            api.get_pull_request(context, target(input, number)),
            api.get_diff_stat(context, target(input, number)),
            async {
                let read = api.get_mergeability(context, target(input, number)).await;
                recover_read(read, "unknown".to_owned())
            },
            async {
                let read = api.list_checks(context, target(input, number)).await;
                recover_read(read, Vec::new())
            },
            async {
                let repository = RepositoryInput {
                    repository: input.repository.clone(),
                };
                recover_read(
                    api.get_repository_permission(context, repository).await,
                    true,
                )
            },
        )
        .map_err(fail("getChangeRequest"))?;
        let head_sha = (pull_request.head_sha.clone()).filter(|sha| !sha.is_empty());
        let body = pull_request.body.clone();
        let closed_at = pull_request.closed_at.clone();
        let reviewers = pull_request.reviewers.iter().cloned().map(actor).collect();
        let listed = to_change_request(pull_request);
        let when = |state: &str| closed_at.clone().filter(|_| listed.state == state);
        Ok(ProviderChangeRequestDetail {
            merged_at: when("merged"),
            closed_at: when("closed"),
            stack: None,
            number: listed.number,
            title: listed.title,
            url: listed.url,
            author: listed.author,
            head_branch: listed.head_branch,
            head_repository_name_with_owner: listed.head_repository_name_with_owner,
            base_branch: listed.base_branch,
            state: listed.state,
            is_draft: listed.is_draft,
            mergeability,
            rebase_required: None,
            additions: diff_stat.additions,
            deletions: diff_stat.deletions,
            created_at: listed.created_at,
            updated_at: listed.updated_at,
            review_request_logins: listed.review_request_logins,
            labels: listed.labels,
            review_decision: None,
            checks_state: None,
            visibility: None,
            maintainer_can_modify: None,
            head_sha,
            body,
            changed_files: diff_stat.changed_files,
            merge_commit_sha: None,
            merged_by: None,
            reviewers,
            checks: checks_of(checks),
            // Bitbucket exposes no strategy permissions; unsupported strategies fail at merge.
            merge_capabilities: PullRequestMergeCapabilities {
                merge: true,
                squash: true,
                rebase: true,
                fast_forward: None,
                merge_trains_enabled: None,
            },
            viewer_permissions: bitbucket_viewer_permissions(can_write),
            base_comparison: None,
            behind_by: None,
            auto_merge_enabled: None,
            merge_queue: None,
            auto_merge_method: None,
            unresolved_threads_block_merge: None,
            workflow_approvals_required: None,
            merge_queue_removal: None,
        })
    }

    pub async fn get_change_request_activity(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<ProviderChangeRequestActivity> {
        let context = (self.request_context)();
        let (api, context) = (self.api.as_ref(), &context);
        let (pull_request, listed, commits) = try_join!(
            api.get_pull_request(context, target(input, number)),
            async {
                let unread = BitbucketCommentList {
                    comments: Vec::new(),
                    threads: Vec::new(),
                    truncated: true,
                };
                recover_read(
                    api.list_comments(context, target(input, number)).await,
                    unread,
                )
            },
            async {
                let read = api.list_commits(context, target(input, number)).await;
                recover_read(read, Vec::new())
            },
        )
        .map_err(fail("getChangeRequestActivity"))?;
        let mut comments = listed.comments;
        comments.extend(pull_request.reviews.into_iter().map(review));
        comments.sort_by(|left, right| locale_compare(&left.created_at, &right.created_at));
        Ok(ProviderChangeRequestActivity {
            author: None,
            reviewers: None,
            comment_count: i64::try_from(comments.len()).unwrap_or(i64::MAX),
            comments,
            comments_truncated: listed.truncated,
            review_threads_truncated: None,
            review_threads: listed.threads,
            overview_threads: None,
            commits,
            reactions: None,
        })
    }

    pub async fn get_viewer_permissions(
        &self,
        input: &ProviderRepositoryRef,
    ) -> Outcome<PullRequestViewerPermissions> {
        let context = (self.request_context)();
        let repository = RepositoryInput {
            repository: input.repository.clone(),
        };
        self.api
            .get_repository_permission(&context, repository)
            .await
            .map(bitbucket_viewer_permissions)
            .map_err(fail("getViewerPermissions"))
    }

    /// `/diff` returns the whole patch without pagination.
    pub async fn get_diff(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        commit: Option<&str>,
    ) -> Outcome<ProviderDiffSlice> {
        let context = (self.request_context)();
        let wanted = GetPullRequestDiffInput {
            repository: input.repository.clone(),
            number,
            commit: commit.map(str::to_owned),
        };
        let diff = self
            .api
            .get_pull_request_diff(&context, wanted)
            .await
            .map_err(fail("getDiff"))?;
        Ok(ProviderDiffSlice {
            patch: diff.patch,
            truncated: diff.truncated,
            next_cursor: None,
            omitted_file_stats: None,
            withheld_files_readable: None,
        })
    }

    pub async fn get_file_revisions(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        paths: &[String],
    ) -> Outcome<ProviderFileRevisions> {
        let context = (self.request_context)();
        let wanted = GetFileRevisionsInput {
            repository: input.repository.clone(),
            number,
            paths: paths.to_vec(),
        };
        let read = self
            .api
            .get_file_revisions(&context, wanted)
            .await
            .map_err(fail("getFileRevisions"))?;
        Ok(ProviderFileRevisions {
            revisions: read.revisions.into_iter().collect(),
            complete: Some(read.complete),
        })
    }

    /// Bitbucket supports user reviewers only.
    pub async fn list_reviewer_candidates(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Outcome<PullRequestReviewerCandidateList> {
        let context = (self.request_context)();
        self.api
            .list_reviewer_candidates(&context, target(input, number))
            .await
            .map_err(fail("listReviewerCandidates"))
    }

    pub async fn set_reviewer_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        reviewers: Vec<String>,
        requested: bool,
    ) -> Outcome<()> {
        let context = (self.request_context)();
        let change = SetReviewerRequestInput {
            repository: input.repository.clone(),
            number,
            reviewers,
            requested,
        };
        self.api
            .set_reviewer_request(&context, change)
            .await
            .map_err(fail("setReviewerRequest"))
    }

    pub async fn run_action(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        action: PullRequestAction,
        merge_method: Option<PullRequestMergeMethod>,
    ) -> Outcome<Option<ProviderChangeRequestSummary>> {
        let context = (self.request_context)();
        let run = RunActionInput {
            repository: input.repository.clone(),
            number,
            action,
            merge_method,
        };
        self.api
            .run_action(&context, run)
            .await
            .map(|pull_request| pull_request.map(to_action_summary))
            .map_err(fail("runAction"))
    }

    pub async fn update_change_request(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Outcome<()> {
        let context = (self.request_context)();
        let change = UpdateChangeRequestInput {
            repository: input.repository.clone(),
            number,
            title: title.map(str::to_owned),
            body: body.map(str::to_owned),
        };
        self.api
            .update_change_request(&context, change)
            .await
            .map_err(fail("updateChangeRequest"))
    }

    pub async fn comment(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        body: &str,
    ) -> Outcome<()> {
        let context = (self.request_context)();
        let comment = CommentInput {
            repository: input.repository.clone(),
            number,
            body: body.to_owned(),
        };
        self.api
            .comment(&context, comment)
            .await
            .map_err(fail("comment"))
    }

    pub async fn update_comment(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        comment_id: &str,
        body: &str,
    ) -> Outcome<()> {
        let context = (self.request_context)();
        let change = CommentOnCommentInput {
            repository: input.repository.clone(),
            number,
            comment_id: comment_id.to_owned(),
            body: body.to_owned(),
        };
        self.api
            .update_comment(&context, change)
            .await
            .map_err(fail("updateComment"))
    }

    pub async fn submit_review(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        verdict: PullRequestReviewVerdict,
        body: &str,
        comments: Vec<PullRequestReviewCommentDraft>,
    ) -> Outcome<()> {
        let context = (self.request_context)();
        let review = SubmitReviewInput {
            repository: input.repository.clone(),
            number,
            verdict,
            body: body.to_owned(),
            comments,
        };
        self.api
            .submit_review(&context, review)
            .await
            .map_err(fail("submitReview"))
    }

    pub async fn reply_to_thread(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        body: &str,
    ) -> Outcome<()> {
        let context = (self.request_context)();
        let reply = CommentOnCommentInput {
            repository: input.repository.clone(),
            number,
            comment_id: thread_id.to_owned(),
            body: body.to_owned(),
        };
        self.api
            .reply_to_comment(&context, reply)
            .await
            .map_err(fail("replyToThread"))
    }

    /// Refuses: Bitbucket has no reactions.
    pub fn set_reaction(&self) -> Outcome<()> {
        Err(PullRequestProviderError {
            provider: KIND.to_owned(),
            operation: "setReaction".to_owned(),
            reason: "failed".to_owned(),
            detail: "Bitbucket does not support reactions.".to_owned(),
            retry_at: None,
            access_hint: None,
            cause: None,
        })
    }

    pub async fn set_thread_resolution(
        &self,
        input: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        resolved: bool,
    ) -> Outcome<()> {
        let context = (self.request_context)();
        let change = SetCommentResolutionInput {
            repository: input.repository.clone(),
            number,
            comment_id: thread_id.to_owned(),
            resolved,
        };
        self.api
            .set_comment_resolution(&context, change)
            .await
            .map_err(fail("setThreadResolution"))
    }
}

#[cfg(test)]
mod tests;
