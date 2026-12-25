//! The fake GitHub the API's tests talk to. Every request is recorded; nothing leaves the process.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use serde_json::{Value, json};

use super::check_log_max_bytes::lock;
use super::*;
use crate::forge::source_control_core::server_source_control_rate_limit;
use crate::forge::source_control_github::server_git_hub_app_access::GitHubAppAccess;
use crate::forge::source_control_github::server_git_hub_app_sign_in::{
    Dependencies, GitHubAppSignIn,
};
use crate::forge::source_control_github::server_git_hub_credentials::{
    BoxFuture, GitHubCredentials, HostSettings,
};
use crate::forge::source_control_github::server_git_hub_graph_ql_client::GitHubGraphQlClient;
use crate::forge::source_control_github::server_git_hub_quota;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubRequestContext, GitHubRequestPolicy,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    GitHubRest, HttpClient, HttpRequest, HttpResponse,
};
use crate::forge::source_control_github::server_github_stack_actions::{
    Clock, StackActionServices, make_runner,
};
use crate::server_source_control_host::SourceControlProcessOutput;

/// `Date.parse("2026-10-05T12:00:00.000Z")`.
const NOW: i64 = 1_791_201_600_000;

/// One request as GitHub would see it.
#[derive(Debug, Clone)]
pub struct Call {
    pub method: String,
    /// The REST path and query, without the API root; `graphql` for a GraphQL request.
    pub path: String,
    pub host: String,
    pub operation_name: String,
    pub query: String,
    pub variables: Value,
    /// The JSON body of a REST request.
    pub body: Value,
    pub headers: Vec<(String, String)>,
}

impl Call {
    pub fn is_graphql(&self) -> bool {
        self.path == "graphql"
    }

    /// `matches`.
    pub fn matches(&self, needle: &str) -> bool {
        if self.is_graphql() {
            self.operation_name == needle || self.query.contains(needle)
        } else {
            self.path.contains(needle)
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// A 200 with these bytes.
pub fn text(body: impl Into<Vec<u8>>) -> Answer {
    Answer {
        status: 200,
        headers: Vec::new(),
        body: body.into(),
    }
}

/// A 200 with this JSON.
pub fn ok(body: Value) -> Answer {
    text(body.to_string())
}

/// A refusal with GitHub's `message`.
pub fn status(status: u16, message: &str) -> Answer {
    Answer {
        status,
        ..ok(json!({ "message": message }))
    }
}

/// `mutationAnswer`: the selected root field, null.
pub fn mutation_answer(query: &str) -> Answer {
    let root = query
        .split_once("){")
        .map(|(_, rest)| {
            rest.chars()
                .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
                .collect::<String>()
        })
        .unwrap_or_default();
    let mut data = serde_json::Map::new();
    if !root.is_empty() {
        data.insert(root, Value::Null);
    }
    ok(json!({ "data": data }))
}

/// `route`: the first route whose needle the call matches, else an empty answer.
pub fn route(
    routes: Vec<(&'static str, Value)>,
) -> impl Fn(&Call) -> Answer + Send + Sync + 'static {
    move |call| match routes.iter().find(|(needle, _)| call.matches(needle)) {
        Some((_, body)) => ok(body.clone()),
        None if call.query.starts_with("mutation ") => mutation_answer(&call.query),
        None => ok(json!({})),
    }
}

struct Settings;

impl HostSettings for Settings {
    fn get(&self) -> BoxFuture<'_, Result<Value, Value>> {
        Box::pin(async { Ok(json!({ "sourceControlHosts": { "github": { "signIns": {} } } })) })
    }
    fn get_with_secrets(&self, _kind: String) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }
    fn update(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        self.get()
    }
}

pub struct Harness {
    pub api: Arc<GitHubPullRequestApi>,
    calls: Arc<Mutex<Vec<Call>>>,
    /// What the stack action runner was asked to do.
    pub stack_actions: Arc<Mutex<Vec<RunPullRequestActionInput>>>,
    credentials: Arc<GitHubCredentials>,
    /// The token `gh` answers with; a responder may rotate it mid-test.
    pub token: Arc<Mutex<String>>,
}

impl Harness {
    /// The account `gh` is signed in as changes.
    pub async fn sign_in_as(&self, token: &str) {
        *lock(&self.token) = token.to_string();
        self.credentials.invalidate("github.com").await;
    }

