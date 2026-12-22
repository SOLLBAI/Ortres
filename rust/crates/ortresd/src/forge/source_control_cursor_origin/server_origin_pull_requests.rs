#![allow(dead_code)]

//! Port of `packages/source-control-cursor-origin/src/server/originPullRequests.ts`.
//!
//! Origin's REST shapes, read leniently: the API is in beta and int64 fields
//! arrive as strings. The `@ortres/contracts` types are not generated into
//! `ortres-types` yet, so the fields this module reads/returns are modelled
//! locally with the same JSON field names. Depends on the cursor-origin
//! definition port (#2197); `quoteGitPatchPath` from `ortres-shared`.

use std::collections::HashMap;

use ortres_shared::git_patch_path::quote_git_patch_path;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::shared_definition::parse_change_request_url;
use crate::server_pull_request_utils::parse_js_iso_timestamp;

/// `Int64`: a whole number or its decimal string form. Anything else fails the decode.
fn int64<E: serde::de::Error>(value: &Value) -> Result<i64, E> {
    let read = match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => js_trim(text).parse().ok(),
        _ => None,
    };
    read.ok_or_else(|| E::custom("expected a whole number or its string form"))
}

fn de_int64<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<Value>::deserialize(deserializer)?
        .as_ref()
        .map(int64)
        .transpose()
}

fn de_int64_required<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    int64(&Value::deserialize(deserializer)?)
}

/// `OptionalString = Schema.optional(Schema.NullOr(Schema.String))`.
type OptionalString = Option<Option<String>>;

