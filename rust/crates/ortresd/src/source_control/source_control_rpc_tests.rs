#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;
use crate::forge::source_control_core::server_driver::SourceControlSignIn;
use crate::forge::source_control_core::server_source_control_rate_limit;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::forge::source_control_github::server_driver as github;
use crate::forge::source_control_github::server_git_hub_app_access::GitHubAppAccess;
use crate::forge::source_control_github::server_git_hub_rest::{self, HttpClient, HttpResponse};
use crate::project::project_clone_node::test_node::{FakeNode, died, start};
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    ListChangeRequestsInput, SourceControlProvider, SourceControlProviderError,
    SourceControlRepositoryCloneUrls,
};
use crate::source_control::source_control_repository_service::{GitCommand, RepositoryGit};
use crate::source_control::test_drivers;
use crate::source_control::test_host::{ProbeHost, output};
use futures::StreamExt as _;
use ortres_shared::feature_flags::{FeatureFlagValues, FeatureFlags};

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(output.status.success(), "git {args:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A forge whose every repository is one bare folder.
struct Forge {
    url: String,
    created: Arc<Mutex<Vec<String>>>,
}

type Answer<T> = BoxFuture<'static, Result<T, SourceControlProviderError>>;

impl Forge {
    fn urls(&self) -> Answer<SourceControlRepositoryCloneUrls> {
        let urls = SourceControlRepositoryCloneUrls {
            name_with_owner: "o/n".to_owned(),
            url: self.url.clone(),
            ssh_url: self.url.clone(),
        };
        Box::pin(async move { Ok(urls) })
    }
}

impl SourceControlProvider for Forge {
    fn kind(&self) -> &str {
        "github"
    }

    fn list_change_requests(&self, _: ListChangeRequestsInput) -> Answer<Vec<ChangeRequest>> {
        Box::pin(std::future::pending())
    }

    fn get_change_request(&self, _: GetChangeRequestInput) -> Answer<ChangeRequest> {
        Box::pin(std::future::pending())
    }

    fn create_change_request(&self, _: CreateChangeRequestInput) -> Answer<()> {
        Box::pin(std::future::pending())
    }

    fn get_repository_clone_urls(
        &self,
        _: GetRepositoryCloneUrlsInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        self.urls()
    }

    fn create_repository(
        &self,
        input: CreateRepositoryInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        self.created.lock().unwrap().push(input.repository);
        self.urls()
    }

    fn get_default_branch(&self, _: GetDefaultBranchInput) -> Answer<Option<String>> {
        Box::pin(std::future::pending())
    }

    fn checkout_change_request(&self, _: CheckoutChangeRequestInput) -> Answer<()> {
        Box::pin(std::future::pending())
    }
}

/// Every command works at once but the push, which tells it started and never ends.
struct StuckPush(Arc<Notify>);

impl RepositoryGit for StuckPush {
    fn execute(&self, _: GitCommand) -> BoxFuture<'static, Result<(), Value>> {
        Box::pin(async { Ok(()) })
    }

    fn invalidate_refs(&self, _: String) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn ensure_remote(
        &self,
        _: String,
        preferred_name: String,
        _: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        Box::pin(async { Ok(preferred_name) })
    }

    fn push_current_branch(
        &self,
        _: String,
        _: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        let started = Arc::clone(&self.0);
        Box::pin(async move {
            started.notify_one();
            std::future::pending().await
        })
    }

    fn status_branch(&self, _: String) -> BoxFuture<'static, Result<Option<String>, Value>> {
        Box::pin(async { Ok(None) })
    }
}

fn accounts() -> SourceControlSignInService {
    let mut entry = test_drivers::entry("github");
    let refused = || json!({ "_tag": "SourceControlSignInError" });
    entry.instance.sign_in = Some(SourceControlSignIn {
        start: Arc::new(move |_| Box::pin(std::future::ready(Err(refused())))),
        wait: Arc::new(move |_| Box::pin(std::future::ready(Err(refused())))),
        cancel: Arc::new(move |_| Box::pin(std::future::ready(Err(refused())))),
        sign_out: Arc::new(move |_| Box::pin(std::future::ready(Err(refused())))),
        access: Arc::new(|_, _| Box::pin(std::future::ready(Ok(json!("covered"))))),
        repositories: Some(Arc::new(|host| {
            Box::pin(std::future::ready(Err(json!({
                "_tag": "SourceControlSignInError",
                "host": host,
            }))))
        })),
    });
    entry.instance.is_repository_starred =
        Some(Arc::new(|_, _| Box::pin(std::future::ready(Ok(true)))));
    entry.instance.star_repository = Some(Arc::new(|_, _| {
        Box::pin(std::future::ready(Err("the forge broke".to_owned())))
    }));
    SourceControlSignInService::new(vec![entry].into())
}

