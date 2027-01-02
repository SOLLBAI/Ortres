#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/gitLabMergeRequestJson.ts` lines 12–20.
//!
//! The slice imports nine `@ortres/contracts` types: `PullRequestLabel`,
//! `PullRequestMergeability`, `PullRequestMergeCapabilities`,
//! `PullRequestMergeMethod`, `PullRequestReaction`,
//! `PullRequestReactionContent`, `PullRequestReferenceCandidate`,
//! `PullRequestReviewDecision`, `PullRequestConversationThread`,
//! `PullRequestReviewerCandidate`, `PullRequestState`. Their schemas live in
//! `packages/contracts/src/pullRequest.ts`; the generated `ortres-types`
//! pull-request types are per-RPC variants, so the canonical contract shapes
//! are modelled here with exact JSON field names and literal vocabularies.

use serde::{Deserialize, Serialize};

fn deserialize_present<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// `PullRequestState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestState {
    Open,
    Closed,
    Merged,
}

impl PullRequestState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::Merged => "merged",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "open" => Self::Open,
            "closed" => Self::Closed,
            "merged" => Self::Merged,
            _ => return None,
        })
    }
}

/// `PullRequestReviewDecision`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestReviewDecision {
    Approved,
    #[serde(rename = "changes-requested")]
    ChangesRequested,
    #[serde(rename = "review-required")]
    ReviewRequired,
}

impl PullRequestReviewDecision {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::ChangesRequested => "changes-requested",
            Self::ReviewRequired => "review-required",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "approved" => Self::Approved,
            "changes-requested" => Self::ChangesRequested,
            "review-required" => Self::ReviewRequired,
            _ => return None,
        })
    }
}

/// `PullRequestMergeability`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestMergeability {
    Mergeable,
    Conflicting,
    Unknown,
}

impl PullRequestMergeability {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Mergeable => "mergeable",
            Self::Conflicting => "conflicting",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "mergeable" => Self::Mergeable,
            "conflicting" => Self::Conflicting,
            "unknown" => Self::Unknown,
            _ => return None,
        })
    }
}

/// `PullRequestMergeMethod`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestMergeMethod {
    Merge,
    Squash,
    Rebase,
    #[serde(rename = "fast-forward")]
    FastForward,
}

impl PullRequestMergeMethod {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
            Self::FastForward => "fast-forward",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "merge" => Self::Merge,
            "squash" => Self::Squash,
            "rebase" => Self::Rebase,
            "fast-forward" => Self::FastForward,
            _ => return None,
        })
    }
}

/// `PullRequestLabel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestLabel {
    pub name: String,
    pub color: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub description: Option<Option<String>>,
}

/// `PullRequestMergeCapabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestMergeCapabilities {
    pub merge: bool,
    pub squash: bool,
    pub rebase: bool,
    /// Optional so servers that predate it still decode; absent means not allowed.
    #[serde(
        rename = "fast-forward",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub fast_forward: Option<bool>,
    #[serde(
        rename = "mergeTrainsEnabled",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub merge_trains_enabled: Option<bool>,
}

/// `PullRequestReactionContent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestReactionContent {
    #[serde(rename = "thumbs-up")]
    ThumbsUp,
    #[serde(rename = "thumbs-down")]
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
}

impl PullRequestReactionContent {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ThumbsUp => "thumbs-up",
            Self::ThumbsDown => "thumbs-down",
            Self::Laugh => "laugh",
            Self::Hooray => "hooray",
            Self::Confused => "confused",
            Self::Heart => "heart",
            Self::Rocket => "rocket",
            Self::Eyes => "eyes",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "thumbs-up" => Self::ThumbsUp,
            "thumbs-down" => Self::ThumbsDown,
            "laugh" => Self::Laugh,
            "hooray" => Self::Hooray,
            "confused" => Self::Confused,
            "heart" => Self::Heart,
            "rocket" => Self::Rocket,
            "eyes" => Self::Eyes,
            _ => return None,
        })
    }
}

/// `PullRequestReaction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReaction {
    pub content: PullRequestReactionContent,
    pub count: i64,
    /// Excludes the viewer's login when viewerHasReacted; count still includes them.
    pub actors: Vec<String>,
    #[serde(rename = "viewerHasReacted")]
    pub viewer_has_reacted: bool,
}

/// `PullRequestReferenceCandidate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReferenceCandidate {
    pub reference: String,
    pub kind: String,
    pub number: i64,
    pub title: String,
    pub state: String,
}

/// `PullRequestActor` (embedded by thread comments / reviewer candidates).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestActor {
    #[serde(rename = "isBot", default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

