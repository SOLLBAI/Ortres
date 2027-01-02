#![allow(dead_code)]
//! Port of `GitLabPullRequestCli.ts` lines 2385–2841: the detail, conversation, diff, label,
//! reviewer and action operations of the service.

use futures::{StreamExt, TryStreamExt};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};

use super::git_lab_unknown_label_error::{
    COMMIT_PAGE_SIZE, DIFF_FILE_MAX_OUTPUT_BYTES, DIFF_TIMEOUT_MS, GitLabDiscussionThreads,
    GitLabMergeRequestDiffSlice, GitLabPullRequestCli, GitLabPullRequestCliError,
    GitLabUnknownLabelError, MAX_PAGE_SIZE,
};
use super::project_path::{
    Params, diff_cursor_page, merge_reference_pages, project_path, reference_searches,
    ReferenceCandidates, ReferencePage,
};
use super::query::{
    ApiInput, GitLabNotesRead, MergeRequestInput, action_args, colour_labels, is_not_found, query,
    read_error,
};
use super::raw::{GitLabAwards, award_subject_path, is_optional_read_failure, or_when_unanswered};
use super::{GitLabDiffCommitError, GitLabDiffCursorError, GitLabDiffFileContentsUnavailableError,
    GitLabDiffFileContentsUnavailableReason, GitLabMutationRefusedError};
