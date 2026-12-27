#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::future::ready;
use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::super::server_git_cafe_api::testing::{FakeGitCafe, Routes, fixed, refused, route};
use super::*;
use crate::server_source_control_host::{
    SourceControlGitOutput, SourceControlProcessInput, SourceControlProcessOutput,
};
use crate::server_source_control_provider::{
    SourceControlProviderInfo, SourceControlRefSelector, user_facing_source_control_detail,
};

type HostFuture<'a, T> = std::pin::Pin<Box<dyn Future<Output = Result<T, Value>> + Send + 'a>>;
type RunProcess = Box<dyn Fn(SourceControlProcessInput) -> String + Send + Sync>;

/// `TestSourceControlHost`: git answers only when `git` is set, and records what it was asked.
#[derive(Default)]
pub struct FakeHost {
    pub settings: Value,
    pub process: Option<RunProcess>,
    pub branches: Option<Vec<String>>,
    pub calls: Arc<Mutex<Vec<String>>>,
}

impl FakeHost {
    fn git<T: Send + 'static>(&self, call: String, answer: T) -> HostFuture<'static, T> {
        self.calls.lock().unwrap().push(call);
        let provided = self.branches.is_some();
        Box::pin(ready(if provided { Ok(answer) } else { unprovided() }))
    }
}

fn unprovided<T>() -> Result<T, Value> {
    Err(json!({ "_tag": "GitCommandError", "detail": "No git remote is configured." }))
}

impl SourceControlHost for FakeHost {
    fn get(&self) -> HostFuture<'_, Value> {
        Box::pin(ready(Ok(self.settings.clone())))
    }
    fn get_with_secrets(&self, _: String) -> HostFuture<'_, Value> {
        SourceControlHost::get(self)
    }
    fn update(&self, _: Value) -> HostFuture<'_, Value> {
        Box::pin(ready(unprovided()))
    }
    fn run(&self, input: SourceControlProcessInput) -> HostFuture<'_, SourceControlProcessOutput> {
        let run = self.process.as_ref().expect("no process may run");
        Box::pin(ready(Ok(SourceControlProcessOutput {
            exit_code: json!(0),
            stdout: run(input),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_invalid_utf8: None,
            stderr_invalid_utf8: None,
        })))
    }
    fn execute(
        &self,
        _: String,
        _: String,
        args: Vec<String>,
        _: Option<usize>,
        _: Option<bool>,
    ) -> HostFuture<'_, SourceControlGitOutput> {
        let output = SourceControlGitOutput {
            exit_code: json!(0),
            stdout: String::new(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
        };
        self.git(args.join(" "), output)
    }
    fn resolve_commit(&self, _: String, _: String) -> HostFuture<'_, String> {
        Box::pin(ready(unprovided()))
    }
    fn remotes(&self, _: String) -> HostFuture<'_, HostFuture<'static, Value>> {
        Box::pin(ready(unprovided()))
    }
    fn read_config_value(&self, _: String, _: String) -> HostFuture<'_, Option<String>> {
        Box::pin(ready(unprovided()))
    }
    fn resolve_primary_remote_name(&self, _: String) -> HostFuture<'_, String> {
        Box::pin(ready(unprovided()))
    }
    fn ensure_remote(&self, _: String, name: String, url: String) -> HostFuture<'_, String> {
        self.git(format!("ensureRemote {url}"), name)
    }
    fn list_local_branch_names(&self, _: String) -> HostFuture<'_, Vec<String>> {
        let branches = self.branches.clone().unwrap_or_default();
        self.git("listLocalBranchNames".to_string(), branches)
    }
    fn fetch_remote_branch(
        &self,
        input: SourceControlGitRemoteBranch,
        local_branch: String,
    ) -> HostFuture<'_, ()> {
        let call = format!(
            "fetchRemoteBranch {} {} {local_branch}",
            input.remote_name, input.remote_branch
        );
        self.git(call, ())
    }
    fn fetch_remote_tracking_branch(
        &self,
        input: SourceControlGitRemoteBranch,
    ) -> HostFuture<'_, ()> {
        let call = format!(
            "fetchRemoteTrackingBranch {} {}",
            input.remote_name, input.remote_branch
        );
        self.git(call, ())
    }
    fn set_branch_upstream(
        &self,
        input: SourceControlGitRemoteBranch,
        branch: String,
    ) -> HostFuture<'_, ()> {
        let call = format!(
            "setBranchUpstream {} {} {branch}",
            input.remote_name, input.remote_branch
        );
        self.git(call, ())
    }
    fn create_branch(&self, _: String, _: String, _: String) -> HostFuture<'_, ()> {
        Box::pin(ready(unprovided()))
    }
    fn write_config_value(&self, _: String, _: String, _: String) -> HostFuture<'_, ()> {
        Box::pin(ready(unprovided()))
    }
    fn switch_ref(&self, input: Value) -> HostFuture<'_, Value> {
        self.git(
            format!("switchRef {}", input["refName"].as_str().unwrap()),
            json!({ "refName": null }),
        )
    }
}

