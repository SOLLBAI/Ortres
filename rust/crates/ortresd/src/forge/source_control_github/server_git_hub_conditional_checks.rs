#![allow(dead_code, clippy::type_complexity)]
#![allow(clippy::result_large_err)]
//! Port of `packages/source-control-github/src/server/gitHubConditionalChecks.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::try_join_all;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::Value;

use super::server_git_hub_credentials::BoxFuture;
use super::server_git_hub_request_policy::{
    GitHubApiError, GitHubApiResponseError, GitHubRequestContext,
};
use super::server_git_hub_rest::{GitHubRest, GitHubRestInput, GitHubRestResponse};
use crate::server_git_hub_pull_request_json_review_events::{PullRequestCheck, PullRequestState};

const OPERATION: &str = "revalidateChecks";
const CACHE_CAPACITY: usize = 128;
const CACHE_TIME_TO_LIVE_MS: i64 = 30 * 60_000;
const READ_AGAIN_AFTER_MS: i64 = 5 * 60_000;
const MAX_PAGES: usize = 100;
const UNSUPPORTED_STATUSES: [u16; 3] = [404, 405, 501];

/// `HeadSchema`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Head {
    sha: String,
    /// `None` once the fork a pull request came from has been deleted.
    head_repository: Option<i64>,
    base_repository: i64,
}

fn decode_head(body: &str) -> Option<Head> {
    let value: Value = serde_json::from_str(body).ok()?;
    let id = |repository: &Value| repository.get("id")?.as_i64().filter(|id| *id > 0);
    let head = value.get("head")?;
    let sha = head.get("sha")?.as_str()?;
    let is_sha = (40..=64).contains(&sha.len())
        && sha
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'f' | b'0'..=b'9'));
    Some(Head {
        sha: is_sha.then(|| sha.to_string())?,
        head_repository: match head.get("repo")? {
            Value::Null => None,
            repository => Some(id(repository)?),
        },
        base_repository: id(value.get("base")?.get("repo")?)?,
    })
}

/// `WorkflowRunSchema`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct KnownWorkflowRun {
    pub id: i64,
    pub name: Option<String>,
    pub html_url: Option<String>,
    pub status: Option<String>,
    pub conclusion: Option<String>,
    pub head_branch: Option<String>,
}

fn decode_workflow_runs(body: &str) -> Option<Vec<KnownWorkflowRun>> {
    let mut value: Value = serde_json::from_str(body).ok()?;
    let runs = value.get_mut("workflow_runs")?.take();
    // serde would also read a run from an array.
    if !runs.as_array()?.iter().all(Value::is_object) {
        return None;
    }
    serde_json::from_value(runs).ok()
}

/// What the revalidation learned already, so the read need not ask again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownWorkflowRuns {
    pub head_sha: String,
    pub runs: Vec<KnownWorkflowRun>,
}

/// The pull request a caller names: `ProviderRepositoryRef` and a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevalidateChecksInput {
    pub host: String,
    pub repository: String,
    pub number: u64,
}

/// What a full read answers with.
#[derive(Debug, Clone, PartialEq)]
pub struct ChecksRead {
    pub state: PullRequestState,
    pub checks: Vec<PullRequestCheck>,
    pub head_sha: Option<String>,
    pub workflow_approvals_required: Option<u64>,
}

/// `PullRequestChecks`.
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestChecks {
    pub state: PullRequestState,
    pub checks: Vec<PullRequestCheck>,
}

impl From<ChecksRead> for PullRequestChecks {
    fn from(read: ChecksRead) -> Self {
        Self {
            state: read.state,
            checks: read.checks,
        }
    }
}

struct Validator {
    etag: Option<String>,
    next: bool,
    body: String,
}

struct EntryState {
    validators: HashMap<String, Validator>,
    head: Option<Head>,
    value: Option<PullRequestChecks>,
    read_at: i64,
    supported: bool,
}

struct Entry {
    /// One revalidation of a pull request at a time.
    gate: tokio::sync::Mutex<()>,
    state: Mutex<EntryState>,
}

