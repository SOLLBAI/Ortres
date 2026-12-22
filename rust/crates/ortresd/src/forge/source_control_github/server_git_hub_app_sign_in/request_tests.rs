//! The cases of `GitHubAppSignIn.test.ts` that read through `GitHubRest` and `GitHubAppAccess`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use futures::StreamExt;
use pretty_assertions::assert_eq;
use reqwest::Url;

use super::tests::{FakeSettings, HOUR, session};
use super::*;
use crate::forge::source_control_core::server_source_control_rate_limit;
use crate::forge::source_control_github::server_git_hub_app_access::{
    GitHubAppAccess, GitHubAppReach, GitHubAppRepository,
};
use crate::forge::source_control_github::server_git_hub_credentials::{
    GitHubCredentials, ProcessRun,
};
use crate::forge::source_control_github::server_git_hub_quota;
use crate::forge::source_control_github::server_git_hub_request_policy::{
    GitHubApiError, GitHubRequestContext,
};
use crate::forge::source_control_github::server_git_hub_rest::{
    self, GitHubRest, GitHubRestInput, GitHubRestResponse, HttpResponse,
};
use crate::server_source_control_host::SourceControlProcessOutput;

#[derive(Debug, Clone)]
struct Sent {
    host: String,
    path: String,
    /// The bearer token, if any.
    token: Option<String>,
}

struct Options {
    sign_ins: Option<String>,
    token: Option<&'static str>,
    gh_token: Option<&'static str>,
    /// Without one, the server has no `gh` login to fall back to.
    gh_signed_in: bool,
    client_id: Option<&'static str>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sign_ins: None,
            token: None,
            gh_token: None,
            gh_signed_in: true,
            client_id: Some("Iv-test-client"),
        }
    }
}

fn signed_in() -> Options {
    Options {
        sign_ins: Some(session(8.0 * HOUR)),
        ..Options::default()
    }
}

struct Harness {
    sign_in: Arc<GitHubAppSignIn>,
    rest: Arc<GitHubRest>,
    access: GitHubAppAccess,
    settings: Arc<FakeSettings>,
    requests: Arc<Mutex<Vec<Sent>>>,
    /// Milliseconds the coverage cache's clock is ahead.
    elapsed: Arc<AtomicU64>,
    context: GitHubRequestContext,
}

impl Harness {
    /// A REST read through the request policy, answering with the token it went out with.
    async fn read_user(&self) -> Result<GitHubRestResponse, GitHubApiError> {
        let input = GitHubRestInput {
            host: "github.com".to_string(),
            operation: "test".to_string(),
            path: "user".to_string(),
            ..GitHubRestInput::default()
        };
        self.rest.rest(&self.context, input).await
    }

    async fn reach(&self, repository: &str) -> GitHubAppReach {
        self.access
            .reach(&self.context, "github.com", repository)
            .await
    }

    async fn token_for(&self, repository: &str) -> String {
        let held = self
            .access
            .credential_for(&self.context, "github.com", repository)
            .await
            .unwrap();
        held.token.value().to_string()
    }

    fn sent(&self) -> Vec<Sent> {
        lock(&self.requests).clone()
    }

    fn tokens(&self) -> Vec<Option<String>> {
        self.sent().into_iter().map(|sent| sent.token).collect()
    }

