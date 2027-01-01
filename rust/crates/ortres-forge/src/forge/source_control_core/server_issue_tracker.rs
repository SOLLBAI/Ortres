#![allow(dead_code)]
//! The issue-tracker port every tracker implements, ported from
//! `packages/source-control-core/src/server/IssueTracker.ts`, along with the neutral
//! contract shapes from `packages/contracts/src/issue.ts` its callers exchange.

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};

use crate::forge::source_control_core::shared_definition::IssueLink;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `IssueTrackerKind`: trimmed, max 64 chars, `/^[a-z][a-z0-9-]*$/`
/// (`packages/contracts/src/issue.ts`). Kept as a validated newtype string so
/// the wire spelling is preserved byte for byte.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IssueTrackerKind(pub String);

impl IssueTrackerKind {
    pub fn new(value: &str) -> Option<Self> {
        let trimmed = js_trim(value);
        if trimmed.is_empty()
            || trimmed.chars().count() > 64
            || !trimmed.starts_with(|c: char| c.is_ascii_lowercase())
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return None;
        }
        Some(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for IssueTrackerKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// `IssueTrackerAccountId`: trimmed, max 64 chars, `/^[a-z0-9][a-z0-9-]*$/`
/// (`packages/contracts/src/issue.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IssueTrackerAccountId(pub String);

impl IssueTrackerAccountId {
    pub fn new(value: &str) -> Option<Self> {
        let trimmed = js_trim(value);
        if trimmed.is_empty()
            || trimmed.chars().count() > 64
            || !trimmed
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return None;
        }
        Some(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for IssueTrackerAccountId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_js_trim_char(value: char) -> bool {
    matches!(
        value,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_trim_char)
}

/// `IssueTrackerError.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueTrackerErrorReason {
    MissingTool,
    Unauthenticated,
    RateLimited,
    NotFound,
    Failed,
}

impl IssueTrackerErrorReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::MissingTool => "missing-tool",
            Self::Unauthenticated => "unauthenticated",
            Self::RateLimited => "rate-limited",
            Self::NotFound => "not-found",
            Self::Failed => "failed",
        }
    }
}

impl std::fmt::Display for IssueTrackerErrorReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `IssueTrackerError` (`IssueTracker.ts`): `message` reads
/// `` `${tracker} failed in ${operation}: ${detail}` ``.
#[derive(Debug, Clone, PartialEq)]
pub struct IssueTrackerError {
    pub tracker: IssueTrackerKind,
    pub operation: String,
    pub reason: IssueTrackerErrorReason,
    pub detail: String,
    pub retry_at: Option<f64>,
    pub cause: Option<String>,
}

impl IssueTrackerError {
    pub fn message(&self) -> String {
        format!(
            "{} failed in {}: {}",
            self.tracker.as_str(),
            self.operation,
            self.detail
        )
    }
}

impl std::fmt::Display for IssueTrackerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for IssueTrackerError {}

impl Serialize for IssueTrackerError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        #[derive(Serialize)]
        struct Wire<'a> {
            #[serde(rename = "_tag")]
            tag: &'static str,
            tracker: &'a IssueTrackerKind,
            operation: &'a str,
            reason: IssueTrackerErrorReason,
            detail: &'a str,
            #[serde(rename = "retryAt", skip_serializing_if = "Option::is_none")]
            retry_at: Option<f64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            cause: Option<&'a str>,
        }

        Wire {
            tag: "IssueTrackerError",
            tracker: &self.tracker,
            operation: &self.operation,
            reason: self.reason,
            detail: &self.detail,
            retry_at: self.retry_at,
            cause: self.cause.as_deref(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for IssueTrackerError {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            #[serde(rename = "_tag")]
            _tag: Option<String>,
            tracker: IssueTrackerKind,
            operation: String,
            reason: IssueTrackerErrorReason,
            detail: String,
            retry_at: Option<f64>,
            cause: Option<String>,
        }

        let wire = Wire::deserialize(deserializer)?;
        Ok(Self {
            tracker: wire.tracker,
            operation: wire.operation,
            reason: wire.reason,
            detail: wire.detail,
            retry_at: wire.retry_at,
            cause: wire.cause,
        })
    }
}

/// `IssueActor` (`IssueActor = PullRequestActor` in `issue.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueActor {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
}

