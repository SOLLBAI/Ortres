//! `GitHubSourceControlProvider.test.ts`, the cases about the provider. The account and discovery
//! parsers are tested beside `parse_git_hub_auth`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use futures::StreamExt;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_core::server_source_control_rate_limit;
use crate::forge::source_control_github::server_git_hub_app_sign_in::{
    Dependencies, GitHubAppSignIn,
};
use crate::forge::source_control_github::server_git_hub_credentials::{
    BoxFuture as SettingsFuture, GitHubCredentials, HostSettings,
};
use crate::forge::source_control_github::server_git_hub_quota;
use crate::forge::source_control_github::server_git_hub_request_policy::GitHubRequestPolicy;
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, HttpRequest, HttpResponse,
};
use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlProcessInput, SourceControlProcessOutput,
};
use crate::server_source_control_provider::{
    SourceControlProviderInfo, user_facing_source_control_detail,
};

const NOW: i64 = 1_791_201_600_000;
const ORIGIN: &str = "origin\thttps://github.com/acme/web.git (fetch)\n";

struct Settings;

impl HostSettings for Settings {
    fn get(&self) -> SettingsFuture<'_, Result<Value, Value>> {
        Box::pin(async { Ok(json!({})) })
    }
    fn get_with_secrets(&self, _kind: String) -> SettingsFuture<'_, Result<Value, Value>> {
        self.get()
    }
    fn update(&self, _patch: Value) -> SettingsFuture<'_, Result<Value, Value>> {
        self.get()
    }
}

#[derive(Default)]
struct Git {
    remotes: String,
    resolved: String,
    origin_urls: String,
    /// Operations that fail.
    failing: Vec<&'static str>,
    calls: Mutex<Vec<String>>,
}

impl Git {
    fn said<T: Send + 'static>(
        &self,
        operation: &'static str,
        call: String,
        value: T,
    ) -> Pin<Box<dyn Future<Output = Result<T, Value>> + Send + '_>> {
        self.calls.lock().unwrap().push(call);
        let answer = if self.failing.contains(&operation) {
            Err(json!({ "_tag": "GitCommandError", "detail": "/home/secret-path" }))
        } else {
            Ok(value)
        };
        Box::pin(async move { answer })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

type HostFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Value>> + Send + 'a>>;

