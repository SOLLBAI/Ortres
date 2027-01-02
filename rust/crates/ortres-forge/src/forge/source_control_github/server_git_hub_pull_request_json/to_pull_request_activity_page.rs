#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 1237–1549.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use super::{
    ActorFields, Connection, ReactionGroup, RepositoryResult, RequestedReviewer, ReviewRequestNode,
    connection_cursor, event_actor, nodes_of, review_events, to_actor, to_reactions,
    to_requested_team, unset_timestamp,
};
use crate::server_pull_request_provider::{
    PullRequestActor, PullRequestCheck, PullRequestComment, PullRequestCommit, PullRequestReaction,
    PullRequestReviewThread, PullRequestThreadComment,
};
use crate::server_pull_request_utils::trim_optional_string as trimmed;

#[derive(Debug, Clone, Deserialize)]
pub struct CommitNode<T> {
    pub commit: T,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CommitUser {
    pub login: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitAuthorNode {
    pub name: Option<String>,
    pub email: Option<String>,
    pub avatar_url: Option<String>,
    pub user: Option<CommitUser>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityCommit {
    pub id: String,
    pub oid: String,
    pub message_headline: String,
    pub committed_date: String,
    pub parents: Connection<serde_json::Value>,
    pub authors: Option<Connection<CommitAuthorNode>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemarkNode {
    pub id: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub state: String,
    pub created_at: Option<String>,
    pub submitted_at: Option<String>,
    pub last_edited_at: Option<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub is_minimized: bool,
    pub author: Option<ActorFields>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPullRequest {
    /// Absent on later pages.
    #[serde(default, deserialize_with = "deserialize_present")]
    pub author: Option<Option<ActorFields>>,
    pub commits: Option<Connection<CommitNode<ActivityCommit>>>,
    pub comments: Option<Connection<RemarkNode>>,
    pub reviews: Option<Connection<RemarkNode>>,
}

fn deserialize_present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// `GitHubPullRequestActivityPage`.
#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestActivityPage {
    pub non_merge_commit_ids: Vec<String>,
    pub author: Option<Option<PullRequestActor>>,
    pub commits: Option<Vec<PullRequestCommit>>,
    pub remarks: Vec<PullRequestComment>,
    pub next_comments_cursor: Option<String>,
    pub next_reviews_cursor: Option<String>,
}

fn remark_fields(remark: &RemarkNode) -> unset_timestamp::RemarkFields {
    unset_timestamp::RemarkFields {
        id: remark.id.clone(),
        last_edited_at: remark.last_edited_at.clone(),
        author: remark.author.clone(),
        body: remark.body.clone(),
        url: remark.url.clone(),
        is_minimized: remark.is_minimized,
        created_at: remark.created_at.clone().unwrap_or_default(),
    }
}

fn comment(mapped: unset_timestamp::MappedPullRequestComment) -> PullRequestComment {
    PullRequestComment {
        id: mapped.id,
        kind: mapped.kind,
        author: mapped.author.map(super::contract_actor),
        body: mapped.body,
        created_at: mapped.created_at,
        edited_at: mapped.edited_at,
        url: mapped.url,
        path: mapped.path,
        review_state: mapped.review_state,
        reactions: None,
        can_edit: None,
    }
}

/// `toPullRequestActivityPage`.
pub fn to_pull_request_activity_page(
    result: &RepositoryResult<ActivityPullRequest>,
) -> Option<GitHubPullRequestActivityPage> {
    let pr = result.repository.as_ref()?.pull_request.as_ref()?;
    let comments: Vec<_> = nodes_of(pr.comments.as_ref()).map(remark_fields).collect();
    let reviews: Vec<_> = nodes_of(pr.reviews.as_ref()).map(remark_fields).collect();
    let review_states: Vec<_> = nodes_of(pr.reviews.as_ref())
        .map(|review| (Some(review.state.clone()), review.submitted_at.clone()))
        .collect();
    let commits = pr.commits.as_ref().map(|connection| {
        let commits: Vec<_> = nodes_of(Some(connection))
            .map(|node| {
                let commit = &node.commit;
                (
                    commit.oid.clone(),
                    commit.message_headline.clone(),
                    commit.committed_date.clone(),
                    nodes_of(commit.authors.as_ref())
                        .map(|author| unset_timestamp::CommitAuthorFields {
                            email: author.email.clone(),
                            login: author.user.as_ref().and_then(|user| user.login.clone()),
                            name: author.name.clone(),
                        })
                        .collect(),
                )
            })
            .collect();
        unset_timestamp::to_commits(&commits)
            .into_iter()
            .map(|commit| PullRequestCommit {
                oid: commit.oid,
                message_headline: commit.message_headline,
                committed_date: commit.committed_date,
                additions: None,
                deletions: None,
                authors: Some(
                    commit
                        .authors
                        .into_iter()
                        .map(super::contract_actor)
                        .collect(),
                ),
            })
            .collect()
    });
    Some(GitHubPullRequestActivityPage {
        non_merge_commit_ids: nodes_of(pr.commits.as_ref())
            .filter(|node| node.commit.parents.total_count.unwrap_or(0) <= 1)
            .map(|node| node.commit.id.clone())
            .collect(),
        author: pr.author.as_ref().map(|author| to_actor(author.as_ref())),
        commits,
        remarks: unset_timestamp::to_comments(&comments, &reviews, &review_states)
            .into_iter()
            .map(comment)
            .collect(),
        next_comments_cursor: connection_cursor(pr.comments.as_ref()),
        next_reviews_cursor: connection_cursor(pr.reviews.as_ref()),
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct CommitStatsNode {
    #[serde(rename = "__typename")]
    pub typename: Option<String>,
    pub oid: Option<String>,
    pub additions: Option<i64>,
    pub deletions: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CommitStatsResult {
    pub nodes: Option<Vec<Option<CommitStatsNode>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitStats {
    pub additions: i64,
    pub deletions: i64,
}

/// `toPullRequestCommitStats`.
pub fn to_pull_request_commit_stats(result: &CommitStatsResult) -> HashMap<String, CommitStats> {
    result
        .nodes
        .iter()
        .flatten()
        .flatten()
        .filter(|commit| commit.typename.as_deref() == Some("Commit"))
        .filter_map(|commit| {
            Some((
                commit.oid.clone()?,
                CommitStats {
                    additions: commit.additions.unwrap_or(0).max(0),
                    deletions: commit.deletions.unwrap_or(0).max(0),
                },
            ))
        })
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
pub struct WorkflowName {
    pub id: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckWorkflowRun {
    pub event: String,
    pub run_number: u64,
    pub workflow: WorkflowName,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckSuite {
    pub workflow_run: Option<CheckWorkflowRun>,
}

/// A `CheckRun` or `StatusContext` of the head commit.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckContext {
    #[serde(rename = "__typename")]
    pub typename: Option<String>,
    pub name: Option<String>,
    pub context: Option<String>,
    pub status: Option<String>,
    pub conclusion: Option<String>,
    pub state: Option<String>,
    pub description: Option<String>,
    pub details_url: Option<String>,
    pub target_url: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub is_required: Option<bool>,
    pub check_suite: Option<CheckSuite>,
}

/// A check context as the rollup reports it; opaque outside this module.
pub type GitHubCheckContext = unset_timestamp::RichCheckFields;

/// `toCheckContexts`.
pub fn to_check_contexts(nodes: &[&CheckContext]) -> Vec<GitHubCheckContext> {
    nodes
        .iter()
        .map(|check| {
            let run = check
                .check_suite
                .as_ref()
                .filter(|_| check.typename.as_deref() == Some("CheckRun"))
                .and_then(|suite| suite.workflow_run.as_ref());
            GitHubCheckContext {
                name: check.name.clone(),
                context: check.context.clone(),
                description: check.description.clone(),
                details_url: check.details_url.clone(),
                target_url: check.target_url.clone(),
                workflow_name: run.and_then(|run| run.workflow.name.clone()),
                completed_at: check.completed_at.clone(),
                started_at: check.started_at.clone(),
                is_required: check.is_required,
                base: unset_timestamp::CheckFields {
                    status: check.status.clone(),
                    conclusion: check.conclusion.clone(),
                    state: check.state.clone(),
                    name: check.name.clone(),
                    context: check.context.clone(),
                },
                workflow_run: run.map(|run| unset_timestamp::WorkflowRunFields {
                    workflow_id: run.workflow.id.clone(),
                    event: run.event.clone(),
                    run_number: run.run_number,
                }),
            }
        })
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
pub struct CheckRollup {
    pub contexts: Option<Connection<CheckContext>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckContextsCommit {
    pub status_check_rollup: Option<CheckRollup>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckContextsPullRequest {
    pub head_ref_oid: String,
    pub commits: Option<Connection<CommitNode<CheckContextsCommit>>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubCheckContextsPage {
    pub head_sha: String,
    pub contexts: Vec<GitHubCheckContext>,
    pub next_cursor: Option<String>,
}

/// `toPullRequestCheckContextsPage`.
pub fn to_pull_request_check_contexts_page(
    result: &RepositoryResult<CheckContextsPullRequest>,
) -> Option<GitHubCheckContextsPage> {
    let pr = result.repository.as_ref()?.pull_request.as_ref()?;
    let contexts = nodes_of(pr.commits.as_ref())
        .next()
        .and_then(|node| node.commit.status_check_rollup.as_ref())
        .and_then(|rollup| rollup.contexts.as_ref());
    let nodes: Vec<&CheckContext> = nodes_of(contexts).collect();
    Some(GitHubCheckContextsPage {
        head_sha: pr.head_ref_oid.clone(),
        contexts: to_check_contexts(&nodes),
        next_cursor: connection_cursor(contexts),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubPullRequestChecks {
    pub checks: Vec<PullRequestCheck>,
    pub checks_state: Option<String>,
}

/// `pullRequestChecksFromContexts`.
pub fn pull_request_checks_from_contexts(
    contexts: &[GitHubCheckContext],
) -> GitHubPullRequestChecks {
    GitHubPullRequestChecks {
        checks: unset_timestamp::to_checks(Some(contexts))
            .into_iter()
            .map(|check| PullRequestCheck {
                name: check.name,
                status: check.status,
                description: check.description,
                url: check.url,
                native_id: None,
                required: check.required,
                placeholder: None,
            })
            .collect(),
        checks_state: unset_timestamp::rollup_checks_state(Some(contexts)),
    }
}

/// `GitHubReviewThreadComments`.
#[derive(Debug, Clone, PartialEq)]
pub struct GitHubReviewThreadComments {
    pub comments: Vec<PullRequestComment>,
    pub dismissals_by_review_id: HashMap<String, String>,
    pub review_threads: Vec<PullRequestReviewThread>,
    pub comment_count: i64,
    pub truncated: bool,
    pub review_threads_truncated: bool,
    pub reactions: Vec<PullRequestReaction>,
    pub reactions_by_id: HashMap<String, Vec<PullRequestReaction>>,
    pub edited_at_by_id: HashMap<String, String>,
    pub reviewers: Vec<PullRequestActor>,
    pub avatars_by_login: HashMap<String, String>,
    pub bot_logins: HashSet<String>,
    /// Empty wherever the read never happened, which reads as "keep the `gh pr view` list".
    pub commits: Vec<PullRequestCommit>,
    pub viewer: GitHubViewerFields,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitHubViewerFields {
    pub can_update: bool,
    pub did_author: bool,
}

/// `GitHubReviewThreadEntry`.
#[derive(Debug, Clone, PartialEq)]
pub struct GitHubReviewThreadEntry {
    pub thread: PullRequestReviewThread,
    pub comment_count: i64,
    pub next_comment_cursor: Option<String>,
}

/// `GitHubReviewThreadPage`.
#[derive(Debug, Clone, PartialEq)]
pub struct GitHubReviewThreadPage {
    pub threads: Vec<GitHubReviewThreadEntry>,
    pub next_cursor: Option<String>,
    pub reactions: Vec<PullRequestReaction>,
    pub reactions_by_id: HashMap<String, Vec<PullRequestReaction>>,
    pub edited_at_by_id: HashMap<String, String>,
    pub reviewers: Vec<PullRequestActor>,
    pub avatars_by_login: HashMap<String, String>,
    pub bot_logins: HashSet<String>,
    pub commits: Vec<PullRequestCommit>,
    pub viewer: GitHubViewerFields,
    pub dismissals_by_review_id: HashMap<String, String>,
    pub next_dismissal_cursor: Option<String>,
}

/// `reviewThreadConversation`.
pub fn review_thread_conversation(threads: &[PullRequestReviewThread]) -> Vec<PullRequestComment> {
    threads
        .iter()
        .flat_map(|thread| {
            thread.comments.iter().map(|comment| PullRequestComment {
                id: comment.id.clone(),
                kind: "review-comment".to_owned(),
                author: comment.author.clone(),
                body: comment.body.clone(),
                created_at: comment.created_at.clone(),
                edited_at: comment.edited_at.clone(),
                url: comment.url.clone(),
                path: Some(thread.path.clone()),
                review_state: None,
                reactions: Some(comment.reactions.clone().unwrap_or_default()),
                can_edit: None,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
pub struct DismissedReview {
    pub id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DismissalNode {
    pub dismissal_message: Option<String>,
    pub review: Option<DismissedReview>,
}

/// `toDismissalEntries`.
fn to_dismissal_entries(connection: Option<&Connection<DismissalNode>>) -> HashMap<String, String> {
    nodes_of(connection)
        .filter_map(|node| {
            let review_id = trimmed(node.review.as_ref().and_then(|review| review.id.as_deref()))?;
            let message = trimmed(node.dismissal_message.as_deref())?;
            Some((review_id, message))
        })
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DismissalsPullRequest {
    pub timeline_items: Option<Connection<DismissalNode>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubReviewDismissalsPage {
    pub dismissals_by_review_id: HashMap<String, String>,
    pub next_cursor: Option<String>,
}

/// `toReviewDismissalsPage`.
pub fn to_review_dismissals_page(
    result: &RepositoryResult<DismissalsPullRequest>,
) -> Option<GitHubReviewDismissalsPage> {
    let items = result
        .repository
        .as_ref()?
        .pull_request
        .as_ref()?
        .timeline_items
        .as_ref()?;
    Some(GitHubReviewDismissalsPage {
        dismissals_by_review_id: to_dismissal_entries(Some(items)),
        next_cursor: connection_cursor(Some(items)),
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReviewUrl {
    pub url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadCommentNode {
    pub id: String,
    pub author: Option<ActorFields>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub created_at: String,
    pub last_edited_at: Option<String>,
    pub url: Option<String>,
    #[serde(default)]
    pub is_minimized: bool,
    pub pull_request_review: Option<ReviewUrl>,
    pub reaction_groups: Option<Vec<ReactionGroup>>,
}

/// `toThreadComment`.
pub(super) fn to_thread_comment(
    comment: &ThreadCommentNode,
    viewer: Option<&str>,
) -> PullRequestThreadComment {
    PullRequestThreadComment {
        id: comment.id.clone(),
        author: to_actor(comment.author.as_ref()),
        body: comment.body.clone(),
        created_at: comment.created_at.clone(),
        edited_at: comment.last_edited_at.clone(),
        url: trimmed(comment.url.as_deref()),
        review_url: trimmed(
            comment
                .pull_request_review
                .as_ref()
                .and_then(|review| review.url.as_deref()),
        ),
        reactions: Some(to_reactions(
            comment.reaction_groups.as_deref().unwrap_or_default(),
            viewer,
        )),
        can_edit: None,
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadNode {
    pub id: Option<String>,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub diff_side: Option<String>,
    #[serde(default)]
    pub is_resolved: bool,
    #[serde(default)]
    pub is_outdated: bool,
    pub comments: Option<Connection<ThreadCommentNode>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemarkAuthorNode {
    pub id: Option<String>,
    pub last_edited_at: Option<String>,
    pub author: Option<ActorFields>,
    pub reaction_groups: Option<Vec<ReactionGroup>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerdictNode {
    #[serde(default)]
    pub is_minimized: bool,
    pub author: Option<ActorFields>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadsCommit {
    pub oid: Option<String>,
    pub message_headline: Option<String>,
    pub committed_date: Option<String>,
    pub authors: Option<Connection<CommitAuthorNode>>,
}

/// `ReviewThreadsPullRequest`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ReviewThreadsPullRequest {
    pub review_threads: Option<Connection<ThreadNode>>,
    pub viewer_can_update: Option<bool>,
    pub viewer_did_author: Option<bool>,
    pub author: Option<ActorFields>,
    pub reaction_groups: Option<Vec<ReactionGroup>>,
    pub comments: Option<Connection<RemarkAuthorNode>>,
    pub reviews: Option<Connection<RemarkAuthorNode>>,
    pub review_requests: Option<Connection<ReviewRequestNode>>,
    pub latest_reviews: Option<Connection<VerdictNode>>,
    pub review_dismissals: Option<Connection<DismissalNode>>,
    pub commits: Option<Connection<CommitNode<ThreadsCommit>>>,
}

struct ReviewThreadEntries<'a> {
    entries: Vec<GitHubReviewThreadEntry>,
    next_cursor: Option<String>,
    authors: Vec<Option<&'a ActorFields>>,
}

/// A page of threads and the people commenting on them, whichever query carried it.
fn to_review_thread_entries<'a>(
    threads: Option<&'a Connection<ThreadNode>>,
    viewer: Option<&str>,
) -> ReviewThreadEntries<'a> {
    let entries = nodes_of(threads)
        .filter_map(|thread| {
            let path = trimmed(thread.path.as_deref())?;
            let id = trimmed(thread.id.as_deref())?;
            let loaded: Vec<_> = nodes_of(thread.comments.as_ref()).collect();
            // Hidden comments are left out, as in `toComments`; a thread with none left is dropped.
            let comments: Vec<_> = loaded
                .iter()
                .filter(|comment| !comment.is_minimized)
                .map(|comment| to_thread_comment(comment, viewer))
                .collect();
            if comments.is_empty() {
                return None;
            }
            let hidden = i64::try_from(loaded.len() - comments.len()).unwrap_or(i64::MAX);
            let total = thread
                .comments
                .as_ref()
                .and_then(|comments| comments.total_count)
                .unwrap_or(0);
            let left = thread
                .diff_side
                .as_deref()
                .is_some_and(|side| side.eq_ignore_ascii_case("LEFT"));
            Some(GitHubReviewThreadEntry {
                thread: PullRequestReviewThread {
                    id,
                    path,
                    // Outdated threads lose their diff line; list them without a line anchor.
                    line: thread.line.filter(|line| *line > 0),
                    side: if left { "left" } else { "right" }.to_owned(),
                    is_resolved: thread.is_resolved,
                    is_outdated: thread.is_outdated,
                    comments,
                    comment_count: None,
                    next_comments_cursor: None,
                    can_resolve: None,
                },
                comment_count: total - hidden,
                next_comment_cursor: connection_cursor(thread.comments.as_ref()),
            })
        })
        .collect();
    ReviewThreadEntries {
        entries,
        next_cursor: connection_cursor(threads),
        authors: nodes_of(threads)
            .flat_map(|thread| {
                nodes_of(thread.comments.as_ref()).map(|comment| comment.author.as_ref())
            })
            .collect(),
    }
}

/// `collectActors`.
fn collect_actors(raws: &[Option<&ActorFields>]) -> (HashMap<String, String>, HashSet<String>) {
    let mut avatars_by_login = HashMap::new();
    let mut bot_logins = HashSet::new();
    for raw in raws.iter().flatten() {
        let Some(login) = trimmed(raw.login.as_deref()) else {
            continue;
        };
        if let Some(avatar_url) = trimmed(raw.avatar_url.as_deref()) {
            avatars_by_login.insert(login.clone(), avatar_url);
        }
        if to_actor(Some(raw)).is_some_and(|actor| actor.is_bot == Some(true)) {
            bot_logins.insert(login);
        }
    }
    (avatars_by_login, bot_logins)
}

#[derive(Debug, Clone, Deserialize)]
pub struct ViewerLogin {
    pub login: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReviewThreadsResult {
    pub viewer: Option<ViewerLogin>,
    pub repository: Option<super::PullRequestResult<ReviewThreadsPullRequest>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GitHubLaterReviewThreadPage {
    pub threads: Vec<GitHubReviewThreadEntry>,
    pub next_cursor: Option<String>,
    pub avatars_by_login: HashMap<String, String>,
    pub bot_logins: HashSet<String>,
}

fn viewer_login(viewer: Option<&ViewerLogin>) -> Option<String> {
    trimmed(viewer.and_then(|viewer| viewer.login.as_deref()))
}

/// `toLaterReviewThreadPage`.
pub fn to_later_review_thread_page(
    result: &ReviewThreadsResult,
) -> Option<GitHubLaterReviewThreadPage> {
    let threads = result
        .repository
        .as_ref()?
        .pull_request
        .as_ref()?
        .review_threads
        .as_ref()?;
    let viewer = viewer_login(result.viewer.as_ref());
    let page = to_review_thread_entries(Some(threads), viewer.as_deref());
    let (avatars_by_login, bot_logins) = collect_actors(&page.authors);
    Some(GitHubLaterReviewThreadPage {
        threads: page.entries,
        next_cursor: page.next_cursor,
        avatars_by_login,
        bot_logins,
    })
}

fn reviewer_actor_fields(reviewer: &RequestedReviewer) -> ActorFields {
    ActorFields {
        login: reviewer.login.clone(),
        name: reviewer.name.clone(),
        avatar_url: reviewer.avatar_url.clone(),
        typename: reviewer.typename.clone(),
    }
}

/// `toReviewThreadPage`.
pub fn to_review_thread_page(result: &ReviewThreadsResult) -> Option<GitHubReviewThreadPage> {
    let pull_request = result.repository.as_ref()?.pull_request.as_ref()?;
    let viewer = viewer_login(result.viewer.as_ref());
    let page = to_review_thread_entries(pull_request.review_threads.as_ref(), viewer.as_deref());
    let requested: Vec<(&RequestedReviewer, ActorFields)> =
        nodes_of(pull_request.review_requests.as_ref())
            .filter_map(|node| node.requested_reviewer.as_ref())
            .map(|reviewer| (reviewer, reviewer_actor_fields(reviewer)))
            .collect();
    // Someone whose review was hidden is not listed as a reviewer.
    let latest_reviews: Vec<&VerdictNode> = nodes_of(pull_request.latest_reviews.as_ref())
        .filter(|node| !node.is_minimized)
        .collect();
    let comments: Vec<_> = nodes_of(pull_request.comments.as_ref()).collect();
    let reviews: Vec<_> = nodes_of(pull_request.reviews.as_ref()).collect();
    let raws: Vec<Option<&ActorFields>> = std::iter::once(pull_request.author.as_ref())
        .chain(comments.iter().map(|node| node.author.as_ref()))
        .chain(reviews.iter().map(|node| node.author.as_ref()))
        .chain(requested.iter().map(|(_, fields)| Some(fields)))
        .chain(latest_reviews.iter().map(|node| node.author.as_ref()))
        .chain(page.authors.iter().copied())
        .collect();
    let (avatars_by_login, bot_logins) = collect_actors(&raws);
    let mut reviewers: Vec<PullRequestActor> = Vec::new();
    let candidates = requested
        .iter()
        .map(|(reviewer, fields)| to_actor(Some(fields)).or_else(|| to_requested_team(reviewer)))
        .chain(
            latest_reviews
                .iter()
                .map(|node| to_actor(node.author.as_ref())),
        );
    for actor in candidates.flatten() {
        if !reviewers.iter().any(|known| known.login == actor.login) {
            reviewers.push(actor);
        }
    }
    let commits = nodes_of(pull_request.commits.as_ref())
        .filter_map(|node| {
            let commit = &node.commit;
            Some(PullRequestCommit {
                oid: trimmed(commit.oid.as_deref())?,
                committed_date: trimmed(commit.committed_date.as_deref())?,
                message_headline: commit.message_headline.clone().unwrap_or_default(),
                additions: None,
                deletions: None,
                authors: Some(
                    nodes_of(commit.authors.as_ref())
                        .filter_map(|author| {
                            review_events::to_graphql_commit_actor(
                                author.name.as_deref(),
                                author.avatar_url.as_deref(),
                                author.user.as_ref().and_then(|user| user.login.as_deref()),
                            )
                            .map(event_actor)
                        })
                        .collect(),
                ),
            })
        })
        .collect();
    let mut reactions_by_id = HashMap::new();
    let mut edited_at_by_id = HashMap::new();
    for node in comments.iter().chain(reviews.iter()) {
        let Some(id) = trimmed(node.id.as_deref()) else {
            continue;
        };
        if let Some(edited_at) = trimmed(node.last_edited_at.as_deref()) {
            edited_at_by_id.insert(id.clone(), edited_at);
        }
        let reactions = to_reactions(
            node.reaction_groups.as_deref().unwrap_or_default(),
            viewer.as_deref(),
        );
        if !reactions.is_empty() {
            reactions_by_id.insert(id, reactions);
        }
    }
    let (can_update, did_author) = review_events::to_pull_request_viewer_fields(
        pull_request.viewer_can_update,
        pull_request.viewer_did_author,
    );
    let dismissals = pull_request.review_dismissals.as_ref();
    Some(GitHubReviewThreadPage {
        threads: page.entries,
        next_cursor: page.next_cursor,
        reactions: to_reactions(
            pull_request.reaction_groups.as_deref().unwrap_or_default(),
            viewer.as_deref(),
        ),
        reactions_by_id,
        edited_at_by_id,
        reviewers,
        avatars_by_login,
        bot_logins,
        commits,
        viewer: GitHubViewerFields {
            can_update,
            did_author,
        },
        dismissals_by_review_id: to_dismissal_entries(dismissals),
        next_dismissal_cursor: connection_cursor(dismissals),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;

    fn threads_page(pull_request: Value) -> GitHubReviewThreadPage {
        let result = serde_json::from_value(json!({
            "repository": { "pullRequest": pull_request },
        }))
        .unwrap();
        to_review_thread_page(&result).unwrap()
    }

    #[test]
    fn selects_stats_only_for_non_merge_activity_commits() {
        let last_page = json!({ "hasNextPage": false, "endCursor": null });
        let commits: Vec<Value> = [1, 2]
            .iter()
            .map(|parents| {
                json!({ "commit": {
                    "id": format!("commit-{parents}"),
                    "oid": format!("sha-{parents}"),
                    "messageHeadline": "Commit",
                    "committedDate": "2026-07-05T00:00:00Z",
                    "parents": { "totalCount": parents },
                    "authors": { "nodes": [] },
                } })
            })
            .collect();
        let result = serde_json::from_value(json!({ "repository": { "pullRequest": {
            "author": null,
            "comments": { "nodes": [], "pageInfo": last_page },
            "reviews": { "nodes": [], "pageInfo": last_page },
            "commits": { "nodes": commits },
        } } }))
        .unwrap();
        let page = to_pull_request_activity_page(&result).unwrap();
        assert_eq!(page.non_merge_commit_ids, vec!["commit-1"]);
        let oids: Vec<_> = page
            .commits
            .unwrap()
            .into_iter()
            .map(|commit| commit.oid)
            .collect();
        assert_eq!(oids, vec!["sha-1", "sha-2"]);
    }

    #[test]
    fn decodes_the_newest_commits_off_the_same_connection() {
        let page = threads_page(json!({
            "reviewThreads": { "totalCount": 0, "nodes": [] },
            "commits": { "nodes": [
                { "commit": {
                    "oid": "abc123",
                    "messageHeadline": "Ship the timeline",
                    "committedDate": "2026-07-05T00:00:00Z",
                    "additions": 18,
                    "deletions": 7,
                    "authors": { "nodes": [{ "name": "Julius", "user": { "login": "julius" } }] },
                } },
                { "commit": {
                    "oid": "def456",
                    "messageHeadline": "Fix the flaky test",
                    "committedDate": "2026-07-06T00:00:00Z",
                } },
            ] },
        }));
        assert_eq!(
            serde_json::to_value(&page.commits).unwrap(),
            json!([
                {
                    "oid": "abc123",
                    "messageHeadline": "Ship the timeline",
                    "committedDate": "2026-07-05T00:00:00Z",
                    "authors": [{ "login": "julius", "name": "Julius", "avatarUrl": null }],
                },
                {
                    "oid": "def456",
                    "messageHeadline": "Fix the flaky test",
                    "committedDate": "2026-07-06T00:00:00Z",
                    "authors": [],
                },
            ])
        );
    }

    #[test]
    fn lists_someone_who_was_asked_and_then_answered_only_once() {
        let julius = json!({ "login": "julius", "avatarUrl": "https://avatars/j.png" });
        let page = threads_page(json!({
            "reviewRequests": { "nodes": [{ "requestedReviewer": julius }] },
            "latestReviews": { "nodes": [{ "author": julius }] },
        }));
        assert_eq!(page.reviewers.len(), 1);
    }

    #[test]
    fn keeps_githubs_own_count_of_a_thread_whose_comments_were_not_all_read() {
        let page = threads_page(json!({ "reviewThreads": { "totalCount": 1, "nodes": [{
            "id": "PRRT_e",
            "path": "apps/server/src/ws.ts",
            "isResolved": false,
            "comments": {
                "totalCount": 140,
                "pageInfo": { "hasNextPage": true, "endCursor": "Y3Vyc29yOjI" },
                "nodes": [{ "id": "t1", "createdAt": "2026-07-01T00:00:00Z" }],
            },
        }] } }));
        assert_eq!(page.threads[0].comment_count, 140);
        assert_eq!(
            page.threads[0].next_comment_cursor,
            Some("Y3Vyc29yOjI".to_owned())
        );
    }
}
