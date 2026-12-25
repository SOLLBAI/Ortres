//! The methods over the real tracker, repository service and git, cloning temporary local
//! repositories.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use futures::future::BoxFuture;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::*;
use crate::project::project_clone_git::{ProcessRepositoryGit, PublishGit, TrackedCloneRepository};
use crate::project::project_clone_tracker::{
    CreateProjectInput, OnClonedInput, ProjectCloneCreateError,
};
use crate::source_control::source_control_repository_service::SourceControlRepositoryService;

struct NoPublish;

impl PublishGit for NoPublish {
    fn ensure_remote(
        &self,
        _: String,
        _: String,
        _: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        panic!("cloning does not add remotes")
    }
    fn push_current_branch(
        &self,
        _: String,
        _: String,
    ) -> BoxFuture<'static, Result<String, Value>> {
        panic!("cloning does not push")
    }
    fn status_branch(&self, _: String) -> BoxFuture<'static, Result<Option<String>, Value>> {
        panic!("cloning does not read the branch")
    }
}

/// Creates the project's folder, as the project service does, and reports finished clones.
struct Hooks {
    cloned: mpsc::UnboundedSender<OnClonedInput>,
    refuse: bool,
}

impl ProjectCloneHooks for Hooks {
    fn create_project(
        &self,
        input: CreateProjectInput,
    ) -> BoxFuture<'static, Result<(), ProjectCloneCreateError>> {
        let refuse = self.refuse;
        Box::pin(async move {
            if refuse {
                return Err(ProjectCloneCreateError::Other(
                    "Failed to create clone project.".to_owned(),
                ));
            }
            std::fs::create_dir_all(input.workspace_root).unwrap();
            Ok(())
        })
    }

    fn on_cloned(&self, input: OnClonedInput) -> BoxFuture<'static, Result<(), String>> {
        let _ = self.cloned.send(input);
        Box::pin(async { Ok(()) })
    }
}

struct Fixture {
    temp: tempfile::TempDir,
    tracker: ProjectCloneTracker,
    hooks: Arc<Hooks>,
    cloned: mpsc::UnboundedReceiver<OnClonedInput>,
}

impl Fixture {
    fn new() -> Self {
        Self::refusing(false)
    }

    fn refusing(refuse: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().to_string_lossy().into_owned();
        let git = Arc::new(ProcessRepositoryGit::new(
            "git".to_owned(),
            Arc::new(NoPublish),
            Arc::new(|_| Box::pin(async {})),
        ));
        let service = SourceControlRepositoryService {
            cwd: folder.clone(),
            home: folder,
            git: git.clone(),
            providers: Arc::new(|kind| panic!("no host is asked about {kind}")),
            lfs_poll_interval: Duration::from_secs(2),
        };
        let (cloned_tx, cloned) = mpsc::unbounded_channel();
        Self {
            tracker: ProjectCloneTracker::with_system_clock(Arc::new(TrackedCloneRepository {
                service,
                git,
            })),
            hooks: Arc::new(Hooks {
                cloned: cloned_tx,
                refuse,
            }),
            cloned,
            temp,
        }
    }

    fn path(&self, name: &str) -> String {
        self.temp.path().join(name).to_string_lossy().into_owned()
    }

    async fn call(&self, method: &str, payload: Value) -> Result<Value, Failure> {
        call(method, payload, &self.tracker, self.hooks.clone()).await
    }

    async fn start(&self, remote: &str) -> Result<Value, Failure> {
        self.call(
            "projectClone.start",
            json!({
                "projectId": "p",
                "title": "Copy",
                "createdAt": "2026-12-01T00:00:00.000Z",
                "remoteUrl": remote,
                "destinationPath": self.path("copy"),
            }),
        )
        .await
    }

    async fn action(&self, method: &str) -> bool {
        let answer = self
            .call(method, json!({ "projectId": "p" }))
            .await
            .unwrap();
        answer["applied"].as_bool().unwrap()
    }
}

fn source_repository(path: &str) {
    std::fs::create_dir_all(path).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "T"],
        &["config", "user.email", "t@example.test"],
        &["config", "commit.gpgsign", "false"],
        &["commit", "-q", "--allow-empty", "-m", "init"],
    ] {
        let status = Command::new("git")
            .args(args)
            .current_dir(path)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
}

/// The first event of `events` whose one clone is no longer running.
async fn ended(events: &mut BoxStream<'static, Result<Vec<Value>, Failure>>) -> Value {
    loop {
        let event = events.next().await.unwrap().unwrap();
        if let Some(clone) = event[0].get(0)
            && clone["phase"] != "running"
        {
            return clone.clone();
        }
    }
}

#[tokio::test]
async fn clones_a_local_repository_and_reports_it_to_subscribers() {
    let mut fixture = Fixture::new();
    let source = fixture.path("source");
    source_repository(&source);
    let mut events = subscribe(&fixture.tracker);
    assert_eq!(events.next().await.unwrap().unwrap(), [json!([])]);

    let started = fixture.start(&source).await.unwrap();
    assert_eq!(started["projectId"], "p");
    assert_eq!(started["remoteUrl"], source.as_str());
    assert_eq!(started["repository"], Value::Null);

    let clone = ended(&mut events).await;
    assert_eq!(clone["phase"], "done", "{clone}");
    assert_eq!(clone["percent"], 100);
    for time in ["startedAt", "endedAt"] {
        let text = clone[time].as_str().unwrap();
        assert!(crate::iso::parse(text).is_some(), "{time}: {text:?}");
    }
    let cloned = fixture.cloned.recv().await.unwrap();
    assert_eq!(cloned.project_id, "p");
    assert!(Path::new(&cloned.workspace_root).join(".git").is_dir());
    assert!(!fixture.action("projectClone.cancel").await);
    assert!(!fixture.action("projectClone.retry").await);
}