impl SourceControlHost for Git {
    fn get(&self) -> HostFuture<'_, Value> {
        Box::pin(async { Ok(json!({})) })
    }
    fn get_with_secrets(&self, _kind: String) -> HostFuture<'_, Value> {
        SourceControlHost::get(self)
    }
    fn update(&self, _patch: Value) -> HostFuture<'_, Value> {
        SourceControlHost::get(self)
    }
    fn run(&self, input: SourceControlProcessInput) -> HostFuture<'_, SourceControlProcessOutput> {
        assert_eq!(input.command, "git");
        let stdout = if input.args.first().is_some_and(|arg| arg == "remote") {
            self.remotes.clone()
        } else {
            self.resolved.clone()
        };
        let exit_code = i32::from(stdout.is_empty());
        Box::pin(async move {
            Ok(SourceControlProcessOutput {
                exit_code: json!(exit_code),
                stdout,
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_invalid_utf8: None,
                stderr_invalid_utf8: None,
            })
        })
    }
    fn execute(
        &self,
        _operation: String,
        _cwd: String,
        args: Vec<String>,
        _max_output_bytes: Option<usize>,
        _append_truncation_marker: Option<bool>,
    ) -> HostFuture<'_, SourceControlGitOutput> {
        let stdout = if args.first().is_some_and(|arg| arg == "config") {
            self.origin_urls.clone()
        } else {
            String::new()
        };
        self.said(
            "execute",
            format!("execute {}", args.join(" ")),
            SourceControlGitOutput {
                exit_code: json!(0),
                stdout,
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
            },
        )
    }
    fn resolve_commit(&self, _cwd: String, revision: String) -> HostFuture<'_, String> {
        self.said(
            "resolve_commit",
            format!("resolveCommit {revision}"),
            "abc123".to_owned(),
        )
    }
    fn remotes(
        &self,
        _cwd: String,
    ) -> HostFuture<'_, Pin<Box<dyn Future<Output = Result<Value, Value>> + Send>>> {
        Box::pin(async { Err(Value::Null) })
    }
    fn read_config_value(&self, _cwd: String, _key: String) -> HostFuture<'_, Option<String>> {
        Box::pin(async { Ok(None) })
    }
    fn resolve_primary_remote_name(&self, _cwd: String) -> HostFuture<'_, String> {
        self.said(
            "resolve_primary_remote_name",
            "primaryRemote".to_owned(),
            "origin".to_owned(),
        )
    }
    fn ensure_remote(
        &self,
        _cwd: String,
        preferred_name: String,
        url: String,
    ) -> HostFuture<'_, String> {
        let call = format!("ensureRemote {preferred_name} {url}");
        self.said("ensure_remote", call, preferred_name)
    }
    fn list_local_branch_names(&self, _cwd: String) -> HostFuture<'_, Vec<String>> {
        self.said("list_local_branch_names", "listBranches".to_owned(), vec![])
    }
    fn fetch_remote_branch(
        &self,
        _input: SourceControlGitRemoteBranch,
        _local_branch: String,
    ) -> HostFuture<'_, ()> {
        Box::pin(async { Err(Value::Null) })
    }
    fn fetch_remote_tracking_branch(
        &self,
        input: SourceControlGitRemoteBranch,
    ) -> HostFuture<'_, ()> {
        let call = format!("fetch {} {}", input.remote_name, input.remote_branch);
        self.said("fetch", call, ())
    }
    fn set_branch_upstream(
        &self,
        input: SourceControlGitRemoteBranch,
        branch: String,
    ) -> HostFuture<'_, ()> {
        let call = format!("upstream {branch} {}", input.remote_name);
        self.said("set_branch_upstream", call, ())
    }
    fn create_branch(
        &self,
        _cwd: String,
        branch: String,
        start_point: String,
    ) -> HostFuture<'_, ()> {
        let call = format!("createBranch {branch} {start_point}");
        self.said("create_branch", call, ())
    }
    fn write_config_value(&self, _cwd: String, key: String, value: String) -> HostFuture<'_, ()> {
        self.said("write_config_value", format!("config {key} {value}"), ())
    }
    fn switch_ref(&self, input: Value) -> HostFuture<'_, Value> {
        let call = format!("switch {}", input["refName"].as_str().unwrap_or_default());
        self.said("switch_ref", call, Value::Null)
    }
}

struct Answer {
    status: u16,
    headers: Vec<(&'static str, &'static str)>,
    body: Value,
}

fn ok(body: Value) -> Answer {
    Answer {
        status: 200,
        headers: vec![],
        body,
    }
}

/// `host path` of a request, as the TypeScript fake records it.
fn asked(request: &HttpRequest) -> String {
    let url = Url::parse(&request.url).unwrap();
    let host = match url.host_str().unwrap() {
        "api.github.com" => "github.com",
        host => host,
    };
    let path = url.path().trim_start_matches('/');
    let path = path.strip_prefix("api/v3/").unwrap_or(path);
    match url.query() {
        Some(query) => format!("{host} {path}?{query}"),
        None => format!("{host} {path}"),
    }
}

struct Harness {
    provider: GitHubSourceControlProvider,
    git: Arc<Git>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
}

