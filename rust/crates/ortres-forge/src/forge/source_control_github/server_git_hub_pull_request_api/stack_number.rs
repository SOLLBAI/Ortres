//! `GitHubPullRequestApi.ts` lines 2757–3235: the pull request actions, comments, check logs,
//! re-runs and review submission.

use std::collections::{HashMap, HashSet};

use futures::stream::{self, StreamExt, TryStreamExt};
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::{Value, json};

use super::check_log_max_bytes::{
    ActionsJob, CHECK_LOG_MAX_BYTES, CheckRun, CheckRunAnnotation, FAILED_CONCLUSIONS,
    LocatedCheckJob, NOT_A_JOB, ONE_JOB_AT_A_TIME, RunJobs, Target, from_json,
    graphql_merge_method, parse_repository_selector, read_error,
};
use super::pull_request_graphql as documents;
use super::simple_action_mutations::simple_action_mutation;
use super::subject_belongs_to_pull_request::{tolerating_missing_pull_ref, typed};
use super::*;
use crate::forge::source_control_core::server_merge_message::remove_agent_credits;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    GitHubRestInput, GitHubRestResponse,
};
use crate::server_git_hub_pull_request_json::to_review_thread_comments_page::IMMEDIATELY_MERGEABLE;
use crate::server_git_hub_pull_request_json_review_events::{
    ProviderChangeRequestSummary, PullRequestReviewCommentDraft, build_review_submission,
};
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestAction, PullRequestMergeMethod, PullRequestReviewVerdict, PullRequestUpdateMethod,
};
use crate::server_pull_request_provider::{
    ProviderCheckLog, ProviderCheckReference, ProviderCheckRerun, git_hub_actions_job_id,
    tail_log_lines,
};

const RUN_ACTION: &str = "runPullRequestAction";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionState {
    id: String,
    head_ref_oid: String,
    is_merge_queue_enabled: Option<bool>,
    merge_state_status: Option<String>,
    base_ref: Option<ActionBaseRef>,
}