impl Entry {
    fn new() -> Self {
        Self {
            gate: tokio::sync::Mutex::new(()),
            state: Mutex::new(EntryState {
                validators: HashMap::new(),
                head: None,
                value: None,
                read_at: 0,
                supported: true,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, EntryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

enum Interrupted {
    /// `ChecksUnavailable`.
    ChecksUnavailable,
    Failed(GitHubApiError),
}

/// `GitHubRest.rest`.
type RestRequest = Box<
    dyn Fn(
            GitHubRequestContext,
            GitHubRestInput,
        ) -> BoxFuture<'static, Result<GitHubRestResponse, GitHubApiError>>
        + Send
        + Sync,
>;

struct Cached {
    created_at: i64,
    entry: Arc<Entry>,
}

/// `makeChecksRevalidator`.
pub struct ChecksRevalidator {
    rest: RestRequest,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    /// Least recently used first.
    entries: Mutex<IndexMap<String, Cached>>,
}

/// One revalidation: the requests of `get` under its caller's context.
struct Revalidation<'a> {
    rest: &'a RestRequest,
    context: &'a GitHubRequestContext,
    host: &'a str,
    entry: &'a Entry,
}

impl Revalidation<'_> {
    fn fail(&self, status: u16) -> GitHubApiError {
        GitHubApiError::Response(GitHubApiResponseError {
            host: self.host.to_string(),
            operation: OPERATION.to_string(),
            status,
            github_errors: None,
            github_error_types: None,
        })
    }

    /// Whether `endpoint` has another page; `None` when it cannot be read.
    async fn get(&self, endpoint: &str, head: bool) -> Result<Option<bool>, GitHubApiError> {
        let (previous, etag) = {
            let state = self.entry.state();
            let previous = state.validators.get(endpoint);
            (
                previous.map(|validator| validator.next),
                previous
                    .and_then(|validator| validator.etag.clone())
                    .filter(|etag| !etag.is_empty()),
            )
        };
        let answer = (self.rest)(
            self.context.clone(),
            GitHubRestInput {
                host: self.host.to_string(),
                operation: OPERATION.to_string(),
                path: endpoint.to_string(),
                if_none_match: etag,
                ..GitHubRestInput::default()
            },
        )
        .await;
        let mut state = self.entry.state();
        let response = match answer {
            Ok(response) => response,
            Err(error) => {
                match error {
                    GitHubApiError::NotFound(_) => state.supported = false,
                    GitHubApiError::Response(error) => {
                        state.supported &= !UNSUPPORTED_STATUSES.contains(&error.status);
                    }
                    error => return Err(error),
                }
                state.value = None;
                return Ok(None);
            }
        };
        if response.status == 304
            && let Some(next) = previous
        {
            return Ok(Some(next));
        }
        if response.status != 200 || response.truncated {
            return Err(self.fail(response.status));
        }
        state.value = None;
        if head {
            let decoded = decode_head(&response.body).ok_or_else(|| self.fail(response.status))?;
            if state.head.as_ref().map(|head| &head.sha) != Some(&decoded.sha) {
                state.validators.clear();
            }
            state.head = Some(decoded);
        }
        let next = response
            .headers
            .get("link")
            .is_some_and(|link| link.contains("rel=\"next\""));
        let etag = response
            .headers
            .get("etag")
            .map(|etag| etag.trim().to_string());
        state.validators.insert(
            endpoint.to_string(),
            Validator {
                etag,
                next,
                body: response.body,
            },
        );
        Ok(Some(next))
    }

    /// Revalidates every page of `endpoint` and names them.
    async fn revalidate_endpoint(&self, endpoint: &str) -> Result<Vec<String>, Interrupted> {
        let separator = if endpoint.contains('?') { '&' } else { '?' };
        let mut pages = Vec::new();
        for page in 1..=MAX_PAGES {
            let paged = format!("{endpoint}{separator}per_page=100&page={page}");
            let next = self
                .get(&paged, false)
                .await
                .map_err(Interrupted::Failed)?
                .ok_or(Interrupted::ChecksUnavailable)?;
            pages.push(paged);
            if !next {
                return Ok(pages);
            }
        }
        Err(Interrupted::Failed(self.fail(200)))
    }
}

impl ChecksRevalidator {
    pub fn make(rest: Arc<GitHubRest>) -> Self {
        Self::with(
            Box::new(move |context, input| {
                let rest = Arc::clone(&rest);
                Box::pin(async move { rest.rest(&context, input).await })
            }),
            Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |elapsed| {
                        i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
                    })
            }),
        )
    }

    fn with(rest: RestRequest, now: Box<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self {
            rest,
            now,
            entries: Mutex::default(),
        }
    }

