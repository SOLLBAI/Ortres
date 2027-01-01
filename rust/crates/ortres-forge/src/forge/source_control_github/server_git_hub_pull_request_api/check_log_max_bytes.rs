#![allow(clippy::result_large_err)]

//! `GitHubPullRequestApi.ts` lines 867–1316: what the service is made of, its identity check and
//! the reads every method shares.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use super::pull_request_graphql::{self as documents, Template};
use super::simple_action_mutations::AliasBatcher;
use super::*;
use crate::forge::source_control_github::server_git_hub_app_access::GitHubAppAccess;
use crate::forge::source_control_github::server_git_hub_conditional_checks::ChecksRevalidator;
use crate::forge::source_control_github::server_git_hub_graph_ql_client::{
    GitHubGraphQlClient, GitHubGraphQlError, GitHubGraphQlTarget, GraphQlClientError,
    GraphQlRequest, decode_strict, from_client_error,
};
use crate::forge::source_control_github::server_git_hub_pull_request_events::GitHubPullRequestEvents;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubApiNotFoundError, GitHubRequestContext, PinnedGitHubCredential,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    GitHubRest, GitHubRestInput, HttpClient,
};
use crate::server_git_hub_pull_request_json::to_review_thread_comments_page::search_phrase;
use crate::server_git_hub_pull_request_json::{
    NodeId, PullRequestSubjectResult, RepositoryResult, is_subject_of_pull_request,
    to_pull_request_node_id,
};
use crate::server_git_hub_pull_request_json_unset_timestamp::GitHubPullRequestListItem;
use crate::server_pull_request_provider::ProviderCheckReference;
use crate::server_pull_request_provider::provider_diff_file_contents::{
    PullRequestInvolvement, PullRequestListFilters, PullRequestMergeMethod,
};
use crate::server_pull_request_utils::normalize_host;

pub(super) const CHECK_LOG_MAX_BYTES: usize = 16 * 1024 * 1024;
pub(super) const NOT_A_JOB: &str =
    "This check is not a GitHub Actions job, so GitHub cannot re-run it.";

/// Reads an optional key, which may be absent but not null.
fn optional<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// serde's error for a JSON answer, after trimming as `decodeWith` does.
pub(super) fn from_json<T: DeserializeOwned>(raw: &str) -> Result<T, String> {
    serde_json::from_str(raw).map_err(|error| error.to_string())
}

#[derive(Deserialize)]
pub(super) struct ActionsJob {
    pub run_id: u64,
}