/// `IssueLabel` (`IssueLabel = PullRequestLabel` in `issue.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueLabel {
    pub name: String,
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `IssueReactionContent` (`IssueReactionContent = PullRequestReactionContent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueReactionContent {
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
}

/// `IssueReaction` (`IssueReaction = PullRequestReaction`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueReaction {
    pub content: IssueReactionContent,
    pub count: u32,
    /// Excludes the viewer's login when `viewerHasReacted`; count still includes them.
    pub actors: Vec<String>,
    pub viewer_has_reacted: bool,
}

/// `IssueStateCategory`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueStateCategory {
    Open,
    Closed,
}

/// `IssueState`: the tracker's own name for the state and its common category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueState {
    pub category: IssueStateCategory,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_reason: Option<String>,
}

/// `IssueListState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueListState {
    All,
    Open,
    Closed,
}

/// `IssueInvolvement`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueInvolvement {
    All,
    Assigned,
    Authored,
    Mentioned,
}

/// `IssueListSort`: newest first by the named date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueListSort {
    Updated,
    Created,
}

/// `IssueInvolvementFilter`: only a narrowed listing names the viewer it compares against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "involvement", rename_all = "kebab-case")]
pub enum IssueInvolvementFilter {
    All,
    Assigned { viewer: String },
    Authored { viewer: String },
    Mentioned { viewer: String },
}

impl IssueInvolvementFilter {
    pub fn involvement(&self) -> IssueInvolvement {
        match self {
            Self::All => IssueInvolvement::All,
            Self::Assigned { .. } => IssueInvolvement::Assigned,
            Self::Authored { .. } => IssueInvolvement::Authored,
            Self::Mentioned { .. } => IssueInvolvement::Mentioned,
        }
    }
}

/// Where a tracker's issues are addressed from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueScopeTarget {
    pub cwd: String,
    pub host: String,
    pub scope: String,
}

/// `IssueTarget`: an `IssueScopeTarget` plus the issue's native key within the scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTarget {
    pub cwd: String,
    pub host: String,
    pub scope: String,
    pub key: String,
}

/// An issue as the tracker sees it, before the service attaches project context.
/// `Omit<IssueSummary, "tracker" | "host" | "scope">`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackerIssueSummary {
    pub key: String,
    pub display_key: String,
    pub title: String,
    pub url: String,
    pub author: Option<IssueActor>,
    pub state: IssueState,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
    pub assignees: Vec<IssueActor>,
    pub labels: Vec<IssueLabel>,
    pub comment_count: u32,
}

/// `TrackerIssueLink` (`Pick<TrackerIssueSummary, "title" | "url" | "displayKey">`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackerIssueLink {
    pub title: String,
    pub url: String,
    pub display_key: String,
}

/// `TrackerIssuePage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackerIssuePage {
    pub items: Vec<TrackerIssueSummary>,
    /// Where the next slice starts, or null once the tracker has nothing more. Opaque.
    pub next_cursor: Option<String>,
}

/// `IssueComment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueComment {
    pub id: String,
    pub author: Option<IssueActor>,
    pub body: String,
    pub created_at: String,
    pub url: Option<String>,
    /// Absent from a tracker with no reactions, which differs from none on this comment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactions: Option<Vec<IssueReaction>>,
}

/// `IssueEventKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueEventKind {
    Closed,
    Reopened,
    Labeled,
    Unlabeled,
    Assigned,
    Unassigned,
    Renamed,
    Referenced,
    StateChanged,
}

/// `IssueEventReference.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IssueEventReferenceKind {
    Issue,
    PullRequest,
}

/// `IssueEventReference`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueEventReference {
    pub repository: String,
    pub number: u32,
    pub kind: IssueEventReferenceKind,
    pub url: String,
}

/// `IssueEvent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueEvent {
    pub id: String,
    pub kind: IssueEventKind,
    pub actor: Option<IssueActor>,
    pub created_at: String,
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference: Option<IssueEventReference>,
}

/// `PullRequestState` as an issue's linked change requests report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
}

/// `IssueLinkedPullRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueLinkedPullRequest {
    pub repository: String,
    pub number: u32,
    pub title: String,
    pub url: String,
    pub state: PullRequestState,
    pub is_draft: bool,
    pub closes_issue: bool,
}

/// `IssueViewerPermissions`: a permission the tracker reports nothing about is granted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueViewerPermissions {
    pub set_state: bool,
    pub comment: bool,
    pub edit: bool,
    pub labels: bool,
    pub assignees: bool,
}