#[derive(Deserialize)]
struct ActionBaseRef {
    compare: Option<Comparison>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comparison {
    behind_by: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeMessage {
    head_ref_oid: String,
    is_merge_queue_enabled: Option<bool>,
    viewer_merge_body_text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BranchToDelete {
    state: String,
    head_ref_name: String,
    base_ref_name: String,
    head_ref_oid: String,
    head_repository: Option<NodeRef>,
}

#[derive(Deserialize)]
struct NodeRef {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceRepository {
    #[serde(rename = "ref")]
    branch: Option<SourceRef>,
    default_branch_ref: Option<NamedRef>,
}

#[derive(Deserialize)]
struct SourceRef {
    target: Option<ObjectRef>,
}

#[derive(Deserialize)]
struct ObjectRef {
    oid: String,
}

#[derive(Deserialize)]
struct NamedRef {
    name: String,
}

/// The failures a check's own read or re-run reports as that check's detail.
fn is_the_checks_own(error: &GitHubApiError) -> bool {
    matches!(
        error,
        GitHubApiError::NotFound(_) | GitHubApiError::Response(_)
    )
}

impl GitHubPullRequestApi {
    /// The `delete-branch` action.
    async fn delete_pull_request_branch(
        &self,
        context: &GitHubRequestContext,
        input: &RunPullRequestActionInput,
    ) -> Result<(), GitHubPullRequestApiError> {
        let pull_request = &input.pull_request;
        let refused = |reason: &str| {
            GitHubPullRequestApiError::from(GitHubBranchDeletionRefusedError {
                number: pull_request.number as i64,
                reason: reason.to_string(),
            })
        };
        if input.stack_number.is_some() {
            return Err(refused("stack"));
        }
        let (owner, name) = parse_repository_selector(&pull_request.repository);
        let target = Target::of(pull_request, "deletePullRequestBranch");
        let mut data: Value = self
            .graphql(
                context,
                target.reserved(),
                &documents::PULL_REQUEST_BRANCH_TO_DELETE,
                json!({ "owner": owner, "name": name, "number": pull_request.number }),
            )
            .await?;
        let branch: Option<BranchToDelete> =
            typed(target, data["repository"]["pullRequest"].take())?;
        let branch = target.found(branch)?;
        if branch.state == "OPEN" {
            return Err(refused("open-pr"));
        }
        let repository_id = branch.head_repository.map(|repository| repository.id);
        let Some(repository_id) = repository_id.filter(|id| {
            !id.is_empty() && !branch.head_ref_name.is_empty() && !branch.head_ref_oid.is_empty()
        }) else {
            return Err(refused("source-unavailable"));
        };
        if branch.head_ref_name == branch.base_ref_name {
            return Err(refused("unsafe-branch"));
        }
        let reference = format!("refs/heads/{}", branch.head_ref_name);
        let mut source: Value = self
            .graphql(
                context,
                target.reserved(),
                &documents::PULL_REQUEST_SOURCE_BRANCH,
                json!({ "repositoryId": repository_id, "ref": reference }),
            )
            .await?;
        if source["node"]["__typename"] != "Repository" {
            return Err(refused("source-unavailable"));
        }
        let repository: SourceRepository = typed(target, source["node"].take())?;
        let Some(existing) = repository.branch else {
            return Ok(());
        };
        if repository
            .default_branch_ref
            .is_none_or(|default| default.name == branch.head_ref_name)
        {
            return Err(refused("unsafe-branch"));
        }
        if existing
            .target
            .is_none_or(|object| object.oid != branch.head_ref_oid)
        {
            return Err(refused("head-changed"));
        }
        self.graphql::<Value>(
            context,
            target,
            &documents::DELETE_PULL_REQUEST_BRANCH,
            json!({
                "input": {
                    "repositoryId": repository_id,
                    "refUpdates": [{
                        "name": reference,
                        "beforeOid": branch.head_ref_oid,
                        "afterOid": "0000000000000000000000000000000000000000",
                    }],
                },
            }),
        )
        .await?;
        Ok(())
    }

    /// The actions of a pull request that sits in a stack.
    async fn run_stack_action(
        &self,
        context: &GitHubRequestContext,
        input: &RunPullRequestActionInput,
    ) -> Result<Option<ProviderChangeRequestSummary>, GitHubPullRequestApiError> {
        let pull_request = &input.pull_request;
        let target = Target::of(pull_request, RUN_ACTION);
        // A stack auto-merge request sits on the layer it was armed on and covers those below.
        if input.action == PullRequestAction::DisableAutoMerge {
            let id = self
                .pull_request_node_id(context, pull_request, RUN_ACTION)
                .await?;
            return self
                .action_summary(
                    context,
                    target,
                    &documents::DISABLE_STACK_AUTO_MERGE,
                    json!({ "pullRequestId": id }),
                    "disablePullRequestAutoMerge",
                )
                .await;
        }
        let stack_action = |action: PullRequestAction| {
            (self.run_git_hub_stack_action)(
                context.clone(),
                RunPullRequestActionInput {
                    action,
                    ..input.clone()
                },
            )
        };
        if input.action != PullRequestAction::EnableAutoMerge {
            stack_action(input.action).await?;
            return Ok(None);
        }
        let expected = input
            .expected_stack_heads
            .iter()
            .flatten()
            .find(|layer| layer.number == pull_request.number as i64)
            .map(|layer| layer.head_sha.clone());
        let armed = async {
            stack_action(PullRequestAction::EnableAutoMerge).await?;
            let id = self
                .pull_request_node_id(context, pull_request, RUN_ACTION)
                .await?;
            let mut merge = self.merge_input(&id, input, expected.as_deref());
            merge["includeStack"] = json!(true);
            self.action_summary(
                context,
                target,
                &documents::ENABLE_PULL_REQUEST_AUTO_MERGE,
                json!({ "input": merge }),
                "enablePullRequestAutoMerge",
            )
            .await
        };
        match armed.await {
            // Like `gh pr merge --auto`: a stack that can merge now merges, re-pinned to its
            // heads.
            Err(GitHubPullRequestApiError::Api(GitHubApiError::Response(error)))
                if error
                    .github_errors
                    .iter()
                    .flatten()
                    .any(|message| message.contains("already mergeable")) =>
            {
                stack_action(PullRequestAction::Merge).await?;
                Ok(None)
            }
            answer => answer,
        }
    }

    /// The `approve-workflows` action.
    async fn approve_workflows(
        &self,
        context: &GitHubRequestContext,
        pull_request: &PullRequestInput,
    ) -> Result<(), GitHubPullRequestApiError> {
        let unavailable = || {
            GitHubPullRequestApiError::from(GitHubWorkflowApprovalHeadUnavailableError {
                cwd: pull_request.cwd.clone(),
                number: pull_request.number as i64,
            })
        };
        let detail = self
            .get_pull_request_detail(context, pull_request)
            .await?
            .detail;
        if detail.is_cross_repository != Some(true) {
            return Ok(());
        }
        let (Some(head_sha), Some(head_repository_owner)) =
            (detail.head_sha.flatten(), detail.head_repository_owner)
        else {
            return Err(unavailable());
        };
        let expected = WorkflowRunsInput {
            pull_request: pull_request.clone(),
            head_sha,
            head_branch: detail.list_item.head_branch,
            head_repository_owner,
        };
        let runs = self
            .list_workflow_runs_requiring_approval(context, &expected, None)
            .await?;
        let (owner, name) = parse_repository_selector(&pull_request.repository);
        for run in runs {
            let current = self
                .get_pull_request_detail(context, pull_request)
                .await?
                .detail;
            let (Some(head_sha), Some(head_repository_owner)) =
                (current.head_sha.flatten(), current.head_repository_owner)
            else {
                return Err(unavailable());
            };
            if current.is_cross_repository != Some(true)
                || head_sha != expected.head_sha
                || current.list_item.head_branch != expected.head_branch
                || head_repository_owner.to_lowercase()
                    != expected.head_repository_owner.to_lowercase()
            {
                return Err(GitHubWorkflowApprovalHeadChangedError {
                    cwd: pull_request.cwd.clone(),
                    number: pull_request.number as i64,
                }
                .into());
            }
            let still = WorkflowRunsInput {
                head_sha,
                head_repository_owner,
                ..expected.clone()
            };
            let current_runs = self
                .list_workflow_runs_requiring_approval(context, &still, None)
                .await?;
            if current_runs.iter().any(|current| current.id == run.id) {
                self.rest(
                    context,
                    GitHubRestInput {
                        host: pull_request.host.clone(),
                        operation: "approveWorkflowRun".to_string(),
                        method: Some(reqwest::Method::POST),
                        path: format!("repos/{owner}/{name}/actions/runs/{}/approve", run.id),
                        ..GitHubRestInput::default()
                    },
                )
                .await?;
            }
        }
        Ok(())
    }

    /// `runPullRequestAction`. The summary is the pull request as the mutation left it, where the
    /// mutation reports it.
    pub async fn run_pull_request_action(
        &self,
        context: &GitHubRequestContext,
        input: &RunPullRequestActionInput,
    ) -> Result<Option<ProviderChangeRequestSummary>, GitHubPullRequestApiError> {
        let pull_request = &input.pull_request;
        if input.action == PullRequestAction::DeleteBranch {
            self.delete_pull_request_branch(context, input).await?;
            return Ok(None);
        }
        if input.stack_number.is_some() {
            return self.run_stack_action(context, input).await;
        }
        let target = Target::of(pull_request, RUN_ACTION);
        if input.action == PullRequestAction::Revert {
            let target = Target::of(pull_request, "revertPullRequest");
            let id = self
                .pull_request_node_id(context, pull_request, target.operation)
                .await?;
            self.graphql::<Value>(
                context,
                target,
                &documents::REVERT_PULL_REQUEST,
                json!({ "pullRequestId": id }),
            )
            .await?;
            return Ok(None);
        }
        if input.action == PullRequestAction::ApproveWorkflows {
            self.approve_workflows(context, pull_request).await?;
            return Ok(None);
        }
        if let Some((template, root)) = simple_action_mutation(input.action) {
            let id = self
                .pull_request_node_id(context, pull_request, RUN_ACTION)
                .await?;
            return self
                .action_summary(
                    context,
                    target,
                    template,
                    json!({ "pullRequestId": id }),
                    root,
                )
                .await;
        }

        let (owner, name) = parse_repository_selector(&pull_request.repository);
        // Fresh head and merge-queue state determine the mutation's revision and route.
        let answer = self
            .call::<Value>(
                context,
                target.reserved(),
                &documents::PULL_REQUEST_ACTION_STATE,
                json!({
                    "owner": owner,
                    "name": name,
                    "number": pull_request.number,
                    "headRef": format!("refs/pull/{}/head", pull_request.number),
                }),
            )
            .await;
        let mut data =
            tolerating_missing_pull_ref::<Value>(answer).map_err(|error| target.settle(error))?;
        let state: Option<ActionState> = typed(target, data["repository"]["pullRequest"].take())?;
        let state = target.found(state)?;
        if input.action == PullRequestAction::UpdateBranch {
            let behind = state.base_ref.and_then(|base| base.compare);
            if behind.is_some_and(|compare| compare.behind_by == 0) {
                return Ok(None);
            }
            let method = if input.update_method == Some(PullRequestUpdateMethod::Rebase) {
                "REBASE"
            } else {
                "MERGE"
            };
            return self
                .action_summary(
                    context,
                    target,
                    &documents::UPDATE_PULL_REQUEST_BRANCH,
                    json!({
                        "pullRequestId": state.id,
                        "expectedHeadOid": state.head_ref_oid,
                        "updateMethod": method,
                    }),
                    "updatePullRequestBranch",
                )
                .await;
        }
        let mut body = None;
        let mut expected_head = None;
        if input.remove_agent_credits_on_merge == Some(true)
            && input.merge_method != Some(PullRequestMergeMethod::Rebase)
        {
            let method = graphql_merge_method(input.merge_method);
            let mut data: Value = self
                .graphql(
                    context,
                    target.reserved(),
                    &documents::PULL_REQUEST_MERGE_MESSAGE,
                    json!({
                        "owner": owner,
                        "name": name,
                        "number": pull_request.number,
                        "method": method,
                    }),
                )
                .await?;
            let message: Option<MergeMessage> =
                typed(target, data["repository"]["pullRequest"].take())?;
            let message = target.found(message)?;
            // GitHub's merge queue chooses its own message and ignores custom text.
            if message.is_merge_queue_enabled != Some(true) {
                let cleaned = remove_agent_credits(&message.viewer_merge_body_text);
                if cleaned != message.viewer_merge_body_text {
                    body = Some(cleaned);
                    expected_head = Some(message.head_ref_oid);
                }
            }
        }
        // Merge queues always use auto-merge. A PR that became ready since detail loaded
        // merges directly, matching `gh pr merge --auto`.
        let status = state.merge_state_status.unwrap_or_default().to_uppercase();
        let auto = state.is_merge_queue_enabled == Some(true)
            || (input.action == PullRequestAction::EnableAutoMerge
                && !IMMEDIATELY_MERGEABLE.contains(&status.as_str()));
        let expected = input.expected_head_sha.clone().or(expected_head);
        let mut merge = self.merge_input(&state.id, input, expected.as_deref());
        if let Some(body) = body {
            merge["commitBody"] = Value::String(body);
        }
        let (template, root) = if auto {
            (
                &documents::ENABLE_PULL_REQUEST_AUTO_MERGE,
                "enablePullRequestAutoMerge",
            )
        } else {
            (&documents::MERGE_PULL_REQUEST, "mergePullRequest")
        };
        self.action_summary(context, target, template, json!({ "input": merge }), root)
            .await
    }

    /// `commentOnPullRequest`.
    pub async fn comment_on_pull_request(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        body: &str,
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "commentOnPullRequest";
        let subject_id = self.pull_request_node_id(context, input, OPERATION).await?;
        self.graphql::<Value>(
            context,
            Target::of(input, OPERATION),
            &documents::ADD_COMMENT,
            json!({ "subjectId": subject_id, "body": body }),
        )
        .await?;
        Ok(())
    }

    async fn check_rest(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        operation: &str,
        path: String,
    ) -> Result<GitHubRestResponse, GitHubApiError> {
        let request = GitHubRestInput {
            host: host.to_string(),
            operation: operation.to_string(),
            path,
            ..GitHubRestInput::default()
        };
        self.api.rest(context, request).await
    }

    /// `missingLog`. A job that never started (billing block, skipped) or whose log expired has
    /// no log; its check run (an Actions job id is its check run id) says why.
    async fn missing_log(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        check: &ProviderCheckReference,
        job_id: &str,
        fallback: String,
    ) -> Result<ProviderCheckLog, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let read = |path: String| self.check_rest(context, &input.host, "readCheckRun", path);
        let run = async {
            let response = read(format!("repos/{owner}/{name}/check-runs/{job_id}")).await;
            response.map(|response| from_json::<CheckRun>(&response.body).ok())
        };
        let annotations = async {
            let path = format!("repos/{owner}/{name}/check-runs/{job_id}/annotations?per_page=50");
            let response = read(path).await;
            response.map(|response| from_json::<Vec<CheckRunAnnotation>>(&response.body).ok())
        };
        let detail = match futures::future::try_join(run, annotations).await {
            Ok((Some(run), Some(annotations))) => {
                let concluded = run
                    .conclusion
                    .filter(|conclusion| !conclusion.is_empty())
                    .map(|conclusion| format!("; it concluded {conclusion}"))
                    .unwrap_or_default();
                let (title, summary) = match run.output {
                    Some(output) => (output.title, output.summary),
                    None => (None, None),
                };
                let annotations =
                    annotations
                        .into_iter()
                        .map(|annotation| match annotation.annotation_level {
                            Some(level) if !level.is_empty() => {
                                format!("{level}: {}", annotation.message)
                            }
                            _ => annotation.message,
                        });
                std::iter::once(format!("GitHub returned no log for this job{concluded}."))
                    .chain(title)
                    .chain(summary)
                    .chain(annotations)
                    .filter(|line| !line.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            Ok(_) => fallback,
            Err(error) if is_the_checks_own(&error) => fallback,
            Err(error) => return Err(error.into()),
        };
        Ok(ProviderCheckLog {
            name: check.name.clone(),
            url: check.url.clone(),
            log: None,
            truncated: false,
            detail: Some(detail),
        })
    }

    async fn read_check_log(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        check: &ProviderCheckReference,
        tail_lines: usize,
    ) -> Result<ProviderCheckLog, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let answered = |log: Option<String>, truncated: bool, detail: Option<&str>| {
            Ok(ProviderCheckLog {
                name: check.name.clone(),
                url: check.url.clone(),
                log,
                truncated,
                detail: detail.map(str::to_string),
            })
        };
        let Some(job_id) = git_hub_actions_job_id(check.url.as_deref()) else {
            return answered(
                None,
                false,
                Some("This check is not a GitHub Actions job, so GitHub holds no log for it."),
            );
        };
        // The log is a redirect to storage; the credential is dropped when it leaves GitHub.
        let request = GitHubRestInput {
            host: input.host.clone(),
            operation: "readCheckLog".to_string(),
            path: format!("repos/{owner}/{name}/actions/jobs/{job_id}/logs"),
            max_response_bytes: Some(CHECK_LOG_MAX_BYTES),
            timeout: Some(std::time::Duration::from_secs(60)),
            ..GitHubRestInput::default()
        };
        match self.api.rest(context, request).await {
            Ok(response) => {
                let (log, truncated) = tail_log_lines(&response.body, tail_lines);
                answered(
                    Some(log),
                    truncated || response.truncated,
                    response
                        .truncated
                        .then_some("The log is too large; this is from its start."),
                )
            }
            // Sign-in and rate-limit failures fail the call; the rest are this check's.
            Err(error) if is_the_checks_own(&error) => {
                self.missing_log(context, input, check, &job_id, error.message())
                    .await
            }
            Err(error) => Err(error.into()),
        }
    }

    /// `readCheckLogs`.
    pub async fn read_check_logs(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        checks: &[ProviderCheckReference],
        tail_lines: usize,
    ) -> Result<Vec<ProviderCheckLog>, GitHubPullRequestApiError> {
        // Collected first: a stream over the references gives a future that is not `Send`.
        let reads: Vec<_> = checks
            .iter()
            .map(|check| self.read_check_log(context, input, check, tail_lines))
            .collect();
        stream::iter(reads).buffered(4).try_collect().await
    }

    async fn locate_check_job(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        check: &ProviderCheckReference,
    ) -> Result<LocatedCheckJob, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let located = |job_id: Option<String>, run_id: Option<u64>, detail: Option<String>| {
            Ok(LocatedCheckJob {
                check: check.clone(),
                job_id,
                run_id,
                detail,
            })
        };
        let Some(job_id) = git_hub_actions_job_id(check.url.as_deref()) else {
            return located(None, None, Some(NOT_A_JOB.to_string()));
        };
        let path = format!("repos/{owner}/{name}/actions/jobs/{job_id}");
        match self
            .check_rest(context, &input.host, "readCheckJob", path)
            .await
        {
            Ok(response) => match from_json::<ActionsJob>(&response.body) {
                Ok(job) => located(Some(job_id), Some(job.run_id), None),
                Err(_) => located(Some(job_id), None, Some(NOT_A_JOB.to_string())),
            },
            Err(error) if is_the_checks_own(&error) => {
                located(Some(job_id), None, Some(error.message()))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Posts a re-run, and says why GitHub refused it.
    async fn post_rerun(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        path: String,
    ) -> Result<Option<String>, GitHubPullRequestApiError> {
        let request = GitHubRestInput {
            host: host.to_string(),
            operation: "rerunChecks".to_string(),
            method: Some(reqwest::Method::POST),
            path,
            ..GitHubRestInput::default()
        };
        match self.api.rest(context, request).await {
            Ok(_) => Ok(None),
            Err(error) if is_the_checks_own(&error) => Ok(Some(error.message())),
            Err(error) => Err(error.into()),
        }
    }

    /// The ids of a run's failed jobs; empty where they cannot all be told.
    async fn failed_jobs_of(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        root: &str,
        run_id: u64,
    ) -> Result<HashSet<String>, GitHubPullRequestApiError> {
        let path = format!("{root}/runs/{run_id}/jobs?filter=latest&per_page=100");
        match self.check_rest(context, host, "readRunJobs", path).await {
            Ok(response) => Ok(match from_json::<RunJobs>(&response.body) {
                // Jobs past the first page are unseen, so such a run counts as unknown.
                Ok(run) if run.total_count <= run.jobs.len() as f64 => run
                    .jobs
                    .iter()
                    .filter(|job| {
                        FAILED_CONCLUSIONS.contains(&job.conclusion.as_deref().unwrap_or_default())
                    })
                    .map(|job| job.id.to_string())
                    .collect(),
                _ => HashSet::new(),
            }),
            Err(error) if is_the_checks_own(&error) => Ok(HashSet::new()),
            Err(error) => Err(error.into()),
        }
    }

    /// Re-runs one run's selected jobs: each job's outcome.
    async fn rerun_run(
        &self,
        context: &GitHubRequestContext,
        host: &str,
        root: &str,
        run_id: u64,
        jobs: Vec<String>,
    ) -> Result<Vec<(String, Option<String>)>, GitHubPullRequestApiError> {
        let mut outcomes = Vec::new();
        let Some((first, rest)) = jobs.split_first() else {
            return Ok(outcomes);
        };
        if !rest.is_empty() {
            // Re-running a run's failed jobs fits only when they are exactly the selection.
            let failed = self.failed_jobs_of(context, host, root, run_id).await?;
            if failed.len() == jobs.len() && jobs.iter().all(|job| failed.contains(job)) {
                let path = format!("{root}/runs/{run_id}/rerun-failed-jobs");
                let detail = self.post_rerun(context, host, path).await?;
                return Ok(jobs.into_iter().map(|job| (job, detail.clone())).collect());
            }
        }
        let path = format!("{root}/jobs/{first}/rerun");
        outcomes.push((first.clone(), self.post_rerun(context, host, path).await?));
        for job in rest {
            outcomes.push((job.clone(), Some(ONE_JOB_AT_A_TIME.to_string())));
        }
        Ok(outcomes)
    }

    /// `rerunChecks`.
    pub async fn rerun_checks(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        checks: &[ProviderCheckReference],
    ) -> Result<Vec<ProviderCheckRerun>, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let root = format!("repos/{owner}/{name}/actions");
        let lookups: Vec<_> = checks
            .iter()
            .map(|check| self.locate_check_job(context, input, check))
            .collect();
        let located: Vec<LocatedCheckJob> = stream::iter(lookups).buffered(4).try_collect().await?;
        // GitHub refuses a second job re-run while the run re-runs, so a run's jobs go together.
        let mut by_run: IndexMap<u64, Vec<String>> = IndexMap::new();
        for entry in &located {
            if let (Some(run_id), Some(job_id)) = (entry.run_id, &entry.job_id) {
                by_run.entry(run_id).or_default().push(job_id.clone());
            }
        }
        let root = root.as_str();
        let outcomes: Vec<Vec<(String, Option<String>)>> = stream::iter(by_run)
            .map(|(run_id, jobs)| self.rerun_run(context, &input.host, root, run_id, jobs))
            .buffered(2)
            .try_collect()
            .await?;
        let outcomes: HashMap<String, Option<String>> = outcomes.into_iter().flatten().collect();
        Ok(located
            .into_iter()
            .map(|entry| {
                let outcome = match (entry.run_id, &entry.job_id) {
                    (Some(_), Some(job_id)) => outcomes.get(job_id).cloned().flatten(),
                    _ => entry.detail,
                };
                ProviderCheckRerun {
                    name: entry.check.name,
                    rerun: entry.run_id.is_some() && outcome.is_none(),
                    detail: outcome,
                }
            })
            .collect())
    }

    /// `submitReview`.
    pub async fn submit_review(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        verdict: PullRequestReviewVerdict,
        body: &str,
        comments: &[PullRequestReviewCommentDraft],
        expected_head_sha: Option<&str>,
    ) -> Result<(), GitHubPullRequestApiError> {
        const OPERATION: &str = "submitReview";
        let (owner, name) = parse_repository_selector(&input.repository);
        let verdict = match verdict {
            PullRequestReviewVerdict::Comment => "comment",
            PullRequestReviewVerdict::Approve => "approve",
            PullRequestReviewVerdict::RequestChanges => "request-changes",
        };
        let submission = build_review_submission(verdict, body, comments, expected_head_sha);
        let submission = serde_json::to_value(&submission)
            .map_err(|error| read_error(&input.cwd, OPERATION, error.to_string()))?;
        self.rest(
            context,
            GitHubRestInput {
                host: input.host.clone(),
                operation: OPERATION.to_string(),
                method: Some(reqwest::Method::POST),
                path: format!("repos/{owner}/{name}/pulls/{}/reviews", input.number),
                body: Some(submission),
                ..GitHubRestInput::default()
            },
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "stack_number_tests.rs"]
mod tests;