impl Harness {
    fn new(
        git: Git,
        environment: &[(&str, &str)],
        respond: impl Fn(&str, &Value) -> Answer + Send + Sync + 'static,
    ) -> Self {
        let requests: Arc<Mutex<Vec<HttpRequest>>> = Arc::default();
        let recorded = Arc::clone(&requests);
        let http: HttpClient = Arc::new(move |request| {
            let body = request
                .body
                .as_deref()
                .and_then(|body| serde_json::from_slice(body).ok())
                .unwrap_or(Value::Null);
            let answer = respond(&asked(&request), &body);
            recorded.lock().unwrap().push(request);
            let response = HttpResponse {
                status: answer.status,
                headers: [("content-type", "application/json")]
                    .iter()
                    .chain(&answer.headers)
                    .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                    .collect(),
                body: futures::stream::iter([Ok(answer.body.to_string().into_bytes())]).boxed(),
            };
            Box::pin(async move { Ok(response) })
        });
        let settings = Arc::new(Settings);
        let credentials = Arc::new(GitHubCredentials::make(
            settings.clone(),
            Arc::new(|_| {
                Box::pin(async {
                    Ok(SourceControlProcessOutput {
                        exit_code: json!(0),
                        stdout: "test-token".to_owned(),
                        stderr: String::new(),
                        stdout_truncated: false,
                        stderr_truncated: false,
                        stdout_invalid_utf8: None,
                        stderr_invalid_utf8: None,
                    })
                })
            }),
            HashMap::new(),
            "/".to_owned(),
        ));
        let sign_in = GitHubAppSignIn::make(Dependencies {
            settings,
            http_client: Arc::new(|_| Box::pin(async { Err("no network".to_owned()) })),
            client_id: None,
            now: Arc::new(|| 0.0),
            sleep: Arc::new(|_| Box::pin(async {})),
        });
        let policy = Arc::new(GitHubRequestPolicy::make_with_clock(
            credentials,
            Arc::new(sign_in),
            Arc::new(server_git_hub_quota::layer()),
            Arc::new(server_source_control_rate_limit::make_with_clock(Box::new(
                || NOW,
            ))),
            Box::new(|| NOW),
        ));
        let git = Arc::new(git);
        let environment = environment
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let provider = GitHubSourceControlProvider::new(
            GitHubRest::make(Arc::clone(&http), Arc::clone(&policy)),
            GitHubGraphQlClient::layer(http, policy),
            git.clone(),
            environment,
        );
        Self {
            provider,
            git,
            requests,
        }
    }

    fn asked(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().map(asked).collect()
    }
}

fn origin() -> Git {
    Git {
        remotes: ORIGIN.to_owned(),
        origin_urls: "git@github.com:acme/web.git\n".to_owned(),
        ..Git::default()
    }
}

fn repository(name_with_owner: &str) -> Value {
    json!({
        "full_name": name_with_owner,
        "html_url": format!("https://github.com/{name_with_owner}"),
        "ssh_url": format!("git@github.com:{name_with_owner}.git"),
        "default_branch": "trunk",
    })
}

fn node(number: u64, fork: bool) -> Value {
    let owner = if fork { "someone" } else { "acme" };
    json!({
        "number": number,
        "title": "Change",
        "url": format!("https://github.com/acme/web/pull/{number}"),
        "baseRefName": "main",
        "headRefName": "feature",
        "headRefOid": "0123abc",
        "state": "OPEN",
        "isDraft": false,
        "mergedAt": null,
        "closedAt": null,
        "updatedAt": "2026-12-01T00:00:00Z",
        "isCrossRepository": fork,
        "headRepository": { "name": "web", "nameWithOwner": format!("{owner}/web") },
        "headRepositoryOwner": { "__typename": "User", "login": owner },
    })
}

fn by_number(number: u64, fork: bool) -> Answer {
    ok(json!({ "data": { "repository": { "pullRequest": node(number, fork) } } }))
}

fn context(base_url: &str, remote_url: &str) -> SourceControlProviderContext {
    SourceControlProviderContext {
        provider: SourceControlProviderInfo {
            kind: "github".to_owned(),
            name: "GitHub".to_owned(),
            base_url: base_url.to_owned(),
        },
        remote_name: "origin".to_owned(),
        remote_url: remote_url.to_owned(),
        requested_host: None,
    }
}

fn default_branch_input(context: Option<SourceControlProviderContext>) -> GetDefaultBranchInput {
    GetDefaultBranchInput {
        cwd: "/repo".to_owned(),
        context,
    }
}

fn checkout_input(reference: &str) -> CheckoutChangeRequestInput {
    CheckoutChangeRequestInput {
        cwd: "/repo".to_owned(),
        reference: reference.to_owned(),
        ..CheckoutChangeRequestInput::default()
    }
}

fn lookup_input(repository: &str) -> GetRepositoryCloneUrlsInput {
    GetRepositoryCloneUrlsInput {
        cwd: "/repo".to_owned(),
        repository: repository.to_owned(),
        ..GetRepositoryCloneUrlsInput::default()
    }
}

fn cause(error: &SourceControlProviderError) -> Value {
    serde_json::from_str(error.cause.as_deref().unwrap()).unwrap()
}