    fn entry(&self, key: String) -> Arc<Entry> {
        let now = (self.now)();
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let cached = entries
            .shift_remove(&key)
            .filter(|cached| now - cached.created_at < CACHE_TIME_TO_LIVE_MS)
            .unwrap_or_else(|| Cached {
                created_at: now,
                entry: Arc::new(Entry::new()),
            });
        let entry = Arc::clone(&cached.entry);
        entries.insert(key, cached);
        if entries.len() > CACHE_CAPACITY {
            entries.shift_remove_index(0);
        }
        entry
    }

    /// Answers from the last read while GitHub says nothing changed. `read` gets the
    /// `KnownWorkflowRuns` reference, `None` where the TypeScript leaves it unset.
    pub async fn revalidate_checks<E, Reading>(
        &self,
        context: &GitHubRequestContext,
        input: &RevalidateChecksInput,
        read: impl FnOnce(Option<KnownWorkflowRuns>) -> Reading,
    ) -> Result<PullRequestChecks, E>
    where
        E: From<GitHubApiError>,
        Reading: Future<Output = Result<ChecksRead, E>>,
    {
        let Some(credential) = &context.pinned else {
            return read(None).await.map(PullRequestChecks::from);
        };
        let entry = self.entry(format!(
            "{}\0{}\0{}\0{}",
            credential.credential_fingerprint, input.host, input.repository, input.number
        ));
        let _permit = entry.gate.lock().await;
        if !entry.state().supported {
            return read(None).await.map(PullRequestChecks::from);
        }
        let revalidation = Revalidation {
            rest: &self.rest,
            context,
            host: &input.host,
            entry: &entry,
        };
        let root = format!("repos/{}", input.repository);
        if revalidation
            .get(&format!("{root}/pulls/{}", input.number), true)
            .await?
            .is_none()
        {
            return read(None).await.map(PullRequestChecks::from);
        }
        let head = entry.state().head.clone();
        let Some(head) = head else {
            return Err(revalidation.fail(200).into());
        };
        let mut endpoints = vec![
            format!("{root}/commits/{}/check-runs?filter=all", head.sha),
            format!("{root}/commits/{}/status", head.sha),
        ];
        let from_fork = head.head_repository != Some(head.base_repository);
        if from_fork {
            endpoints.push(format!(
                "{root}/actions/runs?head_sha={}&event=pull_request",
                head.sha
            ));
        }
        // Each endpoint has its own cursor; only pages within one endpoint depend on each other.
        // An unavailable endpoint interrupts the others so the fallback read starts at once.
        let pages = try_join_all(
            endpoints
                .iter()
                .map(|endpoint| revalidation.revalidate_endpoint(endpoint)),
        )
        .await;
        let run_pages = match pages {
            Ok(mut pages) => pages.pop().filter(|_| from_fork),
            Err(Interrupted::ChecksUnavailable) => {
                return read(None).await.map(PullRequestChecks::from);
            }
            Err(Interrupted::Failed(error)) => return Err(error.into()),
        };
        let now = (self.now)();
        let known = {
            let state = entry.state();
            if let Some(value) = &state.value
                && now - state.read_at < READ_AGAIN_AFTER_MS
            {
                return Ok(value.clone());
            }
            run_pages.and_then(|pages| {
                let runs: Option<Vec<_>> = pages
                    .iter()
                    .map(|page| decode_workflow_runs(&state.validators.get(page)?.body))
                    .collect();
                Some(KnownWorkflowRuns {
                    head_sha: head.sha.clone(),
                    runs: runs?.concat(),
                })
            })
        };
        let fresh = read(known).await?;
        let complete = fresh.workflow_approvals_required.is_some()
            && fresh.head_sha.as_deref() == Some(&head.sha);
        let value = PullRequestChecks::from(fresh);
        let mut state = entry.state();
        state.value = complete.then(|| value.clone());
        state.read_at = now;
        Ok(value)
    }
}

