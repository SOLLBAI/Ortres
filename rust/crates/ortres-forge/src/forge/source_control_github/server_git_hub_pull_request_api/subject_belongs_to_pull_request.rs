#![allow(clippy::result_large_err)]

//! `GitHubPullRequestApi.ts` lines 1317–1820: REST reads, diff expansion, the pull request
//! detail and the workflow runs waiting for approval.

use std::future::Future;

use futures::future::try_join;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::check_log_max_bytes::{
    MergeBase, RestReadInput, RevisionRefs, Target, decode_with, from_json,
    parse_repository_selector, read_error,
};
use super::pull_request_graphql as documents;
use super::*;
use crate::forge::source_control_github::server_git_hub_conditional_checks::KnownWorkflowRuns;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::{
    GitHubGraphQlError, GraphQlClientError,
};
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubRequestContext, PinnedGitHubCredential,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    GitHubRestInput, GitHubRestResponse,
};
use crate::server_git_hub_pull_request_json::rollup_states::{
    GitHubPullRequestCore, PullRequestCoreResult, decode_workflow_runs_json, to_pull_request_core,
    to_pull_request_heads,
};
use crate::server_git_hub_pull_request_json::to_pull_request_activity_page::{
    CheckContextsPullRequest, GitHubCheckContext, GitHubCheckContextsPage,
    pull_request_checks_from_contexts, to_pull_request_check_contexts_page,
};
use crate::server_git_hub_pull_request_json::{
    RepositoryResult, decode_commit_files_json, decode_pull_request_files_json,
};
use crate::server_git_hub_pull_request_json_review_events::{
    GitHubPullRequestHead, GitHubWorkflowRunApproval,
};
use crate::server_git_hub_pull_request_json_unset_timestamp::to_checks;
use crate::server_pull_request_utils::{is_commit_sha, normalize_host};

/// `encodeURIComponent`.
pub(super) fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Older Enterprise servers may lack `isRequired`.
fn asks_required(host: &str) -> bool {
    host.to_lowercase() == "github.com"
}

/// A GraphQL answer's data as the shape a decoder takes.
pub(super) fn typed<T: DeserializeOwned>(
    target: Target<'_>,
    data: Value,
) -> Result<T, GitHubPullRequestApiError> {
    serde_json::from_value(data).map_err(|error| target.read_error(error.to_string()))
}

pub(super) const WORKFLOW_APPROVAL_LIMIT: usize = 1_000;
const WORKFLOW_APPROVAL_OPERATION: &str = "listWorkflowRunsRequiringApproval";

impl GitHubPullRequestApi {
    pub(super) async fn rest(
        &self,
        context: &GitHubRequestContext,
        input: GitHubRestInput,
    ) -> Result<GitHubRestResponse, GitHubPullRequestApiError> {
        Ok(self.api.rest(context, input).await?)
    }

    /// `restRead`. A REST read whose JSON answer is decoded the same way.
    pub(super) async fn rest_read<A>(
        &self,
        context: &GitHubRequestContext,
        input: RestReadInput<'_, A>,
    ) -> Result<A, GitHubPullRequestApiError> {
        let response = self
            .rest(
                context,
                GitHubRestInput {
                    host: input.host.to_string(),
                    operation: input.operation.to_string(),
                    path: input.path,
                    ..GitHubRestInput::default()
                },
            )
            .await?;
        decode_with(input.cwd, input.operation, input.decode, &response.body)
    }

    /// `revalidatedRestRead`.
    pub(super) async fn revalidated_rest_read<A>(
        &self,
        context: &GitHubRequestContext,
        input: RestReadInput<'_, A>,
    ) -> Result<A, GitHubPullRequestApiError> {
        let host = normalize_host(input.host);
        let held = self.api.credential(context, &host, false).await?;
        let key = format!("{}\0{host}\0{}", held.fingerprint, input.path);
        let previous = self.validators.get(&key);
        let pinned = GitHubRequestContext {
            pinned: Some(PinnedGitHubCredential {
                host: host.clone(),
                token: held.token,
                credential_fingerprint: held.fingerprint,
                source: None,
            }),
            ..context.clone()
        };
        let response = self
            .rest(
                &pinned,
                GitHubRestInput {
                    host,
                    operation: input.operation.to_string(),
                    path: input.path,
                    if_none_match: previous.as_ref().map(|(etag, _)| etag.clone()),
                    ..GitHubRestInput::default()
                },
            )
            .await?;
        if response.status == 304
            && let Some(previous) = previous
        {
            let decoded = decode_with(input.cwd, input.operation, input.decode, &previous.1);
            self.validators.set(key, previous);
            return decoded;
        }
        let decoded = decode_with(input.cwd, input.operation, input.decode, &response.body)?;
        match response.headers.get("etag").map(|etag| etag.trim()) {
            Some(etag) if !etag.is_empty() => {
                let etag = etag.to_string();
                self.validators.set(key, (etag, response.body));
            }
            _ => self.validators.invalidate(&key),
        }
        Ok(decoded)
    }