fn flatten(value: &OptionalString) -> Option<String> {
    value.clone().flatten()
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginUser {
    #[serde(default)]
    pub id: OptionalString,
    #[serde(default)]
    pub email: OptionalString,
    #[serde(rename = "displayName", default)]
    pub display_name: OptionalString,
    #[serde(default)]
    pub handle: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginBot {
    #[serde(default)]
    pub id: OptionalString,
    #[serde(rename = "displayName", default)]
    pub display_name: OptionalString,
}

/// `OriginActor`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginActor {
    #[serde(default)]
    pub user: Option<Option<OriginUser>>,
    #[serde(default)]
    pub app: Option<Option<OriginBot>>,
    #[serde(rename = "serviceAccount", default)]
    pub service_account: Option<Option<OriginBot>>,
}

/// Cursor profile pictures by actor id. The REST API omits them; the CLI's JSON carries them.
pub type OriginAvatars = HashMap<String, String>;

/// The text, unless it is empty: what is truthy in TypeScript.
fn non_empty(value: &OptionalString) -> Option<String> {
    flatten(value).filter(|text| !text.is_empty())
}

fn trimmed_non_empty(value: &OptionalString) -> Option<String> {
    value
        .as_ref()
        .and_then(|inner| inner.as_deref())
        .map(js_trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The id an actor's avatar is keyed by, which the REST API and the CLI share.
pub fn origin_actor_id(actor: Option<&OriginActor>) -> Option<String> {
    let actor = actor?;
    actor
        .user
        .as_ref()
        .and_then(|user| user.as_ref())
        .and_then(|user| trimmed_non_empty(&user.id))
        .or_else(|| {
            actor
                .app
                .as_ref()
                .and_then(|app| app.as_ref())
                .and_then(|app| trimmed_non_empty(&app.id))
        })
        .or_else(|| {
            actor
                .service_account
                .as_ref()
                .and_then(|account| account.as_ref())
                .and_then(|account| trimmed_non_empty(&account.id))
        })
}

/// Every `{ id, avatarUrl }` pair anywhere in `origin pr list/view --json` output.
pub fn origin_avatars(json: &Value) -> HashMap<String, String> {
    fn visit(value: &Value, avatars: &mut HashMap<String, String>) {
        match value {
            Value::Array(items) => {
                for item in items {
                    visit(item, avatars);
                }
            }
            Value::Object(record) => {
                if let (Some(Value::String(id)), Some(Value::String(avatar_url))) =
                    (record.get("id"), record.get("avatarUrl"))
                {
                    avatars.insert(id.clone(), js_trim(avatar_url).to_string());
                }
                for child in record.values() {
                    visit(child, avatars);
                }
            }
            _ => {}
        }
    }
    let mut avatars = HashMap::new();
    visit(json, &mut avatars);
    avatars
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginRef {
    #[serde(rename = "ref")]
    pub r#ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginLabel {
    pub name: String,
    #[serde(default)]
    pub color: OptionalString,
    #[serde(default)]
    pub description: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginParentPullRequest {
    #[serde(deserialize_with = "de_int64_required")]
    pub number: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginStack {
    #[serde(rename = "parentPullRequest", default)]
    pub parent_pull_request: Option<Option<OriginParentPullRequest>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginPotentialMergeCommit {
    #[serde(default)]
    pub state: OptionalString,
    #[serde(rename = "baseSha", default)]
    pub base_sha: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginVersion {
    #[serde(rename = "headSha", default)]
    pub head_sha: OptionalString,
    #[serde(rename = "baseSha", default)]
    pub base_sha: OptionalString,
    #[serde(rename = "potentialMergeCommit", default)]
    pub potential_merge_commit: Option<Option<OriginPotentialMergeCommit>>,
}

/// `OriginPullRequest`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginPullRequest {
    #[serde(deserialize_with = "de_int64_required")]
    pub number: i64,
    #[serde(default)]
    pub state: OptionalString,
    #[serde(default)]
    pub draft: Option<Option<bool>>,
    #[serde(default)]
    pub merged: Option<Option<bool>>,
    pub title: String,
    #[serde(default)]
    pub body: OptionalString,
    pub head: OriginRef,
    pub base: OriginRef,
    #[serde(default)]
    pub author: Option<Option<OriginActor>>,
    #[serde(rename = "createdAt", default)]
    pub created_at: OptionalString,
    #[serde(rename = "updatedAt", default)]
    pub updated_at: OptionalString,
    #[serde(rename = "closedAt", default)]
    pub closed_at: OptionalString,
    #[serde(rename = "mergedAt", default)]
    pub merged_at: OptionalString,
    #[serde(default, deserialize_with = "de_int64")]
    pub additions: Option<i64>,
    #[serde(default, deserialize_with = "de_int64")]
    pub deletions: Option<i64>,
    #[serde(rename = "changedFiles", default, deserialize_with = "de_int64")]
    pub changed_files: Option<i64>,
    #[serde(default)]
    pub labels: Option<Option<Vec<OriginLabel>>>,
    #[serde(rename = "webUrl")]
    pub web_url: String,
    #[serde(default)]
    pub stack: Option<Option<OriginStack>>,
    #[serde(default)]
    pub version: Option<Option<OriginVersion>>,
}

/// `OriginPullRequestListSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginPullRequestList {
    #[serde(rename = "pullRequests", default)]
    pub pull_requests: Option<Option<Vec<OriginPullRequest>>>,
    #[serde(rename = "nextPageToken", default)]
    pub next_page_token: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginRepositoryOwner {
    pub slug: String,
}

/// `OriginRepository`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginRepository {
    pub name: String,
    #[serde(rename = "fullName", default)]
    pub full_name: OptionalString,
    #[serde(default)]
    pub owner: Option<Option<OriginRepositoryOwner>>,
    #[serde(rename = "defaultBranch", default)]
    pub default_branch: OptionalString,
    #[serde(rename = "cloneUrl", default)]
    pub clone_url: OptionalString,
    #[serde(rename = "allowMergeCommit", default)]
    pub allow_merge_commit: Option<Option<bool>>,
    #[serde(rename = "allowSquashMerge", default)]
    pub allow_squash_merge: Option<Option<bool>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginVersionHeadSha {
    #[serde(rename = "headSha", default)]
    pub head_sha: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginThread {
    pub id: String,
    #[serde(default)]
    pub version: Option<Option<OriginVersionHeadSha>>,
    #[serde(default)]
    pub path: OptionalString,
    #[serde(default)]
    pub side: OptionalString,
    #[serde(rename = "startLine", default, deserialize_with = "de_int64")]
    pub start_line: Option<i64>,
    #[serde(rename = "endLine", default, deserialize_with = "de_int64")]
    pub end_line: Option<i64>,
    #[serde(rename = "resolvedAt", default)]
    pub resolved_at: OptionalString,
}

/// `OriginComment`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginComment {
    pub id: String,
    #[serde(default)]
    pub thread: Option<Option<OriginThread>>,
    #[serde(default)]
    pub body: OptionalString,
    #[serde(default)]
    pub author: Option<Option<OriginActor>>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt", default)]
    pub updated_at: OptionalString,
}

/// `OriginCommentListSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginCommentList {
    #[serde(default)]
    pub comments: Option<Option<Vec<OriginComment>>>,
    #[serde(rename = "nextPageToken", default)]
    pub next_page_token: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginDismissal {
    #[serde(rename = "dismissedAt", default)]
    pub dismissed_at: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginReview {
    pub id: String,
    #[serde(default)]
    pub author: Option<Option<OriginActor>>,
    #[serde(default)]
    pub verdict: OptionalString,
    #[serde(default)]
    pub body: OptionalString,
    #[serde(rename = "submittedAt")]
    pub submitted_at: String,
    #[serde(default)]
    pub dismissal: Option<Option<OriginDismissal>>,
}

/// `OriginReviewListSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginReviewList {
    #[serde(default)]
    pub reviews: Option<Option<Vec<OriginReview>>>,
    #[serde(rename = "nextPageToken", default)]
    pub next_page_token: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginCommitPerson {
    #[serde(default)]
    pub date: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginCommitBody {
    #[serde(default)]
    pub author: Option<Option<OriginCommitPerson>>,
    #[serde(default)]
    pub committer: Option<Option<OriginCommitPerson>>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginCommitStats {
    #[serde(default, deserialize_with = "de_int64")]
    pub additions: Option<i64>,
    #[serde(default, deserialize_with = "de_int64")]
    pub deletions: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginCommit {
    pub sha: String,
    pub commit: OriginCommitBody,
    #[serde(default)]
    pub stats: Option<Option<OriginCommitStats>>,
}

/// `OriginCommitListSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginCommitList {
    #[serde(default)]
    pub commits: Option<Option<Vec<OriginCommit>>>,
    #[serde(rename = "nextPageToken", default)]
    pub next_page_token: OptionalString,
}

/// `OriginFile`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginFile {
    pub filename: String,
    #[serde(default)]
    pub status: OptionalString,
    #[serde(default)]
    pub patch: OptionalString,
    #[serde(rename = "previousFilename", default)]
    pub previous_filename: OptionalString,
    #[serde(default, deserialize_with = "de_int64")]
    pub changes: Option<i64>,
}

/// `OriginFileListSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginFileList {
    #[serde(default)]
    pub files: Option<Option<Vec<OriginFile>>>,
    #[serde(rename = "nextPageToken", default)]
    pub next_page_token: OptionalString,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginCheckOutput {
    #[serde(default)]
    pub title: OptionalString,
}

/// `OriginCheckRun`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginCheckRun {
    pub name: String,
    #[serde(default)]
    pub status: OptionalString,
    #[serde(default)]
    pub conclusion: OptionalString,
    #[serde(rename = "detailsUrl", default)]
    pub details_url: OptionalString,
    #[serde(default)]
    pub output: Option<Option<OriginCheckOutput>>,
}

/// `OriginCheckRunListSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginCheckRunList {
    #[serde(rename = "checkRuns", default)]
    pub check_runs: Option<Option<Vec<OriginCheckRun>>>,
    #[serde(rename = "nextPageToken", default)]
    pub next_page_token: OptionalString,
}

/// `PullRequestActor` (`@ortres/contracts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestActor {
    #[serde(rename = "isBot", default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub login: String,
    pub name: Option<String>,
    #[serde(rename = "avatarUrl")]
    pub avatar_url: Option<String>,
}

/// `PullRequestCheck` (`@ortres/contracts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestCheck {
    pub name: String,
    pub status: String,
    pub description: Option<String>,
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<bool>,
}

/// `ChangeRequest` (`@ortres/contracts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequest {
    pub provider: String,
    pub number: i64,
    pub title: String,
    pub url: String,
    #[serde(rename = "baseRefName")]
    pub base_ref_name: String,
    #[serde(rename = "headRefName")]
    pub head_ref_name: String,
    #[serde(rename = "headSha", default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub state: String,
    #[serde(rename = "isDraft", default, skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(rename = "closedAt", default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<Option<String>>,
    #[serde(rename = "mergedAt", default, skip_serializing_if = "Option::is_none")]
    pub merged_at: Option<Option<String>>,
    #[serde(rename = "updatedAt", default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

fn first_trimmed(values: &[Option<String>]) -> Option<String> {
    values
        .iter()
        .filter_map(|value| value.as_deref().map(js_trim))
        .find(|text| !text.is_empty())
        .map(str::to_string)
}

pub fn origin_actor(
    actor: Option<&OriginActor>,
    avatars: Option<&OriginAvatars>,
) -> Option<PullRequestActor> {
    let actor = actor?;
    let id = origin_actor_id(Some(actor));
    let avatar_url = id
        .as_deref()
        .and_then(|key| avatars.and_then(|map| map.get(key)))
        .filter(|url| !url.is_empty())
        .cloned();
    let user = actor.user.as_ref().and_then(|user| user.as_ref());
    let user_login = user.and_then(|user| {
        first_trimmed(&[
            flatten(&user.handle),
            flatten(&user.email),
            flatten(&user.display_name),
        ])
    });
    if let (Some(login), Some(user)) = (user_login, user) {
        return Some(PullRequestActor {
            login,
            name: flatten(&user.display_name),
            avatar_url,
            is_bot: None,
        });
    }
    let bot = actor.app.as_ref().and_then(|app| app.as_ref()).or_else(|| {
        actor
            .service_account
            .as_ref()
            .and_then(|account| account.as_ref())
    });
    let bot_name =
        bot.and_then(|bot| first_trimmed(&[flatten(&bot.display_name), flatten(&bot.id)]));
    bot_name.map(|name| PullRequestActor {
        login: name.clone(),
        name: Some(name),
        avatar_url,
        is_bot: Some(true),
    })
}

/// Whether the head merges cleanly into the base, from the merge commit Origin prepared for the
/// pull request's latest version. That merge was made against the base as it stood then, so it
/// only answers for the base's current tip when the version was built on it.
pub fn prepared_mergeability(pull_request: &OriginPullRequest) -> &'static str {
    // A version still being built for a new head answers for the old one.
    let head_sha = (pull_request.head.sha.as_deref()).filter(|sha| !sha.is_empty());
    let version_head_sha = pull_request
        .version
        .as_ref()
        .and_then(|version| version.as_ref())
        .and_then(|version| flatten(&version.head_sha));
    if head_sha.is_none() || version_head_sha.as_deref() != head_sha {
        return "unknown";
    }
    let state = pull_request
        .version
        .as_ref()
        .and_then(|version| version.as_ref())
        .and_then(|version| version.potential_merge_commit.as_ref())
        .and_then(|commit| commit.as_ref())
        .and_then(|commit| flatten(&commit.state));
    match state.as_deref() {
        Some("prepared") => "mergeable",
        Some("merge_conflict") => "conflicting",
        _ => "unknown",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginBlocker {
    #[serde(default)]
    pub kind: OptionalString,
}

/// `OriginMergeabilitySchema`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginMergeability {
    #[serde(default)]
    pub verdict: OptionalString,
    #[serde(rename = "headSha", default)]
    pub head_sha: OptionalString,
    #[serde(default)]
    pub blockers: Option<Option<Vec<OriginBlocker>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginGitRefObject {
    #[serde(default)]
    pub sha: OptionalString,
}

/// `OriginGitRefSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OriginGitRef {
    #[serde(default)]
    pub object: Option<Option<OriginGitRefObject>>,
}

pub fn origin_state(pull_request: &OriginPullRequest) -> &'static str {
    if pull_request.merged == Some(Some(true))
        || non_empty(&pull_request.merged_at).is_some()
        || flatten(&pull_request.state).as_deref() == Some("merged")
    {
        return "merged";
    }
    if flatten(&pull_request.state).as_deref() == Some("closed") {
        "closed"
    } else {
        "open"
    }
}

/// Stands in for a time Origin left out, so a row still sorts and renders.
pub const UNKNOWN_TIME: &str = "1970-01-01T00:00:00.000Z";

fn timestamp(value: &OptionalString) -> Option<String> {
    flatten(value)
        .map(|text| js_trim(&text).to_string())
        .filter(|text| !text.is_empty())
}

pub fn origin_updated_at(pull_request: &OriginPullRequest) -> String {
    timestamp(&pull_request.updated_at)
        .or_else(|| timestamp(&pull_request.created_at))
        .unwrap_or_else(|| UNKNOWN_TIME.to_string())
}

pub fn to_origin_change_request(pull_request: &OriginPullRequest) -> ChangeRequest {
    // `DateTime.make`: any date JavaScript reads, in UTC, and nothing for other text.
    let updated_at = timestamp(&pull_request.updated_at)
        .and_then(|text| parse_js_iso_timestamp(&text))
        .and_then(|time| crate::iso::format(time.as_millisecond() as f64));
    ChangeRequest {
        provider: "cursor-origin".to_string(),
        number: pull_request.number,
        title: pull_request.title.clone(),
        url: pull_request.web_url.clone(),
        base_ref_name: pull_request.base.r#ref.clone(),
        head_ref_name: pull_request.head.r#ref.clone(),
        head_sha: pull_request.head.sha.clone().filter(|sha| !sha.is_empty()),
        state: origin_state(pull_request).to_string(),
        is_draft: if pull_request.draft == Some(Some(true)) {
            Some(true)
        } else {
            None
        },
        closed_at: Some(timestamp(&pull_request.closed_at)),
        merged_at: Some(timestamp(&pull_request.merged_at)),
        updated_at,
    }
}

pub fn origin_check(run: &OriginCheckRun) -> PullRequestCheck {
    let status = flatten(&run.status);
    let conclusion = flatten(&run.conclusion);
    let mapped = if status.as_deref() != Some("completed") {
        if status.as_deref() == Some("failing") {
            "failure"
        } else {
            "pending"
        }
    } else {
        match conclusion.as_deref() {
            Some("success") => "success",
            Some("skipped") => "skipped",
            Some("neutral") | Some("stale") => "neutral",
            Some("cancelled") => "cancelled",
            Some("action_required") => "action-required",
            _ => "failure",
        }
    };
    PullRequestCheck {
        name: run.name.clone(),
        status: mapped.to_string(),
        description: run
            .output
            .as_ref()
            .and_then(|output| output.as_ref())
            .and_then(|output| flatten(&output.title)),
        url: flatten(&run.details_url),
        required: None,
        placeholder: None,
    }
}

pub fn checks_state(checks: &[PullRequestCheck]) -> Option<&'static str> {
    if checks.is_empty() {
        return None;
    }
    if checks.iter().any(|check| {
        matches!(
            check.status.as_str(),
            "failure" | "cancelled" | "action-required"
        )
    }) {
        return Some("failing");
    }
    if checks.iter().any(|check| check.status == "pending") {
        return Some("pending");
    }
    Some("passing")
}

/// A unified patch for the files a pull request or commit touches, from GitHub-style hunks.
pub fn origin_files_patch(files: &[OriginFile]) -> String {
    let mut patch = String::new();
    for file in files {
        let old_path = non_empty(&file.previous_filename).unwrap_or_else(|| file.filename.clone());
        let status = flatten(&file.status);
        let added = status.as_deref() == Some("added");
        let removed = matches!(status.as_deref(), Some("removed" | "deleted"));
        let action = if status.as_deref() == Some("copied") {
            "copy"
        } else {
            "rename"
        };
        let before = quote_git_patch_path(&format!("a/{old_path}"));
        let after = quote_git_patch_path(&format!("b/{}", file.filename));
        // TS: `similarity index ${file.patch || Number(file.changes ?? 0) > 0 ? 0 : 100}%`
        let similarity = if non_empty(&file.patch).is_some() || file.changes.unwrap_or(0) > 0 {
            0
        } else {
            100
        };
        let mut header = vec![format!("diff --git {before} {after}")];
        if added {
            header.push("new file mode 100644".to_string());
        } else if removed {
            header.push("deleted file mode 100644".to_string());
        }
        if old_path != file.filename {
            header.push(format!("similarity index {similarity}%"));
            header.push(format!("{action} from {}", quote_git_patch_path(&old_path)));
            header.push(format!(
                "{action} to {}",
                quote_git_patch_path(&file.filename)
            ));
        }
        let Some(file_patch) = non_empty(&file.patch) else {
            patch.push_str(&header.join("\n"));
            patch.push('\n');
            continue;
        };
        let trimmed = file_patch.strip_suffix('\n').unwrap_or(&file_patch);
        let mut lines = header;
        lines.push(format!(
            "--- {}",
            if added { "/dev/null" } else { before.as_str() }
        ));
        lines.push(format!(
            "+++ {}",
            if removed { "/dev/null" } else { after.as_str() }
        ));
        lines.push(trimmed.to_string());
        patch.push_str(&lines.join("\n"));
        patch.push('\n');
    }
    patch
}

/// `42` or `#42`; anything else, such as `123/fix`, is a branch.
fn origin_pull_number(reference: &str) -> Option<u64> {
    let trimmed = js_trim(reference);
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number: u64 = digits.parse().ok()?;
    if number == 0 || number > 9_007_199_254_740_991 {
        return None;
    }
    Some(number)
}

/// A cursor.com pull request URL names its own repository, which need not be the checkout's.
pub fn pull_reference(reference: &str) -> (Option<String>, Option<u64>) {
    let trimmed = js_trim(reference);
    let is_url = (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        && trimmed.split("://").nth(1).is_some_and(|rest| {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
            !authority.is_empty()
        });
    if !is_url {
        return (None, origin_pull_number(trimmed));
    }
    match parse_change_request_url(trimmed) {
        Some(link) => (Some(link.repository), Some(link.number)),
        None => (None, None),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn check(status: &str, conclusion: Option<&str>) -> PullRequestCheck {
        origin_check(&OriginCheckRun {
            name: format!("{status}-{}", conclusion.unwrap_or("")),
            status: Some(Some(status.to_string())),
            conclusion: conclusion.map(|text| Some(text.to_string())),
            ..OriginCheckRun::default()
        })
    }

    // TS: "separates pull request numbers, Origin links, and branches"
    #[test]
    fn pull_reference_separates_numbers_links_and_branches() {
        assert_eq!(pull_reference("42"), (None, Some(42)));
        assert_eq!(pull_reference(" #42 "), (None, Some(42)));
        assert_eq!(
            pull_reference("https://cursor.com/codebase/Acme/Web/pull/7"),
            (Some("acme/web".to_string()), Some(7))
        );
        for branch in [
            "123/fix",
            "feature/pull/42",
            "https://github.com/acme/web/pull/7",
        ] {
            assert_eq!(pull_reference(branch), (None, None));
        }
    }

    // TS: "rolls up Origin check runs"
    #[test]
    fn checks_state_rolls_up_origin_check_runs() {
        assert_eq!(checks_state(&[]), None);
        assert_eq!(
            checks_state(&[
                check("completed", Some("success")),
                check("completed", Some("skipped")),
            ]),
            Some("passing")
        );
        assert_eq!(
            checks_state(&[
                check("completed", Some("success")),
                check("in_progress", None),
            ]),
            Some("pending")
        );
        assert_eq!(
            checks_state(&[
                check("completed", Some("success")),
                check("completed", Some("cancelled")),
            ]),
            Some("failing")
        );
        assert_eq!(
            checks_state(&[
                check("in_progress", None),
                check("completed", Some("action_required")),
            ]),
            Some("failing")
        );
    }

    fn header_lines(file: &OriginFile) -> Vec<String> {
        origin_files_patch(std::slice::from_ref(file))
            .split('\n')
            .take(4)
            .map(str::to_string)
            .collect()
    }

    // TS: "keeps rename and copy metadata"
    #[test]
    fn origin_files_patch_keeps_rename_and_copy_metadata() {
        let renamed = OriginFile {
            filename: "b.ts".to_string(),
            previous_filename: Some(Some("a.ts".to_string())),
            status: Some(Some("renamed".to_string())),
            ..OriginFile::default()
        };
        assert_eq!(
            header_lines(&renamed),
            vec![
                "diff --git a/a.ts b/b.ts".to_string(),
                "similarity index 100%".to_string(),
                "rename from a.ts".to_string(),
                "rename to b.ts".to_string(),
            ]
        );
        let with_changes = OriginFile {
            changes: Some(4),
            ..renamed.clone()
        };
        assert_eq!(header_lines(&with_changes)[1], "similarity index 0%");
        let copied = OriginFile {
            filename: "b.ts".to_string(),
            previous_filename: Some(Some("a.ts".to_string())),
            status: Some(Some("copied".to_string())),
            patch: Some(Some("@@ -1 +1 @@\n-a\n+b".to_string())),
            ..OriginFile::default()
        };
        assert_eq!(
            header_lines(&copied)[1..],
            vec!["similarity index 0%", "copy from a.ts", "copy to b.ts"]
        );
    }

    fn pull_request(changes: Value) -> Result<OriginPullRequest, serde_json::Error> {
        let mut value = serde_json::json!({
            "number": "7", "title": "Fix", "webUrl": "https://cursor.com/codebase/acme/web/pull/7",
            "head": {"ref": "fix", "sha": "abc"}, "base": {"ref": "main"},
        });
        for (key, change) in changes.as_object().unwrap() {
            match change {
                Value::Null => value.as_object_mut().unwrap().remove(key),
                change => value
                    .as_object_mut()
                    .unwrap()
                    .insert(key.clone(), change.clone()),
            };
        }
        serde_json::from_value(value)
    }

    #[test]
    fn a_pull_request_without_what_origin_must_send_is_refused() {
        assert_eq!(pull_request(serde_json::json!({})).unwrap().number, 7);
        for broken in [
            serde_json::json!({"number": null}),
            serde_json::json!({"number": "seven"}),
            serde_json::json!({"webUrl": null}),
            serde_json::json!({"head": {"sha": "abc"}}),
            serde_json::json!({"additions": "many"}),
        ] {
            assert!(pull_request(broken.clone()).is_err(), "{broken}");
        }
    }

    #[test]
    fn empty_text_counts_as_left_out() {
        let request = pull_request(serde_json::json!({
            "mergedAt": "", "updatedAt": "2026-01-02T03:04:05+01:00",
            "head": {"ref": "fix", "sha": ""},
            "version": {"headSha": "", "potentialMergeCommit": {"state": "prepared"}},
        }))
        .unwrap();
        assert_eq!(origin_state(&request), "open");
        assert_eq!(prepared_mergeability(&request), "unknown");
        let change = to_origin_change_request(&request);
        assert_eq!(change.head_sha, None);
        assert_eq!(
            change.updated_at.as_deref(),
            Some("2026-01-02T02:04:05.000Z")
        );
        let unread = pull_request(serde_json::json!({"updatedAt": "soon"})).unwrap();
        assert_eq!(to_origin_change_request(&unread).updated_at, None);

        let file = OriginFile {
            filename: "b.ts".to_string(),
            previous_filename: Some(Some(String::new())),
            patch: Some(Some(String::new())),
            ..OriginFile::default()
        };
        assert_eq!(origin_files_patch(&[file]), "diff --git a/b.ts b/b.ts\n");
    }

    #[test]
    fn a_bot_is_marked_as_the_clients_read_it() {
        let actor: OriginActor =
            serde_json::from_value(serde_json::json!({"app": {"id": "a1", "displayName": "Bot"}}))
                .unwrap();
        let avatars = OriginAvatars::from([("a1".to_string(), String::new())]);
        let actor = origin_actor(Some(&actor), Some(&avatars));
        assert_eq!(
            serde_json::to_value(actor).unwrap(),
            serde_json::json!({"login": "Bot", "name": "Bot", "avatarUrl": null, "isBot": true})
        );
    }
}