/// A provider whose checkout has no remote and which may not run `cafe`.
fn provider(server: &FakeGitCafe) -> GitCafeSourceControlProvider {
    make(Arc::clone(&server.api), Arc::new(FakeHost::default()))
}

fn context(remote_url: &str, host: &str) -> SourceControlProviderContext {
    SourceControlProviderContext {
        provider: SourceControlProviderInfo {
            kind: "gitcafe".to_string(),
            name: "GitCafe".to_string(),
            base_url: format!("https://{host}"),
        },
        remote_name: "origin".to_string(),
        remote_url: remote_url.to_string(),
        requested_host: None,
    }
}

fn urls(server: &FakeGitCafe) -> Vec<String> {
    server
        .sent()
        .iter()
        .map(|request| format!("{} {}{}", request.method, request.host, request.path))
        .collect()
}

fn clone_input(repository: &str) -> GetRepositoryCloneUrlsInput {
    GetRepositoryCloneUrlsInput {
        cwd: "/repo".to_string(),
        repository: repository.to_string(),
        ..Default::default()
    }
}

#[tokio::test]
async fn exposes_repository_lookup_details_only_for_http_404() {
    let upstream = json!({ "detail": "raw upstream response must not be shown" }).to_string();
    for status in [404, 403] {
        let server = FakeGitCafe::new(vec![refused("GET /repos/team/project", status, &upstream)]);
        let provider = provider(&server);
        for repository in ["team/project", "https://git.cafe/team/project.git"] {
            let error = provider
                .get_repository_clone_urls(clone_input(repository))
                .await
                .unwrap_err();
            let cause: Value = serde_json::from_str(&error.cause.unwrap()).unwrap();
            assert_eq!(cause["_tag"], "GitCafeApiError");
            let message = cause["message"].as_str().unwrap();
            assert!(message.starts_with("GitCafe "), "{message}");
            let expected = (status == 404).then_some(
                "Repository team/project was not found. Check the owner and name and try again.",
            );
            assert_eq!(
                user_facing_source_control_detail(&cause).as_deref(),
                expected
            );
        }
    }
}

fn auth_answer(stdout: Value, stderr: Value, exit_code: i64) -> SourceControlAuthProbeInput {
    let text = |value: Value| {
        if value.is_null() {
            String::new()
        } else {
            value.to_string()
        }
    };
    SourceControlAuthProbeInput {
        stdout: text(stdout),
        stderr: text(stderr),
        exit_code: json!(exit_code),
    }
}

