//! Port of `packages/source-control-gitcafe/src/server/GitCafePullRequestProvider.ts`,
//! lines 1-453.
//!
//! `PullRequestProviderApi` in Rust is synchronous and `GitCafeApi.request` is not, so the reads
//! are inherent methods. The span annotations are not ported.
#![allow(dead_code)]
// The error carries the whole TS error value.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Method;
use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use super::server_git_cafe_api::{
    GitCafeApi, GitCafeApiError, GitCafeApiFailure, GitCafeApiRequest, encode_uri_component,
    present, search_params,
};
use super::server_git_cafe_hosts::{GITCAFE_HOSTS, git_cafe_repository_path, is_git_cafe_host};
use super::server_git_cafe_pull_request_json::{
    Actor, GitCafeActorEntries, GitCafeChecks, GitCafeComments, GitCafeCommits, GitCafeDiffFile,
    GitCafeDiffFiles, GitCafeLabels, GitCafePull, GitCafePullDetail, GitCafeReactions,
    GitCafeReviews, GitCafeStack, PullState,
};
use crate::server_pull_request_provider::PullRequestProviderError;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    ProviderRepositoryRef, PullRequestAction, PullRequestCapabilities, PullRequestEditCapabilities,
    PullRequestListFilters, PullRequestMergeMethod, PullRequestReviewCapabilities,
    PullRequestReviewVerdict, PullRequestReviewerCapabilities, PullRequestStackHead,
    PullRequestUpdateMethod,
};
use crate::server_pull_request_utils::to_iso_utc;

pub mod limit;
pub mod operation;
pub mod read_comments;

const KIND: &str = "gitcafe";

/// `CAPABILITIES`.
pub fn capabilities() -> PullRequestCapabilities {
    PullRequestCapabilities {
        diff: true,
        comment: true,
        actions: vec![
            PullRequestAction::Ready,
            PullRequestAction::Draft,
            PullRequestAction::Close,
            PullRequestAction::Reopen,
            PullRequestAction::Merge,
            PullRequestAction::UpdateBranch,
        ],
        merge_methods: vec![
            PullRequestMergeMethod::Merge,
            PullRequestMergeMethod::Squash,
            PullRequestMergeMethod::Rebase,
        ],
        // Branch updates restack every layer above the target.
        update_methods: Some(vec![PullRequestUpdateMethod::Rebase]),
        search: true,
        stacks: Some(true),
        stack_actions: Some(true),
        reactions: Some(true),
        mentions: Some(true),
        reference_sigils: Some(Vec::new()),
        labels: Some(true),
        // Line comments go through GitCafe's review drafts, which arrive with revision fencing.
        review: PullRequestReviewCapabilities {
            inline_comment: false,
            range_comment: None,
            reply: true,
            resolve: true,
            verdicts: vec![
                PullRequestReviewVerdict::Approve,
                PullRequestReviewVerdict::RequestChanges,
                PullRequestReviewVerdict::Comment,
            ],
        },
        reviewers: PullRequestReviewerCapabilities {
            request: true,
            list_candidates: true,
            search_candidates: Some(false),
        },
        edit: Some(PullRequestEditCapabilities {
            change_request: true,
            comment: true,
            maintainer_edits: None,
        }),
        delete_branch: None,
        viewed_files: None,
        stack_auto_merge: None,
        checks_always_report: None,
        withheld_file_diff: None,
    }
}

const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 10;
/// Pages read looking for a GitHub-synced author before a listing filtered by them gives up. The
/// login only appears on their pull requests, so one older than this many is out of reach.
const AUTHOR_DISCOVERY_PAGES: usize = 5;
/// Bounds the logins remembered from listings; a repository's authors fit many times over.
const KNOWN_AUTHORS_LIMIT: usize = 10_000;
/// GitCafe's cap on paths per `/diff-files` read, and so one diff page.
const DIFF_FILES_BATCH: usize = 64;
/// Changed-path pages carry no hunks, so they can be read in larger pages.
const CHANGES_PAGE_LIMIT: usize = 500;
/// Line totals require hunk reads; omit them for large PRs.
const LINE_STATS_MAX_FILES: usize = DIFF_FILES_BATCH * 4;
const MAX_CHANGE_PAGES: usize = 20;
const LINE_STATS_CACHE_SIZE: usize = 256;
const MAX_DIFF_FILE_BYTES: usize = 1024 * 1024;
const CHECK_LOG_TAIL_BYTES: usize = 256 * 1024;

