#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/gitLabMergeRequestJson.ts` lines 21–23.
//!
//! The slice imports three `@ortres/contracts` types: `PullRequestConversationThread`,
//! `PullRequestReviewerCandidate`, `PullRequestState`. Their schemas live in
//! `packages/contracts/src/pullRequest.ts` (lines 22–23, 178–232); the
//! generated `ortres-types` pull-request types are per-RPC variants, so the
//! canonical contract shapes are modelled here with exact JSON field names
//! and literal vocabularies.

use serde::{Deserialize, Serialize};

/// `PullRequestState` (`Schema.Literals(["open", "closed", "merged"])`).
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

/// `PullRequestReactionContent` (embedded by thread-comment reactions).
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
    #[serde(rename = "editedAt", default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<Option<String>>,
    pub url: Option<String>,
    /// The review that posted the comment, so a link to a review with no text finds its comments.
    #[serde(rename = "reviewUrl", default, skip_serializing_if = "Option::is_none")]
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

    // TS contract cases (slice types): state literals + thread/reviewer shapes
    #[test]
    fn state_and_reviewer_kind_literals_round_trip() {
        for (value, state) in [
            ("open", PullRequestState::Open),
            ("closed", PullRequestState::Closed),
            ("merged", PullRequestState::Merged),
        ] {
            assert_eq!(PullRequestState::from_str(value), Some(state));
            assert_eq!(state.as_str(), value);
        }
        assert_eq!(PullRequestState::from_str("draft"), None);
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
    fn review_and_overview_threads_decode() {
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

        let conversation: PullRequestConversationThread =
            PullRequestConversationThread::Review(thread);
        assert!(matches!(
            conversation,
            PullRequestConversationThread::Review(_)
        ));
    }

    #[test]
    fn reviewer_candidate_decodes() {
        let candidate: PullRequestReviewerCandidate = serde_json::from_str(
            r#"{"login":"ada","name":"Ada","avatarUrl":null,"id":"ada","kind":"user","isRequested":true}"#,
        )
        .expect("candidate");
        assert_eq!(candidate.login, "ada");
        assert_eq!(candidate.kind, PullRequestReviewerKind::User);
        assert!(candidate.is_requested);
        assert!(serde_json::from_str::<PullRequestReviewerCandidate>(
            r#"{"login":"ada","name":null,"avatarUrl":null,"id":"ada","kind":"bot","isRequested":false}"#
        )
        .is_err());
    }
}