#[test]
fn reads_a_signed_in_account_and_keeps_transient_failures_apart_from_sign_out() {
    let signed_in = parse_auth(&auth_answer(
        json!({ "schemaVersion": 1, "data": { "host": "git.cafe", "username": "alice" } }),
        Value::Null,
        0,
    ));
    assert_eq!(
        signed_in.status,
        SourceControlProviderAuthStatus::Authenticated
    );
    assert_eq!(signed_in.account.as_deref(), Some("alice"));
    let failure = |code: &str, status: Value| {
        json!({
            "schemaVersion": 1,
            "error": { "code": code, "status": status, "message": format!("Failure {code}") },
        })
    };
    for (code, status, expected) in [
        (
            "AUTHENTICATION_REQUIRED",
            json!(401),
            SourceControlProviderAuthStatus::Unauthenticated,
        ),
        (
            "FORBIDDEN",
            json!(403),
            SourceControlProviderAuthStatus::Unknown,
        ),
        (
            "NETWORK_ERROR",
            Value::Null,
            SourceControlProviderAuthStatus::Unknown,
        ),
    ] {
        let auth = parse_auth(&auth_answer(Value::Null, failure(code, status), 1));
        assert_eq!(auth.status, expected, "{code}");
    }
}

#[tokio::test]
async fn resolves_the_repository_from_the_remote() {
    for (remote_url, host) in [
        (
            "https://staging.git.cafe/team/project.git",
            "staging.git.cafe",
        ),
        ("ssh@git.cafe:team/project.git", "git.cafe"),
    ] {
        let server = FakeGitCafe::with(
            vec![fixed(
                "GET /repos/team/project",
                json!({ "name": "project", "defaultBranch": "trunk" }),
            )],
            200,
            &[("CAFE_TOKEN", "env-token"), ("CAFE_HOST", host)],
        );
        let provider = provider(&server);
        assert_eq!(provider.kind(), "gitcafe");
        let branch = provider
            .get_default_branch(GetDefaultBranchInput {
                cwd: "/repo".to_string(),
                context: Some(context(remote_url, host)),
            })
            .await;
        assert_eq!(branch.unwrap().as_deref(), Some("trunk"));
        let clone_urls = provider
            .get_repository_clone_urls(GetRepositoryCloneUrlsInput {
                context: Some(context(remote_url, host)),
                ..clone_input(remote_url)
            })
            .await;
        assert_eq!(
            clone_urls.unwrap(),
            SourceControlRepositoryCloneUrls {
                name_with_owner: "team/project".to_string(),
                url: format!("https://{host}/team/project"),
                ssh_url: format!("ssh@{host}:team/project.git"),
            }
        );
        let read = format!("GET {host}/repos/team/project");
        assert_eq!(urls(&server), [read.clone(), read]);
    }
}

