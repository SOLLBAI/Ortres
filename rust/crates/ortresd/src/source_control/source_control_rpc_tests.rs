#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::forge::source_control_core::server_driver::SourceControlSignIn;
use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
use crate::project::project_clone_node::test_node::{FakeNode, start};
use crate::server_source_control_provider::{
    ChangeRequest, CheckoutChangeRequestInput, CreateChangeRequestInput, CreateRepositoryInput,
    GetChangeRequestInput, GetDefaultBranchInput, GetRepositoryCloneUrlsInput,
    ListChangeRequestsInput, SourceControlProvider, SourceControlProviderError,
    SourceControlRepositoryCloneUrls,
};
use crate::source_control::test_drivers;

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
        _: CreateRepositoryInput,
    ) -> Answer<SourceControlRepositoryCloneUrls> {
        self.urls()
    }

    fn get_default_branch(&self, _: GetDefaultBranchInput) -> Answer<Option<String>> {
        Box::pin(std::future::pending())
    }

    fn checkout_change_request(&self, _: CheckoutChangeRequestInput) -> Answer<()> {
        Box::pin(std::future::pending())
    }
}

fn accounts() -> SourceControlSignInService {
    let mut entry = test_drivers::entry("github");
    entry.instance.sign_in = Some(SourceControlSignIn {
        start: Arc::new(|_| Box::pin(std::future::pending())),
        wait: Arc::new(|_| Box::pin(std::future::pending())),
        cancel: Arc::new(|_| Box::pin(std::future::pending())),
        sign_out: Arc::new(|_| Box::pin(std::future::pending())),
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
    published: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn path(&self, name: &str) -> std::path::PathBuf {
        self.folder.path().join(name)
    }

    async fn call(&self, method: &str, payload: Value) -> Result<Value, Failure> {
        call(method, payload, &self.rpc).await
    }
}

/// A bare remote, an empty forge in front of it and a checkout of `main` with one commit.
fn fixture() -> Fixture {
    let folder = tempfile::tempdir().expect("tempdir");
    let bare = folder.path().join("bare.git");
    git(folder.path(), &["init", "--quiet", "--bare", "bare.git"]);
    git(folder.path(), &["init", "--quiet", "-b", "main", "work"]);
    let work = folder.path().join("work");
    git(
        &work,
        &["commit", "--quiet", "--allow-empty", "-m", "first"],
    );

    let node = start(|_, _| Exit::Success(Value::Null));
    let definitions = Arc::new(built_in_source_control_definitions().expect("definitions"));
    let publish = Arc::new(HostPublishGit::new(
        "git".to_owned(),
        Arc::new(HostGit::new("git".to_owned(), definitions)),
        Arc::clone(&node.node),
    ));
    let process = Arc::new(ProcessRepositoryGit::new(
        "git".to_owned(),
        publish,
        invalidate_refs(Arc::clone(&node.node), Arc::new(|_| {})),
    ));
    let url = text(&bare);
    let providers: Providers = Arc::new(move |_: &str| Arc::new(Forge { url: url.clone() }) as _);
    let published = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&published);
    let rpc = SourceControlRpc {
        require_settings: Arc::new(|| Ok(())),
        repositories: SourceControlRepositoryService {
            cwd: text(folder.path()),
            home: text(folder.path()),
            git: process,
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
    let missing = text(&fixture.path("nowhere"));
    let failure = fixture
        .call(
            "sourceControl.publishRepository",
            json!({
                "cwd": missing, "provider": "github", "repository": "o/n",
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
    assert_eq!(*fixture.published.lock().unwrap(), [missing]);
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