/// `PullRequestDiffSide`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestDiffSide {
    Left,
    Right,
}

impl PullRequestDiffSide {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "left" => Self::Left,
            "right" => Self::Right,
            _ => return None,
        })
    }
}

/// `PullRequestThreadComment`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestThreadComment {
    pub id: String,
    pub author: Option<PullRequestActor>,
    pub body: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(
        rename = "editedAt",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub edited_at: Option<Option<String>>,
    pub url: Option<String>,
    /// The review that posted the comment, so a link to a review with no text finds its comments.
    #[serde(
        rename = "reviewUrl",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present"
    )]
    pub review_url: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactions: Option<Vec<PullRequestReaction>>,
    #[serde(rename = "canEdit", default, skip_serializing_if = "Option::is_none")]
    pub can_edit: Option<bool>,
}

/// `PullRequestReviewThread`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewThread {
    pub id: String,
    pub path: String,
    pub line: Option<i64>,
    pub side: PullRequestDiffSide,
    #[serde(rename = "isResolved")]
    pub is_resolved: bool,
    #[serde(rename = "isOutdated")]
    pub is_outdated: bool,
    pub comments: Vec<PullRequestThreadComment>,
    #[serde(
        rename = "commentCount",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub comment_count: Option<i64>,
    #[serde(
        rename = "nextCommentsCursor",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub next_comments_cursor: Option<String>,
    /// Can only narrow repository-wide resolve permission. Absent when unreported.
    #[serde(
        rename = "canResolve",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub can_resolve: Option<bool>,
}

/// `PullRequestOverviewThread`: a thread on the change request as a whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestOverviewThread {
    pub id: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub line: Option<i64>,
    pub side: PullRequestDiffSide,
    #[serde(rename = "isResolved")]
    pub is_resolved: bool,
    #[serde(rename = "isOutdated")]
    pub is_outdated: bool,
    pub comments: Vec<PullRequestThreadComment>,
    #[serde(
        rename = "commentCount",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub comment_count: Option<i64>,
    #[serde(
        rename = "nextCommentsCursor",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub next_comments_cursor: Option<String>,
    #[serde(
        rename = "canResolve",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub can_resolve: Option<bool>,
}

/// `PullRequestConversationThread = PullRequestReviewThread | PullRequestOverviewThread`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullRequestConversationThread {
    Review(PullRequestReviewThread),
    Overview(PullRequestOverviewThread),
}

/// `PullRequestReviewerKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestReviewerKind {
    User,
    Team,
}

impl PullRequestReviewerKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Team => "team",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "user" => Self::User,
            "team" => Self::Team,
            _ => return None,
        })
    }
}