fn detailable_paths(files: &[GitCafeDiffFile]) -> Vec<String> {
    files
        .iter()
        .filter(|file| file.binary != Some(true) && file.too_large != Some(true))
        .map(|file| file.path.clone())
        .collect()
}

fn merge_strategy_open(status: &Status, strategy: &str) -> bool {
    let names = |strategies: &[String]| strategies.iter().any(|name| name == strategy);
    status.merge.permitted != Some(false)
        && names(&status.merge.strategies)
        && !status
            .merge
            .blockers
            .iter()
            .flatten()
            .any(|blocker| blocker.blocked_strategies.as_deref().is_some_and(names))
}

/// `Schema.NullOr`: null is allowed, a missing key is not.
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

/// `TrimmedNonEmptyString`.
fn trimmed_non_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    match js_trim(&value) {
        "" => Err(D::Error::custom("expected a non-empty string")),
        trimmed => Ok(trimmed.to_string()),
    }
}

fn nullable_trimmed_non_empty<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    struct Text(#[serde(deserialize_with = "trimmed_non_empty")] String);
    Ok(Option::<Text>::deserialize(deserializer)?.map(|text| text.0))
}

fn is_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// `Id`.
fn id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = trimmed_non_empty(deserializer)?;
    if is_id(&value) {
        Ok(value)
    } else {
        Err(D::Error::custom("expected an opaque slug"))
    }
}

