#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt;
use pretty_assertions::assert_eq;
use tracing::field::{Field, Visit};
use tracing::span;

use super::*;
use crate::forge::source_control_core::server_source_control_rate_limit;
use crate::forge::source_control_github::server_git_hub_app_sign_in::{
    Dependencies, GitHubAppSignIn,
};
use crate::forge::source_control_github::server_git_hub_credentials::{
    BoxFuture, GitHubCredentials, HostSettings, Redacted,
};
use crate::forge::source_control_github::server_git_hub_quota;
use crate::forge::source_control_github::server_git_hub_request_policy::PinnedGitHubCredential;
use crate::forge::source_control_github::server_git_hub_rest::{
    GitHubRest, GitHubRestInput, HttpResponse,
};
use crate::server_source_control_host::SourceControlProcessOutput;

/// `Date.parse("2026-10-05T12:00:00.000Z")`.
const NOW: i64 = 1_791_201_600_000;

/// The app sign-in's saved token, when there is one.
struct Settings(Option<&'static str>);

impl HostSettings for Settings {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        let sign_ins = match self.0 {
            None => json!({}),
            Some(token) => {
                let session = json!({
                    "accessToken": token,
                    "accessTokenExpiresAt": null,
                    "refreshToken": null,
                    "refreshTokenExpiresAt": null,
                });
                json!({ "github.com": session.to_string() })
            }
        };
        Box::pin(async move {
            Ok(json!({ "sourceControlHosts": { "github": { "signIns": sign_ins } } }))
        })
    }
    fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }
    fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }
}

struct Harness {
    client: GitHubGraphQlClient,
    rest: GitHubRest,
    credentials: Arc<GitHubCredentials>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
    /// Times gh was asked for a token: once per host, then once more per dropped token.
    gh_reads: Arc<AtomicUsize>,
}

fn harness_with(
    app_token: Option<&'static str>,
    respond: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
) -> Harness {
    let requests: Arc<Mutex<Vec<HttpRequest>>> = Arc::default();
    let recorded = Arc::clone(&requests);
    let http: HttpClient = Arc::new(move |request| {
        let answer = respond(&request);
        recorded.lock().unwrap().push(request);
        Box::pin(async move { Ok(answer) })
    });
    let gh_reads = Arc::new(AtomicUsize::new(0));
    let reads = Arc::clone(&gh_reads);
    let settings = Arc::new(Settings(app_token));
    let credentials = Arc::new(GitHubCredentials::make(
        settings.clone(),
        Arc::new(move |_| {
            reads.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout: "secret".to_string(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: None,
                    stderr_invalid_utf8: None,
                })
            })
        }),
        HashMap::new(),
        "/".to_string(),
    ));
    let sign_in = GitHubAppSignIn::make(Dependencies {
        settings,
        http_client: Arc::new(|_| Box::pin(async { Err("no network".to_string()) })),
        client_id: app_token.map(|_| "Iv-test-client".to_string()),
        now: Arc::new(|| 0.0),
        sleep: Arc::new(|_| Box::pin(async {})),
    });
    let policy = Arc::new(GitHubRequestPolicy::make_with_clock(
        Arc::clone(&credentials),
        Arc::new(sign_in),
        Arc::new(server_git_hub_quota::layer()),
        Arc::new(server_source_control_rate_limit::make_with_clock(Box::new(
            || NOW,
        ))),
        Box::new(|| NOW),
    ));
    Harness {
        client: GitHubGraphQlClient::layer(Arc::clone(&http), Arc::clone(&policy)),
        rest: GitHubRest::make(http, policy),
        credentials,
        requests,
        gh_reads,
    }
}

fn harness(respond: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static) -> Harness {
    harness_with(None, respond)
}

fn json_response(status: u16, headers: &[(&str, &str)], body: Value) -> HttpResponse {
    HttpResponse {
        status,
        headers: [("content-type", "application/json")]
            .iter()
            .chain(headers)
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect(),
        body: futures::stream::iter([Ok(body.to_string().into_bytes())]).boxed(),
    }
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(header, _)| header == name)
        .map(|(_, value)| value.as_str())
}

fn stats() -> Value {
    json!({ "repository": { "pullRequest": { "additions": 3, "deletions": 1 } } })
}

fn target(host: &str) -> GitHubGraphQlTarget {
    GitHubGraphQlTarget {
        host: host.to_string(),
        operation: "stats".to_string(),
        ..GitHubGraphQlTarget::default()
    }
}