impl Default for IssueViewerPermissions {
    fn default() -> Self {
        Self {
            set_state: true,
            comment: true,
            edit: true,
            labels: true,
            assignees: true,
        }
    }
}

/// `IssueCapabilities`: what a tracker can do at all.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCapabilities {
    pub create: bool,
    /// Title and body can be rewritten after filing.
    pub edit: bool,
    pub comment: bool,
    pub labels: bool,
    pub assignees: bool,
    /// Reactions can be read and written on the issue and its comments.
    pub reactions: bool,
    /// The scope offers starting points for a new issue.
    pub templates: bool,
    /// The tracker reports linked change requests of its own accord.
    pub linked_pull_requests: bool,
    /// State changes arrive as events beside the comments, not only as comments.
    pub events: bool,
    /// The tracker narrows a listing by free text itself.
    pub search: bool,
}

/// `TrackerIssueDetail`: `TrackerIssueSummary` plus conversation and viewer fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackerIssueDetail {
    #[serde(flatten)]
    pub summary: TrackerIssueSummary,
    pub body: String,
    pub viewer: Option<String>,
    pub viewer_permissions: IssueViewerPermissions,
    /// Every state the issue can be in, in workflow order.
    pub states: Vec<IssueState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactions: Option<Vec<IssueReaction>>,
    pub comments: Vec<IssueComment>,
    /// Where older comments carry on; null once the conversation is whole.
    pub comments_cursor: Option<String>,
    pub events: Vec<IssueEvent>,
    pub linked_pull_requests: Vec<IssueLinkedPullRequest>,
}

/// `IssueCommentsPage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCommentsPage {
    pub comments: Vec<IssueComment>,
    pub next_cursor: Option<String>,
}

/// `IssueCreateResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCreateResult {
    pub key: String,
    pub display_key: String,
    pub url: String,
}

/// `IssueTemplate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTemplate {
    pub key: String,
    pub name: String,
    pub about: String,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
}

/// `IssueExternalTemplate`: a starting point only the tracker's own site can render.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueExternalTemplate {
    pub name: String,
    pub about: String,
    pub url: String,
}

/// `IssueTemplateList`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTemplateList {
    pub templates: Vec<IssueTemplate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_templates: Option<Vec<IssueExternalTemplate>>,
    pub blank_issues_enabled: bool,
}

/// `IssueLabelCandidate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueLabelCandidate {
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

/// `IssueAssigneeCandidate`: an `IssueActor` plus the id writes address them by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueAssigneeCandidate {
    #[serde(flatten)]
    pub actor: IssueActor,
    pub id: String,
}

/// `IssueCandidates`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCandidates {
    pub labels: Vec<IssueLabelCandidate>,
    pub assignees: Vec<IssueAssigneeCandidate>,
    pub truncated: bool,
}

/// The `listIssues` input: an `IssueScopeTarget`, an `IssueInvolvementFilter` and the query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueListQuery {
    #[serde(flatten)]
    pub target: IssueScopeTarget,
    #[serde(flatten)]
    pub involvement: IssueInvolvementFilter,
    pub state: IssueListState,
    pub limit: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    pub sort: IssueListSort,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh: Option<bool>,
}

/// The `getComments` input: an `IssueTarget` plus a cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCommentsQuery {
    #[serde(flatten)]
    pub target: IssueTarget,
    pub cursor: String,
}

/// The `create` input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCreateQuery {
    #[serde(flatten)]
    pub target: IssueScopeTarget,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
}

/// The `comment` input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCommentQuery {
    #[serde(flatten)]
    pub target: IssueTarget,
    pub body: String,
}

/// The `update` input: only present fields are written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueUpdateQuery {
    #[serde(flatten)]
    pub target: IssueTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<String>>,
    /// How many of `assignees`, from the start, are logins the issue holds, not candidate ids.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_assignees: Option<usize>,
}

/// The `setState` input: the state name must be one `getIssue` listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueSetStateQuery {
    #[serde(flatten)]
    pub target: IssueTarget,
    pub state: String,
}

/// The `setReaction` input: absent `subjectId` reacts to the issue itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueReactionQuery {
    #[serde(flatten)]
    pub target: IssueTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject_id: Option<String>,
    pub content: IssueReactionContent,
    pub reacted: bool,
}