/// `PullRequestReviewerCandidate` (`...PullRequestActor.fields` + identity fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewerCandidate {
    #[serde(rename = "isBot", default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
    pub id: String,
    pub kind: PullRequestReviewerKind,
    #[serde(rename = "isRequested")]
    pub is_requested: bool,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS contract cases (slice types): vocabularies + struct shapes
    #[test]
    fn literal_vocabularies_round_trip() {
        for (value, state) in [
            ("open", PullRequestState::Open),
            ("closed", PullRequestState::Closed),
            ("merged", PullRequestState::Merged),
        ] {
            assert_eq!(PullRequestState::from_str(value), Some(state));
            assert_eq!(state.as_str(), value);
        }
        assert_eq!(PullRequestState::from_str("draft"), None);
        for (value, decision) in [
            ("approved", PullRequestReviewDecision::Approved),
            (
                "changes-requested",
                PullRequestReviewDecision::ChangesRequested,
            ),
            ("review-required", PullRequestReviewDecision::ReviewRequired),
        ] {
            assert_eq!(PullRequestReviewDecision::from_str(value), Some(decision));
            assert_eq!(decision.as_str(), value);
        }
        assert_eq!(PullRequestReviewDecision::from_str("dismissed"), None);
        for (value, mergeability) in [
            ("mergeable", PullRequestMergeability::Mergeable),
            ("conflicting", PullRequestMergeability::Conflicting),
            ("unknown", PullRequestMergeability::Unknown),
        ] {
            assert_eq!(PullRequestMergeability::from_str(value), Some(mergeability));
            assert_eq!(mergeability.as_str(), value);
        }
        for (value, method) in [
            ("merge", PullRequestMergeMethod::Merge),
            ("squash", PullRequestMergeMethod::Squash),
            ("rebase", PullRequestMergeMethod::Rebase),
            ("fast-forward", PullRequestMergeMethod::FastForward),
        ] {
            assert_eq!(PullRequestMergeMethod::from_str(value), Some(method));
            assert_eq!(method.as_str(), value);
        }
        for (value, kind) in [
            ("user", PullRequestReviewerKind::User),
            ("team", PullRequestReviewerKind::Team),
        ] {
            assert_eq!(PullRequestReviewerKind::from_str(value), Some(kind));
            assert_eq!(kind.as_str(), value);
        }
        assert_eq!(PullRequestReviewerKind::from_str("bot"), None);
    }

    #[test]
    fn label_merge_capabilities_and_reactions_decode() {
        let label: PullRequestLabel =
            serde_json::from_str(r##"{"name":"bug","color":"#f00","description":null}"##)
                .expect("label");
        assert_eq!(label.name, "bug");
        assert_eq!(label.description, Some(None));
        let bare: PullRequestLabel =
            serde_json::from_str(r#"{"name":"docs","color":null}"#).expect("label");
        assert_eq!(bare.description, None);

        let caps: PullRequestMergeCapabilities = serde_json::from_str(
            r#"{"merge":true,"squash":true,"rebase":false,"fast-forward":true}"#,
        )
        .expect("caps");
        assert!(caps.merge && caps.squash && !caps.rebase);
        assert_eq!(caps.fast_forward, Some(true));
        let legacy: PullRequestMergeCapabilities =
            serde_json::from_str(r#"{"merge":true,"squash":false,"rebase":false}"#).expect("caps");
        assert_eq!(legacy.fast_forward, None);

        let reaction: PullRequestReaction = serde_json::from_str(
            r#"{"content":"rocket","count":2,"actors":["ada"],"viewerHasReacted":true}"#,
        )
        .expect("reaction");
        assert_eq!(reaction.content, PullRequestReactionContent::Rocket);
        assert_eq!(reaction.count, 2);
        assert_eq!(reaction.actors, ["ada"]);
        assert!(reaction.viewer_has_reacted);
    }

    #[test]
    fn reference_candidate_decodes() {
        let candidate: PullRequestReferenceCandidate = serde_json::from_str(
            r##"{"reference":"#42","kind":"change-request","number":42,"title":"Ship it","state":"open"}"##,
        )
        .expect("candidate");
        assert_eq!(candidate.reference, "#42");
        assert_eq!(candidate.kind, "change-request");
        assert_eq!(candidate.number, 42);
        assert_eq!(candidate.state, "open");
        assert!(
            serde_json::from_str::<PullRequestReferenceCandidate>(
                r##"{"reference":"#42","kind":"change-request","title":"x","state":"open"}"##
            )
            .is_err()
        );
    }

    #[test]
    fn review_thread_overview_and_reviewer_decode() {
        let thread: PullRequestReviewThread = serde_json::from_str(
            r#"{"id":"t1","path":"src/lib.rs","line":10,"side":"right","isResolved":false,"isOutdated":true,"comments":[{"id":"c1","author":null,"body":"hi","createdAt":"2026-01-01T00:00:00Z","url":null}],"commentCount":1}"#,
        )
        .expect("thread");
        assert_eq!(thread.path, "src/lib.rs");
        assert_eq!(thread.line, Some(10));
        assert_eq!(thread.side, PullRequestDiffSide::Right);
        assert!(thread.is_outdated);
        assert_eq!(thread.comments.len(), 1);
        assert_eq!(thread.can_resolve, None);
        assert!(serde_json::from_str::<PullRequestReviewThread>(
            r#"{"id":"t1","path":"x","line":null,"side":"middle","isResolved":false,"isOutdated":false,"comments":[]}"#
        )
        .is_err());

        let overview: PullRequestOverviewThread = serde_json::from_str(
            r#"{"id":"o1","path":null,"line":null,"side":"right","isResolved":true,"isOutdated":false,"comments":[]}"#,
        )
        .expect("overview");
        assert_eq!(overview.path, None);
        assert_eq!(overview.line, None);
        assert!(overview.is_resolved);

        let candidate: PullRequestReviewerCandidate = serde_json::from_str(
            r#"{"login":"ada","name":"Ada","avatarUrl":null,"id":"ada","kind":"user","isRequested":true}"#,
        )
        .expect("candidate");
        assert_eq!(candidate.login, "ada");
        assert_eq!(candidate.kind, PullRequestReviewerKind::User);
        assert!(candidate.is_requested);
        let kind: PullRequestConversationThread = PullRequestConversationThread::Review(thread);
        assert!(matches!(kind, PullRequestConversationThread::Review(_)));
    }
}