    fn signed_in_hosts(&self) -> Vec<String> {
        lock(&self.settings.value)["sourceControlHosts"]["github"]["signIns"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    }
}

/// The whole GitHub request stack over a fake GitHub that `handle` answers.
fn harness(
    options: Options,
    handle: impl Fn(&Sent) -> (u16, Value) + Send + Sync + 'static,
) -> Harness {
    let by_host = |value: Option<&str>| match value {
        Some(value) => json!({ "github.com": value }),
        None => json!({}),
    };
    let settings = Arc::new(FakeSettings {
        value: Mutex::new(json!({
            "sourceControlHosts": { "github": {
                "signIns": by_host(options.sign_ins.as_deref()),
                "tokens": by_host(options.token),
            } }
        })),
        writes_fail: false,
    });
    let requests: Arc<Mutex<Vec<Sent>>> = Arc::default();
    let recorded = requests.clone();
    let answer = Arc::new(move |url: &str, token: Option<String>| {
        let url = Url::parse(url).unwrap();
        let sent = Sent {
            host: url.host_str().unwrap().to_string(),
            path: url.path().to_string(),
            token,
        };
        lock(&recorded).push(sent.clone());
        let (status, body) = handle(&sent);
        (status, body.to_string().into_bytes())
    });
    let posted = answer.clone();
    let sign_in = Arc::new(GitHubAppSignIn::make(Dependencies {
        settings: settings.clone(),
        http_client: Arc::new(move |request| {
            let reply = posted(&request.url, None);
            Box::pin(async move { Ok(reply) })
        }),
        client_id: options.client_id.map(str::to_string),
        now: Arc::new(|| 0.0),
        sleep: Arc::new(|_| Box::pin(async {})),
    }));
    let http_client: server_git_hub_rest::HttpClient = Arc::new(move |request| {
        let token = request
            .headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .map(|(_, value)| value.strip_prefix("Bearer ").unwrap().to_string());
        let (status, body) = answer(&request.url, token);
        Box::pin(async move {
            Ok(HttpResponse {
                status,
                headers: HashMap::from([(
                    "content-type".to_string(),
                    "application/json".to_string(),
                )]),
                body: futures::stream::iter([Ok(body)]).boxed(),
            })
        })
    });
    let stdout = if options.gh_signed_in {
        "gh-token\n"
    } else {
        ""
    };
    let gh: ProcessRun = Arc::new(move |_| {
        Box::pin(async move {
            Ok(SourceControlProcessOutput {
                exit_code: json!(0),
                stdout: stdout.to_string(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_invalid_utf8: None,
                stderr_invalid_utf8: None,
            })
        })
    });
    let environment = options
        .gh_token
        .map(|token| ("GH_TOKEN".to_string(), token.to_string()))
        .into_iter()
        .collect();
    let rest = Arc::new(GitHubRest::layer(
        http_client,
        Arc::new(GitHubCredentials::make(
            settings.clone(),
            gh,
            environment,
            "/".to_string(),
        )),
        sign_in.clone(),
        Arc::new(server_git_hub_quota::layer()),
        Arc::new(server_source_control_rate_limit::layer()),
    ));
    let elapsed = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    let clock = elapsed.clone();
    let access = GitHubAppAccess::make_with_clock(
        rest.clone(),
        sign_in.clone(),
        Arc::new(move || started + Duration::from_millis(clock.load(Ordering::SeqCst))),
    );
    Harness {
        sign_in,
        rest,
        access,
        settings,
        requests,
        elapsed,
        context: GitHubRequestContext::default(),
    }
}

fn some(tokens: &[&str]) -> Vec<Option<String>> {
    tokens.iter().map(|token| Some(token.to_string())).collect()
}

fn answer_user(sent: &Sent) -> (u16, Value) {
    let login = sent.token.as_deref().unwrap_or("anonymous");
    (200, json!({ "login": login }))
}

fn installed_on(sent: &Sent) -> (u16, Value) {
    match sent.path.as_str() {
        "/user/installations" => (
            200,
            json!({ "installations": [
                { "id": 1, "repository_selection": "all", "account": { "login": "pingdotgg" } },
                { "id": 2, "repository_selection": "selected", "account": { "login": "acme" } },
            ] }),
        ),
        "/user/installations/2/repositories" => (
            200,
            json!({ "repositories": [{ "full_name": "acme/one" }] }),
        ),
        _ => (404, json!({})),
    }
}

#[tokio::test]
async fn does_nothing_with_the_app_when_the_server_has_no_client_id() {
    let options = Options {
        client_id: None,
        ..signed_in()
    };
    let harness = harness(options, |_| (200, json!({ "login": "octocat" })));
    assert!(!harness.sign_in.enabled());
    let started = harness.sign_in.start("github.com").await.unwrap_err();
    assert_eq!(started.reason, SourceControlSignInFailure::Unsupported);
    assert_eq!(harness.reach("acme/one").await.as_str(), "signed-out");
    // A session saved while it was on stays put but is not used.
    harness.read_user().await.unwrap();
    assert_eq!(harness.tokens(), some(&["gh-token"]));
    assert_eq!(harness.signed_in_hosts(), ["github.com"]);
}

#[tokio::test]
async fn uses_the_app_before_gh_token_and_gh_and_a_saved_token_before_the_app() {
    let from_env = || Options {
        gh_token: Some("from-env"),
        ..signed_in()
    };
    let app = harness(from_env(), answer_user);
    let with_token = harness(
        Options {
            token: Some("saved-pat"),
            ..from_env()
        },
        answer_user,
    );
    app.read_user().await.unwrap();
    with_token.read_user().await.unwrap();
    assert_eq!(app.tokens(), some(&["ghu_current"]));
    assert_eq!(with_token.tokens(), some(&["saved-pat"]));
}

#[tokio::test]
async fn asks_again_with_the_users_own_credential_when_the_app_gets_not_found() {
    let harness = harness(signed_in(), |sent| {
        if sent.token.as_deref() == Some("ghu_current") {
            (404, json!({}))
        } else {
            answer_user(sent)
        }
    });
    let response = harness.read_user().await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&response.body).unwrap(),
        json!({ "login": "gh-token" })
    );
    assert_eq!(harness.tokens(), some(&["ghu_current", "gh-token"]));
}