#[derive(Deserialize)]
pub(super) struct RunJob {
    pub id: u64,
    #[serde(deserialize_with = "Option::deserialize")]
    pub conclusion: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct RunJobs {
    pub total_count: f64,
    pub jobs: Vec<RunJob>,
}

#[derive(Deserialize)]
pub(super) struct CheckRunOutput {
    pub title: Option<String>,
    pub summary: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct CheckRun {
    pub conclusion: Option<String>,
    #[serde(default, deserialize_with = "optional")]
    pub output: Option<CheckRunOutput>,
}

#[derive(Deserialize)]
pub(super) struct CheckRunAnnotation {
    pub annotation_level: Option<String>,
    pub message: String,
}

pub(super) const FAILED_CONCLUSIONS: [&str; 4] =
    ["failure", "cancelled", "timed_out", "startup_failure"];
pub(super) const ONE_JOB_AT_A_TIME: &str =
    "GitHub re-runs one job of a run at a time. Re-run this one after the other finishes.";

/// `LocatedCheckJob`.
pub(super) struct LocatedCheckJob {
    pub check: ProviderCheckReference,
    pub job_id: Option<String>,
    pub run_id: Option<u64>,
    pub detail: Option<String>,
}

/// `parseRepositorySelector`: the owner and the name.
pub(super) fn parse_repository_selector(value: &str) -> (&str, &str) {
    let mut parts = js_trim(value).rsplit('/').filter(|part| !part.is_empty());
    let name = parts.next().unwrap_or_default();
    let owner = parts.next().unwrap_or_default();
    (owner, name)
}

/// `diffCursorPage`. Bound decimal length to prevent exponential notation in request paths.
pub(super) fn diff_cursor_page(cursor: &str) -> Option<usize> {
    let digits = !cursor.is_empty()
        && cursor.len() <= 7
        && !cursor.starts_with('0')
        && cursor.bytes().all(|byte| byte.is_ascii_digit());
    if digits { cursor.parse().ok() } else { None }
}

/// `REVIEW_QUALIFIERS`.
fn review_qualifier(review: &str) -> Option<&'static str> {
    match review {
        "approved" => Some("approved"),
        "changes-requested" => Some("changes_requested"),
        "review-required" => Some("required"),
        "none" => Some("none"),
        _ => None,
    }
}

/// `qualifierValue`. Labels/logins cannot contain quotes; strip them to prevent qualifier
/// injection.
fn qualifier_value(value: &str) -> String {
    format!("\"{}\"", js_trim(&value.replace('"', "")))
}

/// `resolvePullRequestAuthorFilter`.
fn resolve_pull_request_author_filter<'a>(author: &'a str, viewer: &'a str) -> &'a str {
    let trimmed = js_trim(author);
    let me = trimmed
        .strip_prefix('@')
        .unwrap_or(trimmed)
        .eq_ignore_ascii_case("me");
    if !me || js_trim(viewer).is_empty() {
        trimmed
    } else {
        viewer
    }
}

fn filter_qualifiers(filters: Option<&PullRequestListFilters>, viewer: &str) -> Vec<String> {
    let Some(filters) = filters else {
        return Vec::new();
    };
    let mut qualifiers = Vec::new();
    // Commas within a qualifier mean OR to GitHub.
    for group in filters.labels.iter().flatten() {
        if !group.is_empty() {
            let names: Vec<String> = group.iter().map(|name| qualifier_value(name)).collect();
            qualifiers.push(format!("label:{}", names.join(",")));
        }
    }
    for label in filters.excluded_labels.iter().flatten() {
        qualifiers.push(format!("-label:{}", qualifier_value(label)));
    }
    if let Some(author) = &filters.author {
        let author = resolve_pull_request_author_filter(author, viewer);
        qualifiers.push(format!("author:{}", qualifier_value(author)));
    }
    if let Some(assignee) = &filters.assignee {
        qualifiers.push(format!("assignee:{}", qualifier_value(assignee)));
    }
    if let Some(draft) = &filters.draft {
        qualifiers.push(format!("draft:{}", draft == "only"));
    }
    if let Some(review) = filters.review.as_deref().and_then(review_qualifier) {
        qualifiers.push(format!("review:{review}"));
    }
    if filters.review.as_deref() == Some("undecided") {
        qualifiers.push("-review:approved".to_owned());
        qualifiers.push("-review:changes_requested".to_owned());
    }
    if let Some(checks) = &filters.checks {
        let status = if checks == "passing" {
            "success"
        } else {
            "failure"
        };
        qualifiers.push(format!("status:{status}"));
    }
    qualifiers
}

fn matches_filters(
    item: &GitHubPullRequestListItem,
    filters: Option<&PullRequestListFilters>,
    viewer: &str,
) -> bool {
    let Some(filters) = filters else { return true };
    let lower = |text: &str| js_trim(text).to_lowercase();
    let labels: Vec<String> = item.labels.iter().map(|label| lower(&label.name)).collect();
    let holds = |label: &String| labels.contains(&lower(label));
    let assigned = filters.assignee.as_deref().is_none_or(|assignee| {
        let login = lower(assignee);
        item.assignees
            .iter()
            .flatten()
            .any(|actor| actor.login.to_lowercase() == login)
    });
    filters
        .draft
        .as_deref()
        .is_none_or(|draft| item.is_draft == (draft == "only"))
        && filters.review.as_deref().is_none_or(|review| {
            let decision = item.review_decision.as_deref();
            match review {
                "none" => decision.is_none(),
                "undecided" => !matches!(decision, Some("approved" | "changes-requested")),
                _ => decision == Some(review),
            }
        })
        && filters
            .checks
            .as_deref()
            .is_none_or(|checks| item.checks_state.as_deref() == Some(checks))
        && filters
            .labels
            .iter()
            .flatten()
            .all(|group| group.iter().any(holds))
        && !filters.excluded_labels.iter().flatten().any(holds)
        && assigned
        && filters.author.as_deref().is_none_or(|author| {
            let author = resolve_pull_request_author_filter(author, viewer).to_lowercase();
            item.author
                .as_ref()
                .is_some_and(|actor| actor.login.to_lowercase() == author)
        })
}

/// `matchesUnsortedListing`.
pub(super) fn matches_unsorted_listing(
    item: &GitHubPullRequestListItem,
    input: &ListPullRequestsInput,
) -> bool {
    let matches_state = input.state == "all" || item.state == input.state;
    let viewer = input.viewer.to_lowercase();
    let matches_involvement = match input.involvement {
        PullRequestInvolvement::All => true,
        PullRequestInvolvement::Authored => item
            .author
            .as_ref()
            .is_some_and(|actor| actor.login.to_lowercase() == viewer),
        PullRequestInvolvement::Reviewing => {
            item.has_team_review_request
                || item
                    .review_request_logins
                    .iter()
                    .any(|login| login.to_lowercase() == viewer)
        }
    };
    matches_state
        && matches_involvement
        && matches_filters(item, input.filters.as_ref(), &input.viewer)
}

static SEARCH_REPOSITORY: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$").ok());

/// What `searchQuery` reads of a listing's input.
pub(super) struct SearchQueryInput<'a> {
    pub repositories: &'a [String],
    pub state: &'a str,
    pub involvement: PullRequestInvolvement,
    pub viewer: &'a str,
    pub query: Option<&'a str>,
    pub updated_before: Option<&'a str>,
    pub filters: Option<&'a PullRequestListFilters>,
}