    /// `diffFilesPage`.
    pub(super) async fn diff_files_page(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        page: usize,
        commit: Option<&str>,
    ) -> Result<GitHubPullRequestDiffSlice, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let paging = format!("per_page={DIFF_FILES_PAGE_SIZE}&page={page}");
        let number = input.number;
        let path = match commit {
            None => format!("repos/{owner}/{name}/pulls/{number}/files?{paging}"),
            Some(commit) => format!("repos/{owner}/{name}/commits/{commit}?{paging}"),
        };
        let response = self
            .rest(
                context,
                GitHubRestInput {
                    host: input.host.clone(),
                    operation: "getPullRequestDiff".to_string(),
                    path,
                    max_response_bytes: Some(DIFF_MAX_OUTPUT_BYTES),
                    timeout: Some(DIFF_TIMEOUT),
                    ..GitHubRestInput::default()
                },
            )
            .await?;
        // Byte-truncated responses are unparseable JSON prefixes.
        if response.truncated {
            return Err(read_error(
                &input.cwd,
                "getPullRequestDiff",
                format!("Page {page} of the changed files was too large to read."),
            ));
        }
        let decode = if commit.is_none() {
            decode_pull_request_files_json
        } else {
            decode_commit_files_json
        };
        let files = decode(response.body.trim())
            .map_err(|error| read_error(&input.cwd, "getPullRequestDiff", format!("{error:?}")))?;
        // Use raw row counts so malformed files cannot prematurely end pagination.
        let more_pages = files.raw_count >= DIFF_FILES_PAGE_SIZE;
        Ok(GitHubPullRequestDiffSlice {
            patch: files.patch,
            truncated: files.truncated,
            next_cursor: more_pages.then(|| (page + 1).to_string()),
            omitted_file_stats: (!files.omitted_file_stats.is_empty())
                .then_some(files.omitted_file_stats),
            withheld_files_readable: None,
        })
    }

    /// `getPullRequestDiffFileContents`.
    pub async fn get_pull_request_diff_file_contents(
        &self,
        context: &GitHubRequestContext,
        input: &DiffFileContentsInput,
    ) -> Result<DiffFileContents, GitHubPullRequestApiError> {
        const OPERATION: &str = "getPullRequestDiffFileContents";
        let pull_request = &input.pull_request;
        let commit = input.commit.as_deref();
        if commit.is_some_and(|commit| !is_commit_sha(commit)) {
            return Err(GitHubDiffCommitError {
                cwd: pull_request.cwd.clone(),
            }
            .into());
        }
        let (owner, name) = parse_repository_selector(&pull_request.repository);
        let number = pull_request.number;
        let read = |path: String| GitHubRestInput {
            host: pull_request.host.clone(),
            operation: OPERATION.to_string(),
            path,
            timeout: Some(DIFF_TIMEOUT),
            ..GitHubRestInput::default()
        };
        let path = match commit {
            None => format!("repos/{owner}/{name}/pulls/{number}"),
            Some(commit) => format!("repos/{owner}/{name}/commits/{commit}"),
        };
        let response = self.rest(context, read(path)).await?;
        let refs: Option<RevisionRefs> = from_json(&response.body).ok();
        let (base_ref, head_ref) = match refs {
            None => (None, None),
            Some(refs) if commit.is_none() => (
                refs.base.map(|base| base.sha),
                refs.head.map(|head| head.sha),
            ),
            Some(refs) => {
                let parent = refs
                    .parents
                    .and_then(|parents| parents.into_iter().next())
                    .map(|parent| parent.sha);
                (Some(parent.unwrap_or_default()), refs.sha)
            }
        };
        let root_commit_new_file = commit.is_some()
            && input.change_type == DiffChangeType::New
            && base_ref.as_deref() == Some("");
        let head_ref = head_ref.filter(|head| {
            is_commit_sha(head)
                && (root_commit_new_file || base_ref.as_deref().is_some_and(is_commit_sha))
        });
        let Some(head_ref) = head_ref else {
            return Err(GitHubDiffRevisionsUnavailableError {
                cwd: pull_request.cwd.clone(),
                number: pull_request.number as i64,
                commit: input.commit.clone(),
            }
            .into());
        };
        let base_ref = base_ref.unwrap_or_default();
        // A pull request's patch runs from the merge base, and the base branch may have moved on
        // since, so its old side is read there. Page 2 of a compare leaves out the file list; a
        // failed read falls back to the base branch tip.
        let old_ref = if commit.is_none() && input.change_type != DiffChangeType::New {
            let path =
                format!("repos/{owner}/{name}/compare/{base_ref}...{head_ref}?per_page=1&page=2");
            match self.rest(context, read(path)).await {
                Ok(response) => from_json::<MergeBase>(&response.body)
                    .ok()
                    .map(|compare| compare.merge_base_commit.sha)
                    .filter(|sha| is_commit_sha(sha))
                    .unwrap_or(base_ref),
                Err(_) => base_ref,
            }
        } else {
            base_ref
        };

        let read_file = |revision: &str, file_path: &str| {
            let encoded: Vec<String> = file_path.split('/').map(encode_uri_component).collect();
            let request = GitHubRestInput {
                accept: Some("application/vnd.github.raw+json".to_string()),
                max_response_bytes: Some(DIFF_FILE_MAX_OUTPUT_BYTES),
                ..read(format!(
                    "repos/{owner}/{name}/contents/{}?ref={}",
                    encoded.join("/"),
                    encode_uri_component(revision)
                ))
            };
            let file_path = file_path.to_string();
            async move {
                let response = self.rest(context, request).await?;
                if response.truncated || response.body.contains('\0') || response.invalid_utf8 {
                    let reason = if response.truncated {
                        "oversized"
                    } else {
                        "binary"
                    };
                    return Err(GitHubDiffFileContentsUnavailableError {
                        cwd: pull_request.cwd.clone(),
                        path: file_path,
                        reason: reason.to_string(),
                    }
                    .into());
                }
                Ok::<_, GitHubPullRequestApiError>(response.body)
            }
        };
        let old = (input.change_type != DiffChangeType::New)
            .then(|| read_file(&old_ref, &input.old_path));
        let new = (input.change_type != DiffChangeType::Deleted)
            .then(|| read_file(&head_ref, &input.new_path));
        let (old_contents, new_contents) = try_join(
            async move {
                match old {
                    Some(read) => read.await,
                    None => Ok(String::new()),
                }
            },
            async move {
                match new {
                    Some(read) => read.await,
                    None => Ok(String::new()),
                }
            },
        )
        .await?;
        Ok(DiffFileContents {
            old_contents,
            new_contents,
        })
    }

    /// `readAllCheckContexts`. Every check context of the head commit, a page at a time, for a
    /// rollup the detail read cut at its first hundred. Each page names the head it read, so a
    /// push mid-walk fails rather than mixing two revisions' checks.
    async fn read_all_check_contexts(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        allow_reserve: bool,
        first: GitHubCheckContextsPage,
    ) -> Result<(Vec<GitHubCheckContext>, bool), GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let mut target = Target::of(input, "getPullRequestDetail");
        target.allow_reserve = allow_reserve;
        let complete = first.next_cursor.is_some();
        let mut contexts = first.contexts;
        let mut after = first.next_cursor;
        let mut page = 1;
        while page < CHECK_CONTEXT_PAGES
            && let Some(cursor) = after.clone()
        {
            let result: RepositoryResult<CheckContextsPullRequest> = self
                .graphql(
                    context,
                    target,
                    &documents::PULL_REQUEST_CHECK_CONTEXTS,
                    json!({
                        "owner": owner,
                        "name": name,
                        "number": input.number,
                        "required": asks_required(&input.host),
                        "after": cursor,
                    }),
                )
                .await?;
            let next = to_pull_request_check_contexts_page(&result)
                .filter(|next| next.head_sha == first.head_sha);
            let Some(next) = next else {
                return Err(target.read_error("Pull request head changed while reading checks."));
            };
            if next.next_cursor == after {
                return Ok((contexts, true));
            }
            contexts.extend(next.contexts);
            after = next.next_cursor;
            page += 1;
        }
        Ok((contexts, !complete || after.is_some()))
    }

    /// `readRequestedReviewers`. The inner result is `read`'s own.
    pub(super) async fn read_requested_reviewers<A, Reading>(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        wanted: u32,
        read: impl Fn(u32) -> Reading,
    ) -> Result<Result<A, GitHubGraphQlError>, GitHubPullRequestApiError>
    where
        Reading: Future<Output = Result<A, GitHubGraphQlError>>,
    {
        let host = normalize_host(&input.host);
        let held = self.api.credential(context, &host, false).await?;
        let key = format!(
            "{}\0{host}\0{}\0{}",
            held.fingerprint,
            input.repository.to_lowercase(),
            input.number
        );
        if self.refused_reviewers.get(&key).is_some() {
            return Ok(read(0).await);
        }
        Ok(match read(wanted).await {
            Err(error) if is_refused_requested_reviewers_only(&error) => {
                self.refused_reviewers.set(key, ());
                read(0).await
            }
            answer => answer,
        })
    }

    /// `getPullRequestDetail`.
    pub async fn get_pull_request_detail(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
    ) -> Result<GitHubPullRequestCore, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let allow_reserve = context.interactive;
        let mut target = Target::of(input, "getPullRequestDetail");
        target.allow_reserve = allow_reserve;
        let read = |requested_reviewers: u32| {
            let variables = json!({
                "owner": owner,
                "name": name,
                "number": input.number,
                "headRef": format!("refs/pull/{}/head", input.number),
                "required": asks_required(&input.host),
                "requestedReviewers": requested_reviewers,
                "mergeQueue": input.host.to_lowercase() == "github.com",
            });
            async move {
                let answer = self
                    .call::<Value>(context, target, &documents::PULL_REQUEST_CORE, variables)
                    .await;
                tolerating_missing_pull_ref::<PullRequestCoreResult>(answer)
            }
        };
        let data = self
            .read_requested_reviewers(context, input, 100, read)
            .await?
            .map_err(|error| target.settle(error))?;
        let result: PullRequestCoreResult = typed(target, data.clone())?;
        let mut core = target.found(to_pull_request_core(&result))?;
        if !core.checks_truncated {
            return Ok(core);
        }
        let result: RepositoryResult<CheckContextsPullRequest> = typed(target, data)?;
        let first = target.found(to_pull_request_check_contexts_page(&result))?;
        let (contexts, truncated) = self
            .read_all_check_contexts(context, input, allow_reserve, first)
            .await?;
        let checks = pull_request_checks_from_contexts(&contexts);
        core.detail.checks = to_checks(Some(&contexts));
        core.detail.list_item.checks_state = checks.checks_state;
        core.checks_truncated = truncated;
        Ok(core)
    }

    /// `listHeadsByBranch`.
    async fn list_heads_by_branch(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        head_branch: &str,
    ) -> Result<(Vec<GitHubPullRequestHead>, bool), GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let target = Target::of(input, WORKFLOW_APPROVAL_OPERATION).reserved();
        let (pages, truncated) = self
            .read_pages(
                |page: &(Vec<GitHubPullRequestHead>, Option<String>)| page.1.clone(),
                None,
                |pages| {
                    pages.iter().map(|(heads, _)| heads.len()).sum::<usize>()
                        > WORKFLOW_APPROVAL_LIMIT
                },
                |after| {
                    let mut variables =
                        json!({ "owner": owner, "name": name, "head": head_branch });
                    if let Some(after) = after {
                        variables["after"] = Value::String(after);
                    }
                    async move {
                        let result = self
                            .graphql(context, target, &documents::PULL_REQUEST_HEADS, variables)
                            .await?;
                        let page = to_pull_request_heads(&result);
                        Ok((page.heads, page.next_cursor))
                    }
                },
            )
            .await?;
        let heads = pages.into_iter().flat_map(|(heads, _)| heads).collect();
        Ok((heads, truncated))
    }

    /// `listActionRequiredRuns`. `known` is the `KnownWorkflowRuns` reference.
    async fn list_action_required_runs(
        &self,
        context: &GitHubRequestContext,
        input: &WorkflowRunsInput,
        known: Option<&KnownWorkflowRuns>,
    ) -> Result<Vec<GitHubWorkflowRunApproval>, GitHubPullRequestApiError> {
        if let Some(known) = known.filter(|known| known.head_sha == input.head_sha) {
            let waits = |value: &Option<String>| value.as_deref() == Some("action_required");
            return Ok(known
                .runs
                .iter()
                // Maintainer-gated runs can report completed/action_required.
                .filter(|run| {
                    (waits(&run.conclusion) || waits(&run.status))
                        && run.head_branch.as_deref() == Some(input.head_branch.as_str())
                })
                .map(|run| GitHubWorkflowRunApproval {
                    id: run.id as u64,
                    name: run
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map_or_else(|| format!("Workflow run {}", run.id), str::to_string),
                    url: run
                        .html_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|url| !url.is_empty())
                        .map(str::to_string),
                })
                .collect());
        }
        let pull_request = &input.pull_request;
        let (owner, name) = parse_repository_selector(&pull_request.repository);
        let mut runs = Vec::new();
        let mut page = 1;
        while runs.len() <= WORKFLOW_APPROVAL_LIMIT {
            let path = format!(
                "repos/{owner}/{name}/actions/runs?head_sha={}&branch={}&event=pull_request&status=action_required&per_page=100&page={page}",
                encode_uri_component(&input.head_sha),
                encode_uri_component(&input.head_branch),
            );
            let read = self
                .rest_read(
                    context,
                    RestReadInput {
                        cwd: &pull_request.cwd,
                        host: &pull_request.host,
                        operation: WORKFLOW_APPROVAL_OPERATION,
                        path,
                        decode: |raw| {
                            decode_workflow_runs_json(raw).map_err(|error| format!("{error:?}"))
                        },
                    },
                )
                .await
                .map_err(|error| {
                    read_error(
                        &pull_request.cwd,
                        WORKFLOW_APPROVAL_OPERATION,
                        error.message(),
                    )
                })?;
            runs.extend(read.runs);
            if read.raw_count < 100 {
                break;
            }
            page += 1;
        }
        Ok(runs)
    }

    /// `listWorkflowRunsRequiringApproval`, for a pull request from another repository.
    pub async fn list_workflow_runs_requiring_approval(
        &self,
        context: &GitHubRequestContext,
        input: &WorkflowRunsInput,
        known: Option<&KnownWorkflowRuns>,
    ) -> Result<WorkflowRunApprovals, GitHubPullRequestApiError> {
        let pull_request = &input.pull_request;
        let refused = |reason: &str, observed: usize| {
            GitHubPullRequestApiError::from(GitHubWorkflowApprovalRefusedError {
                cwd: pull_request.cwd.clone(),
                number: pull_request.number as i64,
                reason: reason.to_string(),
                observed_count: observed as i64,
                limit: WORKFLOW_APPROVAL_LIMIT as i64,
            })
        };
        let scope = async {
            let (heads, truncated) = self
                .list_heads_by_branch(context, pull_request, &input.head_branch)
                .await?;
            if truncated || heads.len() > WORKFLOW_APPROVAL_LIMIT {
                return Err(refused("head-list-truncated", heads.len()));
            }
            let owner = input.head_repository_owner.to_lowercase();
            let exact: Vec<&GitHubPullRequestHead> = heads
                .iter()
                .filter(|head| {
                    head.head_sha == input.head_sha
                        && head.is_cross_repository == Some(true)
                        && head
                            .head_repository_owner
                            .as_ref()
                            .is_some_and(|login| login.to_lowercase() == owner)
                })
                .collect();
            if exact.len() != 1 || exact[0].number != pull_request.number {
                return Err(refused("head-not-unique", exact.len()));
            }
            Ok(())
        };
        let runs = async {
            let runs = self
                .list_action_required_runs(context, input, known)
                .await?;
            if runs.len() > WORKFLOW_APPROVAL_LIMIT {
                return Err(refused("run-list-truncated", runs.len()));
            }
            Ok(runs)
        };
        let ((), runs) = try_join(scope, runs).await?;
        Ok(runs)
    }
}

/// `toleratingMissingPullRef`: the data of an answer whose only errors are a missing pull ref,
/// when it still decodes.
pub(super) fn tolerating_missing_pull_ref<T: DeserializeOwned>(
    answer: Result<Value, GitHubGraphQlError>,
) -> Result<Value, GitHubGraphQlError> {
    let Err(GitHubGraphQlError::Client(GraphQlClientError { operation, reason })) = answer else {
        return answer;
    };
    if let Some(data) = is_missing_pull_ref_only(&reason)
        && serde_json::from_value::<T>(data.clone()).is_ok()
    {
        return Ok(data.clone());
    }
    Err(GitHubGraphQlError::Client(GraphQlClientError {
        operation,
        reason,
    }))
}

#[cfg(test)]
#[path = "subject_belongs_to_pull_request_tests.rs"]
mod tests;