fn stats_request(number: u32) -> GraphQlRequest {
    GraphQlRequest {
        query: "query PullRequestStats($owner: String!, $name: String!, $number: Int!) { repository(owner: $owner, name: $name) { pullRequest(number: $number) { additions deletions } } }".to_string(),
        operation_name: "PullRequestStats".to_string(),
        variables: json!({ "owner": "acme", "name": "web", "number": number }),
    }
}

impl Harness {
    async fn read_stats(&self, host: &str) -> Result<Value, GitHubGraphQlError> {
        self.client
            .call(
                &GitHubRequestContext::default(),
                &target(host),
                &stats_request(7),
            )
            .await
    }

    async fn rest(&self, operation: &str, path: &str) -> Result<u16, GitHubApiError> {
        let input = GitHubRestInput {
            host: "github.com".to_string(),
            operation: operation.to_string(),
            path: path.to_string(),
            ..GitHubRestInput::default()
        };
        let context = GitHubRequestContext::default();
        let answer = self.rest.rest(&context, input);
        answer.await.map(|answer| answer.status)
    }

    fn sent(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

fn retry_at(error: &GitHubGraphQlError) -> Option<i64> {
    match error {
        GitHubGraphQlError::Api(GitHubApiError::RateLimit(error)) => error.retry_at,
        other => panic!("expected a rate limit, got {other:?}"),
    }
}

#[tokio::test]
async fn asks_again_with_the_users_own_credential_when_the_app_token_gets_not_found() {
    let harness = harness_with(Some("app-token"), |request| {
        if header(request, "authorization") == Some("Bearer app-token") {
            json_response(
                200,
                &[],
                json!({
                    "data": { "repository": null },
                    "errors": [{ "type": "NOT_FOUND", "message": "Could not resolve to a Repository" }],
                }),
            )
        } else {
            json_response(200, &[], json!({ "data": stats() }))
        }
    });
    assert_eq!(harness.read_stats("github.com").await, Ok(stats()));
    let requests = harness.requests.lock().unwrap();
    let sent: Vec<_> = requests
        .iter()
        .map(|request| header(request, "authorization"))
        .collect();
    assert_eq!(sent, [Some("Bearer app-token"), Some("Bearer secret")]);
}

#[tokio::test]
async fn sends_each_hosts_lookups_to_its_own_endpoint_with_its_token() {
    let harness = harness(|_| json_response(200, &[], json!({ "data": stats() })));
    let (dot_com, enterprise) = futures::join!(
        harness.read_stats("github.com"),
        harness.read_stats("github.acme.test")
    );
    assert_eq!((dot_com, enterprise), (Ok(stats()), Ok(stats())));
    let requests = harness.requests.lock().unwrap();
    let mut urls: Vec<&str> = requests.iter().map(|it| it.url.as_str()).collect();
    urls.sort_unstable();
    assert_eq!(
        urls,
        [
            "https://api.github.com/graphql",
            "https://github.acme.test/api/graphql"
        ]
    );
    assert_eq!(header(&requests[0], "authorization"), Some("Bearer secret"));
    assert_eq!(
        header(&requests[0], "x-github-api-version"),
        Some("2022-11-28")
    );
    let body: Value = serde_json::from_slice(requests[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["operationName"], "PullRequestStats");
    assert_eq!(body["variables"], stats_request(7).variables);
}

#[tokio::test]
async fn pauses_the_host_on_a_rate_limited_answer_sent_with_http_200() {
    let reset = NOW / 1000 + 600;
    let reset_header = reset.to_string();
    let harness = harness(move |_| {
        json_response(
            200,
            &[
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", &reset_header),
            ],
            json!({
                "data": null,
                "errors": [{ "type": "RATE_LIMITED", "message": "API rate limit exceeded" }],
            }),
        )
    });
    let first = harness.read_stats("github.com").await.unwrap_err();
    assert_eq!(first.tag(), "GitHubApiRateLimitError");
    assert_eq!(retry_at(&first), Some(reset * 1000));
    let rest = harness.rest("stack", "repos/acme/web/stacks").await;
    assert_eq!(rest.unwrap_err().tag(), "SourceControlRateLimitPausedError");
    assert_eq!(harness.sent(), 1);
}

#[tokio::test]
async fn reads_an_untyped_exhausted_quota_error_sent_with_http_200_as_a_rate_limit() {
    let reset = NOW / 1000 + 900;
    let reset_header = reset.to_string();
    let harness = harness(move |_| {
        json_response(
            200,
            &[
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset", &reset_header),
            ],
            json!({
                "data": null,
                "errors": [{ "message": "API rate limit already exceeded for user ID 1." }],
            }),
        )
    });
    let error = harness.read_stats("github.com").await.unwrap_err();
    assert_eq!(retry_at(&error), Some(reset * 1000));
}

/// A span's name and fields.
type LoggedSpan = (&'static str, HashMap<String, String>);

/// Every span opened.
#[derive(Clone, Default)]
struct Spans(Arc<Mutex<Vec<LoggedSpan>>>);

struct Fields<'a>(&'a mut HashMap<String, String>);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_string(), format!("{value:?}"));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }
    fn record_f64(&mut self, field: &Field, value: f64) {
        self.0.insert(field.name().to_string(), value.to_string());
    }
}