/// `searchQuery`. Unquoted repo: values must not inject qualifiers.
pub(super) fn search_query(input: &SearchQueryInput<'_>) -> Option<String> {
    if input.repositories.is_empty() {
        return None;
    }
    let repositories: Vec<&str> = input
        .repositories
        .iter()
        .map(|repository| js_trim(repository))
        .collect();
    let pattern = SEARCH_REPOSITORY.as_ref()?;
    if !repositories
        .iter()
        .all(|repository| pattern.is_match(repository))
    {
        return None;
    }
    let query = js_trim(input.query.unwrap_or_default());
    let mut parts = vec!["is:pr".to_string()];
    let mut push = |part: &str| parts.push(part.to_string());
    match input.state {
        "open" => push("is:open"),
        "closed" => {
            push("is:closed");
            push("is:unmerged");
        }
        "merged" => push("is:merged"),
        _ => {}
    }
    match input.involvement {
        PullRequestInvolvement::Authored => push(&format!("author:{}", input.viewer)),
        PullRequestInvolvement::Reviewing => push(&format!("review-requested:{}", input.viewer)),
        PullRequestInvolvement::All => {}
    }
    if !query.is_empty() {
        parts.push(search_phrase(query));
    }
    if let Some(updated_before) = input.updated_before {
        parts.push(format!("updated:<={updated_before}"));
    }
    parts.extend(filter_qualifiers(input.filters, input.viewer));
    parts.push("sort:updated-desc".to_string());
    parts.extend(
        repositories
            .iter()
            .map(|repository| format!("repo:{repository}")),
    );
    Some(parts.join(" "))
}

#[derive(Deserialize)]
pub(super) struct ShaRef {
    pub sha: String,
}

/// `decodeRevisionRefs`.
#[derive(Deserialize)]
pub(super) struct RevisionRefs {
    #[serde(default, deserialize_with = "optional")]
    pub sha: Option<String>,
    #[serde(default, deserialize_with = "optional")]
    pub parents: Option<Vec<ShaRef>>,
    #[serde(default, deserialize_with = "optional")]
    pub base: Option<ShaRef>,
    #[serde(default, deserialize_with = "optional")]
    pub head: Option<ShaRef>,
}

