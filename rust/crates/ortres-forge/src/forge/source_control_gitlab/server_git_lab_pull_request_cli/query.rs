#![allow(dead_code)]
//! Port of `GitLabPullRequestCli.ts` lines 1005–1461: the `glab api` call and the paged reads.

use std::collections::HashMap;

use serde_json::Value;

use super::git_lab_unknown_label_error::{
    CONVERSATION_PAGES, DIFF_MAX_OUTPUT_BYTES, DIFF_TIMEOUT_MS, GitLabDiscussionThreads,
    GitLabMergeRequestListBatch, GitLabPullRequestCli, GitLabPullRequestCliError,
    MAX_PAGE_SIZE, MERGE_REQUEST_LIST_MAX_OUTPUT_BYTES, diff_page_size,
};
use super::project_path::{
    Params, filter_params, involvement_params, project_path, search_params, state_param,
};
use super::GitLabMergeRequestReadError;
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::{
    ExecuteInput, encode_uri_component,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::GitLabCliError;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::{
    GitLabLabel, GitLabMergeRequestListItem,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::git_lab_merge_request_list_batch::{
    decode_discussions_json, decode_merge_request_list_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::git_lab_revert_target::{
    decode_commits_json, decode_merge_request_changes_json, decode_merge_request_diffs_json,
    decode_notes_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::js_trim;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_checks_state::PullRequestComment;
use crate::server_pull_request_provider::ProviderListCursor;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestAction, PullRequestInvolvement, PullRequestListFilters, PullRequestMergeMethod,
};
use crate::server_source_control_host::SourceControlProcessOutput;

pub fn query(params: &[(&str, String)]) -> String {
    params
        .iter()
        .map(|(key, value)| format!("{key}={}", encode_uri_component(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// REST names every label; GraphQL's `labels(first: 100)` only colours the ones on its page.
pub fn colour_labels(rest: Vec<GitLabLabel>, graphql: Option<&[GitLabLabel]>) -> Vec<GitLabLabel> {
    let Some(graphql) = graphql else {
        return rest;
    };
    let by_name: HashMap<&str, &GitLabLabel> = graphql
        .iter()
        .map(|label| (label.name.as_str(), label))
        .collect();
    rest.into_iter()
        .map(|label| {
            by_name
                .get(label.name.as_str())
                .map_or(label, |&coloured| coloured.clone())
        })
        .collect()
}

/// `actionArgs`; `None` is the TypeScript's `throw` for an action GitLab does not have.
pub fn action_args(
    action: PullRequestAction,
    merge_method: Option<PullRequestMergeMethod>,
    merge_trains_enabled: bool,
) -> Option<Vec<&'static str>> {
    let squash = merge_method == Some(PullRequestMergeMethod::Squash);
    let merge = |auto_merge: &'static str| {
        let mut args = vec!["merge", auto_merge, "--yes"];
        if squash {
            args.push("--squash");
        }
        args
    };
    Some(match action {
        // Merge trains only enqueue through auto-merge; an immediate merge skips the train.
        PullRequestAction::Merge => merge(if merge_trains_enabled {
            "--auto-merge=true"
        } else {
            "--auto-merge=false"
        }),
        PullRequestAction::EnableAutoMerge => merge("--auto-merge=true"),
        PullRequestAction::DisableAutoMerge | PullRequestAction::Revert => Vec::new(),
        PullRequestAction::Ready => vec!["update", "--ready"],
        PullRequestAction::Draft => vec!["update", "--draft"],
        PullRequestAction::Close => vec!["close"],
        PullRequestAction::UpdateBranch => vec!["rebase"],
        PullRequestAction::Reopen => vec!["reopen"],
        PullRequestAction::ApproveWorkflows | PullRequestAction::DeleteBranch => return None,
    })
}

/// The merge request most operations are about.
#[derive(Debug, Clone, Copy)]
pub struct MergeRequestInput<'a> {
    pub cwd: &'a str,
    pub host: Option<&'a str>,
    pub repository: &'a str,
    pub number: i64,
}

#[derive(Default)]
pub struct ApiInput<'a> {
    pub cwd: &'a str,
    pub host: Option<&'a str>,
    pub path: String,
    pub method: Option<&'a str>,
    pub stdin: Option<String>,
    pub headers: Vec<String>,
    pub max_output_bytes: Option<usize>,
    pub timeout_ms: Option<u64>,
}

pub struct ListPageInput<'a> {
    pub cwd: &'a str,
    pub host: Option<&'a str>,
    pub repository: &'a str,
    pub state: &'a str,
    pub involvement: PullRequestInvolvement,
    pub viewer: &'a str,
    pub limit: usize,
    pub query: Option<&'a str>,
    pub cursor: Option<&'a ProviderListCursor>,
    pub filters: Option<&'a PullRequestListFilters>,
}

pub struct GitLabDiffPage {
    pub patch: String,
    pub truncated: bool,
    pub next_cursor: Option<String>,
    pub withheld_paths: Vec<String>,
    pub legacy: bool,
}

pub struct GitLabNotesRead {
    pub comments: Vec<PullRequestComment>,
    pub truncated: bool,
}

/// `isVcsProcessExitError(error.cause) && error.cause.failureKind === "not-found"`.
pub(super) fn is_not_found(error: &GitLabCliError) -> bool {
    let GitLabCliError::Command(error) = error else {
        return false;
    };
    error
        .context
        .cause
        .as_deref()
        .and_then(|cause| serde_json::from_str::<Value>(cause).ok())
        .is_some_and(|cause| {
            cause["_tag"] == "VcsProcessExitError" && cause["failureKind"] == "not-found"
        })
}

pub(super) fn read_error(
    cwd: &str,
    operation: &str,
    cause: impl Into<String>,
) -> GitLabPullRequestCliError {
    GitLabMergeRequestReadError {
        cwd: cwd.to_string(),
        operation: operation.to_string(),
        cause: cause.into(),
    }
    .into()
}

impl GitLabPullRequestCli {
    pub(super) async fn api(
        &self,
        input: ApiInput<'_>,
    ) -> Result<SourceControlProcessOutput, GitLabPullRequestCliError> {
        let mut args = vec!["api".to_string(), input.path];
        if let Some(method) = input.method {
            args.extend(["--method".to_string(), method.to_string()]);
        }
        if input.stdin.is_some() {
            args.extend(
                ["--input", "-", "--header", "Content-Type: application/json"].map(String::from),
            );
        }
        for header in input.headers {
            args.extend(["--header".to_string(), header]);
        }
        self.execute(ExecuteInput {
            cwd: input.cwd.to_string(),
            host: input.host.map(str::to_string),
            args,
            stdin: input.stdin,
            max_output_bytes: input.max_output_bytes,
            timeout_ms: input.timeout_ms,
            ..Default::default()
        })
        .await
    }

    /// `GET projects/<repository>/merge_requests/<number><suffix>`.
    pub(super) async fn read_merge_request(
        &self,
        input: MergeRequestInput<'_>,
        suffix: &str,
    ) -> Result<SourceControlProcessOutput, GitLabPullRequestCliError> {
        self.api(ApiInput {
            cwd: input.cwd,
            host: input.host,
            path: format!(
                "projects/{}/merge_requests/{}{suffix}",
                project_path(input.repository),
                input.number
            ),
            ..Default::default()
        })
        .await
    }

    pub(super) async fn list_page(
        &self,
        input: ListPageInput<'_>,
    ) -> Result<GitLabMergeRequestListBatch, GitLabPullRequestCliError> {
        let delivered = input
            .cursor
            .map_or(0, |cursor| usize::try_from(cursor.delivered).unwrap_or(0));
        let per_page = (input.limit + 1).min(MAX_PAGE_SIZE);
        let first_page = delivered / per_page + 1;
        let last_page = (delivered + input.limit) / per_page + 1;
        let mut collected: Vec<GitLabMergeRequestListItem> = Vec::new();
        let mut cursor_advance = 0;
        let mut page = first_page;
        loop {
            let skip_on_first_page = if page == first_page {
                delivered % per_page
            } else {
                0
            };
            let mut params: Params = vec![("state", state_param(input.state).to_string())];
            params.extend(involvement_params(input.involvement, input.viewer));
            params.extend(search_params(input.query));
            params.extend(filter_params(
                input.filters,
                input.involvement,
                input.viewer,
            ));
            params.extend([
                ("order_by", "updated_at".to_string()),
                ("sort", "desc".to_string()),
                ("with_labels_details", "true".to_string()),
                ("per_page", per_page.to_string()),
                ("page", page.to_string()),
            ]);
            let result = self
                .api(ApiInput {
                    cwd: input.cwd,
                    host: input.host,
                    path: format!(
                        "projects/{}/merge_requests?{}",
                        project_path(input.repository),
                        query(&params)
                    ),
                    max_output_bytes: Some(MERGE_REQUEST_LIST_MAX_OUTPUT_BYTES),
                    ..Default::default()
                })
                .await?;
            let batch = |items, truncated, cursor_advance| GitLabMergeRequestListBatch {
                items,
                truncated,
                cursor_advance,
                resume_after: None,
                list_states: None,
            };
            let raw = js_trim(&result.stdout);
            if raw.is_empty() {
                return Ok(batch(collected, false, cursor_advance));
            }
            let decoded = decode_merge_request_list_json(raw)
                .map_err(|cause| read_error(input.cwd, "listMergeRequests", cause))?;
            let raw_count = decoded.raw_count;
            let (raw_indexes, page_items): (Vec<usize>, Vec<GitLabMergeRequestListItem>) = decoded
                .raw_indexes
                .into_iter()
                .zip(decoded.items)
                .filter(|(raw_index, _)| *raw_index >= skip_on_first_page)
                .unzip();
            let remaining = input.limit.saturating_sub(collected.len());
            let last_item_raw_index = remaining
                .checked_sub(1)
                .and_then(|at| raw_indexes.get(at).copied());
            if let Some(last) = last_item_raw_index {
                let consumed = last + 1 - skip_on_first_page;
                collected.extend(page_items.into_iter().take(remaining));
                return Ok(batch(
                    collected,
                    last + 1 < raw_count || raw_count == per_page,
                    cursor_advance + consumed,
                ));
            }
            collected.extend(page_items);
            cursor_advance += raw_count.saturating_sub(skip_on_first_page);
            if raw_count < per_page {
                return Ok(batch(collected, false, cursor_advance));
            }
            if page >= last_page {
                return Ok(batch(collected, true, cursor_advance));
            }
            page += 1;
        }
    }

    pub(super) async fn diff_page(
        &self,
        input: MergeRequestInput<'_>,
        page: i64,
        commit: Option<&str>,
    ) -> Result<GitLabDiffPage, GitLabPullRequestCliError> {
        let project = project_path(input.repository);
        let diffs = match commit {
            None => format!("merge_requests/{}/diffs", input.number),
            Some(commit) => format!("repository/commits/{commit}/diff"),
        };
        let diff_api = |path: String| ApiInput {
            cwd: input.cwd,
            host: input.host,
            path,
            max_output_bytes: Some(DIFF_MAX_OUTPUT_BYTES),
            timeout_ms: Some(DIFF_TIMEOUT_MS),
            ..Default::default()
        };
        let params: Params = vec![
            ("per_page", diff_page_size(commit).to_string()),
            ("page", page.to_string()),
        ];
        let first = self
            .api(diff_api(format!(
                "projects/{project}/{diffs}?{}",
                query(&params)
            )))
            .await;
        let (result, legacy) = match first {
            Ok(result) => (result, false),
            Err(GitLabPullRequestCliError::Cli(error))
                if commit.is_none() && page == 1 && is_not_found(&error) =>
            {
                let path = format!(
                    "projects/{project}/merge_requests/{}/changes?access_raw_diffs=true",
                    input.number
                );
                (self.api(diff_api(path)).await?, true)
            }
            Err(error) => return Err(error),
        };
        if result.stdout_truncated {
            return Err(read_error(
                input.cwd,
                "getMergeRequestDiff",
                format!("Page {page} of the merge request diff was too large to read."),
            ));
        }
        let decode = if legacy {
            decode_merge_request_changes_json
        } else {
            decode_merge_request_diffs_json
        };
        let decoded = decode(js_trim(&result.stdout))
            .map_err(|cause| read_error(input.cwd, "getMergeRequestDiff", cause))?;
        let more_pages = !legacy && decoded.raw_count >= diff_page_size(commit);
        let mut patch = decoded.patch;
        if !patch.is_empty() && !patch.ends_with('\n') {
            patch.push('\n');
        }
        Ok(GitLabDiffPage {
            patch,
            truncated: decoded.truncated,
            next_cursor: more_pages.then(|| (page + 1).to_string()),
            withheld_paths: decoded.withheld_paths,
            legacy,
        })
    }

    /// Reads diff pages until every header is present or GitLab has no more.
    pub(super) async fn patch_covering(
        &self,
        input: MergeRequestInput<'_>,
        headers: &[String],
    ) -> Result<String, GitLabPullRequestCliError> {
        let mut collected = String::new();
        let mut page = 1;
        loop {
            let searched = format!("\n{collected}");
            if headers
                .iter()
                .all(|header| searched.contains(&format!("\n{header}")))
            {
                return Ok(collected);
            }
            let slice = self.diff_page(input, page, None).await?;
            collected.push_str(&slice.patch);
            if slice.next_cursor.is_none() {
                return Ok(collected);
            }
            page += 1;
        }
    }

    pub(super) async fn notes_page(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabNotesRead, GitLabPullRequestCliError> {
        let mut comments = Vec::new();
        let mut page = 1;
        loop {
            let params: Params = vec![
                ("per_page", MAX_PAGE_SIZE.to_string()),
                ("page", page.to_string()),
                ("order_by", "created_at".to_string()),
                ("sort", "asc".to_string()),
            ];
            let result = self
                .read_merge_request(input, &format!("/notes?{}", query(&params)))
                .await?;
            let decoded = decode_notes_json(js_trim(&result.stdout))
                .map_err(|cause| read_error(input.cwd, "listNotes", cause))?;
            comments.extend(decoded.comments);
            let short = decoded.raw_count < MAX_PAGE_SIZE;
            if short || page >= CONVERSATION_PAGES {
                return Ok(GitLabNotesRead {
                    comments,
                    truncated: !short,
                });
            }
            page += 1;
        }
    }

    pub(super) async fn discussions_page(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabDiscussionThreads, GitLabPullRequestCliError> {
        let mut read = GitLabDiscussionThreads {
            threads: Vec::new(),
            diff_refs_by_thread_id: HashMap::new(),
            overview_finding_ids: Vec::new(),
            truncated: false,
        };
        let mut page = 1;
        loop {
            let params: Params = vec![
                ("per_page", MAX_PAGE_SIZE.to_string()),
                ("page", page.to_string()),
            ];
            let result = self
                .read_merge_request(input, &format!("/discussions?{}", query(&params)))
                .await?;
            let decoded = decode_discussions_json(js_trim(&result.stdout))
                .map_err(|cause| read_error(input.cwd, "listDiscussions", cause))?;
            read.threads.extend(decoded.threads);
            read.diff_refs_by_thread_id
                .extend(decoded.diff_refs_by_thread_id);
            read.overview_finding_ids
                .extend(decoded.overview_finding_ids);
            let short = decoded.raw_count < MAX_PAGE_SIZE;
            if short || page >= CONVERSATION_PAGES {
                read.truncated = !short;
                return Ok(read);
            }
            page += 1;
        }
    }

    pub(super) async fn sole_commit_sha(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<Option<String>, GitLabPullRequestCliError> {
        let result = self
            .read_merge_request(input, "/commits?per_page=2")
            .await?;
        let mut commits = decode_commits_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(input.cwd, "runMergeRequestAction", cause))?;
        Ok(match (commits.pop(), commits.is_empty()) {
            (Some(only), true) => Some(only.oid),
            _ => None,
        })
    }
}