/// `StandaloneIssueTrackerDescriptor.credential`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandaloneIssueTrackerCredential {
    pub label: String,
    /// Where to mint one, or null when the tracker has no stable page for it.
    pub help_url: Option<String>,
}

/// `StandaloneIssueTrackerDescriptor`: everything a client needs to draw the connect flow
/// for a standalone tracker without knowing which one it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandaloneIssueTrackerDescriptor {
    pub tracker: IssueTrackerKind,
    pub display_name: String,
    /// Where the tracker is served from; what `IssueRef.host` carries for its issues.
    pub host: String,
    /// What the tracker calls its container, in the singular: "team" on Linear.
    pub scope_noun: String,
    /// True for self-hosted trackers where the user supplies their instance's base URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_base_url: Option<bool>,
    /// Placeholder shown in the base URL input for self-hosted trackers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url_placeholder: Option<String>,
    pub credential: StandaloneIssueTrackerCredential,
}

/// `IssueTrackerScope`: one container the connected account can read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackerScope {
    pub key: String,
    pub name: String,
}

/// What `probeCredential` answers: who the credential signs in as and which scopes it reaches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueTrackerProbeResult {
    pub account: String,
    /// Connected instance host for self-hosted trackers, overriding `standalone.host`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Normalized base URL for self-hosted trackers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// What the tracker's issue URLs name the credential's workspace by.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    pub scopes: Vec<IssueTrackerScope>,
}

/// `parseIssueUrl` result: an `IssueLink` plus the workspace identity for canonical URLs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedIssueUrl {
    #[serde(flatten)]
    pub link: IssueLink,
    pub workspace: String,
}

/// `IssueTrackerApi`. Optional methods return `None` when a tracker omits them, exactly
/// like the TS `| undefined` fields; `Effect` becomes a boxed future so the trait stays
/// object-safe for the account-wrapping host.
pub trait IssueTrackerApi: Send + Sync {
    fn kind(&self) -> &IssueTrackerKind;
    fn capabilities(&self) -> &IssueCapabilities;
    /// Present only on standalone trackers (TS `"standalone" in api`).
    fn standalone(&self) -> Option<&StandaloneIssueTrackerDescriptor> {
        None
    }

    /// The signed-in account, which is what involvement filtering compares against.
    fn get_viewer<'a>(
        &'a self,
        cwd: &'a str,
        host: &'a str,
    ) -> BoxFuture<'a, Result<String, IssueTrackerError>>;

    fn list_issues<'a>(
        &'a self,
        input: &'a IssueListQuery,
    ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>>;

    /// The issue with its first page of conversation, in one read where the tracker allows.
    fn get_issue<'a>(
        &'a self,
        input: &'a IssueTarget,
    ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>>;

    /// Confirms an issue exists and names it for a thread link.
    fn get_issue_link<'a>(
        &'a self,
        _input: &'a IssueTarget,
    ) -> Option<BoxFuture<'a, Result<TrackerIssueLink, IssueTrackerError>>> {
        None
    }

    /// One page of older comments past a cursor `getIssue` or a previous page handed over.
    fn get_comments<'a>(
        &'a self,
        input: &'a IssueCommentsQuery,
    ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>>;

    /// Only called when `capabilities.create` is true.
    fn create<'a>(
        &'a self,
        _input: &'a IssueCreateQuery,
    ) -> Option<BoxFuture<'a, Result<IssueCreateResult, IssueTrackerError>>> {
        None
    }

    /// Only called when `capabilities.comment` is true.
    fn comment<'a>(
        &'a self,
        _input: &'a IssueCommentQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        None
    }

    /// Rewrites the present fields only; never called with all of them absent.
    fn update<'a>(
        &'a self,
        _input: &'a IssueUpdateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        None
    }

    /// Moves the issue to the state `getIssue` listed under that name, and refuses any other.
    fn set_state<'a>(
        &'a self,
        _input: &'a IssueSetStateQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        None
    }

    /// Adds a reaction or takes it back; only called when `capabilities.reactions` is true.
    fn set_reaction<'a>(
        &'a self,
        _input: &'a IssueReactionQuery,
    ) -> Option<BoxFuture<'a, Result<(), IssueTrackerError>>> {
        None
    }

    /// Only called when `capabilities.templates` is true.
    fn list_templates<'a>(
        &'a self,
        _input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueTemplateList, IssueTrackerError>>> {
        None
    }

    /// Only called when `capabilities.labels` or `capabilities.assignees` is true.
    fn list_candidates<'a>(
        &'a self,
        _input: &'a IssueScopeTarget,
    ) -> Option<BoxFuture<'a, Result<IssueCandidates, IssueTrackerError>>> {
        None
    }
}