fn is_commit_oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// `CommitOid`.
fn commit_oid<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if is_commit_oid(&value) {
        Ok(value)
    } else {
        Err(D::Error::custom("expected a commit id"))
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Principal {
    #[serde(deserialize_with = "trimmed_non_empty")]
    actor_id: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    handle: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct User {
    #[serde(deserialize_with = "trimmed_non_empty")]
    actor_id: String,
}

#[derive(Debug, Deserialize)]
struct Written {
    #[serde(rename = "id", deserialize_with = "id")]
    _id: String,
}

#[derive(Debug, Deserialize)]
struct Versioned {
    #[serde(rename = "version")]
    _version: u64,
}

#[derive(Debug, Deserialize)]
struct CommentDetail {
    #[serde(rename = "id", deserialize_with = "id")]
    _id: String,
    version: u64,
}

#[derive(Debug, Deserialize)]
struct Status {
    merge: StatusMerge,
    checks: StatusChecks,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusMerge {
    /// The API reference lists "unknown" and "conflicting", but git.cafe also sends "none" and
    /// "pending", so any state is read and only the known ones are mapped.
    conflicts: String,
    #[serde(deserialize_with = "nullable")]
    fast_forward: Option<bool>,
    strategies: Vec<String>,
    #[serde(default, deserialize_with = "present")]
    permitted: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    reasons: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    blockers: Option<Vec<StatusBlocker>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusBlocker {
    #[serde(default, deserialize_with = "present")]
    blocked_strategies: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct StatusChecks {
    pending: u64,
    failing: u64,
    total: u64,
}

/// A merge GitCafe accepted runs on afterwards: on GitHub for a synced pull request, or natively.
const MERGE_IN_FLIGHT: [&str; 2] = ["provider-merge-pending", "native-operation-pending"];

#[derive(Debug, Deserialize)]
struct Listed {
    items: Vec<ListedItem>,
    #[serde(deserialize_with = "nullable")]
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ListedItem {
    #[serde(deserialize_with = "trimmed_non_empty")]
    id: String,
}

fn encode_ids(ids: &[&str]) -> String {
    json!(ids).to_string()
}

#[derive(Debug, Deserialize)]
struct BranchCommit {
    #[serde(deserialize_with = "trimmed_non_empty")]
    oid: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceSnapshot {
    version: i64,
    #[serde(deserialize_with = "commit_oid")]
    head_oid: String,
    #[serde(deserialize_with = "commit_oid")]
    comparison_base_oid: String,
}

#[derive(Debug, Deserialize)]
struct SourceBlob {
    #[serde(deserialize_with = "commit_oid")]
    commit: String,
    path: String,
    size: u64,
    binary: bool,
    #[serde(deserialize_with = "nullable")]
    content: Option<String>,
}

/// `GitCafeDiffSourceUnavailableError`, which travels as a provider error's `cause`.
#[derive(Debug, Serialize)]
#[serde(tag = "_tag")]
struct GitCafeDiffSourceUnavailableError<'a> {
    path: &'a str,
    /// `"oversized"`, `"binary"` or `"unavailable"`.
    reason: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<&'a PullRequestProviderError>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Changes {
    version: i64,
    #[serde(deserialize_with = "trimmed_non_empty")]
    head_oid: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    comparison_base_oid: String,
    items: GitCafeDiffFiles,
    #[serde(deserialize_with = "nullable_trimmed_non_empty")]
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiffFiles {
    version: i64,
    #[serde(deserialize_with = "trimmed_non_empty")]
    head_oid: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    comparison_base_oid: String,
    items: GitCafeDiffFiles,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiffCursor {
    version: i64,
    #[serde(deserialize_with = "trimmed_non_empty")]
    head_oid: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    base_oid: String,
    #[serde(deserialize_with = "trimmed_non_empty")]
    after: String,
}

#[derive(Debug, Deserialize)]
struct MergeOutcome {
    #[serde(rename = "id")]
    _id: String,
    state: MergeOutcomeState,
    #[serde(default, deserialize_with = "present")]
    reason: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MergeOutcomeState {
    Accepted,
    Completed,
    Failed,
}

#[derive(Debug, Deserialize)]
struct StackOutcome {
    #[serde(rename = "id")]
    _id: String,
    state: String,
}

const FAILED_STACK_STATES: [&str; 4] =
    ["failed", "stopped", "cancelled", "reconciliation_required"];

/// A pull action replies with the pull it left; `closedAt`/`mergedAt` are read only when sent.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActionReply {
    #[serde(flatten)]
    pull: GitCafePull,
    closed_at: Option<String>,
    merged_at: Option<String>,
}

fn decode_action_reply(reply: &str) -> Option<ActionReply> {
    serde_json::from_str(reply).ok()
}

/// When GitHub merged the pull request: that counts as soon as GitCafe records it, ahead of the
/// sync that reports it.
fn settled_merge(pull: &GitCafePullDetail) -> Option<&str> {
    let merge = pull.provider_merge.as_ref()?;
    (pull.state == PullState::Open).then_some(merge.merged_at.as_str())
}

fn stack_heads_current(
    stack: &GitCafeStack,
    number: i64,
    merge: bool,
    expected: &[PullRequestStackHead],
) -> bool {
    let mut members: Vec<_> = stack.members.iter().collect();
    members.sort_by_key(|member| member.position);
    let Some(index) = members
        .iter()
        .position(|member| member.pull_request_number == number)
    else {
        return false;
    };
    if merge {
        members.truncate(index + 1);
    }
    members.retain(|member| member.state != PullState::Merged);
    members.len() == expected.len()
        && members.iter().all(|member| {
            member.head_oid.as_ref().is_some_and(|head_oid| {
                expected.iter().any(|head| {
                    head.number == member.pull_request_number && head.head_sha == *head_oid
                })
            })
        })
}

/// `Date.parse`, for the dates GitCafe sends.
fn date_millis(value: &str) -> Option<i64> {
    crate::iso::parse(&to_iso_utc(value))
}

static POSITION: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^(.+)~([0-9]+)$").ok());

/// `(created, number)`.
fn parse_position(raw: Option<&str>) -> Option<(i64, i64)> {
    let captures = POSITION.as_ref()?.captures(raw?)?;
    let created = date_millis(captures.get(1)?.as_str())?;
    Some((created, captures.get(2)?.as_str().parse().ok()?))
}

fn with_details(files: Vec<GitCafeDiffFile>, details: Vec<GitCafeDiffFile>) -> GitCafeDiffFiles {
    let by_path: HashMap<String, GitCafeDiffFile> = details
        .into_iter()
        .map(|file| (file.path.clone(), file))
        .collect();
    files
        .into_iter()
        .map(|file| by_path.get(&file.path).cloned().unwrap_or(file))
        .collect()
}

#[derive(Debug, Deserialize)]
struct CheckLog {
    content: String,
    truncated: bool,
}

/// `Paged`: an answer that names the page after it.
trait Paged: DeserializeOwned {
    type Item;
    fn items(&mut self) -> &mut Vec<Self::Item>;
    fn next(&mut self) -> &mut Option<String>;
}

macro_rules! paged {
    ($($page:ty => $item:ty),* $(,)?) => {$(
        impl Paged for $page {
            type Item = $item;
            fn items(&mut self) -> &mut Vec<$item> {
                &mut self.items
            }
            fn next(&mut self) -> &mut Option<String> {
                &mut self.next
            }
        }
    )*};
}

paged! {
    Listed => ListedItem,
    GitCafeActorEntries => super::server_git_cafe_pull_request_json::ActorEntry,
    GitCafeChecks => super::server_git_cafe_pull_request_json::Check,
    GitCafeComments => super::server_git_cafe_pull_request_json::GitCafeComment,
    GitCafeCommits => super::server_git_cafe_pull_request_json::Commit,
    GitCafeLabels => super::server_git_cafe_pull_request_json::LabelItem,
    GitCafeReactions => super::server_git_cafe_pull_request_json::Reaction,
    GitCafeReviews => super::server_git_cafe_pull_request_json::Review,
}

/// `resolvePullRequestAuthorFilter` from the contracts, which `ortres-types` does not carry.
fn resolve_pull_request_author_filter(author: &str, viewer: &str) -> String {
    let trimmed = js_trim(author);
    let is_me = trimmed.eq_ignore_ascii_case("me") || trimmed.eq_ignore_ascii_case("@me");
    if !is_me || js_trim(viewer).is_empty() {
        trimmed.to_string()
    } else {
        viewer.to_string()
    }
}

/// A provider error, with the API error it came from.
#[derive(Debug)]
struct Failed {
    error: PullRequestProviderError,
    api: Option<Box<GitCafeApiError>>,
}

impl Failed {
    fn status(&self) -> Option<u16> {
        self.api.as_ref().and_then(|api| api.status)
    }

    /// The service acts on these for the whole host.
    fn is_for_the_host(&self) -> bool {
        matches!(
            self.error.reason.as_str(),
            "unauthenticated" | "rate-limited"
        )
    }
}

impl From<Failed> for PullRequestProviderError {
    fn from(failed: Failed) -> Self {
        failed.error
    }
}

fn failure(operation: &str, detail: impl Into<String>, cause: Option<String>) -> Failed {
    Failed {
        error: PullRequestProviderError {
            provider: KIND.to_string(),
            operation: operation.to_string(),
            reason: GitCafeApiFailure::Failed.as_str().to_string(),
            detail: detail.into(),
            retry_at: None,
            access_hint: None,
            cause,
        },
        api: None,
    }
}

fn source_unavailable(
    operation: &str,
    path: &str,
    reason: &str,
    cause: Option<&PullRequestProviderError>,
) -> Failed {
    let unavailable = GitCafeDiffSourceUnavailableError {
        path,
        reason,
        cause,
    };
    failure(
        operation,
        "GitCafe cannot provide this source file as bounded text.",
        serde_json::to_string(&unavailable).ok(),
    )
}

fn actor_id_of(actor: &Actor) -> &str {
    match actor {
        Actor::Local { actor_id, .. }
        | Actor::Github { actor_id, .. }
        | Actor::Unavailable { actor_id } => actor_id,
    }
}

/// `authorKey`.
fn author_key(host: &str, login: &str) -> String {
    format!("{}\n{}", host.to_lowercase(), login.to_lowercase())
}

fn repository_path(operation: &str, input: &ProviderRepositoryRef) -> Result<String, Failed> {
    let repository = &input.repository;
    if is_git_cafe_host(&input.host)
        && git_cafe_repository_path(repository).as_ref() == Some(repository)
    {
        return Ok(format!("/repos/{repository}"));
    }
    Err(failure(
        operation,
        format!(
            "GitCafe serves owner/name repositories on {}.",
            GITCAFE_HOSTS.join(" and ")
        ),
        None,
    ))
}

fn pull_path(
    operation: &str,
    input: &ProviderRepositoryRef,
    number: i64,
) -> Result<String, Failed> {
    Ok(format!(
        "{}/pulls/{number}",
        repository_path(operation, input)?
    ))
}

#[derive(Debug, Clone, Copy)]
struct LineTotals {
    additions: i64,
    deletions: i64,
}

#[derive(Debug, Clone, Copy)]
struct LineStats {
    changed_files: i64,
    totals: Option<LineTotals>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What `listFilterParams` answers.
struct FilterParams {
    params: Vec<(&'static str, String)>,
    /// An author GitCafe could not resolve, for the listing to find.
    unresolved_author: Option<String>,
}

pub struct GitCafePullRequestProvider {
    api: Arc<GitCafeApi>,
    /// GitCafe filters by actor id and has no lookup from a GitHub login to the actor sync made
    /// for it, so the pairs are learned from the pull requests every listing reads.
    known_authors: Mutex<HashMap<String, String>>,
    /// GitCafe's pulls carry no line totals, and linked pull requests are summarized every minute,
    /// so hunk totals are held per compared pair of commits. The file list that names the pair is
    /// cheap; a retarget or a landed parent layer moves the base without moving the head.
    line_totals: Mutex<IndexMap<String, LineTotals>>,
    /// The compared pair follows from the head and the target tip the pull reports, so while
    /// neither moves the stats are reused without listing the files again.
    stats_by_tips: Mutex<IndexMap<String, LineStats>>,
}

impl GitCafePullRequestProvider {
    /// `make`.
    pub fn make(api: Arc<GitCafeApi>) -> Self {
        Self {
            api,
            known_authors: Mutex::default(),
            line_totals: Mutex::default(),
            stats_by_tips: Mutex::default(),
        }
    }

    fn learn_authors(&self, host: &str, pulls: &[GitCafePull]) {
        let mut known = locked(&self.known_authors);
        for pull in pulls {
            let Actor::Github {
                actor_id, login, ..
            } = &pull.author
            else {
                continue;
            };
            if known.len() >= KNOWN_AUTHORS_LIMIT {
                known.clear();
            }
            known.insert(author_key(host, login), actor_id.clone());
        }
    }

    fn known_author(&self, key: &str) -> Option<String> {
        locked(&self.known_authors).get(key).cloned()
    }

    async fn send(
        &self,
        operation: &str,
        host: &str,
        method: Method,
        path: String,
        body: Option<Value>,
    ) -> Result<String, Failed> {
        let request = GitCafeApiRequest {
            host: host.to_string(),
            operation: operation.to_string(),
            method,
            path,
            body,
        };
        self.api.request(request).await.map_err(|error| {
            let mut failed = failure(operation, error.detail.clone(), Some(error.to_cause()));
            failed.error.reason = error.reason.as_str().to_string();
            failed.api = Some(Box::new(error));
            failed
        })
    }

    /// `read` with a body.
    async fn write<A: DeserializeOwned>(
        &self,
        operation: &str,
        host: &str,
        method: Method,
        path: String,
        body: Option<Value>,
    ) -> Result<A, Failed> {
        let raw = self.send(operation, host, method, path, body).await?;
        serde_json::from_str(&raw).map_err(|cause| {
            failure(
                operation,
                "GitCafe returned an unreadable response.",
                Some(cause.to_string()),
            )
        })
    }

    async fn read<A: DeserializeOwned>(
        &self,
        operation: &str,
        host: &str,
        path: String,
    ) -> Result<A, Failed> {
        self.write(operation, host, Method::GET, path, None).await
    }

    async fn read_pull(
        &self,
        operation: &str,
        input: &ProviderRepositoryRef,
        number: i64,
    ) -> Result<GitCafePullDetail, Failed> {
        let path = pull_path(operation, input, number)?;
        self.read(operation, &input.host, path).await
    }

    async fn read_diff_source(
        &self,
        input: &ProviderRepositoryRef,
        revision: &str,
        file_path: &str,
    ) -> Result<String, Failed> {
        let operation = "getDiffFileContents";
        let base = repository_path(operation, input)?;
        let query = search_params(&[
            ("oid", revision.to_string()),
            ("path", file_path.to_string()),
        ]);
        let blob: SourceBlob = self
            .read(operation, &input.host, format!("{base}/blob?{query}"))
            .await
            .map_err(|failed| {
                let reason = match failed.status() {
                    Some(413) => "oversized",
                    Some(501) => "unavailable",
                    _ => return failed,
                };
                source_unavailable(operation, file_path, reason, Some(&failed.error))
            })?;
        if blob.commit != revision || blob.path != file_path {
            return Err(failure(
                operation,
                "GitCafe answered with a different source revision or path.",
                None,
            ));
        }
        let oversized = blob.size > MAX_DIFF_FILE_BYTES as u64
            || blob
                .content
                .as_ref()
                .is_some_and(|text| text.len() > MAX_DIFF_FILE_BYTES);
        let reason = match blob.content {
            _ if oversized => "oversized",
            _ if blob.binary => "binary",
            Some(content) if content.contains('\0') => "binary",
            None => "unavailable",
            Some(content) => return Ok(content),
        };
        Err(source_unavailable(operation, file_path, reason, None))
    }

    /// The pages of a list as one answer, whose `next` is set when it was cut short.
    async fn read_pages<A: Paged>(
        &self,
        operation: &str,
        host: &str,
        path: &str,
    ) -> Result<A, Failed> {
        let page = |after: Option<&String>| {
            let mut query = vec![("limit", PAGE_SIZE.to_string())];
            query.extend(after.map(|after| ("after", after.clone())));
            self.read::<A>(operation, host, format!("{path}?{}", search_params(&query)))
        };
        let mut pages = page(None).await?;
        let mut last_is_empty = pages.items().is_empty();
        let mut previous = None;
        for _ in 1..MAX_PAGES {
            let after = pages.next().clone();
            if after.is_none() || after == previous || last_is_empty {
                break;
            }
            let mut batch = page(after.as_ref()).await?;
            last_is_empty = batch.items().is_empty();
            pages.items().append(batch.items());
            *pages.next() = batch.next().take();
            previous = after;
        }
        Ok(pages)
    }

    /// GitCafe filters by ids, so label names and the author's handle are looked up first. A label
    /// it cannot resolve is left out, and the service narrows the rows by name instead.
    async fn list_filter_params(
        &self,
        input: &ProviderRepositoryRef,
        filters: Option<&PullRequestListFilters>,
        author_narrowed: bool,
        viewer: &str,
        base: &str,
    ) -> Result<FilterParams, Failed> {
        let operation = "listChangeRequests";
        let mut params = Vec::new();
        let Some(filters) = filters else {
            return Ok(FilterParams {
                params,
                unresolved_author: None,
            });
        };
        if let Some(draft) = &filters.draft {
            let key = if draft == "only" {
                "states"
            } else {
                "stateNots"
            };
            params.push((key, encode_ids(&["draft"])));
        }
        let groups = filters.labels.as_deref().unwrap_or_default();
        let excluded = filters.excluded_labels.as_deref().unwrap_or_default();
        if !groups.is_empty() || !excluded.is_empty() {
            let labels: GitCafeLabels = self
                .read_pages(operation, &input.host, &format!("{base}/labels"))
                .await?;
            let ids: HashMap<String, &str> = labels
                .items
                .iter()
                .map(|label| (label.name.to_lowercase(), label.id.as_str()))
                .collect();
            let ids_of = |names: &[String]| -> Vec<&str> {
                names
                    .iter()
                    .filter_map(|name| ids.get(&js_trim(name).to_lowercase()).copied())
                    .collect()
            };
            // Several ids in `labels` match a pull request holding any one of them, which is
            // exactly one group; the remaining groups are the service's to narrow.
            let group = groups
                .iter()
                .find(|names| ids_of(names).len() == names.len());
            if let Some(group) = group {
                params.push(("labels", encode_ids(&ids_of(group))));
            }
            let excluded_ids = ids_of(excluded);
            if !excluded_ids.is_empty() {
                params.push(("labelNots", encode_ids(&excluded_ids)));
            }
        }
        if let Some(author) = filters.author.as_ref().filter(|_| !author_narrowed) {
            let handle = resolve_pull_request_author_filter(author, viewer);
            // A profile matches what GitHub sync authored for it too. A GitHub-synced author with
            // no profile is known only by the actor on their pull requests.
            let path = format!("/users/{}", encode_uri_component(&handle));
            let actor_id = match self.read::<User>(operation, &input.host, path).await {
                Ok(user) => Some(user.actor_id),
                Err(failed) if failed.is_for_the_host() => return Err(failed),
                Err(_) => self.known_author(&author_key(&input.host, &handle)),
            };
            let Some(actor_id) = actor_id else {
                return Ok(FilterParams {
                    params,
                    unresolved_author: Some(handle),
                });
            };
            params.push(("authors", encode_ids(&[&actor_id])));
        }
        Ok(FilterParams {
            params,
            unresolved_author: None,
        })
    }
}

#[cfg(test)]
mod tests;