#[tokio::test]
async fn asks_again_when_the_resource_is_not_accessible_by_integration() {
    let harness = harness(signed_in(), |sent| {
        if sent.token.as_deref() == Some("ghu_current") {
            (
                403,
                json!({ "message": "Resource not accessible by integration" }),
            )
        } else {
            answer_user(sent)
        }
    });
    harness.read_user().await.unwrap();
    assert_eq!(harness.tokens(), some(&["ghu_current", "gh-token"]));
}

#[tokio::test]
async fn keeps_the_apps_answer_when_there_is_no_other_credential() {
    let options = Options {
        gh_signed_in: false,
        ..signed_in()
    };
    let harness = harness(options, |_| (404, json!({})));
    let error = harness.read_user().await.unwrap_err();
    assert_eq!(error.tag(), "GitHubApiNotFoundError");
    assert_eq!(harness.tokens(), some(&["ghu_current"]));
}

#[tokio::test]
async fn does_not_ask_again_after_the_users_own_credential_is_refused() {
    let harness = harness(Options::default(), |_| (404, json!({})));
    let error = harness.read_user().await.unwrap_err();
    assert_eq!(error.tag(), "GitHubApiNotFoundError");
    assert_eq!(harness.tokens(), some(&["gh-token"]));
}

#[tokio::test]
async fn uses_the_gh_login_while_the_app_session_cannot_refresh_and_keeps_the_session() {
    let options = Options {
        sign_ins: Some(session(0.0)),
        ..Options::default()
    };
    let harness = harness(options, |sent| {
        if sent.host == "github.com" {
            (502, json!({}))
        } else {
            answer_user(sent)
        }
    });
    harness.read_user().await.unwrap();
    let reads: Vec<Option<String>> = harness
        .sent()
        .into_iter()
        .filter(|sent| sent.path == "/user")
        .map(|sent| sent.token)
        .collect();
    assert_eq!(reads, some(&["gh-token"]));
    assert_eq!(harness.signed_in_hosts(), ["github.com"]);
}

#[tokio::test]
async fn refreshes_the_app_token_after_github_rejects_it() {
    let rejected = AtomicBool::new(false);
    let harness = harness(signed_in(), move |sent| {
        if sent.path == "/login/oauth/access_token" {
            return (
                200,
                json!({ "access_token": "ghu_refreshed", "expires_in": 28_800 }),
            );
        }
        if sent.token.as_deref() == Some("ghu_current") && !rejected.swap(true, Ordering::SeqCst) {
            return (401, json!({}));
        }
        answer_user(sent)
    });
    let error = harness.read_user().await.unwrap_err();
    assert_eq!(error.tag(), "GitHubApiAuthenticationError");
    harness.read_user().await.unwrap();
    let asked: Vec<String> = harness
        .sent()
        .into_iter()
        .map(|sent| sent.token.unwrap_or(sent.path))
        .collect();
    assert_eq!(
        asked,
        ["ghu_current", "/login/oauth/access_token", "ghu_refreshed"]
    );
}

#[tokio::test]
async fn reads_the_installations_as_the_app_even_with_a_saved_token() {
    let options = Options {
        token: Some("saved-pat"),
        ..signed_in()
    };
    let harness = harness(options, installed_on);
    let listings = |harness: &Harness| {
        harness
            .sent()
            .iter()
            .filter(|sent| sent.path == "/user/installations")
            .count()
    };
    for (repository, expected) in [
        ("pingdotgg/t3code", "covered"),
        ("acme/one", "covered"),
        ("acme/two", "not-covered"),
        ("https://github.com/Acme/One.git", "covered"),
    ] {
        assert_eq!(harness.reach(repository).await.as_str(), expected);
    }
    assert!(
        harness
            .tokens()
            .iter()
            .all(|token| token.as_deref() == Some("ghu_current"))
    );
    // One read of the installations serves every repository until it goes stale.
    assert_eq!(listings(&harness), 1);
    harness.elapsed.store(2 * 60_000, Ordering::SeqCst);
    harness.reach("acme/one").await;
    assert_eq!(listings(&harness), 2);
}

#[tokio::test]
async fn answers_signed_out_without_a_session_and_covered_while_github_fails() {
    let signed_out = harness(Options::default(), installed_on);
    assert_eq!(signed_out.reach("acme/one").await.as_str(), "signed-out");
    let failing = harness(signed_in(), |_| (502, json!({})));
    assert_eq!(failing.reach("acme/one").await.as_str(), "covered");
    assert_eq!(failing.reach("acme/two").await.as_str(), "covered");
    // A failed read is kept briefly instead of asked again per request.
    assert_eq!(failing.sent().len(), 1);
    failing.elapsed.store(30_000, Ordering::SeqCst);
    failing.reach("acme/one").await;
    assert_eq!(failing.sent().len(), 2);
}