#[tokio::test]
async fn names_a_host_github_once_a_login_confirms_it() {
    let harness = Harness::new(Git::default(), &[], |_, _| ok(json!({})));
    let identity = RepositoryIdentity {
        root_path: Some("/repo".to_owned()),
        locator: crate::server_source_control_provider::RepositoryIdentityLocator {
            source: "git-remote".to_owned(),
            remote_name: "origin".to_owned(),
            remote_url: "https://code.example.test/acme/web.git".to_owned(),
        },
        ..RepositoryIdentity::default()
    };
    for (kind, expected) in [("github", Some("github")), ("unknown", None)] {
        let refined = harness
            .provider
            .refine_repository_identity(
                identity.clone(),
                Arc::new(move |cwd, context| {
                    assert_eq!(cwd, "/repo");
                    let mut context = context.clone();
                    context.provider.kind = kind.to_owned();
                    Box::pin(async move { Ok(Some(context)) })
                }),
            )
            .await
            .unwrap();
        assert_eq!(refined.provider.as_deref(), expected);
    }
}

#[tokio::test]
async fn reads_the_repository_gh_would_pick() {
    let harness = Harness::new(origin(), &[], |_, _| ok(repository("acme/web")));
    let branch = harness
        .provider
        .get_default_branch(default_branch_input(None))
        .await
        .unwrap();
    assert_eq!(branch.as_deref(), Some("trunk"));
    assert_eq!(harness.asked(), ["github.com repos/acme/web"]);
}

#[tokio::test]
async fn looks_clone_urls_up_on_the_given_host_first() {
    let harness = Harness::new(origin(), &[], |_, _| ok(repository("acme/web")));
    let mut input = lookup_input("acme/web");
    input.host = Some("GitHub.Enterprise.test".to_owned());
    let urls = harness
        .provider
        .get_repository_clone_urls(input)
        .await
        .unwrap();
    assert_eq!(urls.name_with_owner, "acme/web");
    harness
        .provider
        .get_repository_clone_urls(lookup_input("acme/web"))
        .await
        .unwrap();
    assert_eq!(
        harness.asked(),
        [
            "github.enterprise.test repos/acme/web",
            "github.com repos/acme/web"
        ]
    );
}

#[tokio::test]
async fn reads_an_ssh_alias_as_its_web_host() {
    for url in [
        "git@github:acme/web.git",
        "git@github.com-scale:acme/web.git",
        "ssh://git@github.com:22/acme/web.git",
    ] {
        let git = Git {
            remotes: format!("origin\t{url} (fetch)\n"),
            ..Git::default()
        };
        let harness = Harness::new(git, &[], |_, _| ok(repository("acme/web")));
        let context = context("https://github", url);
        let host = harness
            .provider
            .resolve_remote_web_host(
                "/repo".to_owned(),
                context,
                Arc::new(|_, _| Box::pin(async { Ok(None) })),
            )
            .await
            .unwrap();
        assert_eq!(host.as_deref(), Some("github.com"), "{url}");
        harness
            .provider
            .get_default_branch(default_branch_input(None))
            .await
            .unwrap();
        assert_eq!(harness.asked(), ["github.com repos/acme/web"], "{url}");
    }
}

#[tokio::test]
async fn keeps_the_host_of_an_https_context() {
    let remotes = [
        "origin\thttps://code.example.test/team/project.git (fetch)\n",
        "origin\thttps://github.com/acme/web.git (fetch)\n\
         upstream\thttps://code.example.test/team/project.git (fetch)\n",
        "origin\thttps://github.com/acme/web.git (fetch)\n",
    ];
    for remotes in remotes {
        let git = Git {
            remotes: remotes.to_owned(),
            ..Git::default()
        };
        let harness = Harness::new(git, &[], |_, _| ok(repository("team/project")));
        let context = context(
            "https://code.example.test",
            "https://code.example.test/team/project.git",
        );
        harness
            .provider
            .get_default_branch(default_branch_input(Some(context)))
            .await
            .unwrap();
        assert_eq!(
            harness.asked(),
            ["code.example.test repos/team/project"],
            "{remotes}"
        );
    }
}