/// `StandaloneIssueTrackerApi`: a tracker reached with its own credential rather than a
/// checkout's. The `cwd` on every target is then only the project's root, which it ignores.
pub trait StandaloneIssueTrackerApi: IssueTrackerApi {
    /// Retains the workspace identity so canonical URLs can disambiguate repeated scope keys.
    fn parse_issue_url(&self, url: &str, base_url: Option<&str>) -> Option<ParsedIssueUrl>;

    /// Resolves the active host for a self-hosted tracker from its stored base URL.
    /// Fixed-host trackers omit this and use `standalone.host`.
    fn resolve_host<'a>(&'a self) -> Option<BoxFuture<'a, Result<String, IssueTrackerError>>> {
        None
    }

    /// Resolves the stored base URL for a self-hosted tracker, or null if not configured.
    fn resolve_base_url<'a>(
        &'a self,
    ) -> Option<BoxFuture<'a, Result<Option<String>, IssueTrackerError>>> {
        None
    }

    /// Who a credential signs in as and which scopes it reaches, asked of the tracker itself.
    fn probe_credential<'a>(
        &'a self,
        token: &'a str,
        base_url: Option<&'a str>,
    ) -> BoxFuture<'a, Result<IssueTrackerProbeResult, IssueTrackerError>>;
}

