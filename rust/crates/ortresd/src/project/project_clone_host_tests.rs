//! The clones of this run, over the services ortresd builds in production and temporary local
//! repositories.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use futures::StreamExt as _;
use ortres_protocol::Router;
use ortres_protocol::{CauseReason, Exit, FromServer, Session};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::project::project_clone_node::test_node::{self, FakeNode};
use crate::project::project_clone_rpc::METHODS;
use crate::project::project_clone_rpc::subscribe;
use crate::project::project_clone_rpc::tests::source_repository;
use crate::source_control::source_control_rpc::{SourceControlStateInputs, production};
use crate::source_control::source_control_services;

pub(crate) struct Fixture {
    temp: tempfile::TempDir,
    pub(crate) clones: &'static ProjectClones,
    node: FakeNode,
}

/// Node, which creates each project with its folder, one for each folder, and records finished
/// clones.
fn node() -> FakeNode {
    let projects = std::sync::Mutex::new(HashMap::<String, Value>::new());
    test_node::start(move |tag, payload| {
        if tag != "projectCloneCreate" {
            return Exit::Success(Value::Null);
        }
        let root = payload["workspaceRoot"].as_str().unwrap();
        let mut projects = projects.lock().unwrap();
        if let Some(owner) = projects
            .get(root)
            .filter(|owner| **owner != payload["projectId"])
        {
            return Exit::Success(json!({ "status": "conflict", "conflictingProjectId": owner }));
        }
        projects.insert(root.to_owned(), payload["projectId"].clone());
        std::fs::create_dir_all(root).unwrap();
        Exit::Success(json!({ "status": "created" }))
    })
}

impl Fixture {
    pub(crate) fn undecided() -> Self {
        Self {
            temp: tempfile::tempdir().unwrap(),
            clones: Box::leak(Box::new(ProjectClones::new())),
            node: node(),
        }
    }

    pub(crate) async fn here() -> Self {
        let fixture = Self::undecided();
        let folder = fixture.temp.path();
        let path = folder.to_string_lossy().into_owned();
        let inputs = SourceControlStateInputs {
            node: Arc::clone(&fixture.node.node),
            vcs: Arc::default(),
            git: "git".to_owned(),
            cwd: path.clone(),
            home: path,
        };
        let services = source_control_services::tests::services(folder).await;
        let state = production(services, inputs).await.unwrap();
        fixture.clones.settle(Some(Arc::new(state)));
        fixture
    }

    pub(crate) fn path(&self, name: &str) -> String {
        self.temp.path().join(name).to_string_lossy().into_owned()
    }

    /// A bare repository with one file in one commit.
    pub(crate) fn bare_repository(&self, name: &str) {
        let (work, bare) = (self.path("work"), self.path(name));
        source_repository(&work);
        std::fs::write(Path::new(&work).join("a.txt"), "one\n").unwrap();
        for args in [
            &["-C", &work, "add", "."][..],
            &["-C", &work, "commit", "-q", "-m", "x"],
            &["clone", "-q", "--bare", &work, &bare],
        ] {
            let status = std::process::Command::new("git").args(args).status();
            assert!(status.unwrap().success(), "git {args:?}");
        }
    }

    /// A client with every scope the four methods ask for.
    pub(crate) fn client(&self) -> Session {
        let scopes = METHODS.iter().map(|(_, scope)| (*scope).to_owned());
        let scopes = Arc::new(scopes.collect());
        let state = self.clones.source_control().unwrap();
        let router = crate::methods::with_project_clones(Router::new(), &scopes, Some(&state));
        Session::new(Arc::new(router), Vec::new())
    }

    async fn start(&self, remote: &str) -> Exit {
        let input = json!({
            "projectId": "p", "title": "Copy", "createdAt": "2026-12-01T00:00:00.000Z",
            "remoteUrl": remote, "destinationPath": self.path("copy"),
        });
        let mut client = self.client();
        client.handle_value(&request("projectClone.start", &input));
        match client.next().await {
            FromServer::Exit { exit, .. } => exit,
            other => panic!("the start did not end: {other:?}"),
        }
    }

    async fn discard(&self) {
        self.clones.discard("p").await;
    }

    fn phase(&self) -> Value {
        let clone = self.clones.snapshot("p").unwrap();
        clone.map_or(Value::Null, |clone| json!(clone.phase))
    }
}

fn request(tag: &str, payload: &Value) -> Value {
    json!({ "_tag": "Request", "id": tag, "tag": tag, "payload": payload, "headers": [] })
}

/// A git server on this machine that takes the connection and never answers.
pub(crate) async fn silent_host() -> (tokio::net::TcpListener, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote = format!("git://{}/repository", listener.local_addr().unwrap());
    (listener, remote)
}

#[tokio::test]
async fn deleting_the_project_stops_its_clone_and_removes_what_it_wrote() {
    let fixture = Fixture::here().await;
    let (listener, remote) = silent_host().await;
    assert!(matches!(fixture.start(&remote).await, Exit::Success(_)));
    let connection = listener.accept().await.unwrap();
    assert_eq!(fixture.phase(), "running");
    fixture.discard().await;
    drop(connection);
    assert_eq!(fixture.phase(), Value::Null);
    assert!(!Path::new(&fixture.path("copy")).join(".git").exists());
}