#[tokio::test]
async fn filters_an_owner_qualified_head_over_rest() {
    let probe = |harness: &Harness, owner: Option<&str>| {
        harness
            .provider
            .head_branch_probe(HeadBranchProbeInput {
                head_selectors: vec!["main".to_owned(), "me:main".to_owned()],
                state: "open".to_owned(),
                owner_head_selector: owner.map(str::to_owned),
            })
            .unwrap()
    };
    let rest = |state: &str, merged: Option<&str>| {
        json!({
            "number": 7,
            "title": "Change",
            "html_url": "https://github.com/acme/web/pull/7",
            "state": state,
            "merged_at": merged,
            "closed_at": null,
            "updated_at": "2026-12-01T00:00:00Z",
            "base": { "ref": "main", "repo": { "full_name": "acme/web" } },
            "head": {
                "ref": "main",
                "sha": "abc",
                "repo": {
                    "name": "web",
                    "full_name": "me/web",
                    "owner": { "login": "me", "type": "User" },
                },
            },
        })
    };
    let entries = json!([
        rest("open", None),
        rest("closed", Some("2026-12-01T00:00:00Z")),
    ]);
    let harness = Harness::new(origin(), &[], move |_, _| ok(entries.clone()));
    assert_eq!(probe(&harness, None).head_selectors, ["main"]);
    assert_eq!(probe(&harness, Some("me:main")).head_selectors, ["me:main"]);
    for (state, expected, sent) in [("open", "open", "open"), ("merged", "merged", "closed")] {
        let found = harness
            .provider
            .list_change_requests(ListChangeRequestsInput {
                cwd: "/repo".to_owned(),
                head_selector: "me:main".to_owned(),
                state: state.to_owned(),
                limit: Some(5),
                ..ListChangeRequestsInput::default()
            })
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].state, expected);
        assert_eq!(
            found[0].head_repository_name_with_owner,
            Some(Some("me/web".to_owned()))
        );
        let last = harness.asked().pop().unwrap();
        assert_eq!(
            last,
            format!(
                "github.com repos/acme/web/pulls?head=me%3Amain&state={sent}&sort=created&direction=desc&per_page=100"
            )
        );
    }
}

#[tokio::test]
async fn batches_head_lookups_of_separate_callers() {
    let harness = Harness::new(origin(), &[], |_, body| {
        let mut data = serde_json::Map::new();
        for index in 0..2 {
            let head = &body["variables"][format!("_{index}_head")];
            assert!(head.is_string(), "{body}");
            let number = if head == "one" { 1 } else { 2 };
            data.insert(
                format!("_{index}_repository"),
                json!({ "pullRequests": { "nodes": [node(number, false), {}] } }),
            );
        }
        ok(json!({ "data": data }))
    });
    let list = |head: &str| {
        harness
            .provider
            .list_change_requests(ListChangeRequestsInput {
                cwd: "/repo".to_owned(),
                head_selector: head.to_owned(),
                state: "open".to_owned(),
                ..ListChangeRequestsInput::default()
            })
    };
    let (one, two) = tokio::join!(list("one"), list("two"));
    assert_eq!(one.unwrap()[0].number, 1);
    assert_eq!(two.unwrap()[0].number, 2);
    assert_eq!(harness.asked(), ["github.com graphql"]);
}

#[tokio::test]
async fn maps_api_failures_to_what_the_user_can_do() {
    let limited = Harness::new(origin(), &[], |_, _| Answer {
        status: 403,
        headers: vec![
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "1791201723"),
        ],
        body: json!({ "message": "API rate limit exceeded" }),
    });
    let error = limited
        .provider
        .get_change_request(GetChangeRequestInput {
            cwd: "/repo".to_owned(),
            reference: "#42".to_owned(),
            ..GetChangeRequestInput::default()
        })
        .await
        .unwrap_err();
    assert_eq!(
        error.detail,
        "GitHub API rate limit exceeded. Requests resume when the limit resets."
    );
    assert_eq!(cause(&error)["retryAt"], json!(NOW + 123_000));
    assert_eq!(error.reference.as_deref(), Some("#42"));
}