#[tokio::test]
async fn keeps_gits_explanation_of_a_failed_clone_and_retries_it() {
    let fixture = Fixture::new();
    let source = fixture.path("source");
    let mut events = subscribe(&fixture.tracker);
    fixture.start(&source).await.unwrap();

    let failed = ended(&mut events).await;
    assert_eq!(failed["phase"], "failed");
    // Git's own line about the missing source, which it words differently on Windows.
    let reason = if cfg!(windows) {
        format!("'{source}' does not appear to be a git repository")
    } else {
        format!("repository '{source}' does not exist")
    };
    assert!(
        failed["error"].as_str().unwrap().contains(&reason),
        "{failed}"
    );

    source_repository(&source);
    assert!(fixture.action("projectClone.retry").await);
    let done = ended(&mut events).await;
    assert_eq!(done["phase"], "done", "{done}");
}

#[tokio::test]
async fn cancel_ends_a_running_git_and_removes_what_it_wrote() {
    // A server on this machine that takes the connection and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote = format!("git://{}/repository", listener.local_addr().unwrap());
    let fixture = Fixture::new();
    fixture.start(&remote).await.unwrap();
    let connection = listener.accept().await.unwrap();

    assert!(fixture.action("projectClone.cancel").await);
    drop(connection);
    let clone = fixture.tracker.get("p").unwrap();
    assert_eq!(json!(clone.phase), "cancelled");
    assert!(!Path::new(&fixture.path("copy")).join(".git").exists());
    assert!(!fixture.action("projectClone.cancel").await);
}

#[tokio::test]
async fn deleting_the_project_stops_its_clone_and_removes_what_it_wrote() {
    // A server on this machine that takes the connection and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote = format!("git://{}/repository", listener.local_addr().unwrap());
    let fixture = Fixture::new();
    fixture.start(&remote).await.unwrap();
    let connection = listener.accept().await.unwrap();

    let answer = discard(json!({ "projectId": "p" }), &fixture.tracker).await;
    assert_eq!(answer, Ok(Value::Null));
    drop(connection);
    assert_eq!(fixture.tracker.get("p"), None);
    assert!(!Path::new(&fixture.path("copy")).join(".git").exists());
    let refused = discard(json!({}), &fixture.tracker).await;
    assert_eq!(refused, Err(hand_back()));
}

#[tokio::test]
async fn failures_take_the_shapes_the_contract_names() {
    let fixture = Fixture::refusing(true);
    let Err(Failure::Fail(error)) = fixture.start(&fixture.path("source")).await else {
        panic!("expected a contract error");
    };
    assert_eq!(
        error,
        json!({
            "_tag": "OrchestrationDispatchCommandError",
            "message": "Failed to create clone project.",
        })
    );

    std::fs::create_dir_all(fixture.path("copy")).unwrap();
    std::fs::write(Path::new(&fixture.path("copy")).join("a"), "a").unwrap();
    let Err(Failure::Fail(error)) = fixture.start(&fixture.path("source")).await else {
        panic!("expected a contract error");
    };
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
    assert_eq!(error["operation"], "cloneRepository");
    assert_eq!(error["provider"], "unknown");
}

#[tokio::test]
async fn what_the_schema_would_reject_or_trim_goes_back_to_node() {
    let fixture = Fixture::new();
    for (method, payload) in [
        ("projectClone.cancel", json!({ "projectId": " p" })),
        ("projectClone.retry", json!({})),
        ("projectClone.start", json!({ "projectId": "p" })),
        (
            "projectClone.start",
            json!({
                "projectId": "p", "title": "t", "createdAt": "now",
                "destinationPath": "d", "provider": null,
            }),
        ),
        (
            "projectClone.start",
            json!({
                "projectId": "p", "title": "t", "createdAt": "now",
                "destinationPath": "d", "protocol": "ftp",
            }),
        ),
        ("projectClone.unknown", json!({})),
    ] {
        assert_eq!(
            fixture.call(method, payload).await,
            Err(hand_back()),
            "{method}"
        );
    }
}

#[test]
fn every_method_runs_on_the_main_threads_one_mebibyte_stack() {
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let fixture = Fixture::new();
                    let source = fixture.path("source");
                    let mut events = subscribe(&fixture.tracker);
                    let mut ran = vec!["subscribeProjectClones"];
                    fixture.start(&source).await.unwrap();
                    ran.push("projectClone.start");
                    assert_eq!(ended(&mut events).await["phase"], "failed");
                    source_repository(&source);
                    assert!(fixture.action("projectClone.retry").await);
                    ran.push("projectClone.retry");
                    assert_eq!(ended(&mut events).await["phase"], "done");
                    assert!(!fixture.action("projectClone.cancel").await);
                    ran.push("projectClone.cancel");
                    let gone = discard(json!({ "projectId": "p" }), &fixture.tracker).await;
                    assert_eq!(gone, Ok(Value::Null));
                    for (method, _) in METHODS {
                        assert!(ran.contains(&method), "{method} was not run");
                    }
                });
        })
        .unwrap()
        .join()
        .unwrap();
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
