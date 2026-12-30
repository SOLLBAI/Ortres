#![allow(dead_code)]
//! Port of `GitLabPullRequestCli.ts` lines 1928–2384: withheld diffs, the GraphQL list, source
//! branch deletion, batched reads and the list operations.

use futures::{StreamExt, TryStreamExt};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

use super::git_lab_unknown_label_error::{
    DIFF_TIMEOUT_MS, GitLabMergeRequestDiffSlice, GitLabMergeRequestListBatch,
    GitLabPullRequestCli, GitLabPullRequestCliError, MAX_PAGE_SIZE,
    WITHHELD_FILE_DIFF_MAX_OUTPUT_BYTES, WITHHELD_FILE_MAX_LINE_LENGTH,
};
use super::project_path::{GraphqlListQueryInput, graphql_list_query, is_resume_after, project_path};
use super::query::{ApiInput, ListPageInput, MergeRequestInput, read_error};
use super::raw::{STAT_IIDS_PER_REQUEST, is_optional_read_failure, or_when_unanswered};
use super::{
    GitLabBranchDeletionRefusedError, GitLabBranchDeletionRefusedReason,
    GitLabMutationRefusedError, GitLabViewerUnavailableError,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::encode_uri_component;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::git_lab_merge_request_list_batch::decode_viewer_json;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::merge_messages_graphql_query::{
    GitLabMergeRequestListState, LIST_STATES_GRAPHQL_QUERY, decode_list_states_json,
    decode_merge_request_graphql_list_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::server_version_graphql_query::{
    GitLabLabelPermission, GitLabLineCounts, LABEL_PERMISSION_GRAPHQL_QUERY,
    MERGE_REQUEST_STATS_GRAPHQL_QUERY, SERVER_VERSION_GRAPHQL_QUERY,
    decode_graphql_list_support_json, decode_label_permission_json,
    decode_merge_request_stats_json, decode_mutation_errors_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::to_reactions::{
    GitLabSourceBranch, REPOSITORY_BLOBS_GRAPHQL_QUERY, SOURCE_BRANCH_GRAPHQL_QUERY,
    decode_branch_json, decode_repository_blobs_json, decode_source_branch_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::js_trim;
use crate::server_diff_file_revisions::{diff_file_section, truncate_long_diff_lines};

pub const STAT_REQUEST_CONCURRENCY: usize = 4;
pub const BLOB_PATHS_PER_REQUEST: usize = 100;

pub struct ListMergeRequestsInput<'a> {
    pub page: ListPageInput<'a>,
    pub graphql: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabMergeRequestStat {
    pub repository: String,
    pub number: i64,
    pub additions: i64,
    pub deletions: i64,
}

impl GitLabPullRequestCli {
    pub(super) async fn withheld_file_diff(
        &self,
        input: MergeRequestInput<'_>,
        commit: Option<&str>,
        path: &str,
    ) -> Result<GitLabMergeRequestDiffSlice, GitLabPullRequestCliError> {
        let error = |message: String| read_error(input.cwd, "getMergeRequestDiff", message);
        if commit.is_some() {
            return Err(error(
                "A commit's withheld files cannot be read one at a time.".to_string(),
            ));
        }
        let result = self
            .api(ApiInput {
                cwd: input.cwd,
                host: input.host,
                path: format!(
                    "projects/{}/merge_requests/{}/raw_diffs",
                    project_path(input.repository),
                    input.number
                ),
                max_output_bytes: Some(WITHHELD_FILE_DIFF_MAX_OUTPUT_BYTES),
                timeout_ms: Some(DIFF_TIMEOUT_MS),
                ..Default::default()
            })
            .await?;
        if result.stdout_truncated {
            return Err(error(format!("The diff for {path} is too large to load.")));
        }
        let section = diff_file_section(&result.stdout, path)
            .ok_or_else(|| error(format!("GitLab's diff does not include {path}.")))?;
        Ok(GitLabMergeRequestDiffSlice {
            patch: truncate_long_diff_lines(&section, WITHHELD_FILE_MAX_LINE_LENGTH),
            truncated: false,
            next_cursor: None,
            omitted_file_stats: None,
            withheld_files_readable: None,
        })
    }

    pub(super) async fn graphql_mutation(
        &self,
        cwd: &str,
        host: Option<&str>,
        operation: &str,
        graphql: &str,
        variables: Value,
    ) -> Result<(), GitLabPullRequestCliError> {
        let reasons = self
            .graphql_read(
                cwd,
                host,
                operation,
                graphql,
                variables,
                decode_mutation_errors_json,
            )
            .await?;
        if reasons.is_empty() {
            return Ok(());
        }
        Err(GitLabMutationRefusedError {
            cwd: cwd.to_string(),
            operation: operation.to_string(),
            reasons,
        }
        .into())
    }

    pub(super) async fn graphql_list_page(
        &self,
        input: &ListPageInput<'_>,
    ) -> Result<GitLabMergeRequestListBatch, GitLabPullRequestCliError> {
        let mut after = input.cursor.and_then(|cursor| cursor.resume_after.clone());
        let mut reads = input.limit.div_ceil(MAX_PAGE_SIZE) + 1;
        let mut collected = Vec::new();
        let mut states = IndexMap::new();
        let mut cursor_advance = 0;
        loop {
            let request = graphql_list_query(&GraphqlListQueryInput {
                repository: input.repository,
                state: input.state,
                involvement: input.involvement,
                viewer: input.viewer,
                query: input.query,
                filters: input.filters,
                first: input
                    .limit
                    .saturating_sub(collected.len())
                    .clamp(1, MAX_PAGE_SIZE),
                after: after.as_deref(),
            });
            let page = self
                .graphql_read(
                    input.cwd,
                    input.host,
                    "listMergeRequests",
                    &request.query,
                    Value::Object(request.variables),
                    decode_merge_request_graphql_list_json,
                )
                .await?;
            collected.extend(page.items);
            states.extend(page.states);
            cursor_advance += page.raw_count;
            let resume_after = page.end_cursor.filter(|cursor| is_resume_after(cursor));
            if page.has_next_page
                && resume_after.is_some()
                && collected.len() < input.limit
                && reads > 1
            {
                after = resume_after;
                reads -= 1;
                continue;
            }
            return Ok(GitLabMergeRequestListBatch {
                items: collected,
                truncated: page.has_next_page,
                cursor_advance,
                resume_after,
                list_states: Some(states),
            });
        }
    }

    pub(super) async fn label_permission(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabLabelPermission, GitLabPullRequestCliError> {
        or_when_unanswered(
            self.graphql_read(
                input.cwd,
                input.host,
                "getLabelPermission",
                LABEL_PERMISSION_GRAPHQL_QUERY,
                json!({ "fullPath": input.repository, "iid": input.number.to_string() }),
                decode_label_permission_json,
            )
            .await,
            GitLabLabelPermission {
                viewer_can_edit_labels: false,
                labels: None,
            },
        )
    }

    pub(super) async fn source_branch(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<Option<GitLabSourceBranch>, GitLabPullRequestCliError> {
        self.graphql_read(
            input.cwd,
            input.host,
            "getSourceBranch",
            SOURCE_BRANCH_GRAPHQL_QUERY,
            json!({ "fullPath": input.repository, "iid": input.number.to_string() }),
            decode_source_branch_json,
        )
        .await
    }

    pub(super) async fn delete_source_branch(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<(), GitLabPullRequestCliError> {
        let refuse = |reason| {
            GitLabPullRequestCliError::from(GitLabBranchDeletionRefusedError {
                cwd: input.cwd.to_string(),
                number: input.number,
                reason,
            })
        };
        let source = self.source_branch(input).await?.ok_or_else(|| {
            read_error(
                input.cwd,
                "getSourceBranch",
                "GitLab reported no merge request.",
            )
        })?;
        if source.open {
            return Err(refuse(GitLabBranchDeletionRefusedReason::Open));
        }
        if !source.can_delete {
            return Err(refuse(GitLabBranchDeletionRefusedReason::NotAllowed));
        }
        let (Some(project), Some(head_sha)) = (&source.source_project, &source.head_sha) else {
            return Err(refuse(GitLabBranchDeletionRefusedReason::SourceUnavailable));
        };
        let path = format!(
            "projects/{}/repository/branches/{}",
            project_path(project),
            encode_uri_component(&source.branch)
        );
        let result = self
            .api(ApiInput {
                cwd: input.cwd,
                host: input.host,
                path: path.clone(),
                ..Default::default()
            })
            .await?;
        let branch = decode_branch_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(input.cwd, "getSourceBranch", cause))?;
        if branch.is_default {
            return Err(refuse(GitLabBranchDeletionRefusedReason::DefaultBranch));
        }
        if branch.head_sha.as_ref() != Some(head_sha) {
            return Err(refuse(GitLabBranchDeletionRefusedReason::HeadChanged));
        }
        let authored_at = branch
            .head_authored_date
            .and_then(|date| date.parse::<jiff::Timestamp>().ok())
            .and_then(|date| {
                jiff::fmt::rfc2822::DateTimePrinter::new()
                    .timestamp_to_rfc9110_string(&date)
                    .ok()
            });
        self.api(ApiInput {
            cwd: input.cwd,
            host: input.host,
            path,
            method: Some("DELETE"),
            headers: authored_at
                .map(|date| format!("If-Unmodified-Since: {date}"))
                .into_iter()
                .collect(),
            ..Default::default()
        })
        .await?;
        Ok(())
    }

    pub(super) async fn merge_request_stats(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
        numbers: &[i64],
    ) -> Result<IndexMap<i64, GitLabLineCounts>, GitLabPullRequestCliError> {
        let iids: Vec<String> = numbers.iter().map(i64::to_string).collect();
        self.graphql_read(
            cwd,
            host,
            "listMergeRequestStats",
            MERGE_REQUEST_STATS_GRAPHQL_QUERY,
            json!({ "fullPath": repository, "iids": iids }),
            decode_merge_request_stats_json,
        )
        .await
    }

    pub async fn list_merge_request_stats(
        &self,
        cwd: &str,
        host: Option<&str>,
        change_requests: &[(String, i64)],
    ) -> Result<Vec<GitLabMergeRequestStat>, GitLabPullRequestCliError> {
        let mut by_repository: IndexMap<&str, IndexSet<i64>> = IndexMap::new();
        for (repository, number) in change_requests {
            by_repository.entry(repository).or_default().insert(*number);
        }
        let mut reads = Vec::new();
        for (repository, numbers) in by_repository {
            let numbers: Vec<i64> = numbers.into_iter().collect();
            for batch in numbers.chunks(STAT_IIDS_PER_REQUEST) {
                reads.push((repository, batch.to_vec()));
            }
        }
        // Boxed and gathered first: a closure inside the stream hides that the whole is `Send`.
        let reads: Vec<_> = (reads.into_iter())
            .map(|(repository, numbers)| {
                futures::FutureExt::boxed(async move {
                    match self
                        .merge_request_stats(cwd, host, repository, &numbers)
                        .await
                    {
                        Ok(stats) => Ok(numbers
                            .iter()
                            .filter_map(|number| {
                                stats.get(number).map(|stat| GitLabMergeRequestStat {
                                    repository: repository.to_string(),
                                    number: *number,
                                    additions: stat.additions,
                                    deletions: stat.deletions,
                                })
                            })
                            .collect()),
                        Err(cause) if is_optional_read_failure(&cause) => {
                            tracing::warn!(
                                repository,
                                reason = %cause,
                                "GitLab merge request line count read failed"
                            );
                            Ok(Vec::new())
                        }
                        Err(cause) => Err(cause),
                    }
                })
            })
            .collect();
        let results: Vec<Vec<GitLabMergeRequestStat>> = futures::stream::iter(reads)
            .buffered(STAT_REQUEST_CONCURRENCY)
            .try_collect()
            .await?;
        Ok(results.into_iter().flatten().collect())
    }

    pub(super) async fn blobs_at(
        &self,
        input: MergeRequestInput<'_>,
        reference: &str,
        paths: &[String],
    ) -> Result<Option<IndexMap<String, String>>, GitLabPullRequestCliError> {
        self.graphql_read(
            input.cwd,
            input.host,
            "getFileRevisions",
            REPOSITORY_BLOBS_GRAPHQL_QUERY,
            json!({ "fullPath": input.repository, "ref": reference, "paths": paths }),
            decode_repository_blobs_json,
        )
        .await
    }

    pub async fn get_file_revisions(
        &self,
        input: MergeRequestInput<'_>,
        paths: &[String],
    ) -> Result<IndexMap<String, String>, GitLabPullRequestCliError> {
        let mut revisions = IndexMap::new();
        if paths.is_empty() {
            return Ok(revisions);
        }
        let refs = self.get_diff_refs(input).await?;
        let reads: Vec<_> = (paths.chunks(BLOB_PATHS_PER_REQUEST))
            .map(|batch| {
                let head = refs.head_sha.as_str();
                futures::FutureExt::boxed(async move {
                    self.blobs_at(input, head, batch)
                        .await
                        .map(|page| (batch, page))
                })
            })
            .collect();
        let pages: Vec<_> = futures::stream::iter(reads)
            .buffered(2)
            .try_collect()
            .await?;
        for (batch, page) in pages {
            let Some(page) = page else {
                continue;
            };
            revisions.extend(page);
            for path in batch {
                revisions.entry(path.clone()).or_default();
            }
        }
        Ok(revisions)
    }

    pub(super) async fn list_states_of(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
        numbers: &[i64],
    ) -> Result<IndexMap<i64, GitLabMergeRequestListState>, GitLabPullRequestCliError> {
        let iids: Vec<String> = numbers.iter().map(i64::to_string).collect();
        self.graphql_read(
            cwd,
            host,
            "getListStates",
            LIST_STATES_GRAPHQL_QUERY,
            json!({ "fullPath": repository, "iids": iids }),
            decode_list_states_json,
        )
        .await
    }

    pub async fn get_viewer_username(
        &self,
        cwd: &str,
        host: Option<&str>,
    ) -> Result<String, GitLabPullRequestCliError> {
        let result = self
            .api(ApiInput {
                cwd,
                host,
                path: "user".to_string(),
                ..Default::default()
            })
            .await?;
        decode_viewer_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(cwd, "getViewerUsername", cause))?
            .ok_or_else(|| {
                GitLabViewerUnavailableError {
                    cwd: cwd.to_string(),
                }
                .into()
            })
    }

    pub async fn list_merge_requests(
        &self,
        input: ListMergeRequestsInput<'_>,
    ) -> Result<GitLabMergeRequestListBatch, GitLabPullRequestCliError> {
        let ListMergeRequestsInput { page, graphql } = input;
        let via_graphql = match page.cursor {
            None => graphql,
            Some(cursor) => cursor.resume_after.is_some(),
        };
        if !via_graphql {
            return self.list_page(page).await;
        }
        match self.graphql_list_page(&page).await {
            Err(cause) if page.cursor.is_none() && is_optional_read_failure(&cause) => {
                tracing::warn!(
                    repository = page.repository,
                    reason = %cause,
                    "GitLab GraphQL merge request list failed; reading REST instead"
                );
                self.list_page(page).await
            }
            read => read,
        }
    }

    pub async fn supports_graphql_list(
        &self,
        cwd: &str,
        host: Option<&str>,
    ) -> Result<bool, GitLabPullRequestCliError> {
        self.graphql_read(
            cwd,
            host,
            "supportsGraphqlList",
            SERVER_VERSION_GRAPHQL_QUERY,
            json!({}),
            decode_graphql_list_support_json,
        )
        .await
    }
}
