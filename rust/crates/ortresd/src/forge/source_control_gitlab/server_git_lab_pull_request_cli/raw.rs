#![allow(dead_code)]
//! Port of `GitLabPullRequestCli.ts` lines 1462–1927: revert and the single reads the service
//! operations are built from.

use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

use super::git_lab_unknown_label_error::{
    CONVERSATION_PAGES, GitLabPullRequestCli, GitLabPullRequestCliError, MAX_PAGE_SIZE,
};
use super::project_path::{
    Params, REFERENCE_PAGE_SIZE, ReferencePage, host_search_params, project_path, search_params,
};
use super::query::{ApiInput, MergeRequestInput, query, read_error};
use super::{
    GitLabDiffCommitParentUnavailableError, GitLabDiffRefsUnavailableError,
    GitLabRevertUnavailableError, GitLabRevertUnavailableReason,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::encode_uri_component;
use crate::forge::source_control_gitlab::server_git_lab_cli::GitLabCliError;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::git_lab_merge_request_list_batch::{
    GitLabProjectLabel, GitLabProjectUsers, decode_diff_refs_json,
    decode_merge_request_detail_json, decode_project_labels_json, decode_project_users_json,
    decode_reference_candidates_json, decode_trigger_job_checks_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::git_lab_revert_target::{
    AWARD_EMOJI_GRAPHQL_QUERY, decode_commit_diff_refs_json, decode_revert_target_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::server_version_graphql_query::{
    GitLabFileStats, MERGE_REQUEST_FILE_STATS_GRAPHQL_QUERY,
    decode_merge_request_file_stats_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::to_changed_files::{
    DecodeFailure, PIPELINE_STAGES_GRAPHQL_QUERY, decode_pipeline_stage_checks_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::to_reactions::decode_award_emoji_json;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::{
    GitLabDiffRefs, GitLabHeadPipeline, GitLabMergeRequestDetail,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::js_trim;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_actor::PullRequestCheck;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_checks_state::PullRequestReaction;

/// Deletes the revert branch if the revert is dropped part way, as `Effect.onError` does on an
/// interrupt.
struct RevertBranch {
    cli: GitLabPullRequestCli,
    cwd: String,
    host: Option<String>,
    path: String,
    armed: bool,
}

impl RevertBranch {
    /// Best effort: the failure that stopped the revert is the one to report.
    async fn delete(cli: &GitLabPullRequestCli, cwd: &str, host: Option<&str>, path: String) {
        let _ = cli
            .api(ApiInput {
                cwd,
                host,
                path,
                method: Some("DELETE"),
                ..Default::default()
            })
            .await;
    }
}

impl Drop for RevertBranch {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let cli = self.cli.clone();
        let (cwd, host, path) = (self.cwd.clone(), self.host.clone(), self.path.clone());
        runtime.spawn(async move { Self::delete(&cli, &cwd, host.as_deref(), path).await });
    }
}

pub const STAT_IIDS_PER_REQUEST: usize = 100;

pub struct GitLabProjectLabelsRead {
    pub labels: Vec<GitLabProjectLabel>,
    pub truncated: bool,
}

pub struct GitLabAwards {
    pub reactions: Vec<PullRequestReaction>,
    pub reactions_by_note_id: IndexMap<String, Vec<PullRequestReaction>>,
    pub edited_at_by_note_id: IndexMap<String, String>,
    pub bot_logins: IndexSet<String>,
}

pub fn award_subject_path(repository: &str, number: i64, note_id: Option<&str>) -> String {
    let merge_request = format!(
        "projects/{}/merge_requests/{number}",
        project_path(repository)
    );
    match note_id {
        None => format!("{merge_request}/award_emoji"),
        Some(note_id) => format!(
            "{merge_request}/notes/{}/award_emoji",
            encode_uri_component(note_id)
        ),
    }
}

pub fn is_optional_read_failure(cause: &GitLabPullRequestCliError) -> bool {
    !matches!(
        cause,
        GitLabPullRequestCliError::Cli(
            GitLabCliError::Unavailable(_)
                | GitLabCliError::Authentication(_)
                | GitLabCliError::RateLimit(_)
        )
    )
}

pub fn or_when_unanswered<A>(
    read: Result<A, GitLabPullRequestCliError>,
    fallback: A,
) -> Result<A, GitLabPullRequestCliError> {
    match read {
        Err(cause) if is_optional_read_failure(&cause) => Ok(fallback),
        read => read,
    }
}

impl GitLabPullRequestCli {
    pub(super) async fn revert_merge_request(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<(), GitLabPullRequestCliError> {
        let project = format!("projects/{}", project_path(input.repository));
        let write = |path: String, body: Value| {
            self.api(ApiInput {
                cwd: input.cwd,
                host: input.host,
                path: format!("{project}/{path}"),
                method: Some("POST"),
                stdin: Some(body.to_string()),
                ..Default::default()
            })
        };
        let raw = self.read_merge_request(input, "").await?;
        let target = decode_revert_target_json(js_trim(&raw.stdout))
            .map_err(|cause| read_error(input.cwd, "runMergeRequestAction", cause))?;
        let unavailable = |reason| {
            GitLabPullRequestCliError::from(GitLabRevertUnavailableError {
                cwd: input.cwd.to_string(),
                number: input.number,
                reason,
            })
        };
        if !target.merged {
            return Err(unavailable(GitLabRevertUnavailableReason::NotMerged));
        }
        let commit_sha = match target.commit_sha {
            Some(sha) => sha,
            None => self
                .sole_commit_sha(input)
                .await?
                .ok_or_else(|| unavailable(GitLabRevertUnavailableReason::SeveralCommits))?,
        };
        let branch = format!("revert-{}", commit_sha.get(..8).unwrap_or(&commit_sha));
        write(
            "repository/branches".to_string(),
            json!({ "branch": branch, "ref": target.target_branch }),
        )
        .await?;
        let mut created = RevertBranch {
            cli: self.clone(),
            cwd: input.cwd.to_string(),
            host: input.host.map(str::to_string),
            path: format!(
                "{project}/repository/branches/{}",
                encode_uri_component(&branch)
            ),
            armed: true,
        };
        let reverted = async {
            write(
                format!("repository/commits/{commit_sha}/revert"),
                json!({ "branch": branch }),
            )
            .await?;
            write(
                "merge_requests".to_string(),
                json!({
                    "source_branch": branch,
                    "target_branch": target.target_branch,
                    "title": format!("Revert \"{}\"", target.title),
                    "description": format!("This reverts merge request !{}", input.number),
                    "remove_source_branch": true,
                }),
            )
            .await
        }
        .await;
        created.armed = false;
        if let Err(error) = reverted {
            RevertBranch::delete(self, input.cwd, input.host, created.path.clone()).await;
            return Err(error);
        }
        Ok(())
    }

    pub(super) async fn get_diff_refs(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabDiffRefs, GitLabPullRequestCliError> {
        let result = self.read_merge_request(input, "").await?;
        decode_diff_refs_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(input.cwd, "getDiffRefs", cause))?
            .ok_or_else(|| {
                GitLabDiffRefsUnavailableError {
                    cwd: input.cwd.to_string(),
                    number: input.number,
                }
                .into()
            })
    }

    pub(super) async fn get_commit_diff_refs(
        &self,
        input: MergeRequestInput<'_>,
        commit: &str,
        allow_root: bool,
    ) -> Result<GitLabDiffRefs, GitLabPullRequestCliError> {
        let result = self
            .api(ApiInput {
                cwd: input.cwd,
                host: input.host,
                path: format!(
                    "projects/{}/repository/commits/{commit}",
                    project_path(input.repository)
                ),
                ..Default::default()
            })
            .await?;
        let decoded = decode_commit_diff_refs_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(input.cwd, "getMergeRequestDiffFileContents", cause))?;
        match decoded {
            Some(refs) => Ok(refs),
            None if allow_root => Ok(GitLabDiffRefs {
                base_sha: String::new(),
                head_sha: commit.to_string(),
                start_sha: String::new(),
            }),
            None => Err(GitLabDiffCommitParentUnavailableError {
                cwd: input.cwd.to_string(),
                commit: commit.to_string(),
            }
            .into()),
        }
    }

    pub(super) async fn merge_request_detail(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabMergeRequestDetail, GitLabPullRequestCliError> {
        let params: Params = vec![("include_diverged_commits_count", "true".to_string())];
        let result = self
            .read_merge_request(input, &format!("?{}", query(&params)))
            .await?;
        decode_merge_request_detail_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(input.cwd, "getMergeRequestDetail", cause))
    }

    pub(super) async fn trigger_job_checks(
        &self,
        cwd: &str,
        pipeline: &GitLabHeadPipeline,
    ) -> Vec<PullRequestCheck> {
        let params: Params = vec![("per_page", MAX_PAGE_SIZE.to_string())];
        let result = self
            .api(ApiInput {
                cwd,
                path: format!(
                    "projects/{}/pipelines/{}/bridges?{}",
                    pipeline.project_id,
                    pipeline.id,
                    query(&params)
                ),
                ..Default::default()
            })
            .await;
        match result.map(|result| decode_trigger_job_checks_json(js_trim(&result.stdout))) {
            Ok(Ok(decoded)) if decoded.raw_count < MAX_PAGE_SIZE => decoded.checks,
            _ => Vec::new(),
        }
    }

    pub(super) async fn pipeline_stage_checks(
        &self,
        input: MergeRequestInput<'_>,
        url: &str,
    ) -> Option<Vec<PullRequestCheck>> {
        let origin = reqwest::Url::parse(url)
            .ok()?
            .origin()
            .ascii_serialization();
        self.graphql_read(
            input.cwd,
            input.host,
            "getPipelineStageChecks",
            PIPELINE_STAGES_GRAPHQL_QUERY,
            json!({ "fullPath": input.repository, "iid": input.number.to_string() }),
            |raw| decode_pipeline_stage_checks_json(raw, &origin),
        )
        .await
        .ok()
        .flatten()
    }

    pub(super) async fn project_users(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
        search: Option<&str>,
    ) -> Result<GitLabProjectUsers, GitLabPullRequestCliError> {
        let mut params: Params = vec![("per_page", MAX_PAGE_SIZE.to_string())];
        params.extend(host_search_params(search));
        let result = self
            .api(ApiInput {
                cwd,
                host,
                path: format!(
                    "projects/{}/users?{}",
                    project_path(repository),
                    query(&params)
                ),
                ..Default::default()
            })
            .await?;
        decode_project_users_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(cwd, "listReviewerCandidates", cause))
    }

    pub(super) async fn project_references(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
        kind: &str,
        mut params: Params,
    ) -> Result<ReferencePage, GitLabPullRequestCliError> {
        params.push(("per_page", REFERENCE_PAGE_SIZE.to_string()));
        let collection = if kind == "issue" {
            "issues"
        } else {
            "merge_requests"
        };
        let result = self
            .api(ApiInput {
                cwd,
                host,
                path: format!(
                    "projects/{}/{collection}?{}",
                    project_path(repository),
                    query(&params)
                ),
                ..Default::default()
            })
            .await?;
        let decoded = decode_reference_candidates_json(js_trim(&result.stdout), kind)
            .map_err(|cause| read_error(cwd, "searchProjectReferences", cause))?;
        Ok(ReferencePage {
            items: decoded.items,
            raw_count: decoded.raw_count,
        })
    }

    pub(super) async fn awards_page(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabAwards, GitLabPullRequestCliError> {
        let mut collected: Option<GitLabAwards> = None;
        let mut cursor: Option<String> = None;
        let mut page = 1;
        loop {
            let decoded = self
                .graphql_read(
                    input.cwd,
                    input.host,
                    "listReactions",
                    AWARD_EMOJI_GRAPHQL_QUERY,
                    json!({
                        "fullPath": input.repository,
                        "iid": input.number.to_string(),
                        "cursor": cursor,
                    }),
                    decode_award_emoji_json,
                )
                .await?;
            // The merge request's own reactions come whole with the first page.
            let read = collected.get_or_insert_with(|| GitLabAwards {
                reactions: decoded.reactions,
                reactions_by_note_id: IndexMap::new(),
                edited_at_by_note_id: IndexMap::new(),
                bot_logins: IndexSet::new(),
            });
            read.reactions_by_note_id
                .extend(decoded.reactions_by_note_id);
            read.edited_at_by_note_id
                .extend(decoded.edited_at_by_note_id);
            read.bot_logins.extend(decoded.bot_logins);
            if decoded.next_cursor.is_none() || page >= CONVERSATION_PAGES {
                break;
            }
            cursor = decoded.next_cursor;
            page += 1;
        }
        Ok(collected.unwrap_or_else(|| GitLabAwards {
            reactions: Vec::new(),
            reactions_by_note_id: IndexMap::new(),
            edited_at_by_note_id: IndexMap::new(),
            bot_logins: IndexSet::new(),
        }))
    }

    pub(super) async fn project_labels(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
        search: Option<&str>,
    ) -> Result<GitLabProjectLabelsRead, GitLabPullRequestCliError> {
        let mut params: Params = vec![
            ("per_page", MAX_PAGE_SIZE.to_string()),
            ("include_ancestor_groups", "true".to_string()),
        ];
        params.extend(search_params(search));
        let result = self
            .api(ApiInput {
                cwd,
                host,
                path: format!(
                    "projects/{}/labels?{}",
                    project_path(repository),
                    query(&params)
                ),
                ..Default::default()
            })
            .await?;
        let decoded = decode_project_labels_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(cwd, "listProjectLabels", cause))?;
        Ok(GitLabProjectLabelsRead {
            labels: decoded.labels,
            truncated: decoded.raw_count >= MAX_PAGE_SIZE,
        })
    }

    pub(super) async fn graphql_read<A>(
        &self,
        cwd: &str,
        host: Option<&str>,
        operation: &str,
        graphql: &str,
        variables: Value,
        decode: impl FnOnce(&str) -> Result<A, DecodeFailure>,
    ) -> Result<A, GitLabPullRequestCliError> {
        let result = self
            .api(ApiInput {
                cwd,
                host,
                path: "graphql".to_string(),
                method: Some("POST"),
                stdin: Some(json!({ "query": graphql, "variables": variables }).to_string()),
                ..Default::default()
            })
            .await?;
        decode(js_trim(&result.stdout)).map_err(|cause| read_error(cwd, operation, cause))
    }

    pub(super) async fn merge_request_file_stats(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabFileStats, GitLabPullRequestCliError> {
        self.graphql_read(
            input.cwd,
            input.host,
            "getMergeRequestFileStats",
            MERGE_REQUEST_FILE_STATS_GRAPHQL_QUERY,
            json!({ "fullPath": input.repository, "iid": input.number.to_string() }),
            decode_merge_request_file_stats_json,
        )
        .await
    }
}