/// `isStandaloneIssueTracker`: the TS guard checks for the readonly `standalone` property.
pub fn is_standalone_issue_tracker<A: IssueTrackerApi + ?Sized>(api: &A) -> bool {
    api.standalone().is_some()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn github() -> IssueTrackerKind {
        IssueTrackerKind::new("github").unwrap()
    }

    fn target() -> IssueTarget {
        IssueTarget {
            cwd: "/w".to_owned(),
            host: "github.com".to_owned(),
            scope: "o/r".to_owned(),
            key: "123".to_owned(),
        }
    }

    fn scope_target() -> IssueScopeTarget {
        IssueScopeTarget {
            cwd: "/w".to_owned(),
            host: "github.com".to_owned(),
            scope: "o/r".to_owned(),
        }
    }

    fn failed() -> IssueTrackerError {
        IssueTrackerError {
            tracker: github(),
            operation: "getIssue".to_owned(),
            reason: IssueTrackerErrorReason::Failed,
            detail: "missing-tool".to_owned(),
            retry_at: None,
            cause: None,
        }
    }

    #[test]
    fn error_message_uses_tracker_operation_and_detail() {
        let error = IssueTrackerError {
            retry_at: Some(1.0),
            ..failed()
        };
        assert_eq!(error.message(), "github failed in getIssue: missing-tool");
        assert_eq!(error.to_string(), error.message());
    }

    #[test]
    fn error_reason_spelling_and_tagged_serde_shape() {
        for (reason, wire) in [
            (IssueTrackerErrorReason::MissingTool, "missing-tool"),
            (IssueTrackerErrorReason::Unauthenticated, "unauthenticated"),
            (IssueTrackerErrorReason::RateLimited, "rate-limited"),
            (IssueTrackerErrorReason::NotFound, "not-found"),
            (IssueTrackerErrorReason::Failed, "failed"),
        ] {
            assert_eq!(reason.as_str(), wire);
            assert_eq!(json!(reason), json!(wire));
            let parsed: IssueTrackerErrorReason = serde_json::from_value(json!(wire)).unwrap();
            assert_eq!(parsed, reason);
        }
    }

    #[test]
    fn issue_tracker_error_serializes_with_tag_and_camel_case_and_round_trips() {
        let error = IssueTrackerError {
            tracker: github(),
            operation: "listIssues".to_owned(),
            reason: IssueTrackerErrorReason::RateLimited,
            detail: "slow down".to_owned(),
            retry_at: Some(30.0),
            cause: Some("boom".to_owned()),
        };
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            json!({
                "_tag": "IssueTrackerError",
                "tracker": "github",
                "operation": "listIssues",
                "reason": "rate-limited",
                "detail": "slow down",
                "retryAt": 30.0,
                "cause": "boom",
            })
        );
        let round_trip: IssueTrackerError =
            serde_json::from_value(serde_json::to_value(&error).unwrap()).unwrap();
        assert_eq!(round_trip, error);
    }

    #[test]
    fn issue_tracker_error_omits_absent_optional_fields() {
        let value = serde_json::to_value(failed()).unwrap();
        assert_eq!(
            value,
            json!({
                "_tag": "IssueTrackerError",
                "tracker": "github",
                "operation": "getIssue",
                "reason": "failed",
                "detail": "missing-tool",
            })
        );
    }

    #[test]
    fn standalone_descriptor_serialization_matches_contract() {
        let descriptor = StandaloneIssueTrackerDescriptor {
            tracker: IssueTrackerKind::new("linear").unwrap(),
            display_name: "Linear".to_owned(),
            host: "linear.app".to_owned(),
            scope_noun: "team".to_owned(),
            requires_base_url: None,
            base_url_placeholder: None,
            credential: StandaloneIssueTrackerCredential {
                label: "Personal API key".to_owned(),
                help_url: None,
            },
        };
        assert_eq!(
            serde_json::to_value(&descriptor).unwrap(),
            json!({
                "tracker": "linear",
                "displayName": "Linear",
                "host": "linear.app",
                "scopeNoun": "team",
                "credential": {
                    "label": "Personal API key",
                    "helpUrl": null,
                },
            })
        );

        let self_hosted = StandaloneIssueTrackerDescriptor {
            requires_base_url: Some(true),
            base_url_placeholder: Some("https://vikunja.example.com".to_owned()),
            credential: StandaloneIssueTrackerCredential {
                label: "API token".to_owned(),
                help_url: Some("https://vikunja.io/docs/api/".to_owned()),
            },
            ..descriptor
        };
        let value = serde_json::to_value(&self_hosted).unwrap();
        assert_eq!(value["requiresBaseUrl"], json!(true));
        assert_eq!(
            value["baseUrlPlaceholder"],
            json!("https://vikunja.example.com")
        );
        assert_eq!(
            value["credential"]["helpUrl"],
            json!("https://vikunja.io/docs/api/")
        );
    }

    #[test]
    fn capability_flags_and_viewer_permissions_defaults() {
        assert_eq!(
            IssueCapabilities::default(),
            IssueCapabilities {
                create: false,
                edit: false,
                comment: false,
                labels: false,
                assignees: false,
                reactions: false,
                templates: false,
                linked_pull_requests: false,
                events: false,
                search: false,
            }
        );
        let capabilities = IssueCapabilities {
            create: true,
            templates: true,
            ..IssueCapabilities::default()
        };
        assert_eq!(
            serde_json::to_value(&capabilities).unwrap(),
            json!({
                "create": true,
                "edit": false,
                "comment": false,
                "labels": false,
                "assignees": false,
                "reactions": false,
                "templates": true,
                "linkedPullRequests": false,
                "events": false,
                "search": false,
            })
        );
        assert_eq!(
            IssueViewerPermissions::default(),
            IssueViewerPermissions {
                set_state: true,
                comment: true,
                edit: true,
                labels: true,
                assignees: true,
            }
        );
        assert_eq!(
            serde_json::to_value(IssueViewerPermissions::default()).unwrap(),
            json!({
                "setState": true,
                "comment": true,
                "edit": true,
                "labels": true,
                "assignees": true,
            })
        );
    }

    #[test]
    fn domain_enum_spellings_match_contract() {
        assert_eq!(
            serde_json::to_value(IssueReactionContent::ThumbsUp).unwrap(),
            json!("thumbs-up")
        );
        assert_eq!(
            serde_json::to_value(IssueEventKind::StateChanged).unwrap(),
            json!("state-changed")
        );
        assert_eq!(
            serde_json::to_value(IssueEventReferenceKind::PullRequest).unwrap(),
            json!("pull-request")
        );
        assert_eq!(
            serde_json::to_value(IssueListState::Open).unwrap(),
            json!("open")
        );
        assert_eq!(
            serde_json::to_value(IssueInvolvement::Mentioned).unwrap(),
            json!("mentioned")
        );
        assert_eq!(
            serde_json::to_value(IssueListSort::Created).unwrap(),
            json!("created")
        );
        assert_eq!(
            serde_json::to_value(PullRequestState::Merged).unwrap(),
            json!("merged")
        );
        assert_eq!(
            serde_json::to_value(IssueStateCategory::Closed).unwrap(),
            json!("closed")
        );
    }

    #[test]
    fn involvement_filter_serializes_narrowed_viewer() {
        assert_eq!(
            serde_json::to_value(IssueInvolvementFilter::All).unwrap(),
            json!({ "involvement": "all" })
        );
        assert_eq!(
            serde_json::to_value(IssueInvolvementFilter::Assigned {
                viewer: "alice".to_owned()
            })
            .unwrap(),
            json!({ "involvement": "assigned", "viewer": "alice" })
        );
    }

    #[test]
    fn tracker_issue_detail_flattens_summary_and_uses_contract_null_fields() {
        let detail = TrackerIssueDetail {
            summary: TrackerIssueSummary {
                key: "123".to_owned(),
                display_key: "#123".to_owned(),
                title: "Crash".to_owned(),
                url: "https://github.com/o/r/issues/123".to_owned(),
                author: None,
                state: IssueState {
                    category: IssueStateCategory::Open,
                    name: "Open".to_owned(),
                    close_reason: None,
                },
                created_at: "2026-01-01T00:00:00Z".to_owned(),
                updated_at: "2026-01-02T00:00:00Z".to_owned(),
                closed_at: None,
                assignees: Vec::new(),
                labels: Vec::new(),
                comment_count: 0,
            },
            body: "details".to_owned(),
            viewer: None,
            viewer_permissions: IssueViewerPermissions::default(),
            states: Vec::new(),
            reactions: None,
            comments: Vec::new(),
            comments_cursor: None,
            events: Vec::new(),
            linked_pull_requests: Vec::new(),
        };
        let value = serde_json::to_value(&detail).unwrap();
        assert_eq!(value["key"], json!("123"));
        assert_eq!(value["displayKey"], json!("#123"));
        assert_eq!(value["author"], json!(null));
        assert_eq!(value["closedAt"], json!(null));
        assert_eq!(value["commentCount"], json!(0));
        assert_eq!(value["commentsCursor"], json!(null));
        assert!(value.get("reactions").is_none());
        assert!(value.get("summary").is_none());
        let round_trip: TrackerIssueDetail = serde_json::from_value(value).unwrap();
        assert_eq!(round_trip, detail);
    }

    struct PlainTracker;

    impl IssueTrackerApi for PlainTracker {
        fn kind(&self) -> &IssueTrackerKind {
            static KIND: std::sync::OnceLock<IssueTrackerKind> = std::sync::OnceLock::new();
            KIND.get_or_init(github)
        }
        fn capabilities(&self) -> &IssueCapabilities {
            static CAPS: std::sync::OnceLock<IssueCapabilities> = std::sync::OnceLock::new();
            CAPS.get_or_init(IssueCapabilities::default)
        }
        fn get_viewer<'a>(
            &'a self,
            _cwd: &'a str,
            _host: &'a str,
        ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
            Box::pin(async {
                Err(IssueTrackerError {
                    tracker: github(),
                    operation: "getViewer".to_owned(),
                    reason: IssueTrackerErrorReason::MissingTool,
                    detail: "missing-tool".to_owned(),
                    retry_at: None,
                    cause: None,
                })
            })
        }
        fn list_issues<'a>(
            &'a self,
            _input: &'a IssueListQuery,
        ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
            Box::pin(async {
                Ok(TrackerIssuePage {
                    items: Vec::new(),
                    next_cursor: None,
                })
            })
        }
        fn get_issue<'a>(
            &'a self,
            _input: &'a IssueTarget,
        ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
            Box::pin(async { Err(failed()) })
        }
        fn get_comments<'a>(
            &'a self,
            _input: &'a IssueCommentsQuery,
        ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
            Box::pin(async {
                Ok(IssueCommentsPage {
                    comments: Vec::new(),
                    next_cursor: None,
                })
            })
        }
    }

    struct StandaloneTracker;

    impl IssueTrackerApi for StandaloneTracker {
        fn kind(&self) -> &IssueTrackerKind {
            static KIND: std::sync::OnceLock<IssueTrackerKind> = std::sync::OnceLock::new();
            KIND.get_or_init(github)
        }
        fn capabilities(&self) -> &IssueCapabilities {
            static CAPS: std::sync::OnceLock<IssueCapabilities> = std::sync::OnceLock::new();
            CAPS.get_or_init(IssueCapabilities::default)
        }
        fn standalone(&self) -> Option<&StandaloneIssueTrackerDescriptor> {
            static DESCRIPTOR: std::sync::OnceLock<StandaloneIssueTrackerDescriptor> =
                std::sync::OnceLock::new();
            Some(DESCRIPTOR.get_or_init(|| StandaloneIssueTrackerDescriptor {
                tracker: github(),
                display_name: "Test".to_owned(),
                host: "example.com".to_owned(),
                scope_noun: "project".to_owned(),
                requires_base_url: None,
                base_url_placeholder: None,
                credential: StandaloneIssueTrackerCredential {
                    label: "Token".to_owned(),
                    help_url: None,
                },
            }))
        }
        fn get_viewer<'a>(
            &'a self,
            _cwd: &'a str,
            _host: &'a str,
        ) -> BoxFuture<'a, Result<String, IssueTrackerError>> {
            Box::pin(async { Ok("viewer".to_owned()) })
        }
        fn list_issues<'a>(
            &'a self,
            _input: &'a IssueListQuery,
        ) -> BoxFuture<'a, Result<TrackerIssuePage, IssueTrackerError>> {
            Box::pin(async {
                Ok(TrackerIssuePage {
                    items: Vec::new(),
                    next_cursor: None,
                })
            })
        }
        fn get_issue<'a>(
            &'a self,
            _input: &'a IssueTarget,
        ) -> BoxFuture<'a, Result<TrackerIssueDetail, IssueTrackerError>> {
            Box::pin(async { Err(failed()) })
        }
        fn get_comments<'a>(
            &'a self,
            _input: &'a IssueCommentsQuery,
        ) -> BoxFuture<'a, Result<IssueCommentsPage, IssueTrackerError>> {
            Box::pin(async {
                Ok(IssueCommentsPage {
                    comments: Vec::new(),
                    next_cursor: None,
                })
            })
        }
    }

    impl StandaloneIssueTrackerApi for StandaloneTracker {
        fn parse_issue_url(&self, _url: &str, _base_url: Option<&str>) -> Option<ParsedIssueUrl> {
            None
        }
        fn probe_credential<'a>(
            &'a self,
            _token: &'a str,
            _base_url: Option<&'a str>,
        ) -> BoxFuture<'a, Result<IssueTrackerProbeResult, IssueTrackerError>> {
            Box::pin(async {
                Ok(IssueTrackerProbeResult {
                    account: "alice".to_owned(),
                    host: None,
                    base_url: None,
                    workspace: None,
                    scopes: Vec::new(),
                })
            })
        }
    }

    #[test]
    fn standalone_detection_follows_the_standalone_property() {
        assert!(!is_standalone_issue_tracker(&PlainTracker));
        assert!(is_standalone_issue_tracker(&StandaloneTracker));
        let api: &dyn IssueTrackerApi = &StandaloneTracker;
        assert!(is_standalone_issue_tracker(api));
    }

    #[test]
    fn optional_api_methods_default_to_absent() {
        let tracker = PlainTracker;
        let target = target();
        let scope_target = scope_target();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        assert!(tracker.get_issue_link(&target).is_none());
        assert!(
            tracker
                .create(&IssueCreateQuery {
                    target: scope_target.clone(),
                    title: "t".to_owned(),
                    body: String::new(),
                    labels: Vec::new(),
                    assignees: Vec::new(),
                })
                .is_none()
        );
        assert!(
            tracker
                .comment(&IssueCommentQuery {
                    target: target.clone(),
                    body: "b".to_owned(),
                })
                .is_none()
        );
        assert!(
            tracker
                .update(&IssueUpdateQuery {
                    target: target.clone(),
                    title: Some("t".to_owned()),
                    body: None,
                    labels: None,
                    assignees: None,
                    held_assignees: None,
                })
                .is_none()
        );
        assert!(
            tracker
                .set_state(&IssueSetStateQuery {
                    target: target.clone(),
                    state: "Closed".to_owned(),
                })
                .is_none()
        );
        assert!(
            tracker
                .set_reaction(&IssueReactionQuery {
                    target,
                    subject_id: None,
                    content: IssueReactionContent::Heart,
                    reacted: true,
                })
                .is_none()
        );
        assert!(tracker.list_templates(&scope_target).is_none());
        assert!(tracker.list_candidates(&scope_target).is_none());
        // Required methods still dispatch through the boxed future.
        assert!(
            runtime
                .block_on(tracker.get_viewer("/w", "github.com"))
                .is_err()
        );
    }
}
