#![allow(dead_code)]

//! Port of `packages/source-control-tanstack-source/src/server/tanStackSourceJson.ts` lines 1–308:
//! the response schemas of Source's API.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// `Schema.optional` without `NullOr`: the key may be missing but not `null`.
fn not_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// Source sends times as epoch milliseconds.
pub type EpochMillis = f64;
pub type Login = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourcePullState {
    Open,
    Closed,
    Merged,
}

/// `SourcePull`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePull {
    pub number: i64,
    pub title: String,
    pub state: SourcePullState,
    pub draft: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub author: Option<Login>,
    #[serde(default, deserialize_with = "not_null")]
    pub labels: Option<Vec<String>>,
    pub head: String,
    pub created_at: EpochMillis,
    #[serde(default, deserialize_with = "not_null")]
    pub visibility: Option<String>,
}

/// `SourcePulls`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePulls {
    pub items: Vec<SourcePull>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub next: Option<String>,
}

/// `AutoMerge`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoMerge {
    #[serde(default, deserialize_with = "not_null")]
    pub method: Option<String>,
}

/// `SourcePullDetail`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourcePullDetail {
    pub number: i64,
    pub title: String,
    pub state: SourcePullState,
    pub draft: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub author: Option<Login>,
    #[serde(default, deserialize_with = "not_null")]
    pub labels: Option<Vec<String>>,
    pub head: String,
    pub created_at: EpochMillis,
    #[serde(default, deserialize_with = "not_null")]
    pub visibility: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub body: Option<String>,
    pub base: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub head_repo: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub head_sha: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub base_sha: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub merge_commit_sha: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub merged_at: Option<EpochMillis>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub merged_by: Option<Login>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub mergeable: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub changed_files: Option<i64>,
    #[serde(default)]
    pub changed_lines: Option<Value>,
    #[serde(default, deserialize_with = "not_null")]
    pub review_requests: Option<Vec<Login>>,
    #[serde(default)]
    pub auto_merge: Option<AutoMerge>,
    #[serde(default, deserialize_with = "not_null")]
    pub locked: Option<bool>,
    #[serde(default, deserialize_with = "not_null")]
    pub html_url: Option<String>,
}

/// `SourceMergeChecks.checks[number]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceMergeCheck {
    pub name: String,
    pub state: String,
    #[serde(default)]
    pub reason: Option<String>,
}

/// `SourceMergeChecks`: `GET /pulls/{n}/checks`, the required checks of the base branch and whether it may merge. `SourceMergeChecks`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceMergeChecks {
    #[serde(default)]
    pub head_sha: Option<String>,
    pub checks: Vec<SourceMergeCheck>,
    #[serde(default)]
    pub up_to_date: Option<bool>,
    pub may_merge: bool,
    #[serde(default)]
    pub refusal: Option<String>,
}

/// `SourceCheckRun`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCheckRun {
    #[serde(default, deserialize_with = "not_null")]
    pub job_id: Option<String>,
    pub name: String,
    #[serde(default, deserialize_with = "not_null")]
    pub view: Option<String>,
    pub status: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub conclusion: Option<String>,
    #[serde(default)]
    pub started_at: Option<EpochMillis>,
    #[serde(default)]
    pub completed_at: Option<EpochMillis>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

/// `SourceCheckRuns`: `GET /check-runs?sha=`, Source CI jobs (with a job id) and checks synced
/// from GitHub (url).
pub type SourceCheckRuns = Vec<SourceCheckRun>;

/// `SourceCiRun`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCiRun {
    pub id: String,
    pub workflow: String,
    pub head_sha: String,
    pub created_at: EpochMillis,
    pub html_url: String,
}

/// `SourceCiRuns`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCiRuns {
    pub items: Vec<SourceCiRun>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub next: Option<String>,
}

/// `SourceCiRunDetail.jobs[number]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCiRunJob {
    pub key: String,
    pub name: String,
    #[serde(deserialize_with = "Option::deserialize")]
    pub job_id: Option<String>,
}

/// `SourceCiRunDetail`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCiRunDetail {
    pub id: String,
    pub jobs: Vec<SourceCiRunJob>,
}

/// The job of a run a check came from, which its log and re-run are addressed by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCiJob {
    pub run_id: String,
    pub workflow: String,
    pub key: String,
    pub run_url: String,
}

/// `TimelineEntry`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineEntry {
    pub id: i64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub comment: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub author: Option<Login>,
    pub at: EpochMillis,
    #[serde(default)]
    pub updated_at: Option<EpochMillis>,
    #[serde(default, deserialize_with = "not_null")]
    pub moderation: Option<String>,
    #[serde(default)]
    pub review: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub reply_to: Option<i64>,
    #[serde(default)]
    pub review_id: Option<i64>,
}

/// Events such as `head_updated` sit between the comments and carry no id.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum SourceTimelineItem {
    Entry(TimelineEntry),
    Event { event: String },
}