/// `decodeMergeBase`. Where a pull request's head forked off its base, the commit its patch is
/// computed from.
#[derive(Deserialize)]
pub(super) struct MergeBase {
    pub merge_base_commit: ShaRef,
}

/// `GRAPHQL_MERGE_METHODS`, with the `?? "MERGE"` of its readers. GitHub has no fast-forward-only
/// merge; the service refuses methods a host does not advertise.
pub(super) fn graphql_merge_method(method: Option<PullRequestMergeMethod>) -> &'static str {
    match method {
        Some(PullRequestMergeMethod::Squash) => "SQUASH",
        Some(PullRequestMergeMethod::Rebase) => "REBASE",
        _ => "MERGE",
    }
}

/// Runs a stacked pull request's action: `runGitHubStackAction` of `githubStackActions.ts`.
pub type StackActionRunner = Arc<
    dyn Fn(
            GitHubRequestContext,
            RunPullRequestActionInput,
        ) -> BoxFuture<'static, Result<(), GitHubPullRequestApiError>>
        + Send
        + Sync,
>;

/// What `make` needs from the server.
pub struct GitHubPullRequestApiServices {
    pub api: Arc<GitHubRest>,
    pub app_access: Arc<GitHubAppAccess>,
    /// What the GraphQL client and the pull request events send through.
    pub client: Arc<GitHubGraphQlClient>,
    pub http_client: HttpClient,
    pub run_git_hub_stack_action: StackActionRunner,
}

/// `Effect.Cache` with a time to live: the least recently used entry goes first.
pub(super) struct TtlCache<V> {
    capacity: usize,
    time_to_live: Duration,
    entries: Mutex<IndexMap<String, (Instant, V)>>,
}

impl<V: Clone> TtlCache<V> {
    fn new(capacity: usize, time_to_live: Duration) -> Self {
        Self {
            capacity,
            time_to_live,
            entries: Mutex::default(),
        }
    }

    pub(super) fn get(&self, key: &str) -> Option<V> {
        let mut entries = lock(&self.entries);
        let (key, (expires, value)) = entries.shift_remove_entry(key)?;
        if Instant::now() >= expires {
            return None;
        }
        entries.insert(key, (expires, value.clone()));
        Some(value)
    }

    pub(super) fn set(&self, key: String, value: V) {
        let mut entries = lock(&self.entries);
        entries.shift_remove(&key);
        entries.insert(key, (Instant::now() + self.time_to_live, value));
        if entries.len() > self.capacity {
            entries.shift_remove_index(0);
        }
    }

    pub(super) fn invalidate(&self, key: &str) {
        lock(&self.entries).shift_remove(key);
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The account a credential signs in as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRoutingIdentity {
    pub account_id: String,
    pub viewer: String,
}

/// What `withVerifiedCredential` tells its `use`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIdentity {
    pub account_id: String,
    pub viewer: String,
    pub credential_fingerprint: String,
}

pub(super) struct CachedIdentity {
    at: i64,
    value: GitHubRoutingIdentity,
}

/// One verification per credential at a time; the last one out forgets the lock.
struct IdentityLock<'a> {
    locks: &'a Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    key: &'a str,
    gate: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl Drop for IdentityLock<'_> {
    fn drop(&mut self) {
        let mut locks = lock(self.locks);
        self.gate = None;
        if locks
            .get(self.key)
            .is_some_and(|gate| Arc::strong_count(gate) == 1)
        {
            locks.remove(self.key);
        }
    }
}

/// `RoutingIdentity`: a positive integer id and a login with something in it.
fn routing_identity(id: Option<&Value>, login: Option<&Value>) -> Option<GitHubRoutingIdentity> {
    let id = id?.as_u64().filter(|id| *id > 0)?;
    let viewer = js_trim(login?.as_str()?);
    (!viewer.is_empty()).then(|| GitHubRoutingIdentity {
        account_id: id.to_string(),
        viewer: viewer.to_string(),
    })
}