#[tokio::test]
async fn reads_a_bare_name_on_git_cafe_without_a_remote_and_no_other_hosts_pulls() {
    let server = FakeGitCafe::new(vec![fixed(
        "GET /repos/team/project",
        json!({ "name": "project", "defaultBranch": "trunk" }),
    )]);
    let provider = provider(&server);
    let clone_urls = provider
        .get_repository_clone_urls(clone_input("team/project"))
        .await;
    assert_eq!(
        clone_urls.unwrap(),
        SourceControlRepositoryCloneUrls {
            name_with_owner: "team/project".to_string(),
            url: "https://git.cafe/team/project".to_string(),
            ssh_url: "ssh@git.cafe:team/project.git".to_string(),
        }
    );
    let foreign = provider
        .get_change_request(GetChangeRequestInput {
            cwd: "/repo".to_string(),
            reference: "https://example.com/team/project/pulls/42".to_string(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(foreign.tag(), "SourceControlProviderError");
    assert_eq!(urls(&server), ["GET git.cafe/repos/team/project"]);
}

fn fork_pull(number: u64) -> Value {
    json!({
        "number": number,
        "title": "Change",
        "state": "open",
        "draft": false,
        "sourceBranch": "feature",
        "targetBranch": "main",
        "headOid": null,
        "updatedAt": null,
        "sourceRepo": { "owner": "fork", "name": "project" },
        "closedAt": null,
        "mergedAt": null,
    })
}

async fn check_out(
    remote_url: Option<&str>,
    branches: &[&str],
    force: Option<bool>,
    references: &[&str],
) -> Vec<String> {
    let server = FakeGitCafe::new(vec![fixed("GET /repos/team/project/pulls/7", fork_pull(7))]);
    let host = FakeHost {
        branches: Some(branches.iter().map(|name| name.to_string()).collect()),
        ..FakeHost::default()
    };
    let calls = Arc::clone(&host.calls);
    let provider = make(Arc::clone(&server.api), Arc::new(host));
    for reference in references {
        provider
            .checkout_change_request(CheckoutChangeRequestInput {
                cwd: "/repo".to_string(),
                context: remote_url.map(|url| context(url, "git.cafe")),
                reference: reference.to_string(),
                force,
            })
            .await
            .unwrap();
    }
    let calls = calls.lock().unwrap();
    calls.clone()
}

#[tokio::test]
async fn checks_a_fork_out_over_the_transport_of_the_checkouts_remote() {
    for (remote_url, expected) in [
        (None, "https://git.cafe/fork/project.git"),
        (
            Some("ssh://ssh@git.cafe/team/project.git"),
            "ssh@git.cafe:fork/project.git",
        ),
        (
            Some("https://alice@git.cafe/team/project.git"),
            "https://git.cafe/fork/project.git",
        ),
    ] {
        let references = [
            "https://git.cafe/team/project/pull/7",
            "https://git.cafe/team/project/pulls/7",
        ];
        let calls = check_out(remote_url, &[], None, &references).await;
        let remotes: Vec<&str> = calls
            .iter()
            .filter_map(|call| call.strip_prefix("ensureRemote "))
            .collect();
        assert_eq!(remotes, [expected, expected]);
    }
}

#[tokio::test]
async fn moves_an_existing_branch_only_when_forced() {
    let reference = ["https://git.cafe/team/project/pulls/7"];
    let own_remote = Some("https://git.cafe/fork/project.git");
    let kept = check_out(own_remote, &["pr-7/feature"], None, &reference).await;
    assert_eq!(
        kept,
        [
            "listLocalBranchNames",
            "fetchRemoteTrackingBranch origin feature",
            "setBranchUpstream origin feature pr-7/feature",
            "switchRef pr-7/feature",
        ]
    );
    let forced = check_out(own_remote, &[], Some(true), &reference).await;
    assert_eq!(
        forced,
        [
            "listLocalBranchNames",
            "fetchRemoteTrackingBranch origin feature",
            "checkout --no-track -B pr-7/feature refs/remotes/origin/feature --",
            "setBranchUpstream origin feature pr-7/feature",
            "switchRef pr-7/feature",
        ]
    );
}

#[tokio::test]
async fn opens_a_pull_request_from_a_fork_over_rest_with_the_body_files_text() {
    let folder = tempfile::tempdir().unwrap();
    let body_file = folder.path().join("body.md");
    std::fs::write(&body_file, "Body").unwrap();
    let server = FakeGitCafe::new(vec![
        fixed(
            "GET /repos/fork/project",
            json!({ "id": "repo_fork", "name": "project", "defaultBranch": "main" }),
        ),
        fixed("POST /repos/team/project/pulls", json!({ "number": 3 })),
    ]);
    provider(&server)
        .create_change_request(CreateChangeRequestInput {
            cwd: "/repo".to_string(),
            target: Some(SourceControlRefSelector {
                ref_name: "main".to_string(),
                owner: None,
                repository: Some("team/project".to_string()),
            }),
            base_ref_name: "main".to_string(),
            head_selector: "fork:feature".to_string(),
            title: "Add a thing".to_string(),
            body_file: body_file.to_str().unwrap().to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        urls(&server),
        [
            "GET git.cafe/repos/fork/project",
            "POST git.cafe/repos/team/project/pulls",
        ]
    );
    assert_eq!(
        *server.last().body(),
        json!({
            "repo": "repo_fork",
            "source": "feature",
            "target": "main",
            "title": "Add a thing",
            "description": "Body",
        })
    );
}

#[tokio::test]
async fn lists_the_pull_requests_whose_head_is_the_one_asked_for() {
    let own = |number: u64| {
        let mut pull = fork_pull(number);
        pull["sourceRepo"] = Value::Null;
        pull
    };
    let server = FakeGitCafe::new(vec![
        route("GET /repos/team/project/pulls", move |request| {
            if request.query("after").is_some() {
                json!({ "items": [fork_pull(8)], "next": "same" })
            } else {
                json!({ "items": [own(7)], "next": "same" })
            }
        }),
        fixed("GET /repos/team/project/pulls/7", own(7)),
        fixed("GET /repos/team/project/pulls/8", fork_pull(8)),
    ]);
    let pulls = provider(&server)
        .list_change_requests(ListChangeRequestsInput {
            cwd: "/repo".to_string(),
            head_selector: "fork:feature".to_string(),
            state: "open".to_string(),
            repository: Some("team/project".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let numbers: Vec<u64> = pulls.iter().map(|pull| pull.number).collect();
    assert_eq!(numbers, [8]);
    assert_eq!(server.sent().len(), 4);
    let listing = &server.sent()[0];
    assert_eq!(listing.query("sourceBranches"), Some("[\"feature\"]"));
    assert_eq!(listing.query("limit"), Some("20"));
    assert_eq!(listing.query("state"), Some("open"));
}

fn admission(state: &str) -> Value {
    json!({ "repoId": "repo_one", "state": state, "owner": "team", "name": "project" })
}

async fn create(routes: Routes) -> Provided<SourceControlRepositoryCloneUrls> {
    let server = FakeGitCafe::new(routes);
    let created = provider(&server)
        .create_repository(CreateRepositoryInput {
            cwd: "/repo".to_string(),
            repository: "team/project".to_string(),
            visibility: "private".to_string(),
        })
        .await;
    let sent = server.sent();
    let body = sent[0].body();
    assert_eq!(body["name"], "project");
    assert_eq!(body["visibility"], "private");
    assert_eq!(body["defaultBranch"], "main");
    created
}

#[tokio::test]
async fn waits_for_a_new_repositorys_admission_and_names_a_blocked_one() {
    let created = create(vec![
        fixed("POST /orgs/team/repos", admission("pending")),
        fixed("GET /orgs/team/admissions/repo_one", admission("complete")),
    ])
    .await;
    assert_eq!(created.unwrap().name_with_owner, "team/project");
    let blocked = create(vec![fixed("POST /orgs/team/repos", admission("blocked"))]).await;
    assert_eq!(
        blocked.unwrap_err().detail,
        "GitCafe repository team/project is blocked. Check it on GitCafe before retrying."
    );
}

#[tokio::test]
async fn shows_a_saved_token_it_cannot_unlock_as_signed_out() {
    let settings = json!({ "sourceControlHosts": { "gitcafe": {
        "token": { "provider": "vault", "reference": "item" },
    } } });
    let credentials = GitCafeCredentials::make(
        Arc::new(FakeHost {
            settings,
            ..FakeHost::default()
        }),
        Arc::new(|input| panic!("unexpected process {}", input.command)),
        HashMap::new(),
        "/server".to_string(),
    );
    let discovery = make_discovery(
        Arc::new(|input| panic!("unexpected process {}", input.command)),
        Arc::new(credentials),
        Arc::new(HostServices {
            platform: "linux".to_string(),
            architecture: "x64".to_string(),
            environment: HashMap::new(),
            resolve_executable: Arc::new(|_, _, _| None),
        }),
    );
    let SourceControlProviderDiscoverySpec::ManagedCli(discovery) = discovery else {
        panic!("expected a managed CLI");
    };
    let item = (discovery.probe)("/repo".to_string()).await;
    assert_eq!(item.status, "missing");
    assert_eq!(
        item.auth.status,
        SourceControlProviderAuthStatus::Unauthenticated
    );
    assert_eq!(item.auth.host.as_deref(), Some("git.cafe"));
}