    pub fn calls(&self) -> Vec<Call> {
        lock(&self.calls).clone()
    }

    /// `variablesOf`.
    pub fn variables_of(&self, needle: &str) -> Vec<Value> {
        self.calls()
            .into_iter()
            .filter(|call| call.is_graphql() && call.matches(needle))
            .map(|call| call.variables)
            .collect()
    }

    /// The paths of the REST calls whose path holds `needle`.
    pub fn paths_to(&self, needle: &str) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|call| !call.is_graphql() && call.path.contains(needle))
            .map(|call| call.path)
            .collect()
    }
}

fn recorded(request: HttpRequest) -> Call {
    let url = reqwest::Url::parse(&request.url).ok();
    let host = url
        .as_ref()
        .and_then(|url| url.host_str())
        .unwrap_or_default();
    let host = host.strip_prefix("api.").unwrap_or(host).to_string();
    let mut path = url
        .as_ref()
        .map(|url| url.path().trim_start_matches('/').to_string())
        .unwrap_or_default();
    if let Some(rest) = path.strip_prefix("api/v3/") {
        path = rest.to_string();
    }
    if path == "api/graphql" {
        path = "graphql".to_string();
    }
    if let Some(query) = url.as_ref().and_then(|url| url.query()) {
        path = format!("{path}?{query}");
    }
    let body: Value = request
        .body
        .as_deref()
        .and_then(|body| serde_json::from_slice(body).ok())
        .unwrap_or(Value::Null);
    let graphql = path == "graphql";
    let field = |name: &str| {
        body[name]
            .as_str()
            .filter(|_| graphql)
            .unwrap_or_default()
            .to_string()
    };
    let operation_name = field("operationName");
    let query = field("query");
    Call {
        method: request.method.to_string(),
        host,
        operation_name,
        query,
        variables: if graphql {
            body["variables"].clone()
        } else {
            Value::Null
        },
        body: if graphql { Value::Null } else { body },
        headers: request.headers,
        path,
    }
}

pub fn harness(respond: impl Fn(&Call) -> Answer + Send + Sync + 'static) -> Harness {
    build(respond, |_| Box::pin(async {}), false)
}

/// `harness` with the real `runGitHubStackAction`, so its requests are recorded too.
pub fn harness_with_stack_actions(
    respond: impl Fn(&Call) -> Answer + Send + Sync + 'static,
) -> Harness {
    build(respond, |_| Box::pin(async {}), true)
}

/// `harness` that answers a request only once `hold` lets it.
pub fn harness_held(
    respond: impl Fn(&Call) -> Answer + Send + Sync + 'static,
    hold: impl Fn(&Call) -> BoxFuture<'static, ()> + Send + Sync + 'static,
) -> Harness {
    build(respond, hold, false)
}