struct Fixture {
    folder: tempfile::TempDir,
    node: FakeNode,
    rpc: SourceControlRpc,
    created: Arc<Mutex<Vec<String>>>,
    published: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn path(&self, name: &str) -> std::path::PathBuf {
        self.folder.path().join(name)
    }

    async fn call(&self, method: &str, payload: Value) -> Result<Value, Failure> {
        call(method, payload, &self.rpc).await
    }

    fn publish_input(&self, checkout: &str) -> Value {
        json!({
            "cwd": text(&self.path(checkout)), "provider": "github", "repository": "o/n",
            "visibility": "private",
        })
    }
}

/// A bare remote, an empty forge in front of it and a checkout of `main` with one commit.
fn fixture() -> Fixture {
    fixture_with(start(|_, _| Exit::Success(Value::Null)))
}

fn repository_git(git: &str, node: &FakeNode) -> Arc<dyn RepositoryGit> {
    let definitions = Arc::new(built_in_source_control_definitions().expect("definitions"));
    let publish = Arc::new(HostPublishGit::new(
        git.to_owned(),
        Arc::new(HostGit::new(git.to_owned(), definitions)),
        Arc::clone(&node.node),
    ));
    Arc::new(ProcessRepositoryGit::new(
        git.to_owned(),
        publish,
        invalidate_refs(Arc::clone(&node.node), Arc::new(|_| {})),
    ))
}

fn fixture_with(node: FakeNode) -> Fixture {
    let folder = tempfile::tempdir().expect("tempdir");
    let bare = folder.path().join("bare.git");
    git(folder.path(), &["init", "--quiet", "--bare", "bare.git"]);
    git(folder.path(), &["init", "--quiet", "-b", "main", "work"]);
    let work = folder.path().join("work");
    git(
        &work,
        &["commit", "--quiet", "--allow-empty", "-m", "first"],
    );

    let url = text(&bare);
    let created = Arc::new(Mutex::new(Vec::new()));
    let forge = Arc::clone(&created);
    let providers: Providers = Arc::new(move |_: &str| {
        Arc::new(Forge {
            url: url.clone(),
            created: Arc::clone(&forge),
        }) as _
    });
    let published = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&published);
    let rpc = SourceControlRpc {
        node: Arc::clone(&node.node),
        require_settings: Arc::new(|| Ok(())),
        require_sign_in: Arc::new(|| Ok(())),
        repositories: SourceControlRepositoryService {
            cwd: text(folder.path()),
            home: text(folder.path()),
            git: repository_git("git", &node),
            providers,
            lfs_poll_interval: Duration::from_secs(2),
        },
        accounts: accounts(),
        published: Arc::new(move |cwd| {
            let log = Arc::clone(&log);
            Box::pin(async move { log.lock().unwrap().push(cwd) })
        }),
    };
    Fixture {
        folder,
        node,
        rpc,
        created,
        published,
    }
}

fn account() -> Value {
    json!({ "provider": "github", "host": "github.com", "repository": "o/n" })
}

#[tokio::test]
async fn looks_up_a_repository() {
    let fixture = fixture();
    let found = fixture
        .call(
            "sourceControl.lookupRepository",
            json!({ "provider": "github", "repository": "o/n" }),
        )
        .await
        .expect("found");
    assert_eq!(found["provider"], "github");
    assert_eq!(found["nameWithOwner"], "o/n");
}

#[tokio::test]
async fn publishes_the_checkout_and_refreshes_it() {
    let fixture = fixture();
    let work = text(&fixture.path("work"));
    let published = fixture
        .call(
            "sourceControl.publishRepository",
            json!({
                "cwd": work, "provider": "github", "repository": "o/n",
                "visibility": "private",
            }),
        )
        .await
        .expect("published");
    assert_eq!(published["status"], "pushed");
    assert_eq!(published["branch"], "main");
    assert_eq!(published["remoteName"], "origin");
    git(&fixture.path("bare.git"), &["rev-parse", "refs/heads/main"]);
    assert_eq!(*fixture.published.lock().unwrap(), [work]);
    assert!(
        fixture
            .node
            .asked()
            .iter()
            .any(|(_, payload)| payload["lock"] == "config")
    );
}