#[tokio::test]
async fn gives_work_on_a_repository_the_app_cannot_reach_the_users_credential() {
    let harness = harness(signed_in(), installed_on);
    assert_eq!(harness.token_for("pingdotgg/t3code").await, "ghu_current");
    assert_eq!(harness.token_for("someone/else").await, "gh-token");
}

#[tokio::test]
async fn pins_the_users_credential_while_the_apps_reach_is_unknown() {
    let failing = |sent: &Sent| {
        if sent.path.starts_with("/user/installations") {
            (502, json!({}))
        } else {
            (200, json!({}))
        }
    };
    let with_gh = harness(signed_in(), failing);
    let app_only = harness(
        Options {
            gh_signed_in: false,
            ..signed_in()
        },
        failing,
    );
    assert_eq!(with_gh.token_for("pingdotgg/t3code").await, "gh-token");
    assert_eq!(app_only.token_for("pingdotgg/t3code").await, "ghu_current");
}

fn repository(name_with_owner: &str, account: &str, private: bool) -> GitHubAppRepository {
    GitHubAppRepository {
        name_with_owner: name_with_owner.to_string(),
        account: account.to_string(),
        private,
    }
}

fn two_installations() -> Value {
    json!({ "installations": [
        { "id": 1, "repository_selection": "selected", "account": { "login": "acme" } },
        { "id": 2, "repository_selection": "all", "account": { "login": "pingdotgg" } },
    ] })
}

#[tokio::test]
async fn lists_the_repositories_the_app_installations_reach() {
    let harness = harness(signed_in(), |sent| match sent.path.as_str() {
        "/user/installations" => (200, two_installations()),
        "/user/installations/1/repositories" => (
            200,
            json!({ "repositories": [{ "full_name": "acme/one", "private": true }] }),
        ),
        "/user/installations/2/repositories" => (
            200,
            json!({ "repositories": [{ "full_name": "pingdotgg/t3code", "private": false }] }),
        ),
        _ => (404, json!({})),
    });
    let listed = harness
        .access
        .repositories(&harness.context, "github.com")
        .await;
    assert_eq!(
        listed,
        Ok(vec![
            repository("acme/one", "acme", true),
            repository("pingdotgg/t3code", "pingdotgg", false),
        ])
    );
    assert!(
        harness
            .tokens()
            .iter()
            .all(|token| token.as_deref() == Some("ghu_current"))
    );
}

#[tokio::test]
async fn keeps_later_installations_after_one_hits_the_page_cap_and_still_sorts() {
    let large_page = Arc::new(AtomicUsize::new(0));
    let pages = large_page.clone();
    let harness = harness(signed_in(), move |sent| match sent.path.as_str() {
        "/user/installations" => (200, two_installations()),
        "/user/installations/1/repositories" => {
            let page = pages.fetch_add(1, Ordering::SeqCst) + 1;
            let repositories: Vec<Value> = (0..100)
                .map(|index| {
                    json!({ "full_name": format!("acme/repo-{page}-{index}"), "private": false })
                })
                .collect();
            (200, json!({ "repositories": repositories }))
        }
        "/user/installations/2/repositories" => (
            200,
            json!({ "repositories": [{ "full_name": "pingdotgg/t3code", "private": false }] }),
        ),
        _ => (404, json!({})),
    });
    let listed = harness
        .access
        .repositories(&harness.context, "github.com")
        .await
        .unwrap();
    // The first installation fills all ten pages, then the second one is still listed.
    assert_eq!(large_page.load(Ordering::SeqCst), 10);
    assert_eq!(listed.len(), 10 * 100 + 1);
    assert_eq!(
        listed.last(),
        Some(&repository("pingdotgg/t3code", "pingdotgg", false))
    );
    assert_eq!(
        listed.first(),
        Some(&repository("acme/repo-1-0", "acme", false))
    );
}

#[tokio::test]
async fn names_the_account_the_app_sign_in_acts_as() {
    let options = Options {
        token: Some("saved-pat"),
        ..signed_in()
    };
    let harness = harness(options, |sent| {
        let app = sent.token.as_deref() == Some("ghu_current");
        (
            200,
            json!({ "login": if app { "octocat" } else { "other" } }),
        )
    });
    let viewer = harness.access.viewer(&harness.context, "github.com").await;
    assert_eq!(viewer, Ok("octocat".to_string()));
}