#[tokio::test]
async fn closing_waits_for_git_and_starts_nothing_more() {
    let fixture = Fixture::here().await;
    let (listener, remote) = silent_host().await;
    assert!(matches!(fixture.start(&remote).await, Exit::Success(_)));
    let connection = listener.accept().await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), fixture.clones.close())
        .await
        .unwrap();
    drop(connection);
    // Git removes what it wrote when it is told to end. Windows can only kill it, and the retry
    // removes the rest.
    if cfg!(not(windows)) {
        assert!(!Path::new(&fixture.path("copy")).join(".git").exists());
    }
    // It starts nothing more.
    fixture.start(&remote).await;
    assert_ne!(fixture.phase(), "running");
    // Nothing to stop.
    Fixture::undecided().clones.close().await;
}

#[tokio::test]
async fn a_second_start_of_a_project_is_refused() {
    let fixture = Fixture::here().await;
    let (listener, remote) = silent_host().await;
    assert!(matches!(fixture.start(&remote).await, Exit::Success(_)));
    let connection = listener.accept().await.unwrap();
    let Exit::Failure(reasons) = fixture.start(&remote).await else {
        panic!("started twice");
    };
    let [CauseReason::Fail(error)] = &reasons[..] else {
        panic!("{reasons:?}");
    };
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
    fixture.discard().await;
    drop(connection);
}

fn recorded(name: &str) -> String {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/projectClones");
    std::fs::read_to_string(folder.join(name)).unwrap()
}

/// What differs between two runs: the time, how often git reported progress, and the separator of
/// a path.
fn settled(value: Value) -> Value {
    match value {
        Value::String(text) if text.contains("<ROOT>") => json!(text.replace('\\', "/")),
        Value::Array(items) => items.into_iter().map(settled).collect(),
        Value::Object(fields) => (fields.into_iter())
            .map(|(name, value)| match name.as_str() {
                "startedAt" | "endedAt" if value.is_string() => (name, json!("<TIME>")),
                "sequence" if value.is_u64() => (name, json!("<COUNT>")),
                // Git words the missing repository differently on Windows.
                "error" if cfg!(windows) && value.is_string() => (name, json!("<GIT>")),
                _ => (name, settled(value)),
            })
            .collect(),
        other => other,
    }
}

/// Replays rust/fixtures/golden/projectClones over the production services.
#[tokio::test]
async fn answers_clients_as_node_did() {
    let fixture = Fixture::here().await;
    let root = fixture.path("");
    let root = root.trim_end_matches(['/', '\\']);
    fixture.bare_repository("files/owner/ok.git");
    let (listener, remote) = silent_host().await;
    let port = listener.local_addr().unwrap().port().to_string();
    let place = |payload: &Value| {
        let mut payload = payload.clone();
        for value in payload.as_object_mut().unwrap().values_mut() {
            let text = value.as_str().unwrap();
            *value = json!(text.replace("<ROOT>", root).replace("<PORT>", &port));
        }
        payload
    };
    fn redact(value: Value, from: &str, to: &str) -> Value {
        match value {
            Value::String(text) => json!(text.replace(from, to)),
            Value::Array(items) => (items.into_iter())
                .map(|item| redact(item, from, to))
                .collect(),
            Value::Object(fields) => (fields.into_iter())
                .map(|(name, value)| (name, redact(value, from, to)))
                .collect(),
            other => other,
        }
    }
    assert!(remote.contains(&port));

    let cases: Vec<Value> = serde_json::from_str(&recorded("cases.json")).unwrap();
    let answers: Vec<Value> = (recorded("node.ndjson").lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), answers.len());
    let state = fixture.clones.source_control().unwrap();
    let mut connections = Vec::new();
    let mut compared = HashMap::<&str, usize>::new();
    for (case, node) in cases.iter().zip(&answers) {
        let name = case["name"].as_str().unwrap();
        assert_eq!(node["name"], name);
        for (id, phase) in case["waitFor"].as_object().into_iter().flatten() {
            let mut events = subscribe(&state.clones);
            while state.clones.get(id).map(|clone| json!(clone.phase)) != Some(phase.clone()) {
                events.next().await.unwrap().unwrap();
            }
            if phase == "running" {
                connections.push(listener.accept().await.unwrap());
            }
        }
        let method = case["method"].as_str().unwrap();
        let request = request(method, &place(&case["payload"]));
        let mut client = fixture.client();
        assert!(crate::methods::is_local(&request, &client), "{name}");
        client.handle_value(&request);
        let answer = match client.next().await {
            FromServer::Chunk { values, .. } => json!({ "ok": { "chunks": values } }),
            FromServer::Exit { exit, .. } => {
                let exit = exit.encode();
                match exit["_tag"].as_str() {
                    Some("Success") => json!({ "ok": exit["value"] }),
                    _ => json!({ "err": exit["cause"] }),
                }
            }
            other => panic!("{name}: {other:?}"),
        };
        let answer = redact(
            redact(answer, root, "<ROOT>"),
            &format!(":{port}"),
            ":<PORT>",
        );
        assert_eq!(settled(answer), settled(node["exit"].clone()), "{name}");
        *compared.entry(method).or_default() += 1;
    }
    for (method, _) in METHODS {
        assert!(compared[method] >= 2, "{method}: {compared:?}");
    }
}