/// The `GitHubGraphQlTarget` of one call.
#[derive(Clone, Copy)]
pub(super) struct Target<'a> {
    pub cwd: &'a str,
    pub host: &'a str,
    pub operation: &'a str,
    pub allow_reserve: bool,
}

impl<'a> Target<'a> {
    pub(super) fn of(input: &'a PullRequestInput, operation: &'a str) -> Self {
        Self {
            cwd: &input.cwd,
            host: &input.host,
            operation,
            allow_reserve: false,
        }
    }

    pub(super) fn reserved(mut self) -> Self {
        self.allow_reserve = true;
        self
    }

    pub(super) fn graph_ql(&self) -> GitHubGraphQlTarget {
        GitHubGraphQlTarget {
            host: self.host.to_string(),
            operation: self.operation.to_string(),
            allow_reserve: self.allow_reserve.then_some(true),
            max_response_bytes: None,
        }
    }

    /// `found`.
    pub(super) fn found<A>(&self, value: Option<A>) -> Result<A, GitHubPullRequestApiError> {
        value.ok_or_else(|| {
            GitHubApiError::NotFound(GitHubApiNotFoundError {
                host: normalize_host(self.host),
                operation: self.operation.to_string(),
                github_errors: None,
                credential: None,
            })
            .into()
        })
    }

    /// `readError`.
    pub(super) fn read_error(&self, cause: impl Into<String>) -> GitHubPullRequestApiError {
        read_error(self.cwd, self.operation, cause)
    }

    /// What `graphql` does with a failed call: an error of the client's own is an unreadable
    /// answer.
    pub(super) fn settle(&self, error: GitHubGraphQlError) -> GitHubPullRequestApiError {
        let error = match error {
            GitHubGraphQlError::Client(error) => from_client_error(&self.graph_ql(), error),
            error @ GitHubGraphQlError::Api(_) => error,
        };
        match error {
            GitHubGraphQlError::Api(error) => error.into(),
            GitHubGraphQlError::Client(error) => self.read_error(error.message()),
        }
    }
}

pub(super) fn read_error(
    cwd: &str,
    operation: &str,
    cause: impl Into<String>,
) -> GitHubPullRequestApiError {
    GitHubPullRequestReadError {
        cwd: cwd.to_string(),
        operation: operation.to_string(),
        cause: cause.into(),
    }
    .into()
}

/// `RestReadInput`.
pub(super) struct RestReadInput<'a, A> {
    pub cwd: &'a str,
    pub host: &'a str,
    pub operation: &'a str,
    pub path: String,
    pub decode: fn(&str) -> Result<A, String>,
}

/// `decodeWith`.
pub(super) fn decode_with<A>(
    cwd: &str,
    operation: &str,
    decode: fn(&str) -> Result<A, String>,
    raw: &str,
) -> Result<A, GitHubPullRequestApiError> {
    decode(js_trim(raw)).map_err(|cause| read_error(cwd, operation, cause))
}

/// `GitHubPullRequestApi`.
pub struct GitHubPullRequestApi {
    pub(super) api: Arc<GitHubRest>,
    pub(super) app_access: Arc<GitHubAppAccess>,
    pub(super) client: Arc<GitHubGraphQlClient>,
    pub(super) run_git_hub_stack_action: StackActionRunner,
    /// `pullRequestEvents`.
    pub pull_request_events: Arc<GitHubPullRequestEvents>,
    /// `revalidateChecks`.
    pub revalidate_checks: ChecksRevalidator,
    /// `Clock.currentTimeMillis`.
    pub(super) now: Box<dyn Fn() -> i64 + Send + Sync>,
    routing_identities: Mutex<IndexMap<String, CachedIdentity>>,
    identity_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Immutable PR node IDs can be cached across viewed-file toggles.
    node_ids: Mutex<IndexMap<String, String>>,
    /// The last ETag and body of each polled REST read, so an unchanged answer comes back as a
    /// 304, which GitHub does not charge. Keyed by the credential the request is pinned to, so a
    /// validator never revalidates another account's body. A 304 writes the entry back, so one
    /// that is still polled outlives its time to live.
    pub(super) validators: TtlCache<(String, String)>,
    /// GitHub refuses a requested-reviewer list holding a team the viewer cannot see. Remember
    /// the refusal so later reads of that pull request skip straight to the read without
    /// reviewers.
    pub(super) refused_reviewers: TtlCache<()>,
    pub(super) summaries: Arc<AliasBatcher>,
    pub(super) watch_fingerprints: Arc<AliasBatcher>,
}