#[test]
fn says_where_a_credential_comes_from_when_there_is_none() {
    let missing = crate::forge::source_control_github::server_git_hub_request_policy::GitHubApiError::CredentialUnavailable(
        crate::forge::source_control_github::server_git_hub_credentials::GitHubCredentialUnavailableError::GitHubCliMissingError {
            host: "github.com".to_owned(),
        },
    );
    let failure = super::super::git_hub_failure::from_api_error(missing, "unused");
    let enterprise = super::super::git_hub_failure::from_api_error(
        crate::forge::source_control_github::server_git_hub_request_policy::GitHubApiError::CredentialUnavailable(
            crate::forge::source_control_github::server_git_hub_credentials::GitHubCredentialUnavailableError::GitHubCliMissingError {
                host: "github.example.com".to_owned(),
            },
        ),
        "unused",
    );
    assert!(
        enterprise
            .detail
            .contains("GH_ENTERPRISE_TOKEN and GH_HOST")
    );
    assert!(
        enterprise
            .detail
            .contains("gh auth login --hostname github.example.com")
    );
    assert!(!enterprise.detail.contains("set GH_TOKEN"));
    assert_eq!(
        failure.detail,
        "No GitHub credential on the server. Set GH_TOKEN, or install the GitHub CLI and run `gh auth login`."
    );
}

#[tokio::test]
async fn reads_a_change_request_by_number_and_by_url() {
    let harness = Harness::new(origin(), &[], |_, _| by_number(42, false));
    for reference in ["#42", "https://github.com/other/thing/pull/42"] {
        let found = harness
            .provider
            .get_change_request(GetChangeRequestInput {
                cwd: "/repo".to_owned(),
                reference: reference.to_owned(),
                ..GetChangeRequestInput::default()
            })
            .await
            .unwrap();
        assert_eq!(found.number, 42);
    }
    let sent: Vec<Value> = harness
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| {
            serde_json::from_slice::<Value>(request.body.as_deref().unwrap()).unwrap()["variables"]
                .clone()
        })
        .collect();
    assert_eq!(
        sent,
        [
            json!({ "owner": "acme", "name": "web", "number": 42 }),
            json!({ "owner": "other", "name": "thing", "number": 42 }),
        ]
    );
}

