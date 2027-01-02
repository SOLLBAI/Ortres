#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 932–1236.

use std::collections::HashSet;

use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};

use super::to_pull_request_activity_page::{
    CheckContext, CheckContextsCommit, CheckRollup, CommitNode, to_check_contexts,
};
use super::to_review_thread_comments_page::{
    GitHubBaseComparison, GitHubRepositoryAccess, IMMEDIATELY_MERGEABLE, to_can_triage,
    to_can_write,
};
use super::{
    ActorFields, Connection, DecodeFailure, GitHubViewerAccess, LabelNode, PageInfoFields,
    RawWorkflowRun, RawWorkflowRuns, ReviewRequestNode, connection_cursor, decode_json,
    next_cursor, nodes_of, review_events, to_actor, to_requested_team, unset_timestamp,
};
use crate::server_pull_request_provider::{
    PullRequestActor, PullRequestMergeCapabilities, PullRequestMergeQueueRemoval,
    PullRequestStackMembership,
};
use crate::server_pull_request_utils::trim_optional_string as trimmed;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollupState {
    pub state: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollupStateCommit {
    pub status_check_rollup: Option<RollupState>,
}

/// `rollupStates`.
pub fn rollup_states(
    commits: Option<&Connection<CommitNode<RollupStateCommit>>>,
) -> Vec<unset_timestamp::RichCheckFields> {
    nodes_of(commits)
        .filter_map(|node| {
            let state = trimmed(
                node.commit
                    .status_check_rollup
                    .as_ref()
                    .map(|rollup| rollup.state.as_str()),
            )?;
            Some(unset_timestamp::RichCheckFields {
                base: unset_timestamp::CheckFields {
                    state: Some(state),
                    ..unset_timestamp::CheckFields::default()
                },
                ..unset_timestamp::RichCheckFields::default()
            })
        })
        .collect()
}

/// `GitHubPullRequestSearchItem`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GitHubPullRequestSearchItem {
    #[serde(flatten)]
    pub item: unset_timestamp::GitHubPullRequestListItem,
    pub repository: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RawStack {
    pub number: i64,
    pub size: i64,
    pub base_ref_name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RawStackEntry {
    pub position: i64,
}

/// `toStackMembership`.
pub fn to_stack_membership(
    stack: Option<&RawStack>,
    stack_entry: Option<&RawStackEntry>,
) -> Option<PullRequestStackMembership> {
    let (stack, entry) = (stack?, stack_entry?);
    Some(PullRequestStackMembership {
        number: stack.number,
        size: stack.size,
        base: stack.base_ref_name.clone(),
        position: entry.position,
    })
}

/// `REPOSITORY_PART`.
fn is_repository_part(part: &str) -> bool {
    !part.is_empty()
        && part
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestLookup {
    pub owner: String,
    pub name: String,
    pub number: u32,
}

/// Invalid selectors can fail an entire aliased request, not just their own lookup.
pub fn pull_request_lookup(repository: &str, number: f64) -> Option<PullRequestLookup> {
    let mut parts = js_trim(repository).split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || !is_repository_part(owner) || !is_repository_part(name) {
        return None;
    }
    let valid = number.fract() == 0.0 && number > 0.0 && number <= 2_147_483_647.0;
    valid.then(|| PullRequestLookup {
        owner: owner.to_owned(),
        name: name.to_owned(),
        number: number as u32,
    })
}

/// `GitHubPullRequestSummary`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubPullRequestSummary {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub head_branch: String,
    pub base_branch: String,
    pub state: String,
    pub is_draft: bool,
    pub closed_at: Option<String>,
    pub merged_at: Option<String>,
    pub updated_at: String,
    pub author: Option<PullRequestActor>,
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: i64,
    pub review_decision: Option<String>,
    pub checks_state: Option<String>,
    pub mergeability: String,
    /// Null means no stack; absent means not requested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stack: Option<Option<PullRequestStackMembership>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_queue: Option<crate::server_pull_request_provider::PullRequestMergeQueueEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestReviewNode {
    pub state: Option<String>,
    #[serde(default)]
    pub is_minimized: bool,
}

fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// The `PullRequestSummary` query's pull request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummarizedPullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: String,
    pub is_draft: bool,
    pub mergeable: Option<String>,
    pub review_decision: Option<String>,
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: i64,
    pub updated_at: String,
    pub merged_at: Option<String>,
    pub closed_at: Option<String>,
    pub head_ref_name: String,
    pub base_ref_name: String,
    pub author: Option<ActorFields>,
    pub latest_reviews: Option<Connection<LatestReviewNode>>,
    pub commits: Option<Connection<CommitNode<RollupStateCommit>>>,
    /// Outer `None` when the read did not ask for stacks.
    #[serde(default, deserialize_with = "deserialize_present")]
    pub stack: Option<Option<RawStack>>,
    pub stack_entry: Option<RawStackEntry>,
    #[serde(default)]
    pub auto_merge_request: Option<AutoMergeRequestNode>,
    #[serde(default)]
    pub is_in_merge_queue: Option<bool>,
    #[serde(default)]
    pub merge_queue_entry: Option<crate::server_git_hub_pull_request_json::MergeQueueEntryFields>,
}

/// `toPullRequestSummary`.
pub fn to_pull_request_summary(pr: &SummarizedPullRequest) -> GitHubPullRequestSummary {
    let reviews: Vec<unset_timestamp::LatestReviewFields> = nodes_of(pr.latest_reviews.as_ref())
        .map(|review| unset_timestamp::LatestReviewFields {
            state: review.state.clone(),
            is_minimized: review.is_minimized,
        })
        .collect();
    GitHubPullRequestSummary {
        number: pr.number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        head_branch: pr.head_ref_name.clone(),
        base_branch: pr.base_ref_name.clone(),
        state: unset_timestamp::to_state(Some(&pr.state), pr.merged_at.as_deref()),
        is_draft: pr.is_draft,
        closed_at: trimmed(pr.closed_at.as_deref()),
        merged_at: trimmed(pr.merged_at.as_deref()),
        updated_at: pr.updated_at.clone(),
        author: to_actor(pr.author.as_ref()),
        additions: pr.additions,
        deletions: pr.deletions,
        changed_files: pr.changed_files,
        review_decision: unset_timestamp::to_review_decision_with_reviews(
            pr.review_decision.as_deref(),
            Some(&reviews),
        ),
        checks_state: unset_timestamp::rollup_checks_state(Some(&rollup_states(
            pr.commits.as_ref(),
        ))),
        mergeability: unset_timestamp::to_mergeability(pr.mergeable.as_deref()),
        stack: pr
            .stack
            .as_ref()
            .map(|stack| to_stack_membership(stack.as_ref(), pr.stack_entry.as_ref())),
        auto_merge_enabled: pr
            .auto_merge_request
            .as_ref()
            .map(|_| pr.auto_merge_request.is_some() || pr.is_in_merge_queue == Some(true)),
        auto_merge_method: pr
            .auto_merge_request
            .as_ref()
            .and_then(|request| review_events::to_merge_method(request.merge_method.as_deref())),
        merge_queue: crate::server_git_hub_pull_request_json::merge_queue_entry(
            pr.is_in_merge_queue,
            pr.merge_queue_entry.as_ref(),
        ),
    }
}

/// `GitHubPullRequestWatchFingerprint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubPullRequestWatchFingerprint {
    pub status: String,
    pub remarks: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditedNode {
    pub last_edited_at: Option<String>,
}

/// `EditedConnection`.
pub type EditedConnection = Connection<EditedNode>;

#[derive(Debug, Clone, Deserialize)]
pub struct StateCount {
    pub state: String,
    pub count: i64,
}

/// `StateCounts`.
pub type StateCounts = Option<Vec<StateCount>>;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchContexts {
    pub check_run_counts_by_state: StateCounts,
    pub status_context_counts_by_state: StateCounts,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WatchRollup {
    pub contexts: Option<WatchContexts>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchCommit {
    pub status_check_rollup: Option<WatchRollup>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilteredCount {
    pub filtered_count: i64,
}

/// The `PullRequestWatchFingerprint` query's pull request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedPullRequest {
    pub state: String,
    pub mergeable: String,
    pub head_ref_oid: String,
    pub comments: EditedConnection,
    pub reviews: Option<EditedConnection>,
    pub review_threads: Connection<serde_json::Value>,
    pub merge_queue_removals: Option<FilteredCount>,
    pub commits: Connection<CommitNode<WatchCommit>>,
}

fn newest_edit(connection: Option<&EditedConnection>) -> &str {
    nodes_of(connection)
        .filter_map(|node| node.last_edited_at.as_deref())
        .fold("", |newest, edited| edited.max(newest))
}

fn state_counts(counts: &StateCounts) -> String {
    let mut entries: Vec<String> = counts
        .iter()
        .flatten()
        .filter(|entry| entry.count > 0)
        .map(|entry| format!("{}:{}", entry.state, entry.count))
        .collect();
    entries.sort();
    entries.join(",")
}

/// `toPullRequestWatchFingerprint`.
pub fn to_pull_request_watch_fingerprint(
    pr: &WatchedPullRequest,
) -> GitHubPullRequestWatchFingerprint {
    let contexts = pr
        .commits
        .nodes
        .as_ref()
        .and_then(|nodes| nodes.first())
        .and_then(Option::as_ref)
        .and_then(|node| node.commit.status_check_rollup.as_ref())
        .and_then(|rollup| rollup.contexts.as_ref());
    let counts = |counts: Option<&StateCounts>| counts.map(state_counts).unwrap_or_default();
    GitHubPullRequestWatchFingerprint {
        status: [
            pr.state.clone(),
            pr.mergeable.clone(),
            pr.head_ref_oid.clone(),
            counts(contexts.map(|contexts| &contexts.check_run_counts_by_state)),
            counts(contexts.map(|contexts| &contexts.status_context_counts_by_state)),
            pr.merge_queue_removals
                .as_ref()
                .map_or(0, |removals| removals.filtered_count)
                .to_string(),
        ]
        .join(" "),
        remarks: [
            pr.comments.total_count.unwrap_or(0).to_string(),
            newest_edit(Some(&pr.comments)).to_owned(),
            pr.reviews
                .as_ref()
                .and_then(|reviews| reviews.total_count)
                .unwrap_or(0)
                .to_string(),
            newest_edit(pr.reviews.as_ref()).to_owned(),
            pr.review_threads.total_count.unwrap_or(0).to_string(),
        ]
        .join(" "),
    }
}

/// `GitHubPullRequestCore`.
#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestCore {
    pub detail: unset_timestamp::GitHubPullRequestDetail,
    pub merge_queue_removal: Option<PullRequestMergeQueueRemoval>,
    pub maintainer_can_modify: bool,
    pub can_edit_maintainer_edits: bool,
    pub merge_commit_sha: Option<String>,
    pub merged_by: Option<PullRequestActor>,
    pub review_request_teams: Vec<PullRequestActor>,
    pub viewer_access: GitHubViewerAccess,
    pub repository_access: GitHubRepositoryAccess,
    pub comparison: Option<GitHubBaseComparison>,
    pub checks_truncated: bool,
}

/// `CoreRequestedReviewer`.
pub type CoreRequestedReviewer = ReviewRequestNode;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovalNode {
    pub id: Option<String>,
    pub created_at: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Oid {
    pub oid: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadRepository {
    pub name_with_owner: Option<String>,
    pub viewer_permission: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoMergeRequestNode {
    pub merge_method: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BehindBy {
    pub behind_by: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BaseRef {
    pub compare: Option<BehindBy>,
}

/// The `PullRequestCore` query's pull request.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CorePullRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub body: String,
    pub state: String,
    pub is_draft: bool,
    pub mergeable: Option<String>,
    pub merge_state_status: String,
    pub review_decision: Option<String>,
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: u64,
    pub created_at: String,
    pub updated_at: String,
    pub merged_at: Option<String>,
    pub merge_commit: Option<Oid>,
    pub merged_by: Option<ActorFields>,
    pub closed_at: Option<String>,
    pub head_ref_name: String,
    pub base_ref_name: String,
    pub head_ref_oid: String,
    pub is_cross_repository: bool,
    pub maintainer_can_modify: bool,
    pub head_repository_owner: Option<ActorFields>,
    pub head_repository: Option<HeadRepository>,
    pub head_ref: Option<serde_json::Value>,
    pub author: Option<ActorFields>,
    pub auto_merge_request: Option<AutoMergeRequestNode>,
    #[serde(default)]
    pub is_in_merge_queue: Option<bool>,
    #[serde(default)]
    pub merge_queue_entry: Option<crate::server_git_hub_pull_request_json::MergeQueueEntryFields>,
    pub merge_queue_removals: Option<Connection<RemovalNode>>,
    pub viewer_can_update: Option<bool>,
    pub viewer_did_author: Option<bool>,
    pub viewer_can_update_branch: bool,
    pub base_ref: Option<BaseRef>,
    pub review_requests: Option<Connection<CoreRequestedReviewer>>,
    pub labels: Option<Connection<LabelNode>>,
    pub commits: Option<Connection<CommitNode<CheckContextsCommit>>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreRepository {
    pub merge_commit_allowed: bool,
    pub squash_merge_allowed: bool,
    pub rebase_merge_allowed: bool,
    pub auto_merge_allowed: bool,
    pub viewer_permission: Option<String>,
    pub pull_request: Option<CorePullRequest>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequestCoreResult {
    pub repository: Option<CoreRepository>,
}

/// `toPullRequestCore`.
pub fn to_pull_request_core(result: &PullRequestCoreResult) -> Option<GitHubPullRequestCore> {
    let repository = result.repository.as_ref()?;
    let pr = repository.pull_request.as_ref()?;
    let contexts = nodes_of(pr.commits.as_ref())
        .next()
        .and_then(|node| node.commit.status_check_rollup.as_ref())
        .and_then(|rollup: &CheckRollup| rollup.contexts.as_ref());
    let removal = nodes_of(pr.merge_queue_removals.as_ref()).last();
    let requested: Vec<_> = nodes_of(pr.review_requests.as_ref())
        .filter_map(|node| node.requested_reviewer.as_ref())
        .collect();
    let checks: Vec<&CheckContext> = nodes_of(contexts).collect();
    let mut detail = unset_timestamp::to_detail(&unset_timestamp::DetailFields {
        base: unset_timestamp::ListItemFields {
            number: pr.number,
            title: pr.title.clone(),
            url: pr.url.clone(),
            author: pr.author.clone(),
            head_ref_name: pr.head_ref_name.clone(),
            base_ref_name: pr.base_ref_name.clone(),
            state: Some(pr.state.clone()),
            merged_at: pr.merged_at.clone(),
            is_draft: Some(pr.is_draft),
            mergeable: pr.mergeable.clone(),
            review_decision: pr.review_decision.clone(),
            latest_reviews: Some(Vec::new()),
            additions: Some(pr.additions),
            deletions: Some(pr.deletions),
            created_at: pr.created_at.clone(),
            updated_at: pr.updated_at.clone(),
            review_requests: Some(
                requested
                    .iter()
                    .map(|reviewer| unset_timestamp::ReviewRequestFields {
                        login: reviewer.login.clone(),
                        slug: reviewer.slug.clone(),
                        name: reviewer.team_name.clone().or_else(|| reviewer.name.clone()),
                    })
                    .collect(),
            ),
            labels: Some(
                nodes_of(pr.labels.as_ref())
                    .map(|label| unset_timestamp::LabelFields {
                        name: Some(label.name.clone()),
                        color: label.color.clone(),
                        description: label.description.clone(),
                    })
                    .collect(),
            ),
            status_check_rollup: Some(to_check_contexts(&checks)),
            assignees: None,
            stack: None,
        },
        is_cross_repository: Some(pr.is_cross_repository),
        head_repository_owner_login: pr
            .head_repository_owner
            .as_ref()
            .and_then(|owner| owner.login.clone()),
        head_ref_oid: Some(pr.head_ref_oid.clone()),
        body: Some(pr.body.clone()),
        changed_files: Some(pr.changed_files),
        closed_at: pr.closed_at.clone(),
        auto_merge_request: pr
            .auto_merge_request
            .as_ref()
            .map(|request| request.merge_method.clone()),
        is_in_merge_queue: pr.is_in_merge_queue,
        merge_queue_entry: pr.merge_queue_entry.clone(),
    });
    detail.auto_merge_enabled =
        Some(pr.auto_merge_request.is_some() || pr.is_in_merge_queue == Some(true));
    detail.head_repository_name_with_owner = Some(trimmed(
        pr.head_repository
            .as_ref()
            .and_then(|head| head.name_with_owner.as_deref()),
    ));
    let (can_update, did_author) =
        review_events::to_pull_request_viewer_fields(pr.viewer_can_update, pr.viewer_did_author);
    let viewer_permission = repository.viewer_permission.as_deref();
    let open = pr.state == "OPEN";
    Some(GitHubPullRequestCore {
        detail,
        merge_queue_removal: removal.and_then(|removal| {
            Some(PullRequestMergeQueueRemoval {
                id: removal.id.clone()?,
                removed_at: removal.created_at.clone()?,
                reason: trimmed(removal.reason.as_deref()),
            })
        }),
        maintainer_can_modify: pr.maintainer_can_modify,
        can_edit_maintainer_edits: open
            && pr.is_cross_repository
            && pr.viewer_did_author == Some(true)
            && pr
                .head_repository_owner
                .as_ref()
                .and_then(|owner| owner.typename.as_deref())
                == Some("User")
            && pr.head_repository.is_some()
            && pr.head_ref.is_some(),
        merge_commit_sha: trimmed(pr.merge_commit.as_ref().map(|commit| commit.oid.as_str())),
        merged_by: to_actor(pr.merged_by.as_ref()),
        review_request_teams: requested
            .iter()
            .filter_map(|reviewer| to_requested_team(reviewer))
            .collect(),
        viewer_access: GitHubViewerAccess {
            can_write: to_can_write(Some(viewer_permission)),
            can_delete_branch: Some(
                to_can_write(
                    pr.head_repository
                        .as_ref()
                        .map(|head| head.viewer_permission.as_deref()),
                ) && pr.head_ref.is_some(),
            ),
            can_triage: to_can_triage(Some(viewer_permission)),
            can_update,
            did_author,
            can_update_branch: None,
            can_merge_now: Some(IMMEDIATELY_MERGEABLE.contains(&pr.merge_state_status.as_str())),
        },
        repository_access: GitHubRepositoryAccess {
            merge_capabilities: PullRequestMergeCapabilities {
                merge: repository.merge_commit_allowed,
                squash: repository.squash_merge_allowed,
                rebase: repository.rebase_merge_allowed,
                fast_forward: None,
                merge_trains_enabled: None,
            },
            auto_merge_allowed: repository.auto_merge_allowed,
            can_write: to_can_write(Some(viewer_permission)),
        },
        comparison: pr
            .base_ref
            .as_ref()
            .and_then(|base| base.compare.as_ref())
            .filter(|_| open)
            .map(|compare| GitHubBaseComparison {
                behind_by: compare.behind_by,
                viewer_can_update: pr.viewer_can_update_branch,
            }),
        checks_truncated: contexts
            .and_then(|contexts| contexts.page_info.as_ref())
            .is_some_and(|info| info.has_next_page == Some(true)),
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct RowRepository {
    #[serde(rename = "nameWithOwner")]
    pub name_with_owner: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RowLatestReview {
    pub state: String,
    #[serde(rename = "isMinimized")]
    pub is_minimized: bool,
}

/// `PullRequestRow`, the listing fragment.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestRow {
    pub stack: Option<RawStack>,
    pub stack_entry: Option<RawStackEntry>,
    pub number: u64,
    pub title: String,
    pub url: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub author: Option<ActorFields>,
    pub assignees: Connection<ActorFields>,
    pub head_ref_name: String,
    pub base_ref_name: String,
    pub state: String,
    pub is_draft: bool,
    pub mergeable: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub review_decision: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub latest_reviews: Option<Connection<RowLatestReview>>,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub merged_at: Option<String>,
    pub repository: RowRepository,
    #[serde(deserialize_with = "Option::deserialize")]
    pub review_requests: Option<Connection<ReviewRequestNode>>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub labels: Option<Connection<LabelNode>>,
    pub commits: Connection<CommitNode<RollupStateCommit>>,
}

/// `ListingPageInfo` with its nodes left undecoded.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LenientRows {
    pub page_info: PageInfoFields,
    pub nodes: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestListRow {
    pub item: unset_timestamp::GitHubPullRequestListItem,
    pub repository: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestRows {
    pub rows: Vec<PullRequestListRow>,
    pub raw_count: usize,
    pub has_next_page: bool,
    pub end_cursor: Option<String>,
}

/// `toPullRequestRows`: rows decode individually so one invalid node cannot blank the listing.
pub fn to_pull_request_rows(connection: Option<&LenientRows>) -> PullRequestRows {
    let nodes = connection
        .and_then(|connection| connection.nodes.as_deref())
        .unwrap_or_default();
    let page_info = connection.map(|connection| &connection.page_info);
    PullRequestRows {
        rows: nodes.iter().filter_map(to_row).collect(),
        raw_count: nodes.len(),
        has_next_page: page_info.is_some_and(|info| info.has_next_page == Some(true)),
        end_cursor: next_cursor(page_info),
    }
}

fn to_row(entry: &serde_json::Value) -> Option<PullRequestListRow> {
    let node = PullRequestRow::deserialize(entry).ok()?;
    let review_requests = nodes_of(node.review_requests.as_ref())
        .filter_map(|request| {
            let reviewer = request.requested_reviewer.as_ref()?;
            if let Some(login) = trimmed(reviewer.login.as_deref()) {
                return Some(unset_timestamp::ReviewRequestFields {
                    login: Some(login),
                    ..Default::default()
                });
            }
            let slug = trimmed(reviewer.slug.as_deref())?;
            Some(unset_timestamp::ReviewRequestFields {
                slug: Some(slug),
                ..Default::default()
            })
        })
        .collect();
    let item = unset_timestamp::to_list_item(&unset_timestamp::ListItemFields {
        number: node.number,
        title: node.title.clone(),
        url: node.url.clone(),
        author: node.author.clone(),
        head_ref_name: node.head_ref_name.clone(),
        base_ref_name: node.base_ref_name.clone(),
        state: Some(node.state.clone()),
        merged_at: node.merged_at.clone(),
        is_draft: Some(node.is_draft),
        mergeable: Some(node.mergeable.clone()),
        review_decision: node.review_decision.clone(),
        latest_reviews: Some(
            nodes_of(node.latest_reviews.as_ref())
                .map(|review| unset_timestamp::LatestReviewFields {
                    state: Some(review.state.clone()),
                    is_minimized: review.is_minimized,
                })
                .collect(),
        ),
        additions: node.additions,
        deletions: node.deletions,
        created_at: node.created_at.clone(),
        updated_at: node.updated_at.clone(),
        review_requests: Some(review_requests),
        labels: Some(
            nodes_of(node.labels.as_ref())
                .map(|label| unset_timestamp::LabelFields {
                    name: Some(label.name.clone()),
                    color: label.color.clone(),
                    description: label.description.clone(),
                })
                .collect(),
        ),
        status_check_rollup: Some(rollup_states(Some(&node.commits))),
        assignees: Some(nodes_of(Some(&node.assignees)).cloned().collect()),
        stack: to_stack_membership(node.stack.as_ref(), node.stack_entry.as_ref()),
    });
    Some(PullRequestListRow {
        item,
        repository: trimmed(Some(node.repository.name_with_owner.as_str())),
    })
}

/// `GitHubWorkflowRunPage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubWorkflowRunPage {
    pub runs: Vec<review_events::GitHubWorkflowRunApproval>,
    pub raw_count: usize,
}

fn decode_workflow_runs(raw: &str) -> Result<Vec<RawWorkflowRun>, DecodeFailure> {
    serde_json::from_value::<RawWorkflowRuns>(decode_json(raw)?)
        .map(|decoded| decoded.workflow_runs)
        .map_err(DecodeFailure::invalid_json)
}

fn to_approval(run: &RawWorkflowRun) -> review_events::GitHubWorkflowRunApproval {
    review_events::GitHubWorkflowRunApproval {
        id: run.id,
        name: trimmed(run.name.as_deref()).unwrap_or_else(|| format!("Workflow run {}", run.id)),
        url: trimmed(run.html_url.as_deref()),
    }
}

/// `decodeWorkflowRunsJson`.
pub fn decode_workflow_runs_json(raw: &str) -> Result<GitHubWorkflowRunPage, DecodeFailure> {
    let runs = decode_workflow_runs(raw)?;
    Ok(GitHubWorkflowRunPage {
        runs: runs.iter().map(to_approval).collect(),
        raw_count: runs.len(),
    })
}

// Approval-gated runs (action_required) are read separately as action-required checks.
const UNFINISHED_WORKFLOW_RUN_STATUSES: [&str; 5] =
    ["requested", "queued", "pending", "waiting", "in_progress"];

/// Workflow runs GitHub has not finished, which may have no check runs on the head yet.
pub fn decode_unfinished_workflow_runs_json(
    raw: &str,
) -> Result<Vec<review_events::GitHubWorkflowRunApproval>, DecodeFailure> {
    let unfinished: HashSet<&str> = UNFINISHED_WORKFLOW_RUN_STATUSES.into_iter().collect();
    Ok(decode_workflow_runs(raw)?
        .iter()
        .filter(|run| unfinished.contains(run.status.as_deref().unwrap_or_default()))
        .map(to_approval)
        .collect())
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadNode {
    pub number: u64,
    pub head_ref_oid: String,
    pub is_cross_repository: bool,
    pub head_repository_owner: Option<ActorFields>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadsRepository {
    pub pull_requests: Option<Connection<HeadNode>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequestHeadsResult {
    pub repository: Option<HeadsRepository>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubPullRequestHeads {
    pub heads: Vec<review_events::GitHubPullRequestHead>,
    pub next_cursor: Option<String>,
}

/// `toPullRequestHeads`.
pub fn to_pull_request_heads(result: &PullRequestHeadsResult) -> GitHubPullRequestHeads {
    let connection = result
        .repository
        .as_ref()
        .and_then(|repository| repository.pull_requests.as_ref());
    GitHubPullRequestHeads {
        heads: nodes_of(connection)
            .map(|pull_request| review_events::GitHubPullRequestHead {
                number: pull_request.number,
                head_sha: pull_request.head_ref_oid.clone(),
                is_cross_repository: Some(pull_request.is_cross_repository),
                head_repository_owner: trimmed(
                    pull_request
                        .head_repository_owner
                        .as_ref()
                        .and_then(|owner| owner.login.as_deref()),
                ),
            })
            .collect(),
        next_cursor: connection_cursor(connection),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::{assert_eq, assert_ne};
    use serde_json::json;

    use super::*;

    #[test]
    fn refuses_what_github_cannot_name() {
        assert_eq!(
            pull_request_lookup("acme/web", 7.0),
            Some(PullRequestLookup {
                owner: "acme".to_owned(),
                name: "web".to_owned(),
                number: 7,
            })
        );
        assert_eq!(pull_request_lookup("acme/web\") { x } #", 1.0), None);
        assert_eq!(pull_request_lookup("acme/web", 0.0), None);
        assert_eq!(pull_request_lookup("acme/web", 1.5), None);
        assert_eq!(pull_request_lookup("acme/web", 2_147_483_648.0), None);
    }

    #[test]
    fn fingerprint_moves_status_with_checks_and_remarks_with_comments() {
        struct Input {
            running: i64,
            failed: i64,
            comment_edited_at: Option<&'static str>,
            reviews: i64,
            removals: i64,
            timeline_items: i64,
        }
        let base = || Input {
            running: 2,
            failed: 0,
            comment_edited_at: None,
            reviews: 1,
            removals: 0,
            timeline_items: 3,
        };
        let fingerprint = |input: Input| {
            let pull_request: WatchedPullRequest = serde_json::from_value(json!({
                "state": "OPEN",
                "mergeable": "MERGEABLE",
                "headRefOid": "abc123",
                "comments": {
                    "totalCount": 1,
                    "nodes": [{ "lastEditedAt": input.comment_edited_at }],
                },
                "reviews": { "totalCount": input.reviews, "nodes": [] },
                "reviewThreads": { "totalCount": 0 },
                "mergeQueueRemovals": {
                    "totalCount": input.timeline_items,
                    "filteredCount": input.removals,
                },
                "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": {
                    "checkRunCountsByState": [
                        { "state": "IN_PROGRESS", "count": input.running },
                        { "state": "FAILURE", "count": input.failed },
                        { "state": "SUCCESS", "count": 0 },
                    ],
                    "statusContextCountsByState": null,
                } } } }] },
            }))
            .unwrap();
            to_pull_request_watch_fingerprint(&pull_request)
        };
        let before = fingerprint(base());
        let check_finished = fingerprint(Input {
            running: 1,
            failed: 1,
            ..base()
        });
        let summary_edited = fingerprint(Input {
            comment_edited_at: Some("2026-10-05T23:47:43Z"),
            ..base()
        });
        let replied = fingerprint(Input {
            reviews: 2,
            ..base()
        });

        assert_ne!(check_finished.status, before.status);
        assert_eq!(check_finished.remarks, before.remarks);
        assert_ne!(summary_edited.remarks, before.remarks);
        assert_eq!(summary_edited.status, before.status);
        assert_ne!(replied.remarks, before.remarks);
        let dropped = fingerprint(Input {
            removals: 1,
            timeline_items: 5,
            ..base()
        });
        assert_ne!(dropped.status, before.status);
        assert_eq!(dropped.remarks, before.remarks);
        let queued = fingerprint(Input {
            timeline_items: 4,
            ..base()
        });
        assert_eq!(queued.status, before.status);
    }

    #[test]
    fn workflow_runs_name_unnamed_runs_and_keep_the_unfinished() {
        let raw = r#"{"workflow_runs":[{"id":1,"name":" ","status":"queued"},{"id":2,"name":"CI","html_url":"u","status":"completed"}]}"#;
        let page = decode_workflow_runs_json(raw).unwrap();
        assert_eq!(page.raw_count, 2);
        assert_eq!(page.runs[0].name, "Workflow run 1");
        let unfinished = decode_unfinished_workflow_runs_json(raw).unwrap();
        assert_eq!(unfinished.len(), 1);
        assert_eq!(unfinished[0].id, 1);
        assert!(decode_workflow_runs_json("{}").is_err());
    }
}
