#![allow(dead_code)]

//! Port of `packages/source-control-gitlab/src/server/gitLabMergeRequestJson.ts` lines 9–11.
//!
//! The slice imports three `@ortres/contracts` types: `PullRequestChecksState`,
//! `PullRequestComment`, `PullRequestCommit`. Their schemas live in
//! `packages/contracts/src/pullRequest.ts` (lines 53–54, 150–170, 247–255);
//! the generated `ortres-types` pull-request types are per-RPC variants, so the
//! canonical contract shapes are modelled here with exact JSON field names
//! and literal vocabularies.

use serde::{Deserialize, Serialize};

/// `PullRequestChecksState` (`Schema.Literals(["passing", "failing", "pending"])`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestChecksState {
    Passing,
    Failing,
    Pending,
}

impl PullRequestChecksState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Passing => "passing",
            Self::Failing => "failing",
            Self::Pending => "pending",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "passing" => Some(Self::Passing),
            "failing" => Some(Self::Failing),
            "pending" => Some(Self::Pending),
            _ => None,
        }
    }
}

/// `PullRequestActor` (embedded by comment/commit fields).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestActor {
    #[serde(rename = "isBot", default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

/// `PullRequestReactionContent` (embedded by comment reactions).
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

/// `PullRequestCommentKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestCommentKind {
    #[serde(rename = "issue-comment")]
    IssueComment,
    #[serde(rename = "review-comment")]
    ReviewComment,
    Review,
}

impl PullRequestCommentKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::IssueComment => "issue-comment",
            Self::ReviewComment => "review-comment",
            Self::Review => "review",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "issue-comment" => Self::IssueComment,
            "review-comment" => Self::ReviewComment,
            "review" => Self::Review,
            _ => return None,
        })
    }
}

/// `PullRequestComment` (`Schema.Struct`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestComment {
    pub id: String,
    pub kind: PullRequestCommentKind,
    pub author: Option<PullRequestActor>,
    pub body: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "editedAt", default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<Option<String>>,
    pub url: Option<String>,
    pub path: Option<String>,
    #[serde(rename = "reviewState")]
    pub review_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactions: Option<Vec<PullRequestReaction>>,
    #[serde(rename = "canEdit", default, skip_serializing_if = "Option::is_none")]
    pub can_edit: Option<bool>,
}

/// `PullRequestCommit` (`Schema.Struct`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestCommit {
    pub oid: String,
    #[serde(rename = "messageHeadline")]
    pub message_headline: String,
    #[serde(rename = "committedDate")]
    pub committed_date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authors: Option<Vec<PullRequestActor>>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS contract cases (slice types): checks-state literals + comment/commit shapes
    #[test]
    fn checks_state_literals_round_trip() {
        for (value, state) in [
            ("passing", PullRequestChecksState::Passing),
            ("failing", PullRequestChecksState::Failing),
            ("pending", PullRequestChecksState::Pending),
        ] {
            assert_eq!(PullRequestChecksState::from_str(value), Some(state));
            assert_eq!(state.as_str(), value);
            assert_eq!(
                serde_json::to_string(&state).expect("encode"),
                format!("\"{value}\"")
            );
            assert_eq!(
                serde_json::from_str::<PullRequestChecksState>(&format!("\"{value}\""))
                    .expect("decode"),
                state
            );
        }
        assert_eq!(PullRequestChecksState::from_str("unknown"), None);
    }

    #[test]
    fn comment_decodes_contract_shape() {
        let comment: PullRequestComment = serde_json::from_str(
            r#"{"id":"c1","kind":"issue-comment","author":{"login":"octocat","name":null,"avatarUrl":null},"body":"hi","createdAt":"2026-01-01T00:00:00Z","url":null,"path":null,"reviewState":null}"#,
        )
        .expect("decodes");
        assert_eq!(comment.id, "c1");
        assert_eq!(comment.kind, PullRequestCommentKind::IssueComment);
        assert_eq!(comment.author.expect("author").login, "octocat");
        assert_eq!(comment.edited_at, None);
        assert_eq!(comment.reactions, None);
        assert_eq!(comment.can_edit, None);

        let reviewed: PullRequestComment = serde_json::from_str(
            r#"{"id":"r1","kind":"review","author":null,"body":"","createdAt":"2026-01-01T01:00:00Z","editedAt":null,"url":"https://example.test/r1","path":"src/lib.rs","reviewState":"APPROVED","reactions":[{"content":"thumbs-up","count":2,"actors":["ada"],"viewerHasReacted":true}],"canEdit":true}"#,
        )
        .expect("decodes");
        assert_eq!(reviewed.review_state.as_deref(), Some("APPROVED"));
        assert_eq!(
            reviewed.reactions.expect("reactions")[0].content,
            PullRequestReactionContent::ThumbsUp
        );
        assert_eq!(reviewed.can_edit, Some(true));
        assert!(serde_json::from_str::<PullRequestComment>(
            r#"{"id":"x","kind":"other","author":null,"body":"","createdAt":"2026-01-01T00:00:00Z","url":null,"path":null,"reviewState":null}"#
        )
        .is_err());
    }

    #[test]
    fn commit_decodes_contract_shape() {
        let commit: PullRequestCommit = serde_json::from_str(
            r#"{"oid":"abc123","messageHeadline":"Ship it","committedDate":"2026-01-01T00:00:00Z","additions":3,"deletions":1,"authors":[{"login":"ada","name":"Ada","avatarUrl":null}]}"#,
        )
        .expect("decodes");
        assert_eq!(commit.oid, "abc123");
        assert_eq!(commit.message_headline, "Ship it");
        assert_eq!(commit.additions, Some(3));
        assert_eq!(commit.authors.expect("authors")[0].login, "ada");

        let minimal: PullRequestCommit = serde_json::from_str(
            r#"{"oid":"abc","messageHeadline":"","committedDate":"2026-01-01T00:00:00Z"}"#,
        )
        .expect("decodes");
        assert_eq!(minimal.additions, None);
        assert_eq!(minimal.authors, None);
        assert!(
            serde_json::from_str::<PullRequestCommit>(
                r#"{"messageHeadline":"x","committedDate":"2026-01-01T00:00:00Z"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn comment_kind_literals_round_trip() {
        for (value, kind) in [
            ("issue-comment", PullRequestCommentKind::IssueComment),
            ("review-comment", PullRequestCommentKind::ReviewComment),
            ("review", PullRequestCommentKind::Review),
        ] {
            assert_eq!(PullRequestCommentKind::from_str(value), Some(kind));
            assert_eq!(kind.as_str(), value);
        }
        assert_eq!(PullRequestCommentKind::from_str("comment"), None);
    }
}