#[tokio::test]
async fn a_failed_publish_is_still_refreshed() {
    let fixture = fixture();
    let no_repository = text(fixture.folder.path());
    let failure = fixture
        .call(
            "sourceControl.publishRepository",
            json!({
                "cwd": no_repository, "provider": "github", "repository": "o/n",
                "visibility": "private",
            }),
        )
        .await
        .expect_err("no checkout");
    let Failure::Fail(error) = failure else {
        panic!("expected a contract error");
    };
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
    assert_eq!(error["operation"], "publishRepository");
    assert_eq!(error["cause"]["name"], "GitCommandError");
    assert_eq!(
        error["cause"].as_object().map(serde_json::Map::len),
        Some(2)
    );
    assert!(
        error["cause"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("Git command failed in "))
    );
    assert_eq!(*fixture.published.lock().unwrap(), [no_repository]);
}

#[tokio::test]
async fn a_publish_ortresd_has_no_git_for_creates_nothing() {
    let mut fixture = fixture();
    fixture.rpc.repositories.git = repository_git("ortres-no-such-git", &fixture.node);
    let answer = fixture
        .call(
            "sourceControl.publishRepository",
            fixture.publish_input("work"),
        )
        .await;
    let Err(Failure::Fail(error)) = answer else {
        panic!("{answer:?}");
    };
    let detail = "This folder is not a Git repository that can be published.";
    assert_eq!(error["detail"], detail);
    assert!(fixture.created.lock().unwrap().is_empty());
    assert!(fixture.published.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_publish_no_lock_is_given_for_creates_nothing() {
    let refused = fixture_with(start(|_, _| died()));
    let mut gone = fixture();
    gone.rpc.node = Arc::default();
    for fixture in [refused, gone] {
        let answer = fixture
            .call(
                "sourceControl.publishRepository",
                fixture.publish_input("work"),
            )
            .await;
        let Err(Failure::Fail(error)) = answer else {
            panic!("{answer:?}");
        };
        let detail = "This folder is not a Git repository that can be published.";
        assert_eq!(error["detail"], detail);
        assert!(fixture.created.lock().unwrap().is_empty());
        assert_eq!(git(&fixture.path("work"), &["remote"]), "");
        assert!(fixture.published.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn node_drops_its_refs_after_the_push_and_before_the_refresh() {
    let mut fixture = fixture();
    let hooks = NodeProjectCloneHooks::new(
        Arc::clone(&fixture.node.node),
        Arc::new(|_| Box::pin(async {})),
    );
    fixture.rpc.published = Arc::new(move |cwd| {
        let hooks = hooks.clone();
        Box::pin(async move { hooks.published(cwd).await })
    });
    fixture
        .call(
            "sourceControl.publishRepository",
            fixture.publish_input("work"),
        )
        .await
        .expect("published");
    let asked = fixture.node.asked();
    let (first, lease) = &asked[0];
    assert_eq!(
        (first.as_str(), &lease["lock"]),
        ("vcsWriteLease", &json!("repository"))
    );
    let [.., (released, given_back), (refreshed, cwd)] = asked.as_slice() else {
        panic!("{asked:?}");
    };
    assert_eq!(released, "vcsWriteRelease");
    assert_eq!(given_back["leaseId"], lease["leaseId"]);
    assert_eq!(refreshed, "sourceControlPublished");
    assert_eq!(*cwd, json!({ "cwd": text(&fixture.path("work")) }));
}

#[tokio::test]
async fn a_refresh_the_caller_leaves_still_ends() {
    let mut fixture = fixture();
    let (started, go_on, ended) = (
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    );
    let gates = (Arc::clone(&started), Arc::clone(&go_on), Arc::clone(&ended));
    fixture.rpc.published = Arc::new(move |_| {
        let (started, go_on, ended) = gates.clone();
        Box::pin(async move {
            started.notify_one();
            go_on.notified().await;
            ended.notify_one();
        })
    });
    {
        let publish = fixture.call(
            "sourceControl.publishRepository",
            fixture.publish_input("work"),
        );
        tokio::select! {
            _ = publish => panic!("the publish waits for its refresh"),
            () = started.notified() => {}
        }
    }
    go_on.notify_one();
    let waited = tokio::time::timeout(Duration::from_secs(20), ended.notified()).await;
    assert!(waited.is_ok());
}

#[tokio::test]
async fn an_interrupted_publish_is_still_refreshed() {
    let mut fixture = fixture();
    let refreshed = Arc::new(Notify::new());
    let told = Arc::clone(&refreshed);
    fixture.rpc.published = Arc::new(move |_| {
        let told = Arc::clone(&told);
        Box::pin(async move { told.notify_one() })
    });
    let pushing = Arc::new(Notify::new());
    fixture.rpc.repositories.git = Arc::new(StuckPush(Arc::clone(&pushing)));
    {
        let publish = fixture.call(
            "sourceControl.publishRepository",
            fixture.publish_input("work"),
        );
        tokio::select! {
            _ = publish => panic!("the push never ends"),
            () = pushing.notified() => {}
        }
    }
    let waited = tokio::time::timeout(Duration::from_secs(20), refreshed.notified()).await;
    assert!(waited.is_ok());
}

#[test]
fn sends_a_cause_as_the_errors_name_and_message() {
    let git = json!({
        "_tag": "GitCommandError", "operation": "GitVcsDriver.push", "command": "git",
        "cwd": "/work", "detail": "Rejected.", "reason": "authentication_failed",
    });
    let told = "Git command failed in GitVcsDriver.push (/work): Rejected. (authentication_failed)";
    let provider = json!({
        "provider": "github", "operation": "createRepository", "cwd": "/work",
        "detail": "Not signed in.",
    });
    for (cause, name, message) in [
        (git.clone(), "GitCommandError", told),
        (Value::String(git.to_string()), "GitCommandError", told),
        (
            provider,
            "SourceControlProviderError",
            "Source control provider github failed in createRepository: Not signed in.",
        ),
        (
            json!("Access is denied."),
            "PlatformError",
            "Access is denied.",
        ),
    ] {
        assert_eq!(
            cause_defect(&cause),
            json!({ "name": name, "message": message })
        );
    }
}

#[tokio::test]
async fn clones_a_repository_from_its_url() {
    let fixture = fixture();
    let destination = text(&fixture.path("copy"));
    let cloned = fixture
        .call(
            "sourceControl.cloneRepository",
            json!({
                "remoteUrl": text(&fixture.path("work")),
                "destinationPath": destination,
            }),
        )
        .await
        .expect("cloned");
    assert_eq!(cloned["repository"], Value::Null);
    assert!(fixture.path("copy").join(".git").exists());
}

#[tokio::test]
async fn a_clone_without_a_source_is_the_contract_error() {
    let fixture = fixture();
    let failure = fixture
        .call(
            "sourceControl.cloneRepository",
            json!({ "destinationPath": text(&fixture.path("copy")) }),
        )
        .await
        .expect_err("no source");
    let Failure::Fail(error) = failure else {
        panic!("expected a contract error");
    };
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
}

#[tokio::test]
async fn answers_the_account_methods_through_the_hosts_sign_in() {
    let fixture = fixture();
    assert_eq!(
        fixture
            .call("sourceControl.appAccess", account())
            .await
            .expect("access"),
        json!({ "status": "covered" })
    );
    assert_eq!(
        fixture
            .call("sourceControl.starred", account())
            .await
            .expect("starred"),
        json!(true)
    );
    let refused = fixture
        .call(
            "sourceControl.appRepositories",
            json!({ "provider": "github", "host": "github.com" }),
        )
        .await;
    assert_eq!(
        refused,
        Err(Failure::Fail(
            json!({ "_tag": "SourceControlSignInError", "host": "github.com" })
        ))
    );
    let broken = fixture.call("sourceControl.star", account()).await;
    assert!(matches!(broken, Err(Failure::Die(_))));
}

#[tokio::test]
async fn hands_back_what_the_schema_would_reject() {
    let fixture = fixture();
    for payload in [
        json!({ "provider": "github", "repository": " o/n" }),
        json!({ "provider": "GitHub", "repository": "o/n" }),
        json!({ "provider": "github", "repository": "o/n", "cwd": null }),
    ] {
        let answer = fixture
            .call("sourceControl.lookupRepository", payload)
            .await;
        assert_eq!(answer, Err(hand_back()));
    }
}

#[tokio::test]
async fn starts_nothing_while_only_node_can_answer_for_the_settings() {
    let mut fixture = fixture();
    fixture.rpc.require_settings = Arc::new(|| Err(hand_back()));
    fixture.rpc.require_sign_in = Arc::new(|| Err(hand_back()));
    let work = text(&fixture.path("work"));
    let copy = text(&fixture.path("copy"));
    for (method, _) in METHODS {
        let payload = match method {
            "sourceControl.publishRepository" => json!({
                "cwd": work, "provider": "github", "repository": "o/n",
                "visibility": "private",
            }),
            "sourceControl.cloneRepository" => {
                json!({ "remoteUrl": work, "destinationPath": copy })
            }
            _ => account(),
        };
        let answer = fixture.call(method, payload).await;
        assert_eq!(answer, Err(hand_back()), "{method}");
    }
    let repositories = Arc::new(fixture.rpc.repositories.clone());
    let clones = ProjectCloneTracker::with_system_clock(repositories);
    let refresh: Refresh = Arc::new(|_| Box::pin(async {}));
    let hooks = Arc::new(NodeProjectCloneHooks::new(
        Arc::clone(&fixture.node.node),
        refresh,
    ));
    let started = clone_call(
        "projectClone.start",
        json!({
            "projectId": "p",
            "title": "Copy",
            "createdAt": "2026-12-01T00:00:00.000Z",
            "remoteUrl": work,
            "destinationPath": copy,
        }),
        &fixture.rpc,
        &clones,
        hooks,
    )
    .await;
    assert_eq!(started, Err(hand_back()));
    assert!(clones.list().is_empty());
    assert!(fixture.node.asked().is_empty());
    assert!(fixture.published.lock().unwrap().is_empty());
    assert!(!fixture.path("copy").exists());
    assert_eq!(git(&fixture.path("bare.git"), &["for-each-ref"]), "");
    assert_eq!(git(&fixture.path("work"), &["remote"]), "");
}

#[test]
fn every_method_runs_on_the_main_threads_one_mebibyte_stack() {
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(async {
                    let fixture = fixture();
                    let work = text(&fixture.path("work"));
                    for (method, _) in METHODS {
                        let payload = match method {
                            "sourceControl.publishRepository" => json!({
                                "cwd": work, "provider": "github", "repository": "o/n",
                                "visibility": "private",
                            }),
                            "sourceControl.cloneRepository" => json!({
                                "remoteUrl": work,
                                "destinationPath": text(&fixture.path("copy")),
                            }),
                            _ => account(),
                        };
                        let answer = fixture.call(method, payload).await;
                        assert_ne!(answer, Err(hand_back()), "{method}");
                    }
                });
        })
        .expect("thread")
        .join()
        .expect("every method");
}

#[test]
fn every_method_names_a_scope_the_server_grants() {
    for (method, scope) in METHODS {
        assert_eq!(
            crate::rpc_scopes::RPC_REQUIRED_SCOPES
                .iter()
                .find(|(name, _)| *name == method)
                .map(|(_, scope)| *scope),
            Some(scope),
            "{method}"
        );
    }
}

/// GitHub's app sign-in as `production` mounts it, over a settings file Node would write and a
/// fake GitHub.
async fn github_accounts(
    client_id: Option<&str>,
    node: Arc<NodeCalls>,
    settings: Arc<Mutex<Value>>,
) -> SourceControlSignInService {
    let mut host = ProbeHost::versions(|_| None);
    // `gh config get http_unix_socket` names no socket.
    host.run = Arc::new(|_| Box::pin(std::future::ready(Ok(output(String::new())))));
    host.settings = settings;
    let http: HttpClient = Arc::new(|request| {
        let body = match request.url.as_str() {
            "https://github.com/login/device/code" => json!({
                "device_code": "device-1",
                "user_code": "ABCD-1234",
                "verification_uri": "https://github.com/login/device",
                "expires_in": 900,
                "interval": 0,
            }),
            "https://github.com/login/oauth/access_token" => {
                json!({ "access_token": "placeholder" })
            }
            "https://api.github.com/user" => json!({ "login": "octocat" }),
            url => panic!("unexpected request: {url}"),
        };
        let response = HttpResponse {
            status: 200,
            headers: Default::default(),
            body: futures::stream::iter([Ok(body.to_string().into_bytes())]).boxed(),
        };
        Box::pin(std::future::ready(Ok(response)))
    });
    let github = server_git_hub_rest::layer_over(
        http,
        node,
        Arc::new(host),
        Arc::new(server_source_control_rate_limit::make()),
        FeatureFlags(FeatureFlagValues {
            secret_providers: false,
            tanstack_source: false,
            github_app_client_id: client_id.map(str::to_owned),
        }),
        Default::default(),
        "/".to_owned(),
    )
    .await;
    let access = Arc::new(GitHubAppAccess::make(
        github.rest,
        Arc::clone(&github.app_sign_in),
    ));
    let mut entry = test_drivers::entry("github");
    entry.instance.sign_in = Some(github::make_sign_in(github.app_sign_in, access));
    let others = ["gitlab", "bitbucket"].map(test_drivers::entry);
    let drivers: Vec<_> = std::iter::once(entry).chain(others).collect();
    SourceControlSignInService::new(drivers.into())
}

/// What Node's answer to a case was: `{}` for a method without a result.
fn node_exit(answer: Result<Value, Failure>) -> Value {
    match answer {
        Ok(Value::Null) => json!({}),
        Ok(value) => json!({ "ok": value }),
        Err(Failure::Fail(error)) => json!({ "err": { "_id": "Cause", "reasons": [
            { "_tag": "Fail", "error": error }
        ] } }),
        Err(Failure::Die(defect)) => panic!("a defect: {defect}"),
    }
}

#[tokio::test]
async fn signs_in_and_out_like_node_in_the_recorded_cases() {
    let node = start(|_, _| Exit::Success(Value::Null));
    let settings = Arc::new(Mutex::new(json!({})));
    let mut fixture = fixture();
    let app_on = github_accounts(
        Some("Iv-test-client"),
        Arc::clone(&node.node),
        Arc::clone(&settings),
    )
    .await;
    let app_off = github_accounts(None, Arc::clone(&node.node), settings).await;
    let recording = include_str!("../../../../fixtures/golden/sourceControl.signIn/node.ndjson");
    let cases: Vec<Value> = recording
        .lines()
        .map(|line| serde_json::from_str(line).expect("case"))
        .collect();
    assert_eq!(cases.len(), 14);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        fixture.rpc.accounts = if name.contains("app_off") {
            app_off.clone()
        } else {
            app_on.clone()
        };
        let method = case["method"].as_str().expect("method");
        let answer = fixture.call(method, case["payload"].clone()).await;
        assert_eq!(node_exit(answer), case["exit"], "{name}");
    }
}

#[tokio::test]
async fn a_sign_in_is_saved_by_node_and_names_its_account() {
    let settings = Arc::new(Mutex::new(json!({})));
    let file = Arc::clone(&settings);
    let node = start(move |tag, payload| {
        assert_eq!(tag, "githubAppSaveSignIn");
        let session = payload["session"].as_str();
        *file.lock().unwrap() = session.map_or_else(
            || json!({}),
            |session| {
                json!({ "sourceControlHosts": { "github": {
                    "signIns": { "github.com": session }
                } } })
            },
        );
        Exit::Success(Value::Null)
    });
    let mut fixture = fixture();
    fixture.rpc.accounts = github_accounts(
        Some("Iv-test-client"),
        Arc::clone(&node.node),
        Arc::clone(&settings),
    )
    .await;
    // Node would trim the host: the flow is the same one whichever way it is written.
    let written = json!({ "provider": "github", "host": " GitHub.com " });
    let plain = json!({ "provider": "github", "host": "github.com" });

    let prompt = fixture
        .call("sourceControl.signInStart", written)
        .await
        .expect("started");
    assert_eq!(prompt["userCode"], "ABCD-1234");
    assert!(prompt["expiresAt"].is_u64(), "{prompt}");
    let signed_in = fixture
        .call("sourceControl.signInWait", plain.clone())
        .await
        .expect("signed in");
    assert_eq!(signed_in, json!({ "account": "octocat" }));
    fixture
        .call("sourceControl.signOut", plain)
        .await
        .expect("signed out");
    assert_eq!(*settings.lock().unwrap(), json!({}));
    assert_eq!(node.asked().len(), 2);
}

#[tokio::test]
async fn sign_in_hands_back_only_what_node_refuses_to_decode() {
    let mut fixture = fixture();
    // Unreadable settings hand the other methods to Node, never half of a sign-in.
    fixture.rpc.require_settings = Arc::new(|| Err(hand_back()));
    for payload in [
        json!({ "provider": "github", "host": " " }),
        json!({ "provider": "GitHub", "host": "github.com" }),
        json!({ "provider": "github" }),
    ] {
        let answer = fixture.call("sourceControl.signInWait", payload).await;
        assert_eq!(answer, Err(hand_back()));
    }
    fixture.rpc.require_sign_in = Arc::new(|| Err(hand_back()));
    let valid = json!({ "provider": "github", "host": "github.com" });
    let answer = fixture.call("sourceControl.signOut", valid).await;
    assert_eq!(answer, Err(hand_back()));
}