/// `SourceTimeline`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceTimeline {
    pub timeline: Vec<SourceTimelineItem>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub next: Option<String>,
}

/// `ThreadComment`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadComment {
    pub id: i64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub comment: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub author: Option<Login>,
    pub at: EpochMillis,
    #[serde(default)]
    pub updated_at: Option<EpochMillis>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceThreadSide {
    Old,
    New,
}

/// `SourceThreads[number]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceThread {
    pub id: i64,
    #[serde(default)]
    pub html_url: Option<String>,
    pub path: String,
    pub side: SourceThreadSide,
    #[serde(deserialize_with = "Option::deserialize")]
    pub line: Option<i64>,
    pub outdated: bool,
    pub resolved: bool,
    pub comments: Vec<ThreadComment>,
}

/// `SourceThreads`.
pub type SourceThreads = Vec<SourceThread>;

/// `CommitDetails`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDetails {
    #[serde(deserialize_with = "Option::deserialize")]
    pub base_sha: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub head_sha: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub merge_base_sha: Option<String>,
    pub available: bool,
    #[serde(default)]
    pub unavailable: Option<Value>,
    #[serde(default)]
    pub too_large: Option<Value>,
}

/// `SourceCommits.commits[number].author`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCommitAuthor {
    pub name: String,
    pub timestamp: f64,
}

/// `SourceCommits.commits[number]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCommit {
    pub sha: String,
    pub title: String,
    pub author: SourceCommitAuthor,
}

/// `SourceCommits`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCommits {
    #[serde(flatten)]
    pub details: CommitDetails,
    #[serde(deserialize_with = "Option::deserialize")]
    pub commits_truncated: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub commits: Option<Vec<SourceCommit>>,
}

/// `SourceFiles.files[number]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceFile {
    pub path: String,
    #[serde(default)]
    pub old_path: Option<String>,
    pub status: String,
    #[serde(default, deserialize_with = "not_null")]
    pub binary: Option<bool>,
    #[serde(default, deserialize_with = "not_null")]
    pub additions: Option<i64>,
    #[serde(default, deserialize_with = "not_null")]
    pub deletions: Option<i64>,
}

/// `SourceFiles`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceFiles {
    #[serde(flatten)]
    pub details: CommitDetails,
    #[serde(deserialize_with = "Option::deserialize")]
    pub truncated: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub files: Option<Vec<SourceFile>>,
}

/// `SourceDiff`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceDiff {
    #[serde(flatten)]
    pub details: CommitDetails,
    #[serde(deserialize_with = "Option::deserialize")]
    pub truncated: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub patch: Option<String>,
}

/// `SourceContents`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceContents {
    pub binary: bool,
    pub truncated: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub content: Option<String>,
}

/// `SourceStack.members[number]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStackMember {
    pub number: i64,
    pub title: String,
    pub head_ref: String,
    pub base_ref: String,
    pub draft: bool,
}

/// `SourceStack`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStack {
    pub members: Vec<SourceStackMember>,
}

pub mod completed_status;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nullable_keys_are_required_and_optional_keys_reject_null() {
        let pull = json!({
            "number": 9, "title": "t", "state": "open", "draft": false,
            "author": null, "head": "main", "createdAt": 1,
        });
        assert!(SourcePull::deserialize(&pull).is_ok());
        let mut missing = pull.clone();
        missing.as_object_mut().unwrap().remove("author");
        assert!(SourcePull::deserialize(&missing).is_err());
        let mut null_labels = pull.clone();
        null_labels["labels"] = Value::Null;
        assert!(SourcePull::deserialize(&null_labels).is_err());
        let mut unknown_state = pull;
        unknown_state["state"] = json!("draft");
        assert!(SourcePull::deserialize(&unknown_state).is_err());
    }

    #[test]
    fn a_timeline_holds_entries_and_events() {
        let timeline = SourceTimeline::deserialize(json!({
            "timeline": [
                { "id": 1, "comment": "hi", "author": "alice", "at": 1000 },
                { "event": "head_updated" },
            ],
            "next": null,
        }))
        .unwrap();
        assert!(matches!(timeline.timeline[0], SourceTimelineItem::Entry(_)));
        assert!(matches!(
            timeline.timeline[1],
            SourceTimelineItem::Event { .. }
        ));
    }

    #[test]
    fn commit_details_sit_beside_their_payload() {
        let commits = SourceCommits::deserialize(json!({
            "baseSha": null, "headSha": "h", "mergeBaseSha": null, "available": true,
            "commitsTruncated": false,
            "commits": [{ "sha": "abc", "title": "fix", "author": { "name": "Bob", "timestamp": 3 } }],
        }))
        .unwrap();
        assert_eq!(commits.details.head_sha.as_deref(), Some("h"));
        assert_eq!(commits.commits.unwrap()[0].sha, "abc");
    }
}