use crate::forge::source_control_gitlab::server_git_lab_cli::git_lab_cli::{
    ExecuteInput, encode_uri_component,
};
use crate::forge::source_control_gitlab::server_git_lab_cli::{
    GitLabCliError, VcsError, is_vcs_process_exit_error,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::GitLabMergeRequestDetail;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::git_lab_merge_request_list_batch::{
    decode_label_name_json, decode_merge_blocker_json, decode_merge_request_detail_json,
    decode_project_merge_capabilities_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::git_lab_revert_target::{
    decode_commits_json, git_lab_award_name,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::merge_messages_graphql_query::{
    GitLabMergeRequestListState, MERGE_MESSAGES_GRAPHQL_QUERY, decode_merge_messages_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::merge_request_watch_fingerprint_graphql_query::{
    MERGE_REQUEST_WATCH_FINGERPRINT_GRAPHQL_QUERY, decode_merge_request_watch_fingerprint_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::server_version_graphql_query::{
    MAINTAINER_EDITS_PERMISSION_GRAPHQL_QUERY, decode_maintainer_edits_permission_json,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json::to_reactions::decode_own_award_id_json;
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_decode_json_result::{
    ProviderChangeRequestWatchFingerprint, js_trim,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_checks_state::{
    PullRequestCommit, PullRequestReactionContent,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_conversation_thread::{
    PullRequestReviewerCandidate, PullRequestReviewerKind,
};
use crate::forge::source_control_gitlab::server_git_lab_merge_request_json_pull_request_label::PullRequestMergeCapabilities;
use crate::forge::source_control_core::server_merge_message::remove_agent_credits;
use crate::server_pull_request_provider::PullRequestOmittedFileStat;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestAction, PullRequestLabelCandidate, PullRequestLabelCandidateList,
    PullRequestMergeMethod, PullRequestReferenceSigil,
};
use crate::server_pull_request_utils::is_commit_sha;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabDiffFileContents {
    pub old_contents: String,
    pub new_contents: String,
}

pub struct DiffInput<'a> {
    pub target: MergeRequestInput<'a>,
    pub commit: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub path: Option<&'a str>,
}

pub struct DiffFileContentsInput<'a> {
    pub target: MergeRequestInput<'a>,
    pub commit: Option<&'a str>,
    pub change_type: &'a str,
    pub old_path: &'a str,
    pub new_path: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabProjectLabelName {
    pub name: String,
    pub color: Option<String>,
}

pub struct GitLabProjectLabelList {
    pub items: Vec<GitLabProjectLabelName>,
    pub truncated: bool,
}

pub struct GitLabProjectUserList {
    pub items: Vec<GitLabProjectUser>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLabProjectUser {
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

pub struct GitLabReviewerCandidates {
    pub candidates: Vec<PullRequestReviewerCandidate>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct ActionInput<'a> {
    pub target: MergeRequestInput<'a>,
    pub action: PullRequestAction,
    pub merge_method: Option<PullRequestMergeMethod>,
    pub merge_trains_enabled: bool,
    pub expected_head_sha: Option<&'a str>,
    pub remove_agent_credits_on_merge: bool,
}

impl GitLabPullRequestCli {
    /// `downstream_checks` and `maintainer_edits` are on unless the caller opts out.
    pub async fn get_merge_request_detail(
        &self,
        input: MergeRequestInput<'_>,
        downstream_checks: bool,
        maintainer_edits: bool,
    ) -> Result<GitLabMergeRequestDetail, GitLabPullRequestCliError> {
        let (mut detail, extras) = futures::try_join!(
            self.merge_request_detail(input),
            self.label_permission(input)
        )?;
        detail.list_item.labels = colour_labels(
            std::mem::take(&mut detail.list_item.labels),
            extras.labels.as_deref(),
        );
        detail.viewer_can_edit_labels = Some(extras.viewer_can_edit_labels);
        if detail.list_item.state == "open" {
            if maintainer_edits && detail.maintainer_can_modify.is_some() {
                let can_edit = or_when_unanswered(
                    self.graphql_read(
                        input.cwd,
                        input.host,
                        "getMaintainerEditsPermission",
                        MAINTAINER_EDITS_PERMISSION_GRAPHQL_QUERY,
                        json!({ "fullPath": input.repository, "iid": input.number.to_string() }),
                        decode_maintainer_edits_permission_json,
                    )
                    .await,
                    false,
                )?;
                detail.viewer_can_edit_maintainer_edits = Some(can_edit);
            }
        } else {
            let can_delete = or_when_unanswered(
                self.source_branch(input)
                    .await
                    .map(|source| source.is_some_and(|source| source.can_delete)),
                false,
            )?;
            detail.viewer_can_delete_branch = Some(can_delete);
        }
        if !downstream_checks {
            return Ok(detail);
        }
        let Some(pipeline) = detail.head_pipeline.clone() else {
            return Ok(detail);
        };
        if let Some(stages) = self
            .pipeline_stage_checks(input, &detail.list_item.url)
            .await
        {
            detail.checks = stages
                .iter()
                .filter_map(|check| serde_json::to_value(check).ok())
                .collect();
            return Ok(detail);
        }
        let downstream = self.trigger_job_checks(input.cwd, &pipeline).await;
        detail.checks.extend(
            downstream
                .iter()
                .filter_map(|check| serde_json::to_value(check).ok()),
        );
        Ok(detail)
    }

    pub async fn get_list_states(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
        numbers: &[i64],
    ) -> Result<IndexMap<i64, GitLabMergeRequestListState>, GitLabPullRequestCliError> {
        let reads: Vec<_> = (numbers.chunks(MAX_PAGE_SIZE))
            .map(|batch| {
                futures::FutureExt::boxed(self.list_states_of(cwd, host, repository, batch))
            })
            .collect();
        let pages: Vec<_> = futures::stream::iter(reads)
            .buffered(2)
            .try_collect()
            .await?;
        Ok(pages.into_iter().flatten().collect())
    }

    pub async fn get_merge_request_file_stats(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<
        crate::forge::source_control_gitlab::server_git_lab_merge_request_json::server_version_graphql_query::GitLabFileStats,
        GitLabPullRequestCliError,
    >{
        self.merge_request_file_stats(input).await
    }

    pub async fn get_merge_request_watch_fingerprint(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<Option<ProviderChangeRequestWatchFingerprint>, GitLabPullRequestCliError> {
        self.graphql_read(
            input.cwd,
            input.host,
            "getMergeRequestWatchFingerprint",
            MERGE_REQUEST_WATCH_FINGERPRINT_GRAPHQL_QUERY,
            json!({ "fullPath": input.repository, "iid": input.number.to_string() }),
            decode_merge_request_watch_fingerprint_json,
        )
        .await
    }

    pub async fn list_notes(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabNotesRead, GitLabPullRequestCliError> {
        self.notes_page(input).await
    }

    pub async fn list_reactions(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabAwards, GitLabPullRequestCliError> {
        self.awards_page(input).await
    }

    pub async fn set_reaction(
        &self,
        input: MergeRequestInput<'_>,
        note_id: Option<&str>,
        content: PullRequestReactionContent,
        reacted: bool,
    ) -> Result<(), GitLabPullRequestCliError> {
        let subject = award_subject_path(input.repository, input.number, note_id);
        let request = |path: String, method: Option<&'static str>| ApiInput {
            cwd: input.cwd,
            host: input.host,
            path,
            method,
            ..Default::default()
        };
        if reacted {
            let params: Params = vec![("name", git_lab_award_name(content).to_string())];
            self.api(request(
                format!("{subject}?{}", query(&params)),
                Some("POST"),
            ))
            .await?;
            return Ok(());
        }
        let viewer = self.get_viewer_username(input.cwd, input.host).await?;
        let mut page = 1;
        loop {
            let params: Params = vec![
                ("per_page", MAX_PAGE_SIZE.to_string()),
                ("page", page.to_string()),
            ];
            let listed = self
                .api(request(format!("{subject}?{}", query(&params)), None))
                .await?;
            let own = decode_own_award_id_json(js_trim(&listed.stdout), content, &viewer)
                .map_err(|cause| read_error(input.cwd, "setReaction", cause))?;
            if let Some(id) = own.id {
                self.api(request(format!("{subject}/{id}"), Some("DELETE")))
                    .await?;
                return Ok(());
            }
            if own.empty {
                return Ok(());
            }
            page += 1;
        }
    }

    pub async fn list_commits(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<Vec<PullRequestCommit>, GitLabPullRequestCliError> {
        let params: Params = vec![
            ("per_page", COMMIT_PAGE_SIZE.to_string()),
            ("with_stats", "true".to_string()),
        ];
        let result = self
            .read_merge_request(input, &format!("/commits?{}", query(&params)))
            .await?;
        decode_commits_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(input.cwd, "listCommits", cause))
    }

    pub async fn get_merge_request_diff(
        &self,
        input: DiffInput<'_>,
    ) -> Result<GitLabMergeRequestDiffSlice, GitLabPullRequestCliError> {
        let target = input.target;
        if input.commit.is_some_and(|commit| !is_commit_sha(commit)) {
            return Err(GitLabDiffCommitError {
                cwd: target.cwd.to_string(),
            }
            .into());
        }
        if let Some(path) = input.path {
            return self.withheld_file_diff(target, input.commit, path).await;
        }
        let page = match input.cursor {
            None => 1,
            Some(cursor) => diff_cursor_page(cursor).ok_or_else(|| {
                GitLabPullRequestCliError::from(GitLabDiffCursorError {
                    cwd: target.cwd.to_string(),
                })
            })?,
        };
        let read = self.diff_page(target, page, input.commit).await?;
        let mut slice = GitLabMergeRequestDiffSlice {
            patch: read.patch,
            truncated: read.truncated,
            next_cursor: read.next_cursor,
            omitted_file_stats: None,
            withheld_files_readable: None,
        };
        if input.commit.is_some() {
            return Ok(slice);
        }
        slice.withheld_files_readable = (page == 1 && !read.legacy).then_some(true);
        if read.withheld_paths.is_empty() {
            return Ok(slice);
        }
        let stats = match self.merge_request_file_stats(target).await {
            Ok(stats) => stats.files,
            Err(cause) if is_optional_read_failure(&cause) => Vec::new(),
            Err(cause) => return Err(cause),
        };
        let by_path: IndexMap<&str, _> = stats
            .iter()
            .map(|file| (file.path.as_str(), file))
            .collect();
        let omitted: Vec<PullRequestOmittedFileStat> = read
            .withheld_paths
            .into_iter()
            .filter_map(|path| {
                let stat = by_path.get(path.as_str())?;
                Some(PullRequestOmittedFileStat {
                    additions: stat.additions,
                    deletions: stat.deletions,
                    path,
                })
            })
            .collect();
        slice.omitted_file_stats = (!omitted.is_empty()).then_some(omitted);
        Ok(slice)
    }

    pub async fn get_merge_request_diff_file_contents(
        &self,
        input: DiffFileContentsInput<'_>,
    ) -> Result<GitLabDiffFileContents, GitLabPullRequestCliError> {
        let target = input.target;
        if input.commit.is_some_and(|commit| !is_commit_sha(commit)) {
            return Err(GitLabDiffCommitError {
                cwd: target.cwd.to_string(),
            }
            .into());
        }
        let refs = match input.commit {
            None => self.get_diff_refs(target).await?,
            Some(commit) => {
                self.get_commit_diff_refs(target, commit, input.change_type == "new")
                    .await?
            }
        };
        let read_file = |revision: String, path: String, absent: bool| async move {
            if absent {
                return Ok(String::new());
            }
            let result = self
                .api(ApiInput {
                    cwd: target.cwd,
                    host: target.host,
                    path: format!(
                        "projects/{}/repository/files/{}/raw?ref={}",
                        project_path(target.repository),
                        encode_uri_component(&path),
                        encode_uri_component(&revision)
                    ),
                    max_output_bytes: Some(DIFF_FILE_MAX_OUTPUT_BYTES),
                    timeout_ms: Some(DIFF_TIMEOUT_MS),
                    ..Default::default()
                })
                .await?;
            if result.stdout_truncated
                || result.stdout.contains('\0')
                || result.stdout_invalid_utf8 == Some(true)
            {
                return Err(GitLabPullRequestCliError::from(
                    GitLabDiffFileContentsUnavailableError {
                        cwd: target.cwd.to_string(),
                        path,
                        reason: if result.stdout_truncated {
                            GitLabDiffFileContentsUnavailableReason::Oversized
                        } else {
                            GitLabDiffFileContentsUnavailableReason::Binary
                        },
                    },
                ));
            }
            Ok(result.stdout)
        };
        let (old_contents, new_contents) = futures::try_join!(
            read_file(
                refs.base_sha.clone(),
                input.old_path.to_string(),
                input.change_type == "new"
            ),
            read_file(
                refs.head_sha.clone(),
                input.new_path.to_string(),
                input.change_type == "deleted"
            )
        )?;
        Ok(GitLabDiffFileContents {
            old_contents,
            new_contents,
        })
    }

    pub async fn get_project_merge_capabilities(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
    ) -> Result<PullRequestMergeCapabilities, GitLabPullRequestCliError> {
        let result = self
            .api(ApiInput {
                cwd,
                host,
                path: format!("projects/{}?license=false", project_path(repository)),
                ..Default::default()
            })
            .await?;
        decode_project_merge_capabilities_json(js_trim(&result.stdout))
            .map_err(|cause| read_error(cwd, "getProjectMergeCapabilities", cause))
    }

    pub async fn list_project_labels(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
        search: Option<&str>,
    ) -> Result<GitLabProjectLabelList, GitLabPullRequestCliError> {
        let read = self.project_labels(cwd, host, repository, search).await?;
        Ok(GitLabProjectLabelList {
            items: read
                .labels
                .into_iter()
                .map(|entry| GitLabProjectLabelName {
                    name: entry.label.name,
                    color: entry.label.color,
                })
                .collect(),
            truncated: read.truncated,
        })
    }

    pub async fn list_label_candidates(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<PullRequestLabelCandidateList, GitLabPullRequestCliError> {
        let (merge_request, project) = futures::try_join!(
            self.merge_request_detail(input),
            self.project_labels(input.cwd, input.host, input.repository, None)
        )?;
        let applied: IndexSet<&str> = merge_request
            .list_item
            .labels
            .iter()
            .map(|label| label.name.as_str())
            .collect();
        let listed: IndexSet<&str> = project
            .labels
            .iter()
            .map(|entry| entry.label.name.as_str())
            .collect();
        let unlisted = merge_request
            .list_item
            .labels
            .iter()
            .filter(|label| !listed.contains(label.name.as_str()))
            .map(|label| PullRequestLabelCandidate {
                name: label.name.clone(),
                color: label.color.clone(),
                description: None,
                is_applied: true,
            });
        let known = project
            .labels
            .iter()
            .filter(|entry| !entry.archived || applied.contains(entry.label.name.as_str()))
            .map(|entry| PullRequestLabelCandidate {
                name: entry.label.name.clone(),
                color: entry.label.color.clone(),
                description: entry.label.description.clone().flatten(),
                is_applied: applied.contains(entry.label.name.as_str()),
            });
        Ok(PullRequestLabelCandidateList {
            candidates: unlisted.chain(known).collect(),
            truncated: project.truncated,
        })
    }

    pub async fn set_labels(
        &self,
        input: MergeRequestInput<'_>,
        labels: &[String],
        applied: bool,
    ) -> Result<(), GitLabPullRequestCliError> {
        if applied {
            let reads: Vec<_> = (labels.iter())
                .map(|label| {
                    futures::FutureExt::boxed(async move {
                        let params: Params = vec![("include_ancestor_groups", "true".to_string())];
                        let read = self
                            .api(ApiInput {
                                cwd: input.cwd,
                                host: input.host,
                                path: format!(
                                    "projects/{}/labels/{}?{}",
                                    project_path(input.repository),
                                    encode_uri_component(label),
                                    query(&params)
                                ),
                                ..Default::default()
                            })
                            .await;
                        match read {
                            Ok(result) => Ok(matches!(
                                decode_label_name_json(js_trim(&result.stdout)),
                                Ok(Some(name)) if name == *label
                            )),
                            Err(GitLabPullRequestCliError::Cli(error)) if is_not_found(&error) => {
                                Ok(false)
                            }
                            Err(error) => Err(error),
                        }
                    })
                })
                .collect();
            let found: Vec<bool> = futures::stream::iter(reads)
                .buffered(4)
                .try_collect()
                .await?;
            let unknown: Vec<String> = labels
                .iter()
                .zip(found)
                .filter(|(_, found)| !found)
                .map(|(label, _)| label.clone())
                .collect();
            if !unknown.is_empty() {
                return Err(GitLabUnknownLabelError {
                    cwd: input.cwd.to_string(),
                    labels: unknown,
                }
                .into());
            }
        }
        let field = if applied {
            "add_labels"
        } else {
            "remove_labels"
        };
        self.put_merge_request(input, json!({ field: labels.join(",") }))
            .await
    }

    pub(super) async fn put_merge_request(
        &self,
        input: MergeRequestInput<'_>,
        body: serde_json::Value,
    ) -> Result<(), GitLabPullRequestCliError> {
        self.api(ApiInput {
            cwd: input.cwd,
            host: input.host,
            path: format!(
                "projects/{}/merge_requests/{}",
                project_path(input.repository),
                input.number
            ),
            method: Some("PUT"),
            stdin: Some(body.to_string()),
            ..Default::default()
        })
        .await?;
        Ok(())
    }

    pub async fn list_project_users(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
        search: Option<&str>,
    ) -> Result<GitLabProjectUserList, GitLabPullRequestCliError> {
        let users = self.project_users(cwd, host, repository, search).await?;
        Ok(GitLabProjectUserList {
            truncated: users.raw_count >= MAX_PAGE_SIZE,
            items: users
                .candidates
                .into_iter()
                .map(|candidate| GitLabProjectUser {
                    login: candidate.login,
                    name: candidate.name,
                    avatar_url: candidate.avatar_url,
                })
                .collect(),
        })
    }

    pub async fn search_project_references(
        &self,
        cwd: &str,
        host: Option<&str>,
        repository: &str,
        search: Option<&str>,
        sigil: Option<PullRequestReferenceSigil>,
    ) -> Result<ReferenceCandidates, GitLabPullRequestCliError> {
        let reads = reference_searches(search, sigil)
            .into_iter()
            .map(|search| async move {
                match self
                    .project_references(cwd, host, repository, search.kind, search.params)
                    .await
                {
                    Err(cause) if is_optional_read_failure(&cause) => {
                        tracing::warn!(
                            repository,
                            kind = search.kind,
                            reason = %cause,
                            "GitLab reference search failed"
                        );
                        Ok(ReferencePage {
                            items: Vec::new(),
                            raw_count: 0,
                        })
                    }
                    read => read,
                }
            });
        let pages = futures::future::try_join_all(reads).await?;
        Ok(merge_reference_pages(pages))
    }

    pub async fn list_reviewer_candidates(
        &self,
        input: MergeRequestInput<'_>,
        search: Option<&str>,
    ) -> Result<GitLabReviewerCandidates, GitLabPullRequestCliError> {
        let (merge_request, users) = futures::try_join!(
            self.merge_request_detail(input),
            self.project_users(input.cwd, input.host, input.repository, search)
        )?;
        let author = merge_request
            .list_item
            .author
            .as_ref()
            .map(|author| author.login.as_str());
        let searching = search.is_some_and(|search| !js_trim(search).is_empty());
        let mut candidates: Vec<PullRequestReviewerCandidate> = merge_request
            .reviewer_users
            .iter()
            .filter(|_| !searching)
            .map(|reviewer| PullRequestReviewerCandidate {
                is_bot: None,
                login: reviewer.actor.login.clone(),
                name: reviewer.actor.name.clone(),
                avatar_url: reviewer.actor.avatar_url.clone(),
                id: reviewer.id.to_string(),
                kind: PullRequestReviewerKind::User,
                is_requested: true,
            })
            .collect();
        let listed: IndexSet<String> = candidates
            .iter()
            .map(|reviewer| reviewer.id.clone())
            .collect();
        let requested: IndexSet<String> = merge_request
            .reviewer_ids
            .iter()
            .map(i64::to_string)
            .collect();
        let truncated = users.raw_count >= MAX_PAGE_SIZE;
        for mut candidate in users.candidates {
            if Some(candidate.login.as_str()) == author || listed.contains(&candidate.id) {
                continue;
            }
            if requested.contains(&candidate.id) {
                candidate.is_requested = true;
            }
            candidates.push(candidate);
        }
        Ok(GitLabReviewerCandidates {
            candidates,
            truncated,
        })
    }

    pub async fn set_reviewer_request(
        &self,
        input: MergeRequestInput<'_>,
        reviewer_ids: &[&str],
        requested: bool,
    ) -> Result<(), GitLabPullRequestCliError> {
        let merge_request = self.merge_request_detail(input).await?;
        let mut ids: IndexSet<i64> = merge_request.reviewer_ids.into_iter().collect();
        for reviewer in reviewer_ids {
            // `Number.isSafeInteger(Number(id)) && id > 0`.
            let Ok(id) = js_trim(reviewer).parse::<i64>() else {
                continue;
            };
            if id <= 0 || id > 9_007_199_254_740_991 {
                continue;
            }
            if requested {
                ids.insert(id);
            } else {
                ids.shift_remove(&id);
            }
        }
        let ids: Vec<i64> = ids.into_iter().collect();
        self.put_merge_request(input, json!({ "reviewer_ids": ids }))
            .await
    }

    /// GitLab answers a merge its rules block with a bare 405, so the merge request says which
    /// rule blocked it.
    async fn explain_merge_refusal(
        &self,
        target: MergeRequestInput<'_>,
        error: GitLabPullRequestCliError,
    ) -> GitLabPullRequestCliError {
        let exited = match &error {
            GitLabPullRequestCliError::Cli(GitLabCliError::Command(command)) => command
                .context
                .cause
                .as_deref()
                .and_then(|cause| serde_json::from_str::<VcsError>(cause).ok())
                .is_some_and(|cause| is_vcs_process_exit_error(&cause)),
            _ => false,
        };
        // Without an exit, such as after a timeout, GitLab may not have refused anything.
        if !exited {
            return error;
        }
        let blocker = self
            .api(ApiInput {
                cwd: target.cwd,
                host: target.host,
                path: format!(
                    "projects/{}/merge_requests/{}",
                    project_path(target.repository),
                    target.number
                ),
                ..Default::default()
            })
            .await
            .ok()
            .and_then(|result| {
                decode_merge_blocker_json(js_trim(&result.stdout))
                    .ok()
                    .flatten()
            });
        match blocker {
            Some(reason) => GitLabMutationRefusedError {
                cwd: target.cwd.to_string(),
                operation: "runMergeRequestAction".to_string(),
                reasons: vec![reason],
            }
            .into(),
            None => error,
        }
    }

    /// The car this merge request occupies in the active merge train for its target branch.
    pub async fn get_merge_train_entry(
        &self,
        input: MergeRequestInput<'_>,
        target_branch: &str,
    ) -> Result<Option<Value>, GitLabPullRequestCliError> {
        let base_path = format!(
            "projects/{}/merge_trains/{}",
            project_path(input.repository),
            encode_uri_component(target_branch)
        );
        let mut offset = 0usize;
        for page in 1..=super::git_lab_unknown_label_error::CONVERSATION_PAGES {
            let params = query(&[
                ("scope", "active".to_owned()),
                ("sort", "asc".to_owned()),
                ("per_page", MAX_PAGE_SIZE.to_string()),
                ("page", page.to_string()),
            ]);
            let result = self
                .api(ApiInput {
                    cwd: input.cwd,
                    host: input.host,
                    path: format!("{base_path}?{params}"),
                    ..Default::default()
                })
                .await?;
            let cars: Vec<Value> = serde_json::from_str(js_trim(&result.stdout))
                .map_err(|_| read_error(input.cwd, "getMergeTrainEntry", "invalid JSON"))?;
            let raw_count = cars.len();
            for (index, car) in cars.iter().enumerate() {
                if car["merge_request"]["iid"].as_i64() != Some(input.number) {
                    continue;
                }
                let status = car["status"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                if status == "merged" || status == "skip_merged" {
                    return Ok(None);
                }
                let state = if status == "merging" {
                    Some("locked")
                } else if status == "idle" || status == "stale" {
                    Some("queued")
                } else if status == "fresh" {
                    let pipeline = car["pipeline"]["status"]
                        .as_str()
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase();
                    if pipeline == "success" {
                        Some("mergeable")
                    } else if matches!(pipeline.as_str(), "failed" | "canceled" | "canceling") {
                        Some("unmergeable")
                    } else {
                        Some("queued")
                    }
                } else {
                    None
                };
                return Ok(
                    state.map(|state| json!({ "state": state, "position": offset + index + 1 }))
                );
            }
            if raw_count < MAX_PAGE_SIZE {
                return Ok(None);
            }
            offset += raw_count;
        }
        Ok(None)
    }

    /// Returns the merge request GitLab answers a `disable-auto-merge` with, when it reads; the
    /// TypeScript returns it without its line and file counts.
    pub async fn run_merge_request_action(
        &self,
        input: ActionInput<'_>,
    ) -> Result<Option<GitLabMergeRequestDetail>, GitLabPullRequestCliError> {
        let target = input.target;
        match input.action {
            PullRequestAction::DeleteBranch => {
                self.delete_source_branch(target).await?;
                return Ok(None);
            }
            PullRequestAction::DisableAutoMerge => {
                let result = self
                    .api(ApiInput {
                        cwd: target.cwd,
                        host: target.host,
                        path: format!(
                            "projects/{}/merge_requests/{}/cancel_merge_when_pipeline_succeeds",
                            project_path(target.repository),
                            target.number
                        ),
                        method: Some("POST"),
                        ..Default::default()
                    })
                    .await?;
                return Ok(decode_merge_request_detail_json(js_trim(&result.stdout)).ok());
            }
            PullRequestAction::Revert => {
                self.revert_merge_request(target).await?;
                return Ok(None);
            }
            _ => {}
        }
        let refused = |reason: String| {
            GitLabPullRequestCliError::from(GitLabMutationRefusedError {
                cwd: target.cwd.to_string(),
                operation: "runMergeRequestAction".to_string(),
                reasons: vec![reason],
            })
        };
        let execute_mr = |args: Vec<String>| {
            let mut full = vec![
                "mr".to_string(),
                args.first().cloned().unwrap_or_default(),
                target.number.to_string(),
                "--repo".to_string(),
                target.repository.to_string(),
            ];
            full.extend(args.into_iter().skip(1));
            self.execute(ExecuteInput {
                cwd: target.cwd.to_string(),
                host: target.host.map(str::to_string),
                args: full,
                ..Default::default()
            })
        };
        let mut args: Vec<String> =
            action_args(input.action, input.merge_method, input.merge_trains_enabled)
                .ok_or_else(|| {
                    refused(
                        "GitLab merge request action approve-workflows is unsupported".to_string(),
                    )
                })?
                .into_iter()
                .map(str::to_string)
                .collect();
        if matches!(
            input.action,
            PullRequestAction::Merge | PullRequestAction::EnableAutoMerge
        ) {
            let rebase = input.merge_method == Some(PullRequestMergeMethod::Rebase);
            if rebase {
                if let Some(expected) = input.expected_head_sha {
                    let current = self.get_diff_refs(target).await?;
                    if current.head_sha != expected {
                        return Err(refused(format!(
                            "the head is now {}, not {expected}",
                            current.head_sha
                        )));
                    }
                }
                execute_mr(vec!["rebase".to_string()]).await?;
            }
            let refs = self.get_diff_refs(target).await?;
            let sha = match input.expected_head_sha {
                Some(expected) if !rebase => expected.to_string(),
                _ => refs.head_sha,
            };
            args.extend(["--sha".to_string(), sha]);
            if input.remove_agent_credits_on_merge {
                self.clean_merge_messages(target, input.merge_method, &mut args)
                    .await?;
            }
        }
        if let Err(error) = execute_mr(args).await {
            if input.action == PullRequestAction::Merge {
                return Err(self.explain_merge_refusal(target, error).await);
            }
            return Err(error);
        }
        Ok(None)
    }

    async fn clean_merge_messages(
        &self,
        target: MergeRequestInput<'_>,
        merge_method: Option<PullRequestMergeMethod>,
        args: &mut Vec<String>,
    ) -> Result<(), GitLabPullRequestCliError> {
        let messages = self
            .graphql_read(
                target.cwd,
                target.host,
                "getMergeMessages",
                MERGE_MESSAGES_GRAPHQL_QUERY,
                json!({ "fullPath": target.repository, "iid": target.number.to_string() }),
                decode_merge_messages_json,
            )
            .await?;
        let clean = |message: &str| {
            let cleaned = remove_agent_credits(message);
            if js_trim(&cleaned).is_empty() {
                messages
                    .title
                    .clone()
                    .unwrap_or_else(|| message.to_string())
            } else {
                cleaned
            }
        };
        if let Some(original) = &messages.merge {
            let merge = clean(original);
            if merge != *original {
                args.extend(["--message".to_string(), merge]);
            }
        }
        let squashes =
            merge_method == Some(PullRequestMergeMethod::Squash) || messages.squash_on_merge;
        if let Some(original) = &messages.squash
            && squashes
        {
            let squash = clean(original);
            if squash != *original {
                if !args.iter().any(|arg| arg == "--squash") {
                    args.push("--squash".to_string());
                }
                args.extend(["--squash-message".to_string(), squash]);
            }
        }
        Ok(())
    }

    pub async fn list_discussions(
        &self,
        input: MergeRequestInput<'_>,
    ) -> Result<GitLabDiscussionThreads, GitLabPullRequestCliError> {
        self.discussions_page(input).await
    }
}