fn build(
    respond: impl Fn(&Call) -> Answer + Send + Sync + 'static,
    hold: impl Fn(&Call) -> BoxFuture<'static, ()> + Send + Sync + 'static,
    real_stack_actions: bool,
) -> Harness {
    let calls: Arc<Mutex<Vec<Call>>> = Arc::default();
    let log = Arc::clone(&calls);
    let http: HttpClient = Arc::new(move |request| {
        let call = recorded(request);
        lock(&log).push(call.clone());
        let held = hold(&call);
        let mut answer = respond(&call);
        // `mockHttp`: an empty mutation answer still carries the selected root field.
        if answer.body == b"{}" && call.query.starts_with("mutation ") {
            answer = mutation_answer(&call.query);
        }
        let mut headers: HashMap<String, String> = HashMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        headers.extend(answer.headers);
        let response = HttpResponse {
            status: answer.status,
            headers,
            body: futures::stream::iter([Ok(answer.body)]).boxed(),
        };
        Box::pin(async move {
            // A real request is never answered on the first poll.
            tokio::task::yield_now().await;
            held.await;
            Ok(response)
        })
    });
    let token = Arc::new(Mutex::new("secret".to_string()));
    let held = Arc::clone(&token);
    let settings = Arc::new(Settings);
    let credentials = Arc::new(GitHubCredentials::make(
        settings.clone(),
        Arc::new(move |_| {
            let stdout = lock(&held).clone();
            Box::pin(async move {
                Ok(SourceControlProcessOutput {
                    exit_code: json!(0),
                    stdout,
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
    let sign_in = Arc::new(GitHubAppSignIn::make(Dependencies {
        settings,
        http_client: Arc::new(|_| Box::pin(async { Err("no network".to_string()) })),
        client_id: None,
        now: Arc::new(|| 0.0),
        sleep: Arc::new(|_| Box::pin(async {})),
    }));
    let policy = Arc::new(GitHubRequestPolicy::make_with_clock(
        Arc::clone(&credentials),
        Arc::clone(&sign_in),
        Arc::new(server_git_hub_quota::layer()),
        Arc::new(server_source_control_rate_limit::make_with_clock(Box::new(
            || NOW,
        ))),
        Box::new(|| NOW),
    ));
    let rest = Arc::new(GitHubRest::make(Arc::clone(&http), Arc::clone(&policy)));
    let client = Arc::new(GitHubGraphQlClient::layer(Arc::clone(&http), policy));
    let stack_actions: Arc<Mutex<Vec<RunPullRequestActionInput>>> = Arc::default();
    let asked = Arc::clone(&stack_actions);
    let app_access = Arc::new(GitHubAppAccess::make(Arc::clone(&rest), sign_in));
    let run_git_hub_stack_action: StackActionRunner = if real_stack_actions {
        make_runner(StackActionServices {
            api: Arc::clone(&rest),
            client: Arc::clone(&client),
            app_access: Arc::clone(&app_access),
            process: Arc::new(|_| Box::pin(async { Err(json!({ "message": "no git" })) })),
            clock: Clock::system(),
        })
    } else {
        Arc::new(move |_, input| {
            lock(&asked).push(input);
            Box::pin(async { Ok(()) })
        })
    };
    let api = Arc::new(GitHubPullRequestApi::make(GitHubPullRequestApiServices {
        app_access,
        api: rest,
        client,
        http_client: http,
        run_git_hub_stack_action,
    }));
    Harness {
        api,
        calls,
        stack_actions,
        credentials,
        token,
    }
}

pub fn context() -> GitHubRequestContext {
    GitHubRequestContext {
        pinned: None,
        credential_scope: String::new(),
        interactive: false,
    }
}

/// `pullRequestInput`.
pub fn pull_request() -> PullRequestInput {
    PullRequestInput {
        cwd: "/w".to_string(),
        repository: "acme/web".to_string(),
        host: "github.com".to_string(),
        number: 7,
    }
}

pub fn last_page() -> Value {
    json!({ "hasNextPage": false, "endCursor": null })
}

/// `rows`: `overrides` replaces fields of each row.
pub fn rows(count: u64, first_number: u64, overrides: impl Fn(u64) -> Value) -> Vec<Value> {
    (first_number..first_number + count)
        .map(|number| {
            let mut row = json!({
                "author": null,
                "assignees": { "nodes": [] },
                "state": "OPEN",
                "isDraft": false,
                "mergeable": "UNKNOWN",
                "reviewDecision": null,
                "latestReviews": { "nodes": [] },
                "mergedAt": null,
                "reviewRequests": { "nodes": [] },
                "labels": { "nodes": [] },
                "commits": { "nodes": [] },
                "number": number,
                "title": format!("Pull request {number}"),
                "url": format!("https://github.com/acme/web/pull/{number}"),
                "headRefName": "feat/page",
                "baseRefName": "main",
                "createdAt": "2026-07-01T00:00:00Z",
                "updatedAt": "2026-07-02T00:00:00Z",
                "repository": { "nameWithOwner": "acme/web" },
            });
            if let (Some(row), Value::Object(changes)) = (row.as_object_mut(), overrides(number)) {
                row.extend(changes);
            }
            row
        })
        .collect()
}

pub fn search_page(nodes: Vec<Value>, has_next_page: bool) -> Value {
    let end_cursor = has_next_page.then_some("next");
    json!({ "data": { "search": {
        "pageInfo": { "hasNextPage": has_next_page, "endCursor": end_cursor },
        "nodes": nodes,
    } } })
}

pub fn list_page(nodes: Vec<Value>) -> Value {
    json!({ "data": { "repository": { "pullRequests": {
        "pageInfo": last_page(),
        "nodes": nodes,
    } } } })
}

pub fn node_id(id: &str) -> Value {
    json!({ "data": { "repository": { "pullRequest": { "id": id } } } })
}