/// There is no TypeScript test for this file: one test for each branch.
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::super::server_git_hub_credentials::Redacted;
    use super::super::server_git_hub_request_policy::{
        GitHubApiAuthenticationError, GitHubApiNotFoundError, PinnedGitHubCredential,
    };
    use super::*;

    const PULL: &str = "repos/a/b/pulls/7";

    type Answer = Result<GitHubRestResponse, GitHubApiError>;

    struct Fixture {
        revalidator: ChecksRevalidator,
        /// Path and `if_none_match` of each request.
        requests: Arc<Mutex<Vec<(String, Option<String>)>>>,
        clock: Arc<AtomicI64>,
        reads: AtomicUsize,
        known: Mutex<Vec<Option<KnownWorkflowRuns>>>,
        read_head: Mutex<Option<String>>,
        approvals: Option<u64>,
    }

    fn sha(digit: char) -> String {
        digit.to_string().repeat(40)
    }

    fn ok(body: &str, headers: &[(&str, &str)]) -> Answer {
        Ok(GitHubRestResponse {
            status: 200,
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
            body: body.to_string(),
            truncated: false,
            invalid_utf8: false,
        })
    }

    fn not_modified() -> Answer {
        ok("", &[]).map(|response| GitHubRestResponse {
            status: 304,
            ..response
        })
    }

    fn pull(sha: &str, head_repository: Value) -> Answer {
        let body = json!({
            "head": { "sha": sha, "repo": head_repository },
            "base": { "repo": { "id": 1 } },
        });
        ok(&body.to_string(), &[("etag", " \"pull\" ")])
    }

    fn refused(status: u16) -> Answer {
        Err(GitHubApiError::Response(GitHubApiResponseError {
            host: "github.com".to_string(),
            operation: OPERATION.to_string(),
            status,
            github_errors: None,
            github_error_types: None,
        }))
    }

    /// GitHub that answers 304 to any request with a validator, else what `answer` says.
    fn fixture(answer: impl Fn(&str) -> Answer + Send + Sync + 'static) -> Fixture {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let clock = Arc::new(AtomicI64::new(0));
        let (seen, time) = (Arc::clone(&requests), Arc::clone(&clock));
        Fixture {
            revalidator: ChecksRevalidator::with(
                Box::new(move |_, input| {
                    assert_eq!(input.operation, "revalidateChecks");
                    let response = if input.if_none_match.is_some() {
                        not_modified()
                    } else {
                        answer(&input.path)
                    };
                    seen.lock().unwrap().push((input.path, input.if_none_match));
                    Box::pin(async move { response })
                }),
                Box::new(move || time.load(Ordering::SeqCst)),
            ),
            requests,
            clock,
            reads: AtomicUsize::new(0),
            known: Mutex::default(),
            read_head: Mutex::new(Some(sha('a'))),
            approvals: Some(0),
        }
    }

    impl Fixture {
        async fn run_as(&self, fingerprint: Option<&str>) -> Result<String, GitHubApiError> {
            let context = GitHubRequestContext {
                pinned: fingerprint.map(|fingerprint| PinnedGitHubCredential {
                    host: "github.com".to_string(),
                    token: Redacted::make("token".to_string()),
                    credential_fingerprint: fingerprint.to_string(),
                    source: None,
                }),
                ..GitHubRequestContext::default()
            };
            let input = RevalidateChecksInput {
                host: "github.com".to_string(),
                repository: "a/b".to_string(),
                number: 7,
            };
            let read = async |known| {
                self.known.lock().unwrap().push(known);
                let count = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
                Ok::<_, GitHubApiError>(ChecksRead {
                    state: format!("read {count}"),
                    checks: Vec::new(),
                    head_sha: self.read_head.lock().unwrap().clone(),
                    workflow_approvals_required: self.approvals,
                })
            };
            let checks = self
                .revalidator
                .revalidate_checks(&context, &input, read)
                .await?;
            Ok(checks.state)
        }

        async fn run(&self) -> Result<String, GitHubApiError> {
            self.run_as(Some("account")).await
        }

        fn paths(&self) -> Vec<String> {
            let requests = std::mem::take(&mut *self.requests.lock().unwrap());
            requests.into_iter().map(|(path, _)| path).collect()
        }
    }

    fn quiet(path: &str) -> Answer {
        if path == PULL {
            pull(&sha('a'), json!({ "id": 1 }))
        } else {
            ok("{}", &[("etag", "\"page\"")])
        }
    }

    #[tokio::test]
    async fn answers_from_the_last_read_until_it_is_five_minutes_old() {
        let fixture = fixture(quiet);
        assert_eq!(fixture.run().await.unwrap(), "read 1");
        let a = sha('a');
        let endpoints = [
            PULL.to_string(),
            format!("repos/a/b/commits/{a}/check-runs?filter=all&per_page=100&page=1"),
            format!("repos/a/b/commits/{a}/status?per_page=100&page=1"),
        ];
        assert_eq!(fixture.paths(), endpoints);

        fixture
            .clock
            .store(READ_AGAIN_AFTER_MS - 1, Ordering::SeqCst);
        assert_eq!(fixture.run().await.unwrap(), "read 1");
        let etags: Vec<_> = fixture
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|(_, etag)| etag.clone().unwrap())
            .collect();
        assert_eq!(etags, ["\"pull\"", "\"page\"", "\"page\""]);

        fixture.clock.store(READ_AGAIN_AFTER_MS, Ordering::SeqCst);
        assert_eq!(fixture.run().await.unwrap(), "read 2");
        // The head repository is the base repository, so no workflow run waits for approval.
        assert_eq!(*fixture.known.lock().unwrap(), [None, None]);
    }

    #[tokio::test]
    async fn only_reads_without_a_pinned_credential_and_keeps_accounts_apart() {
        let fixture = fixture(quiet);
        assert_eq!(fixture.run_as(None).await.unwrap(), "read 1");
        assert!(fixture.paths().is_empty());
        assert_eq!(fixture.run_as(Some("one")).await.unwrap(), "read 2");
        assert_eq!(fixture.run_as(Some("two")).await.unwrap(), "read 3");
        assert_eq!(fixture.run_as(Some("one")).await.unwrap(), "read 2");
    }

    #[tokio::test]
    async fn does_not_keep_an_incomplete_read_or_one_of_another_head() {
        let mut fixture = fixture(quiet);
        fixture.approvals = None;
        assert_eq!(fixture.run().await.unwrap(), "read 1");
        assert_eq!(fixture.run().await.unwrap(), "read 2");
        fixture.approvals = Some(1);
        *fixture.read_head.lock().unwrap() = Some(sha('b'));
        assert_eq!(fixture.run().await.unwrap(), "read 3");
        assert_eq!(fixture.run().await.unwrap(), "read 4");
    }

    #[tokio::test]
    async fn reads_again_after_a_change_and_forgets_the_pages_of_the_old_head() {
        let answers = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&answers);
        // Without an etag every request gets a full answer.
        let fixture = fixture(move |path| {
            if path != PULL {
                return ok("{}", &[("etag", "\"page\"")]);
            }
            let digit = if count.fetch_add(1, Ordering::SeqCst) < 2 {
                'a'
            } else {
                'b'
            };
            pull(&sha(digit), json!({ "id": 1 })).map(|mut response| {
                response.headers.clear();
                response
            })
        });
        assert_eq!(fixture.run().await.unwrap(), "read 1");
        // The pull request answered in full, so the value is gone; its pages stay validated.
        assert_eq!(fixture.run().await.unwrap(), "read 2");
        let etags = |fixture: &Fixture| -> Vec<bool> {
            std::mem::take(&mut *fixture.requests.lock().unwrap())
                .iter()
                .map(|(_, etag)| etag.is_some())
                .collect()
        };
        assert_eq!(etags(&fixture), [false, false, false, false, true, true]);
        assert_eq!(fixture.run().await.unwrap(), "read 3");
        assert_eq!(etags(&fixture), [false, false, false]);
    }

    #[tokio::test]
    async fn hands_the_runs_of_a_fork_to_the_read() {
        for repository in [json!({ "id": 2 }), Value::Null] {
            let fixture = fixture(move |path| {
                if path == PULL {
                    return pull(&sha('a'), repository.clone());
                }
                if !path.contains("/actions/runs") {
                    return ok("{}", &[]);
                }
                if path.ends_with("&page=1") {
                    let link = "<https://api.github.com/x>; rel=\"next\"";
                    return ok(
                        r#"{"workflow_runs":[{"id":1,"name":"CI"}]}"#,
                        &[("link", link)],
                    );
                }
                ok(r#"{"workflow_runs":[{"id":2,"status":null}]}"#, &[])
            });
            fixture.run().await.unwrap();
            let runs = format!(
                "repos/a/b/actions/runs?head_sha={}&event=pull_request&per_page=100&page=",
                sha('a')
            );
            let paths = fixture.paths();
            assert!(paths.contains(&format!("{runs}1")));
            assert!(paths.contains(&format!("{runs}2")));
            let run = |id, name: Option<&str>| KnownWorkflowRun {
                id,
                name: name.map(str::to_string),
                html_url: None,
                status: None,
                conclusion: None,
                head_branch: None,
            };
            assert_eq!(
                *fixture.known.lock().unwrap(),
                [Some(KnownWorkflowRuns {
                    head_sha: sha('a'),
                    runs: vec![run(1, Some("CI")), run(2, None)],
                })]
            );
        }
    }

    #[tokio::test]
    async fn does_not_hand_on_runs_it_cannot_decode() {
        let fixture = fixture(|path| {
            if path == PULL {
                pull(&sha('a'), json!({ "id": 2 }))
            } else {
                ok(r#"{"workflow_runs":[[1]]}"#, &[])
            }
        });
        fixture.run().await.unwrap();
        assert_eq!(*fixture.known.lock().unwrap(), [None]);
    }

    #[tokio::test]
    async fn stops_revalidating_where_github_does_not_support_it() {
        let not_found = || {
            Err(GitHubApiError::NotFound(GitHubApiNotFoundError {
                host: "github.com".to_string(),
                operation: OPERATION.to_string(),
                github_errors: None,
                credential: None,
            }))
        };
        for status in [None, Some(404), Some(405), Some(501), Some(500)] {
            for missing in [PULL, "/status"] {
                let fixture = fixture(move |path| {
                    if path == PULL && missing != PULL {
                        return pull(&sha('a'), json!({ "id": 1 }));
                    }
                    if !path.contains(missing) {
                        return ok("{}", &[]);
                    }
                    status.map_or_else(not_found, refused)
                });
                assert_eq!(fixture.run().await.unwrap(), "read 1");
                assert!(!fixture.paths().is_empty());
                assert_eq!(fixture.run().await.unwrap(), "read 2");
                // A server error is worth asking again, a missing endpoint is not.
                assert_eq!(fixture.paths().is_empty(), status != Some(500));
            }
        }
    }

    #[tokio::test]
    async fn passes_other_failures_on_without_reading() {
        let denied = GitHubApiError::Authentication(GitHubApiAuthenticationError {
            host: "github.com".to_string(),
            operation: OPERATION.to_string(),
        });
        let error = denied.clone();
        let fixture = fixture(move |_| Err(error.clone()));
        assert_eq!(fixture.run().await, Err(denied));
        assert_eq!(fixture.reads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn fails_on_an_answer_it_cannot_use() {
        let unreadable = |body: &str| ok(body, &[]);
        let cut = |response: Answer| {
            response.map(|response| GitHubRestResponse {
                truncated: true,
                ..response
            })
        };
        let created = |response: Answer| {
            response.map(|response| GitHubRestResponse {
                status: 201,
                ..response
            })
        };
        let no_repository = json!({ "head": { "sha": sha('a') }, "base": { "repo": { "id": 1 } } });
        for (answer, status) in [
            (unreadable("not json"), 200),
            (unreadable(&no_repository.to_string()), 200),
            (pull("ABC", Value::Null), 200),
            (pull(&sha('a'), json!({ "id": 0 })), 200),
            (cut(pull(&sha('a'), Value::Null)), 200),
            (created(pull(&sha('a'), Value::Null)), 201),
        ] {
            let fixture = fixture(move |_| answer.clone());
            assert_eq!(fixture.run().await, refused(status).map(|_| String::new()));
        }
    }

    #[tokio::test]
    async fn gives_up_after_a_hundred_pages() {
        let fixture = fixture(|path| {
            if path == PULL {
                pull(&sha('a'), json!({ "id": 1 }))
            } else if path.contains("/status") {
                ok("{}", &[("link", "<x>; rel=\"next\"")])
            } else {
                ok("{}", &[])
            }
        });
        assert_eq!(fixture.run().await, refused(200).map(|_| String::new()));
        assert_eq!(fixture.paths().len(), 2 + MAX_PAGES);
    }

    #[test]
    fn keeps_128_pull_requests_for_half_an_hour() {
        let clock = Arc::new(AtomicI64::new(0));
        let time = Arc::clone(&clock);
        let revalidator = ChecksRevalidator::with(
            Box::new(|_, _| panic!("no request expected")),
            Box::new(move || time.load(Ordering::SeqCst)),
        );
        let entry = |key: usize| revalidator.entry(key.to_string());
        let (first, second) = (entry(0), entry(1));
        for key in 2..CACHE_CAPACITY {
            entry(key);
        }
        assert!(Arc::ptr_eq(&entry(0), &first));
        entry(CACHE_CAPACITY);
        assert!(Arc::ptr_eq(&entry(0), &first));
        assert!(!Arc::ptr_eq(&entry(1), &second));
        clock.store(CACHE_TIME_TO_LIVE_MS, Ordering::SeqCst);
        assert!(!Arc::ptr_eq(&entry(0), &first));
    }
}