impl tracing::Subscriber for Spans {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, attributes: &span::Attributes<'_>) -> span::Id {
        let mut fields = HashMap::new();
        attributes.record(&mut Fields(&mut fields));
        let mut log = self.0.lock().unwrap();
        log.push((attributes.metadata().name(), fields));
        span::Id::from_u64(log.len() as u64)
    }
    fn record(&self, id: &span::Id, values: &span::Record<'_>) {
        let mut log = self.0.lock().unwrap();
        let index = id.into_u64() as usize - 1;
        values.record(&mut Fields(&mut log[index].1));
    }
    fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}
    fn event(&self, _event: &tracing::Event<'_>) {}
    fn enter(&self, _id: &span::Id) {}
    fn exit(&self, _id: &span::Id) {}
}

#[tokio::test]
async fn traces_the_query_hash_and_quota_never_the_variables_token_or_url() {
    let spans = Spans::default();
    // With a single dispatcher alive, tracing asks only the thread that reaches a span first,
    // so a test running beside this one would turn the span off for good.
    let _second = tracing::Dispatch::new(Spans::default());
    let _tracer = tracing::subscriber::set_default(spans.clone());
    let harness = harness(|_| {
        json_response(
            200,
            &[
                ("x-ratelimit-remaining", "4990"),
                ("x-ratelimit-resource", "graphql"),
            ],
            json!({ "data": stats() }),
        )
    });
    let context = GitHubRequestContext::default();
    let answer: Value = harness
        .client
        .call(&context, &target("github.com"), &stats_request(4242))
        .await
        .unwrap();
    assert_eq!(answer, stats());
    let log = spans.0.lock().unwrap();
    let (_, fields) = log
        .iter()
        .find(|(name, _)| *name == "GitHubGraphQlAuth.execute")
        .unwrap();
    for (name, value) in [
        ("github.kind", "graphql"),
        ("github.operation", "stats"),
        ("http.response.status_code", "200"),
        ("github.ratelimit.remaining", "4990"),
        ("github.ratelimit.resource", "graphql"),
    ] {
        assert_eq!(fields[name], value, "{name}");
    }
    let hash = &fields["github.graphql.query_hash"];
    assert!(hash.len() == 8 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let everything = format!("{log:?}");
    assert!(!everything.contains("4242"));
    assert!(!everything.contains("secret"));
    assert!(!everything.contains("url.full"));
}

#[tokio::test]
async fn reads_a_403_secondary_limit_as_a_rate_limit_and_a_401_as_a_refused_token() {
    let calls = AtomicUsize::new(0);
    let harness = harness(move |_| match calls.fetch_add(1, Ordering::SeqCst) {
        0 => json_response(
            403,
            &[],
            json!({ "message": "You have exceeded a secondary rate limit." }),
        ),
        1 => json_response(401, &[], json!({ "message": "Bad credentials" })),
        _ => json_response(
            403,
            &[("retry-after", "60")],
            json!({
                "data": null,
                "errors": [{ "message": "You have exceeded a secondary rate limit." }],
            }),
        ),
    });
    let first = harness.read_stats("github.com").await.unwrap_err();
    assert_eq!(first.tag(), "GitHubApiRateLimitError");
    let second = harness.read_stats("github.example").await.unwrap_err();
    assert_eq!(second.tag(), "GitHubApiAuthenticationError");
    let third = harness.read_stats("github.acme.test").await.unwrap_err();
    assert_eq!(retry_at(&third), Some(NOW + 60_000));
    // Only the refused token was dropped.
    let gh_reads = || harness.gh_reads.load(Ordering::SeqCst);
    assert_eq!(gh_reads(), 3);
    for (host, expected) in [
        ("github.com", 3),
        ("github.acme.test", 3),
        ("github.example", 4),
    ] {
        harness.credentials.get(host).await.unwrap();
        assert_eq!(gh_reads(), expected, "{host}");
    }
}

#[tokio::test]
async fn keeps_the_quota_reserve_for_interactive_requests() {
    // `GitHubQuota` reads the system clock, not the harness's.
    let harness = harness(|_| {
        json_response(
            200,
            &[
                ("x-ratelimit-resource", "graphql"),
                ("x-ratelimit-limit", "5000"),
                ("x-ratelimit-remaining", "100"),
                ("x-ratelimit-reset", "4102444800"),
            ],
            json!({ "data": stats() }),
        )
    });
    let interactive = GitHubRequestContext {
        interactive: true,
        ..GitHubRequestContext::default()
    };
    let read: Result<Value, _> = harness
        .client
        .call(&interactive, &target("github.com"), &stats_request(1))
        .await;
    assert_eq!(read, Ok(stats()));
    let background = harness.read_stats("github.com").await.unwrap_err();
    assert_eq!(background.tag(), "SourceControlRateLimitPausedError");
    assert_eq!(harness.sent(), 1);
    assert_eq!(harness.rest("user", "user").await, Ok(200));
    assert_eq!(harness.sent(), 2);
}

#[tokio::test]
async fn fails_an_answer_whose_errors_all_say_not_found_as_a_missing_resource() {
    let harness = harness(|_| {
        json_response(
            200,
            &[(CREDENTIAL_SOURCE_HEADER, "app")],
            json!({
                "data": { "repository": null },
                "errors": [{
                    "type": "NOT_FOUND",
                    "path": ["repository"],
                    "message": "Could not resolve to a Repository",
                }],
            }),
        )
    });
    assert_eq!(
        harness.read_stats("github.com").await,
        Err(GitHubGraphQlError::Api(GitHubApiError::NotFound(
            GitHubApiNotFoundError {
                host: "github.com".to_string(),
                operation: "stats".to_string(),
                github_errors: Some(vec![
                    "Could not resolve to a Repository (at repository)".to_string()
                ]),
                // Not the source the answer claims.
                credential: Some(GitHubCredentialSource::Gh),
            }
        )))
    );
}

fn response_error(result: Result<Value, GitHubGraphQlError>) -> GitHubApiResponseError {
    match result {
        Err(GitHubGraphQlError::Api(GitHubApiError::Response(error))) => error,
        other => panic!("expected a response error, got {other:?}"),
    }
}

#[tokio::test]
async fn fails_a_not_found_below_the_pull_request_as_githubs_reason_not_a_missing_one() {
    let harness = harness(|_| {
        json_response(
            200,
            &[],
            json!({
                "data": stats(),
                "errors": [{
                    "type": "NOT_FOUND",
                    "path": ["repository", "pullRequest", "baseRef", "compare"],
                    "message": "Could not resolve head ref 'refs/pull/7/head'.",
                }],
            }),
        )
    });
    let error = response_error(harness.read_stats("github.com").await);
    assert_eq!(error.status, 200);
    assert_eq!(
        error.github_errors.unwrap(),
        [
            "Could not resolve head ref 'refs/pull/7/head'. (at repository.pullRequest.baseRef.compare)"
        ]
    );
}

#[tokio::test]
async fn fails_not_found_alongside_another_error_as_a_failure_carrying_githubs_reasons() {
    let harness = harness(|_| {
        json_response(
            200,
            &[],
            json!({
                "data": null,
                "errors": [
                    { "type": "NOT_FOUND", "message": "Could not resolve" },
                    { "type": "FORBIDDEN", "message": "Resource not accessible" },
                    { "message": "Unknown error" },
                ],
            }),
        )
    });
    let error = response_error(harness.read_stats("github.com").await);
    assert_eq!(error.status, 200);
    assert_eq!(
        error.github_errors.unwrap(),
        [
            "Could not resolve",
            "Resource not accessible",
            "Unknown error"
        ]
    );
    assert_eq!(
        error.github_error_types.unwrap(),
        [
            Some("NOT_FOUND".to_string()),
            Some("FORBIDDEN".to_string()),
            None
        ]
    );
}

#[tokio::test]
async fn fails_an_answer_past_the_byte_cap_with_its_status() {
    let harness = harness(|_| {
        let mut data = stats();
        data["repository"]["pullRequest"]["padding"] = json!("x".repeat(200));
        json_response(200, &[], json!({ "data": data }))
    });
    let capped = GitHubGraphQlTarget {
        max_response_bytes: Some(64),
        ..target("github.com")
    };
    let context = GitHubRequestContext::default();
    let request = stats_request(7);
    let result = harness.client.call(&context, &capped, &request);
    assert_eq!(response_error(result.await).status, 200);
}

#[tokio::test]
async fn an_answer_that_is_not_graphql_fails_as_its_status_says() {
    let read = async |status: u16, content_type: &'static str, body: &'static str| {
        let harness = harness(move |_| HttpResponse {
            status,
            headers: HashMap::from([("content-type".to_string(), content_type.to_string())]),
            body: futures::stream::iter([Ok(body.as_bytes().to_vec())]).boxed(),
        });
        harness.read_stats("github.com").await.unwrap_err()
    };
    let json = "application/json";
    for (status, content_type, body, tag) in [
        (404, json, "{}", "GitHubApiNotFoundError"),
        (502, "text/html", "<html>", "GitHubApiResponseError"),
        (502, json, "<html>", "GitHubApiResponseError"),
        (502, json, "", "GitHubApiResponseError"),
        (
            502,
            json,
            r#"{"errors":"Throttled"}"#,
            "GitHubApiResponseError",
        ),
        (429, "text/html", "slow down", "GitHubApiRateLimitError"),
        (200, "text/html", "<html>", "GitHubApiResponseError"),
        (200, json, "[]", "GraphQLClientError"),
        (200, json, r#"{"data":null}"#, "GraphQLClientError"),
        (200, json, r#"{"errors":[{}]}"#, "GraphQLClientError"),
    ] {
        assert_eq!(
            read(status, content_type, body).await.tag(),
            tag,
            "{status} {body}"
        );
    }
    assert_eq!(
        read(200, json, r#"{"data":null}"#).await.message(),
        "PullRequestStats: DecodeError: data is null or missing without errors"
    );
}

#[tokio::test]
async fn a_failure_that_never_reached_github_is_a_request_error() {
    let harness = harness(|_| json_response(200, &[], json!({})));
    let client = GitHubGraphQlClient {
        http_client: Arc::new(|_| Box::pin(async { Err("connection refused".to_string()) })),
        policy: harness.client.policy,
    };
    let context = GitHubRequestContext::default();
    let result: Result<Value, _> = client
        .call(&context, &target("github.com"), &stats_request(7))
        .await;
    assert_eq!(result.unwrap_err().tag(), "GitHubApiRequestError");
}

#[test]
fn only_a_lookup_that_found_nothing_counts_as_not_found() {
    let not_found = |errors: Value| {
        is_not_found_only(&GraphQlClientError {
            operation: "Lookup".to_string(),
            reason: GraphQlErrorReason::ResponseError {
                errors: serde_json::from_value(errors).unwrap(),
                data: None,
                status: 200,
                headers: HashMap::new(),
            },
        })
    };
    let at = |path: Value| json!([{ "type": "NOT_FOUND", "message": "", "path": path }]);
    assert!(not_found(json!([{ "type": "NOT_FOUND", "message": "" }])));
    assert!(not_found(at(json!([]))));
    assert!(not_found(at(json!(["nodes", 3]))));
    assert!(not_found(at(json!(["repository", "issueOrPullRequest"]))));
    assert!(!not_found(at(json!(["repository", "ref"]))));
    assert!(!not_found(at(json!([
        "repository",
        "pullRequest",
        "author"
    ]))));
}

#[test]
fn batches_never_mix_credentials_or_rate_limit_scopes() {
    let mut context = GitHubRequestContext::default();
    assert_eq!(batch_key(&context), r#"[null,""]"#);
    context.credential_scope = "scope".to_string();
    context.pinned = Some(PinnedGitHubCredential {
        host: "github.com".to_string(),
        token: Redacted::make("secret".to_string()),
        credential_fingerprint: "github.com:print".to_string(),
        source: None,
    });
    assert_eq!(batch_key(&context), r#"["github.com:print","scope"]"#);
}

#[test]
fn hashes_a_query_with_fnv_1a() {
    assert_eq!(query_hash(""), "811c9dc5");
    assert_eq!(query_hash("a"), "e40c292c");
}