impl GitHubPullRequestApi {
    /// `make`.
    pub fn make(services: GitHubPullRequestApiServices) -> Self {
        let GitHubPullRequestApiServices {
            api,
            app_access,
            client,
            http_client,
            run_git_hub_stack_action,
        } = services;
        Self {
            pull_request_events: Arc::new(GitHubPullRequestEvents::make(
                Arc::clone(&api),
                http_client,
            )),
            revalidate_checks: ChecksRevalidator::make(Arc::clone(&api)),
            summaries: Arc::new(AliasBatcher::new(
                Arc::clone(&client),
                &documents::PULL_REQUEST_SUMMARY,
            )),
            watch_fingerprints: Arc::new(AliasBatcher::new(
                Arc::clone(&client),
                &documents::PULL_REQUEST_WATCH_FINGERPRINT,
            )),
            api,
            app_access,
            client,
            run_git_hub_stack_action,
            now: Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_millis() as i64)
            }),
            routing_identities: Mutex::default(),
            identity_locks: Mutex::default(),
            node_ids: Mutex::default(),
            validators: TtlCache::new(512, Duration::from_secs(60 * 60)),
            refused_reviewers: TtlCache::new(512, Duration::from_secs(10 * 60)),
        }
    }

    /// `captureVerifiedCredential`.
    async fn capture_verified_credential(
        &self,
        context: &GitHubRequestContext,
        cwd: &str,
        host: &str,
        repository: Option<&str>,
    ) -> Result<(PinnedGitHubCredential, GitHubRoutingIdentity), GitHubPullRequestApiError> {
        let unavailable = || {
            GitHubPullRequestApiError::from(GitHubViewerLoginUnavailableError {
                cwd: cwd.to_string(),
            })
        };
        let host = host.to_lowercase();
        // A pinned credential is never handed on to another, so pick one that reaches the
        // repository.
        let held = match repository {
            None => self.api.credential(context, &host, false).await?,
            Some(repository) => {
                self.app_access
                    .credential_for(context, &host, repository)
                    .await?
            }
        };
        let key = held.fingerprint;
        let credential = PinnedGitHubCredential {
            host: host.clone(),
            token: held.token,
            credential_fingerprint: key.clone(),
            source: None,
        };
        let gate = Arc::clone(lock(&self.identity_locks).entry(key.clone()).or_default());
        let lease = IdentityLock {
            locks: &self.identity_locks,
            key: &key,
            gate: Some(gate),
        };
        let _permit = match &lease.gate {
            Some(gate) => Some(Arc::clone(gate).lock_owned().await),
            None => None,
        };
        let now = (self.now)();
        if let Some(cached) = lock(&self.routing_identities).get(&key)
            && now - cached.at < 10 * 60_000
        {
            return Ok((credential, cached.value.clone()));
        }
        // Pin verification so an auth switch cannot poison its cache entry.
        let pinned = GitHubRequestContext {
            pinned: Some(credential.clone()),
            credential_scope: key.clone(),
            interactive: context.interactive,
        };
        let request = GitHubRestInput {
            host: host.clone(),
            operation: "getRoutingIdentity".to_string(),
            path: "user".to_string(),
            allow_reserve: Some(true),
            ..GitHubRestInput::default()
        };
        let identity = match self.api.rest(&pinned, request).await {
            Ok(response) => serde_json::from_str::<Value>(&response.body)
                .ok()
                .and_then(|body| routing_identity(body.get("id"), body.get("login")))
                .ok_or_else(unavailable)?,
            Err(GitHubApiError::Response(error)) if error.status == 403 => {
                let target = Target {
                    cwd,
                    host: &host,
                    operation: "getRoutingIdentity",
                    allow_reserve: true,
                };
                let graph_ql = target.graph_ql();
                let answer: Value = self
                    .call(
                        &pinned,
                        target,
                        &documents::ROUTING_IDENTITY_VIEWER,
                        json!({}),
                    )
                    .await
                    .map_err(|error| {
                        // GitHub's own refusal stays one; only the rest hides the account.
                        let error = match error {
                            GitHubGraphQlError::Client(error) => {
                                from_client_error(&graph_ql, error)
                            }
                            error @ GitHubGraphQlError::Api(_) => error,
                        };
                        match error {
                            GitHubGraphQlError::Api(error) => error.into(),
                            GitHubGraphQlError::Client(_) => unavailable(),
                        }
                    })?;
                let viewer = &answer["viewer"];
                routing_identity(viewer.get("databaseId"), viewer.get("login"))
                    .ok_or_else(unavailable)?
            }
            Err(error) => return Err(error.into()),
        };
        let mut identities = lock(&self.routing_identities);
        if identities.len() >= 128 {
            identities.shift_remove_index(0);
        }
        identities.insert(
            key.clone(),
            CachedIdentity {
                at: now,
                value: identity.clone(),
            },
        );
        Ok((credential, identity))
    }

    /// `withVerifiedCredential`: `run` reads under the context that pins the verified credential.
    pub async fn with_verified_credential<A, E, Using>(
        &self,
        context: &GitHubRequestContext,
        cwd: &str,
        host: &str,
        repository: Option<&str>,
        run: impl FnOnce(VerifiedIdentity, GitHubRequestContext) -> Using,
    ) -> Result<A, E>
    where
        E: From<GitHubPullRequestApiError>,
        Using: Future<Output = Result<A, E>>,
    {
        let (credential, identity) = self
            .capture_verified_credential(context, cwd, host, repository)
            .await?;
        let identity = VerifiedIdentity {
            account_id: identity.account_id,
            viewer: identity.viewer,
            credential_fingerprint: credential.credential_fingerprint.clone(),
        };
        let context = GitHubRequestContext {
            credential_scope: credential.credential_fingerprint.clone(),
            pinned: Some(credential),
            interactive: context.interactive,
        };
        run(identity, context).await
    }

    /// `getRoutingIdentity`.
    pub async fn get_routing_identity(
        &self,
        context: &GitHubRequestContext,
        cwd: &str,
        host: &str,
    ) -> Result<GitHubRoutingIdentity, GitHubPullRequestApiError> {
        self.capture_verified_credential(context, cwd, host, None)
            .await
            .map(|(_, identity)| identity)
    }

    /// `getViewerLogin`.
    pub async fn get_viewer_login(
        &self,
        context: &GitHubRequestContext,
        cwd: &str,
        host: &str,
    ) -> Result<String, GitHubPullRequestApiError> {
        self.get_routing_identity(context, cwd, host)
            .await
            .map(|identity| identity.viewer)
    }

    /// One operation as the client runs it, before `graphql` reads its error: a refusal keeps
    /// GitHub's errors and data.
    pub(super) async fn call<A: DeserializeOwned>(
        &self,
        context: &GitHubRequestContext,
        target: Target<'_>,
        template: &Template,
        variables: Value,
    ) -> Result<A, GitHubGraphQlError> {
        let request = GraphQlRequest {
            query: template.query(),
            operation_name: template.name.to_string(),
            variables,
        };
        let answer = self
            .client
            .execute(context, &target.graph_ql(), &request)
            .await?;
        decode_strict(answer).map_err(|reason| {
            GitHubGraphQlError::Client(GraphQlClientError {
                operation: template.name.to_string(),
                reason,
            })
        })
    }

    /// `graphql`: `call`, with its error read.
    pub(super) async fn graphql<A: DeserializeOwned>(
        &self,
        context: &GitHubRequestContext,
        target: Target<'_>,
        template: &Template,
        variables: Value,
    ) -> Result<A, GitHubPullRequestApiError> {
        self.call(context, target, template, variables)
            .await
            .map_err(|error| target.settle(error))
    }

    /// `readPages`. The pages of a cursor connection, read one after another until GitHub has no
    /// more, `max_pages` have been read, or `until` is satisfied. The `bool` says pages remained
    /// when reading stopped; a cursor GitHub hands back unchanged stops the read as truncated too.
    pub(super) async fn read_pages<Page, Reading>(
        &self,
        next_cursor: impl Fn(&Page) -> Option<String>,
        max_pages: Option<usize>,
        until: impl Fn(&[Page]) -> bool,
        mut read: impl FnMut(Option<String>) -> Reading,
    ) -> Result<(Vec<Page>, bool), GitHubPullRequestApiError>
    where
        Reading: Future<Output = Result<Page, GitHubPullRequestApiError>>,
    {
        let mut pages = Vec::new();
        let mut after = None;
        loop {
            let page = read(after.clone()).await?;
            let next = next_cursor(&page);
            pages.push(page);
            let Some(next) = next else {
                return Ok((pages, false));
            };
            if max_pages.is_some_and(|max| pages.len() >= max) || until(&pages) {
                return Ok((pages, true));
            }
            // It would page forever.
            if after.as_ref() == Some(&next) {
                return Ok((pages, true));
            }
            after = Some(next);
        }
    }

    pub(super) async fn pull_request_node_id(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        operation: &str,
    ) -> Result<String, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let key = format!("{} {owner}/{name} {}", input.host, input.number);
        {
            let mut node_ids = lock(&self.node_ids);
            if let Some((key, held)) = node_ids.shift_remove_entry(&key) {
                node_ids.insert(key, held.clone());
                return Ok(held);
            }
        }
        let target = Target::of(input, operation).reserved();
        let result: RepositoryResult<NodeId> = self
            .graphql(
                context,
                target,
                &documents::PULL_REQUEST_NODE_ID,
                json!({ "owner": owner, "name": name, "number": input.number }),
            )
            .await?;
        let node_id = target.found(to_pull_request_node_id(&result))?;
        let mut node_ids = lock(&self.node_ids);
        if node_ids.len() >= NODE_ID_CACHE_CAPACITY {
            node_ids.shift_remove_index(0);
        }
        node_ids.insert(key, node_id.clone());
        Ok(node_id)
    }

    /// `subjectBelongsToPullRequest`. Mutations follow node IDs; reject IDs from other PRs.
    pub(super) async fn subject_belongs_to_pull_request(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        subject_id: &str,
        operation: &str,
    ) -> Result<bool, GitHubPullRequestApiError> {
        let (owner, name) = parse_repository_selector(&input.repository);
        let result: PullRequestSubjectResult = self
            .graphql(
                context,
                Target::of(input, operation).reserved(),
                &documents::PULL_REQUEST_SUBJECT,
                json!({
                    "owner": owner,
                    "name": name,
                    "number": input.number,
                    "subjectId": subject_id,
                }),
            )
            .await?;
        Ok(is_subject_of_pull_request(&result))
    }

    /// Fails unless the subject belongs to the pull request.
    pub(super) async fn require_subject_of_pull_request(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestInput,
        subject_id: &str,
        operation: &str,
    ) -> Result<(), GitHubPullRequestApiError> {
        if self
            .subject_belongs_to_pull_request(context, input, subject_id, operation)
            .await?
        {
            Ok(())
        } else {
            Err(GitHubSubjectScopeError {
                cwd: input.cwd.clone(),
                operation: operation.to_string(),
            }
            .into())
        }
    }
}

#[cfg(test)]
#[path = "check_log_max_bytes_tests.rs"]
mod tests;