#[tokio::test]
async fn opens_a_cross_repository_pull_request() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "body").unwrap();
    let harness = Harness::new(origin(), &[], |_, _| ok(json!({})));
    harness
        .provider
        .create_change_request(CreateChangeRequestInput {
            cwd: "/repo".to_owned(),
            base_ref_name: "main".to_owned(),
            head_selector: "me:feature".to_owned(),
            title: "Title".to_owned(),
            body_file: file.path().to_string_lossy().into_owned(),
            draft: Some(true),
            ..CreateChangeRequestInput::default()
        })
        .await
        .unwrap();
    assert_eq!(harness.asked(), ["github.com repos/acme/web/pulls"]);
    let requests = harness.requests.lock().unwrap();
    let body: Value = serde_json::from_slice(requests[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(
        body,
        json!({
            "base": "main",
            "head": "me:feature",
            "title": "Title",
            "body": "body",
            "maintainer_can_modify": true,
            "draft": true,
        })
    );
}

#[tokio::test]
async fn creates_a_repository_under_an_organization() {
    let harness = Harness::new(origin(), &[], |asked, _| match asked {
        "github.com user" => ok(json!({ "login": "me" })),
        _ => ok(repository("acme/new")),
    });
    let urls = harness
        .provider
        .create_repository(CreateRepositoryInput {
            cwd: "/repo".to_owned(),
            repository: "acme/new".to_owned(),
            visibility: "private".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(urls.name_with_owner, "acme/new");
    assert_eq!(
        harness.asked(),
        ["github.com user", "github.com orgs/acme/repos"]
    );
}

#[tokio::test]
async fn looks_a_bare_name_up_under_the_viewer() {
    let harness = Harness::new(Git::default(), &[], |asked, _| {
        if asked.ends_with(" user") {
            ok(json!({ "login": "me" }))
        } else {
            ok(repository("me/notes"))
        }
    });
    let mut input = lookup_input(" notes.git ");
    input.context = Some(context(
        "https://code.example.test",
        "https://code.example.test",
    ));
    harness
        .provider
        .get_repository_clone_urls(input)
        .await
        .unwrap();
    assert_eq!(
        harness.asked(),
        ["code.example.test user", "code.example.test repos/me/notes"]
    );
    for bad in ["me/", "/notes", "a/b/c/d", "", "two words"] {
        let error = harness
            .provider
            .get_repository_clone_urls(lookup_input(bad))
            .await
            .unwrap_err();
        assert_eq!(
            user_facing_source_control_detail(&cause(&error)).as_deref(),
            Some("Repositories are named owner/name."),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn tells_a_missing_repository_from_a_refused_login() {
    for (status, expected) in [
        (
            404,
            Some("Repository other/vouch was not found. Check the owner and name and try again."),
        ),
        (401, None),
    ] {
        let harness = Harness::new(origin(), &[], move |_, _| Answer {
            status,
            headers: vec![],
            body: json!({ "message": "no" }),
        });
        let error = harness
            .provider
            .get_repository_clone_urls(lookup_input("other/vouch"))
            .await
            .unwrap_err();
        assert_eq!(
            user_facing_source_control_detail(&cause(&error)).as_deref(),
            expected
        );
        assert_eq!(error.repository.as_deref(), Some("other/vouch"));
    }
}

#[tokio::test]
async fn refuses_a_fork_checkout_without_the_default_branch() {
    let harness = Harness::new(origin(), &[], |asked, _| {
        if asked.ends_with("graphql") {
            by_number(7, true)
        } else {
            Answer {
                status: 500,
                headers: vec![],
                body: json!({ "message": "broken" }),
            }
        }
    });
    harness
        .provider
        .checkout_change_request(checkout_input("7"))
        .await
        .unwrap_err();
    assert_eq!(harness.git.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn adds_a_fork_remote_with_the_protocol_of_origin() {
    for (origin_url, expected) in [
        (
            "git@github.com:acme/web.git\n",
            "ensureRemote someone git@github.com:someone/web.git",
        ),
        (
            "https://github.com/acme/web.git\n",
            "ensureRemote someone https://github.com/someone/web",
        ),
    ] {
        let git = Git {
            origin_urls: origin_url.to_owned(),
            ..origin()
        };
        let harness = Harness::new(git, &[], |asked, _| match asked {
            "github.com repos/someone/web" => ok(repository("someone/web")),
            "github.com repos/acme/web" => ok(repository("acme/web")),
            _ => by_number(7, true),
        });
        harness
            .provider
            .checkout_change_request(checkout_input("7"))
            .await
            .unwrap();
        let calls = harness.git.calls();
        assert!(calls.iter().any(|call| call == expected), "{calls:?}");
        assert!(
            calls.iter().any(|call| call == "upstream feature someone"),
            "{calls:?}"
        );
    }
}

#[tokio::test]
async fn falls_back_to_the_pull_ref_and_hides_git_failures() {
    let fetch_fails = Git {
        failing: vec!["fetch"],
        ..origin()
    };
    let harness = Harness::new(fetch_fails, &[], |_, _| by_number(7, false));
    harness
        .provider
        .checkout_change_request(checkout_input("7"))
        .await
        .unwrap();
    assert_eq!(
        harness.git.calls(),
        [
            "listBranches",
            "fetch origin feature",
            "execute fetch --quiet --no-tags -- origin refs/pull/7/head",
            "resolveCommit FETCH_HEAD",
            "createBranch feature abc123",
            "switch feature",
        ]
    );

    let switch_fails = Git {
        failing: vec!["switch_ref"],
        ..origin()
    };
    let harness = Harness::new(switch_fails, &[], |_, _| by_number(7, false));
    let error = harness
        .provider
        .checkout_change_request(checkout_input("7"))
        .await
        .unwrap_err();
    assert_eq!(
        error.detail,
        "The pull request could not be checked out with git."
    );
    assert!(!error.message().contains("secret-path"));
}

#[tokio::test]
async fn records_the_branch_base_for_gh() {
    let harness = Harness::new(origin(), &[], |_, _| ok(json!({})));
    harness
        .provider
        .record_branch_base("/repo".to_owned(), "feature".to_owned(), "main".to_owned())
        .await
        .unwrap();
    assert_eq!(
        harness.git.calls(),
        ["config branch.feature.gh-merge-base main"]
    );
}

#[test]
fn prefixes_a_fork_branch_named_like_the_default_branch() {
    let name =
        |cross, owner, default| pull_request_checkout_branch_name("main", owner, cross, default);
    assert_eq!(name(true, Some("me"), Some("main")), "me/main");
    assert_eq!(name(false, Some("me"), Some("main")), "main");
    assert_eq!(name(true, None, Some("main")), "main");
    assert_eq!(name(true, Some("me"), Some("trunk")), "main");
}

#[tokio::test]
async fn reads_the_subject_of_a_git_hub_link() {
    for path in ["pull", "issues"] {
        let harness = Harness::new(Git::default(), &[], |_, _| {
            ok(json!({ "title": "Subject", "body": null }))
        });
        let url = Url::parse(&format!("https://github.com/acme/web/{path}/3/files")).unwrap();
        let subject = harness
            .provider
            .resolve_link("/repo", &url)
            .unwrap()
            .await
            .unwrap();
        assert_eq!(
            (subject.title.as_str(), subject.body),
            ("Subject", None),
            "{path}"
        );
        assert_eq!(harness.asked(), ["github.com repos/acme/web/issues/3"]);
    }
}

#[tokio::test]
async fn reads_no_other_link() {
    let harness = Harness::new(Git::default(), &[], |_, _| ok(json!({})));
    for url in [
        "https://code.example.test/acme/web/pull/3",
        "https://github.com:8443/acme/web/pull/3",
        "https://github.com/acme/web/pull/0",
        "https://github.com/acme/web",
    ] {
        let url = Url::parse(url).unwrap();
        assert!(
            harness.provider.resolve_link("/repo", &url).is_none(),
            "{url}"
        );
    }
}

#[tokio::test]
async fn says_a_linked_subject_could_not_be_read() {
    for (status, body, operation) in [
        (500, json!({ "message": "broken" }), "resolveLink"),
        (200, json!({}), "resolveLink.decode"),
    ] {
        let harness = Harness::new(Git::default(), &[], move |_, _| Answer {
            status,
            headers: vec![],
            body: body.clone(),
        });
        let url = Url::parse("https://github.com/acme/web/pull/3").unwrap();
        let error = harness
            .provider
            .resolve_link("/repo", &url)
            .unwrap()
            .await
            .unwrap_err();
        assert_eq!(error.operation, operation);
        assert_eq!(error.detail, "The linked subject could not be read.");
    }
}

#[tokio::test]
async fn runs_enterprise_operations_on_the_selected_remote() {
    let remotes = "origin\thttps://github.com/acme/web.git (fetch)\n\
                   enterprise\thttps://code.example.test/team/project.git (fetch)\n";
    let git = Git {
        remotes: remotes.to_owned(),
        ..Git::default()
    };
    let harness = Harness::new(git, &[], |asked, _| {
        if asked.ends_with("graphql") {
            by_number(7, false)
        } else {
            ok(repository("team/project"))
        }
    });
    let selected = context(
        "https://code.example.test",
        "https://code.example.test/team/project.git",
    );
    let mut input = checkout_input("7");
    input.context = Some(selected.clone());
    harness
        .provider
        .checkout_change_request(input)
        .await
        .unwrap();
    harness
        .provider
        .get_default_branch(default_branch_input(Some(selected)))
        .await
        .unwrap();
    assert_eq!(
        harness.asked(),
        [
            "code.example.test api/graphql",
            "code.example.test repos/team/project"
        ]
    );
    let calls = harness.git.calls();
    assert!(
        calls
            .iter()
            .any(|call| call == "createBranch feature refs/remotes/enterprise/feature"),
        "{calls:?}"
    );
}

#[tokio::test]
async fn takes_the_repository_from_gh_repo_then_gh_resolved() {
    let remotes = "origin\thttps://github.com/me/web.git (fetch)\n\
                   upstream\thttps://github.com/acme/web.git (fetch)\n";
    for (resolved, environment, expected) in [
        ("", None, "acme/web"),
        ("remote.origin.gh-resolved base\n", None, "me/web"),
        ("", Some("other/thing"), "other/thing"),
        ("", Some("not a repository"), "acme/web"),
    ] {
        let git = Git {
            remotes: remotes.to_owned(),
            resolved: resolved.to_owned(),
            ..Git::default()
        };
        let environment: Vec<(&str, &str)> = environment
            .map(|value| ("GH_REPO", value))
            .into_iter()
            .collect();
        let harness = Harness::new(git, &environment, |_, _| ok(repository("acme/web")));
        harness
            .provider
            .get_default_branch(default_branch_input(None))
            .await
            .unwrap();
        assert_eq!(harness.asked(), [format!("github.com repos/{expected}")]);
        let creates = harness
            .provider
            .creates_change_requests_in(
                "/repo".to_owned(),
                context("https://github.com", "https://github.com/me/web.git"),
                Some(expected.to_uppercase()),
            )
            .await
            .unwrap();
        assert!(creates, "{expected}");
    }
}
