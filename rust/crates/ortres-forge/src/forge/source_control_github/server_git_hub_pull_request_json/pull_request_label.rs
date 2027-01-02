#![allow(dead_code)]

//! Port of `packages/source-control-github/src/server/gitHubPullRequestJson.ts` lines 18–29.
//!
//! The slice imports twelve `@ortres/contracts` types: `PullRequestLabel`,
//! `PullRequestMergeCapabilities`, `PullRequestMergeMethod`,
//! `PullRequestMergeQueueRemoval`, `PullRequestOmittedFileStat`,
//! `PullRequestMergeability`, `PullRequestReaction`,
//! `PullRequestReactionContent`, `PullRequestReviewCommentDraft`,
//! `PullRequestReviewDecision`, `PullRequestReviewPosition`,
//! `PullRequestReviewThread`. Their schemas live in
//! `packages/contracts/src/pullRequest.ts`; the generated `ortres-types`
//! pull-request types are per-RPC variants, so the canonical contract shapes
//! are modelled here with exact JSON field names and literal vocabularies.

use serde::{Deserialize, Serialize};

fn deserialize_some<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    T::deserialize(deserializer).map(Some)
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

/// `PullRequestReviewVerdict`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullRequestReviewVerdict {
    Comment,
    Approve,
    #[serde(rename = "request-changes")]
    RequestChanges,
}

impl PullRequestReviewVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Comment => "comment",
            Self::Approve => "approve",
            Self::RequestChanges => "request-changes",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "comment" => Self::Comment,
            "approve" => Self::Approve,
            "request-changes" => Self::RequestChanges,
            _ => return None,
        })
    }
}

/// `PullRequestLabel` (`Schema.Struct`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestLabel {
    pub name: String,
    pub color: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_some",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
}

/// `PullRequestMergeCapabilities` (`Schema.Struct`).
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

/// `PullRequestMergeQueueRemoval` (`Schema.Struct`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestMergeQueueRemoval {
    pub id: String,
    #[serde(rename = "removedAt")]
    pub removed_at: String,
    pub reason: Option<String>,
}

/// `PullRequestOmittedFileStat` (`Schema.Struct`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PullRequestOmittedFileStat {
    pub path: String,
    pub additions: f64,
    pub deletions: f64,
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

/// `PullRequestReaction` (`Schema.Struct`).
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

/// `PullRequestReviewPosition` (`Schema.Union`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum PullRequestReviewPosition {
    #[serde(rename = "added")]
    Added {
        #[serde(rename = "newLine")]
        new_line: i64,
    },
    #[serde(rename = "deleted")]
    Deleted {
        #[serde(rename = "oldLine")]
        old_line: i64,
    },
    #[serde(rename = "context")]
    Context {
        #[serde(rename = "oldLine")]
        old_line: i64,
        #[serde(rename = "newLine")]
        new_line: i64,
        side: PullRequestDiffSide,
    },
}

/// `PullRequestReviewCommentDraft` (`Schema.Struct`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestReviewCommentDraft {
    pub path: String,
    /// GitLab needs both names for renamed-file comments; hosts using one path ignore this.
    #[serde(rename = "oldPath", default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub position: PullRequestReviewPosition,
    /**
     * The first line of a comment on a range, which ends at `position`. Sent only to a host whose
     * capabilities include `review.rangeComment`.
     */
    #[serde(
        rename = "startPosition",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub start_position: Option<PullRequestReviewPosition>,
    pub body: String,
}

/// `PullRequestActor` (embedded by thread comments).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestActor {
    #[serde(rename = "isBot", default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

/// `PullRequestThreadComment` (`Schema.Struct`).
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

/// `PullRequestReviewThread` (`Schema.Struct`).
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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS contract cases (slice types): literal vocabularies + struct shapes
    #[test]
    fn literal_vocabularies_round_trip() {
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
        assert_eq!(PullRequestMergeability::from_str("dirty"), None);
        for (value, method) in [
            ("merge", PullRequestMergeMethod::Merge),
            ("squash", PullRequestMergeMethod::Squash),
            ("rebase", PullRequestMergeMethod::Rebase),
            ("fast-forward", PullRequestMergeMethod::FastForward),
        ] {
            assert_eq!(PullRequestMergeMethod::from_str(value), Some(method));
            assert_eq!(method.as_str(), value);
        }
        assert_eq!(PullRequestMergeMethod::from_str("ff"), None);
        for (value, verdict) in [
            ("comment", PullRequestReviewVerdict::Comment),
            ("approve", PullRequestReviewVerdict::Approve),
            ("request-changes", PullRequestReviewVerdict::RequestChanges),
        ] {
            assert_eq!(PullRequestReviewVerdict::from_str(value), Some(verdict));
            assert_eq!(verdict.as_str(), value);
        }
        assert_eq!(PullRequestReviewVerdict::from_str("dismiss"), None);
    }

    #[test]
    fn label_merge_capabilities_and_queue_removal_decode() {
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

        let removal: PullRequestMergeQueueRemoval =
            serde_json::from_str(r#"{"id":"q1","removedAt":"2026-01-01T00:00:00Z","reason":null}"#)
                .expect("removal");
        assert_eq!(removal.id, "q1");
        assert_eq!(removal.reason, None);

        let stat: PullRequestOmittedFileStat =
            serde_json::from_str(r#"{"path":"src/lib.rs","additions":3,"deletions":1.5}"#)
                .expect("stat");
        assert_eq!(stat.path, "src/lib.rs");
        assert_eq!(stat.additions, 3.0);
        assert_eq!(stat.deletions, 1.5);
    }

    #[test]
    fn reaction_and_review_position_decode() {
        let reaction: PullRequestReaction = serde_json::from_str(
            r#"{"content":"rocket","count":2,"actors":["ada"],"viewerHasReacted":true}"#,
        )
        .expect("reaction");
        assert_eq!(reaction.content, PullRequestReactionContent::Rocket);
        assert_eq!(reaction.count, 2);
        assert_eq!(reaction.actors, ["ada"]);
        assert!(reaction.viewer_has_reacted);

        let added: PullRequestReviewPosition =
            serde_json::from_str(r#"{"kind":"added","newLine":10}"#).expect("position");
        assert_eq!(added, PullRequestReviewPosition::Added { new_line: 10 });
        let context: PullRequestReviewPosition =
            serde_json::from_str(r#"{"kind":"context","oldLine":3,"newLine":4,"side":"right"}"#)
                .expect("position");
        assert_eq!(
            context,
            PullRequestReviewPosition::Context {
                old_line: 3,
                new_line: 4,
                side: PullRequestDiffSide::Right,
            }
        );
        assert!(
            serde_json::from_str::<PullRequestReviewPosition>(r#"{"kind":"moved","newLine":1}"#)
                .is_err()
        );
    }

    #[test]
    fn review_draft_and_thread_decode() {
        let draft: PullRequestReviewCommentDraft = serde_json::from_str(
            r#"{"path":"src/lib.rs","oldPath":"src/old.rs","position":{"kind":"added","newLine":10},"startPosition":{"kind":"added","newLine":8},"body":"hi"}"#,
        )
        .expect("draft");
        assert_eq!(draft.path, "src/lib.rs");
        assert_eq!(draft.old_path.as_deref(), Some("src/old.rs"));
        assert_eq!(draft.body, "hi");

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
    }
}
