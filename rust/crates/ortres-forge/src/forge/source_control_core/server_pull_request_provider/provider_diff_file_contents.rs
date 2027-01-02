#![allow(dead_code, clippy::result_large_err)]

//! Port of `packages/source-control-core/src/server/PullRequestProvider.ts` lines 306â€“710 (X898).
//!
//! Type declarations and the provider API contract. Effect operations become Rust `Result`
//! returns; optional provider methods keep their optionality through default trait methods.
//! Contract types not generated in `ortres-types` are mirrored locally, matching part 1.

use std::collections::BTreeMap;

use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};

use super::{
    ProviderAcrossListCursor, ProviderBatchedChangeRequestPage, ProviderChangeRequestActivity,
    ProviderChangeRequestDetail, ProviderChangeRequestPage, ProviderChangeRequestStack,
    ProviderChangeRequestStat, ProviderChangeRequestSummary, ProviderChangeRequestWatchFingerprint,
    ProviderCheckLog, ProviderCheckReference, ProviderCheckRerun, ProviderDiffSlice,
    ProviderListCursor, ProviderRepositoryNumber, PullRequestActor, PullRequestCheck,
    PullRequestLabel, PullRequestProviderError, PullRequestViewerPermissions,
};

pub type SourceControlProviderKind = String;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiffFileContents {
    pub old_contents: String,
    pub new_contents: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiffFilePath {
    pub old_path: String,
    pub new_path: String,
}

/// Changed file pairs in TS are inline objects `{ oldPath, newPath }`.
pub type ProviderDiffFilePathsEntry = ProviderDiffFilePath;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiffFilePaths {
    pub files: Vec<ProviderDiffFilePath>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestFileViewed {
    pub path: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFilesViewed {
    pub files: Vec<PullRequestFileViewed>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFileStat {
    pub path: String,
    pub additions: i64,
    pub deletions: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFileStats {
    pub files: Vec<ProviderFileStat>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFileRevisions {
    pub revisions: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFilterOptionPage<A> {
    pub items: Vec<A>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderRepositoryRef {
    pub cwd: String,
    pub repository: String,
    pub host: String,
}

// Contract mirrors (not generated in `ortres-types`).

pub type PullRequestListState = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PullRequestInvolvement {
    All,
    Reviewing,
    Authored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PullRequestAction {
    Merge,
    Ready,
    Draft,
    Close,
    Reopen,
    DeleteBranch,
    UpdateBranch,
    EnableAutoMerge,
    DisableAutoMerge,
    Revert,
    ApproveWorkflows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PullRequestMergeMethod {
    Merge,
    Squash,
    Rebase,
    FastForward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PullRequestUpdateMethod {
    Merge,
    Rebase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PullRequestReferenceSigil {
    #[serde(rename = "#")]
    Hash,
    #[serde(rename = "!")]
    Bang,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PullRequestReviewVerdict {
    Comment,
    Approve,
    RequestChanges,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PullRequestReactionContent {
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestListFilters {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded_labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReviewCapabilities {
    pub inline_comment: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_comment: Option<bool>,
    pub reply: bool,
    pub resolve: bool,
    pub verdicts: Vec<PullRequestReviewVerdict>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReviewerCapabilities {
    pub request: bool,
    pub list_candidates: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_candidates: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestEditCapabilities {
    pub change_request: bool,
    pub comment: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maintainer_edits: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestCapabilities {
    pub diff: bool,
    pub comment: bool,
    pub actions: Vec<PullRequestAction>,
    pub merge_methods: Vec<PullRequestMergeMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_branch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_methods: Option<Vec<PullRequestUpdateMethod>>,
    pub search: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewed_files: Option<String>,
    pub review: PullRequestReviewCapabilities,
    pub reviewers: PullRequestReviewerCapabilities,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit: Option<PullRequestEditCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stacks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_actions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack_auto_merge: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mentions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_sigils: Option<Vec<PullRequestReferenceSigil>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks_always_report: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub withheld_file_diff: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnavailableRequirement {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unauthenticated: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedCredentialIdentity {
    pub account_id: String,
    pub viewer: String,
    pub credential_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestChecks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<f64>,
    pub state: String,
    pub checks: Vec<PullRequestCheck>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestPreview {
    pub project_id: String,
    pub repository: String,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: Option<PullRequestActor>,
    pub state: String,
    pub is_draft: bool,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestThreadCommentsResult {
    pub comments: Vec<super::PullRequestThreadComment>,
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hidden_count: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReviewPosition {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReviewCommentDraft {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub position: PullRequestReviewPosition,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_position: Option<PullRequestReviewPosition>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReviewerCandidate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub id: String,
    pub kind: String,
    pub is_requested: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReviewerCandidateList {
    pub candidates: Vec<PullRequestReviewerCandidate>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestLabelCandidate {
    pub name: String,
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub is_applied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestLabelCandidateList {
    pub candidates: Vec<PullRequestLabelCandidate>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReferenceCandidate {
    pub reference: String,
    pub kind: String,
    pub number: i64,
    pub title: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestStackHead {
    pub number: i64,
    pub head_sha: String,
}

fn unavailable_error() -> PullRequestProviderError {
    PullRequestProviderError {
        provider: "unknown".to_owned(),
        operation: "unavailable".to_owned(),
        reason: "unsupported".to_owned(),
        detail: "The provider does not implement this operation.".to_owned(),
        retry_at: None,
        access_hint: None,
        cause: None,
    }
}

/// The provider API each forge implements. Optional TS methods have default Rust implementations.
pub trait PullRequestProviderApi {
    fn kind(&self) -> SourceControlProviderKind;
    fn capabilities(&self) -> PullRequestCapabilities;

    fn with_verified_credential<A, F>(
        &self,
        _cwd: &str,
        _host: &str,
        _repository: Option<&str>,
        _use_identity: F,
    ) -> Result<A, PullRequestProviderError>
    where
        F: FnOnce(&VerifiedCredentialIdentity) -> Result<A, PullRequestProviderError>,
    {
        Err(unavailable_error())
    }

    fn get_routing_identity(
        &self,
        _cwd: &str,
        _host: &str,
    ) -> Result<Option<(String, String)>, PullRequestProviderError> {
        Ok(None)
    }

    fn unavailable_requirement(&self) -> Option<UnavailableRequirement> {
        None
    }

    fn merge_message_rewrite(&self, message: &str) -> String {
        message.to_owned()
    }

    fn repository_key(&self, _canonical_key: &str) -> Option<String> {
        None
    }

    fn reads_public_host_without_checkout(&self) -> bool {
        false
    }

    fn batches_reads(&self) -> bool {
        false
    }

    fn serves_host(&self, _host: &str) -> bool {
        true
    }

    fn get_viewer(&self, cwd: &str, host: Option<&str>)
    -> Result<String, PullRequestProviderError>;

    #[allow(clippy::too_many_arguments)]
    fn list_change_requests(
        &self,
        repository: &ProviderRepositoryRef,
        state: &str,
        involvement: PullRequestInvolvement,
        viewer: &str,
        limit: u32,
        query: Option<&str>,
        cursor: Option<&ProviderListCursor>,
        filters: Option<&PullRequestListFilters>,
    ) -> Result<ProviderChangeRequestPage, PullRequestProviderError>;

    #[allow(clippy::too_many_arguments)]
    fn list_change_requests_across(
        &self,
        cwd: &str,
        host: &str,
        repositories: &[String],
        state: &str,
        involvement: PullRequestInvolvement,
        viewer: &str,
        limit: u32,
        query: Option<&str>,
        cursor: Option<&ProviderAcrossListCursor>,
        filters: Option<&PullRequestListFilters>,
    ) -> Result<Option<ProviderBatchedChangeRequestPage>, PullRequestProviderError> {
        let _ = (
            cwd,
            host,
            repositories,
            state,
            involvement,
            viewer,
            limit,
            query,
            cursor,
            filters,
        );
        Ok(None)
    }

    fn list_change_request_stats(
        &self,
        _cwd: &str,
        _host: &str,
        _change_requests: &[ProviderRepositoryNumber],
    ) -> Result<Option<Vec<ProviderChangeRequestStat>>, PullRequestProviderError> {
        Ok(None)
    }

    fn get_change_request_checks(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<Option<PullRequestChecks>, PullRequestProviderError>;

    fn get_change_request(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<ProviderChangeRequestDetail, PullRequestProviderError>;

    fn forget_change_request_reads(
        &self,
        _repository: Option<&str>,
        _number: Option<i64>,
    ) -> Result<(), PullRequestProviderError> {
        Ok(())
    }

    fn get_change_request_preview(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<Option<PullRequestPreview>, PullRequestProviderError>;

    fn get_change_request_summary(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<Option<ProviderChangeRequestSummary>, PullRequestProviderError>;

    fn get_change_request_watch_fingerprint(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<Option<ProviderChangeRequestWatchFingerprint>, PullRequestProviderError>;

    fn change_request_events(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> BoxStream<'static, ()>;

    fn get_change_request_stack(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        include_details: Option<bool>,
    ) -> Result<Option<ProviderChangeRequestStack>, PullRequestProviderError>;

    fn get_change_request_activity(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<ProviderChangeRequestActivity, PullRequestProviderError>;

    fn get_review_thread_comments(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        cursor: &str,
    ) -> Result<PullRequestThreadCommentsResult, PullRequestProviderError>;

    fn get_viewer_permissions(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        include_update_branch: Option<bool>,
    ) -> Result<PullRequestViewerPermissions, PullRequestProviderError>;

    fn get_diff(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        cursor: Option<&str>,
        commit: Option<&str>,
        path: Option<&str>,
    ) -> Result<ProviderDiffSlice, PullRequestProviderError>;

    fn get_diff_file_paths(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        cursor: Option<&str>,
        commit: Option<&str>,
    ) -> Result<Option<ProviderDiffFilePaths>, PullRequestProviderError>;

    #[allow(clippy::too_many_arguments)]
    fn get_diff_file_contents(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        commit: Option<&str>,
        change_type: &str,
        old_path: &str,
        new_path: &str,
    ) -> Result<ProviderDiffFileContents, PullRequestProviderError>;

    fn get_files_viewed(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<Option<ProviderFilesViewed>, PullRequestProviderError>;

    fn get_file_stats(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<Option<ProviderFileStats>, PullRequestProviderError>;

    fn set_files_viewed(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        files: &[(String, bool)],
    ) -> Result<(), PullRequestProviderError>;

    fn get_file_revisions(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        paths: &[String],
    ) -> Result<ProviderFileRevisions, PullRequestProviderError>;

    #[allow(clippy::too_many_arguments)]
    fn run_action(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        action: PullRequestAction,
        stack_number: Option<i64>,
        expected_stack_heads: Option<&[PullRequestStackHead]>,
        expected_head_sha: Option<&str>,
        remove_agent_credits_on_merge: Option<bool>,
        merge_method: Option<PullRequestMergeMethod>,
        update_method: Option<PullRequestUpdateMethod>,
    ) -> Result<Option<ProviderChangeRequestSummary>, PullRequestProviderError>;

    fn get_check_logs(
        &self,
        repository: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
        tail_lines: usize,
    ) -> Result<Option<Vec<ProviderCheckLog>>, PullRequestProviderError>;

    fn rerun_checks(
        &self,
        repository: &ProviderRepositoryRef,
        checks: &[ProviderCheckReference],
    ) -> Result<Option<Vec<ProviderCheckRerun>>, PullRequestProviderError>;

    fn update_change_request(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        maintainer_can_modify: Option<bool>,
        title: Option<&str>,
        body: Option<&str>,
    ) -> Result<(), PullRequestProviderError>;

    fn comment(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        body: &str,
    ) -> Result<(), PullRequestProviderError>;

    fn update_comment(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        comment_id: &str,
        kind: &str,
        body: &str,
    ) -> Result<(), PullRequestProviderError>;

    fn submit_review(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        verdict: PullRequestReviewVerdict,
        body: &str,
        comments: &[PullRequestReviewCommentDraft],
        expected_head_sha: Option<&str>,
    ) -> Result<(), PullRequestProviderError>;

    fn list_reviewer_candidates(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        query: Option<&str>,
    ) -> Result<PullRequestReviewerCandidateList, PullRequestProviderError>;

    fn set_reviewer_request(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        reviewers: &[(String, String)],
        requested: bool,
    ) -> Result<(), PullRequestProviderError>;

    fn list_label_candidates(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<Option<PullRequestLabelCandidateList>, PullRequestProviderError> {
        let _ = (repository, number);
        Ok(None)
    }

    fn list_repository_labels(
        &self,
        repository: &ProviderRepositoryRef,
        query: Option<&str>,
    ) -> Result<Option<ProviderFilterOptionPage<PullRequestLabel>>, PullRequestProviderError> {
        let _ = (repository, query);
        Ok(None)
    }

    fn search_repository_authors(
        &self,
        repository: &ProviderRepositoryRef,
        query: Option<&str>,
    ) -> Result<Option<ProviderFilterOptionPage<PullRequestActor>>, PullRequestProviderError> {
        let _ = (repository, query);
        Ok(None)
    }

    fn search_repository_references(
        &self,
        repository: &ProviderRepositoryRef,
        query: Option<&str>,
        sigil: Option<PullRequestReferenceSigil>,
    ) -> Result<
        Option<ProviderFilterOptionPage<PullRequestReferenceCandidate>>,
        PullRequestProviderError,
    > {
        let _ = (repository, query, sigil);
        Ok(None)
    }

    fn set_labels(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        labels: &[String],
        applied: bool,
    ) -> Result<(), PullRequestProviderError>;

    fn reply_to_thread(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        body: &str,
    ) -> Result<(), PullRequestProviderError>;

    fn set_reaction(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        subject_id: Option<&str>,
        content: PullRequestReactionContent,
        reacted: bool,
    ) -> Result<(), PullRequestProviderError>;

    fn set_thread_resolution(
        &self,
        repository: &ProviderRepositoryRef,
        number: i64,
        thread_id: &str,
        resolved: bool,
    ) -> Result<(), PullRequestProviderError>;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn diff_file_contents_serialize_camel_case() {
        let contents = ProviderDiffFileContents {
            old_contents: "old".to_owned(),
            new_contents: "new".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&contents).expect("serialize"),
            json!({"oldContents": "old", "newContents": "new"})
        );
    }

    #[test]
    fn diff_file_paths_keep_nullable_cursor_and_pairs() {
        let paths = ProviderDiffFilePaths {
            files: vec![ProviderDiffFilePath {
                old_path: "a.ts".to_owned(),
                new_path: "b.ts".to_owned(),
            }],
            next_cursor: None,
        };
        assert_eq!(
            serde_json::to_value(&paths).expect("serialize"),
            json!({"files": [{"oldPath": "a.ts", "newPath": "b.ts"}], "nextCursor": null})
        );
    }

    #[test]
    fn files_viewed_and_file_stats_shapes() {
        let viewed = ProviderFilesViewed {
            files: vec![PullRequestFileViewed {
                path: "src/a.ts".to_owned(),
                state: "viewed".to_owned(),
            }],
            truncated: true,
        };
        assert_eq!(viewed.files[0].state, "viewed");
        assert!(viewed.truncated);
        let stats = ProviderFileStats {
            files: vec![ProviderFileStat {
                path: "src/a.ts".to_owned(),
                additions: 3,
                deletions: 1,
            }],
            truncated: false,
        };
        assert_eq!(
            serde_json::to_value(&stats).expect("serialize")["files"][0],
            json!({"path": "src/a.ts", "additions": 3, "deletions": 1})
        );
    }

    #[test]
    fn file_revisions_keep_opaque_strings_and_optional_complete() {
        let mut revisions = BTreeMap::new();
        revisions.insert("src/deleted.ts".to_owned(), String::new());
        revisions.insert("src/a.ts".to_owned(), "rev-1".to_owned());
        let result = ProviderFileRevisions {
            revisions,
            complete: Some(true),
        };
        assert_eq!(
            result.revisions.get("src/deleted.ts").map(String::as_str),
            Some("")
        );
        assert_eq!(result.complete, Some(true));
    }

    #[test]
    fn filter_option_page_is_generic_over_items() {
        let page = ProviderFilterOptionPage {
            items: vec!["a", "b"],
            truncated: true,
        };
        assert_eq!(page.items, vec!["a", "b"]);
        assert!(page.truncated);
    }

    #[test]
    fn repository_ref_serializes_cwd_repository_host() {
        let reference = ProviderRepositoryRef {
            cwd: "/repo".to_owned(),
            repository: "owner/repo".to_owned(),
            host: "github.com".to_owned(),
        };
        assert_eq!(
            serde_json::to_value(&reference).expect("serialize"),
            json!({"cwd": "/repo", "repository": "owner/repo", "host": "github.com"})
        );
    }

    #[test]
    fn pull_request_provider_error_remains_cloneable_through_api_results() {
        let result: Result<ProviderDiffFileContents, PullRequestProviderError> =
            Err(unavailable_error());
        assert!(result.is_err());
    }
}
