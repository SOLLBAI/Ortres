//! What Node's `ProjectCloneTracker` asks of the clones here, over the services ortresd builds in
//! production and temporary local repositories.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use ortres_protocol::{CauseReason, Exit, FromServer, RequestId, Session};
use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_clone_node::test_node::{self, FakeNode};
use crate::project::project_clone_rpc::METHODS;
use crate::project::project_clone_rpc::tests::source_repository;
use crate::source_control::source_control_rpc::{SourceControlStateInputs, production};
use crate::source_control::source_control_services;

const TAGS: [&str; 6] = [START, CANCEL, RETRY, DISCARD, GET, SUBSCRIBE];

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

    fn session(&self) -> Session {
        let router = routes(Router::new(), self.clones);
        Session::new(Arc::new(router), Vec::new())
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
        let state = self.clones.serving().unwrap();
        let router = crate::methods::with_project_clones(Router::new(), &scopes, Some(&state));
        Session::new(Arc::new(router), Vec::new())
    }

    /// The first message of a new connection's request.
    async fn ask(&self, tag: &str, payload: Value) -> FromServer {
        let mut session = self.session();
        session.handle_value(&request(tag, &payload));
        session.next().await
    }

    async fn call(&self, tag: &str, payload: Value) -> Result<Value, Vec<CauseReason>> {
        match self.ask(tag, payload).await {
            FromServer::Exit { exit, .. } => match exit {
                Exit::Success(value) => Ok(value),
                Exit::Failure(reasons) => Err(reasons),
            },
            other => panic!("{tag} did not end: {other:?}"),
        }
    }

    async fn start(&self, clone_url: &str) -> Result<Value, Vec<CauseReason>> {
        let copy = self.path("copy");
        self.call(START, prepared_start(clone_url, &copy)).await
    }

    async fn clone(&self) -> Value {
        self.call(GET, project()).await.unwrap()
    }

    async fn ended(&self) -> Value {
        let mut events = subscribe(&self.clones.serving().unwrap().clones);
        loop {
            let event = events.next().await.unwrap().unwrap();
            if event[0][0]["phase"] != "running" {
                return event[0][0].clone();
            }
        }
    }
}

fn request(tag: &str, payload: &Value) -> Value {
    json!({ "_tag": "Request", "id": tag, "tag": tag, "payload": payload, "headers": [] })
}

fn project() -> Value {
    json!({ "projectId": "p" })
}

fn prepared_start(clone_url: &str, copy: &str) -> Value {
    json!({
        "input": {
            "projectId": "p", "title": "Copy", "createdAt": "2026-12-01T00:00:00.000Z",
            "provider": "github", "repository": "octocat/a", "destinationPath": "~/copy",
        },
        "prepared": {
            "destinationPath": copy,
            "remoteUrl": "https://example.test/a.git",
            "cloneUrl": clone_url,
            "repository": null,
        },
    })
}

fn died(message: &str) -> Vec<CauseReason> {
    vec![CauseReason::Die(json!(message))]
}

fn deferred() -> Vec<CauseReason> {
    let Failure::Die(defect) = hand_back() else {
        panic!("a hand-back is a defect");
    };
    vec![CauseReason::Die(defect)]
}

/// A git server on this machine that takes the connection and never answers.
pub(crate) async fn silent_host() -> (tokio::net::TcpListener, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let remote = format!("git://{}/repository", listener.local_addr().unwrap());
    (listener, remote)
}

#[tokio::test]
async fn before_the_decision_there_is_no_clone_and_none_can_start() {
    let fixture = Fixture::undecided();
    assert_eq!(fixture.call(GET, project()).await, Ok(Value::Null));
    assert_eq!(fixture.call(DISCARD, project()).await, Ok(Value::Null));
    for tag in [START, CANCEL, RETRY, SUBSCRIBE] {
        assert_eq!(
            fixture.call(tag, project()).await,
            Err(died("ortresd does not serve project clones yet")),
            "{tag}"
        );
    }
}

#[tokio::test]
async fn every_call_goes_back_to_node_when_the_clones_are_not_here() {
    let fixture = Fixture::undecided();
    fixture.clones.settle(None);
    for tag in TAGS {
        assert_eq!(fixture.call(tag, project()).await, Err(deferred()), "{tag}");
    }
}

#[tokio::test]
async fn the_first_decision_of_a_run_stands() {
    let fixture = Fixture::here().await;
    fixture.clones.settle(None);
    assert_eq!(fixture.call(GET, project()).await, Ok(Value::Null));
}

#[tokio::test]
async fn an_invalid_request_is_not_taken_for_a_hand_back() {
    let fixture = Fixture::here().await;
    for tag in [START, CANCEL, RETRY, DISCARD, GET] {
        for payload in [json!({}), json!({ "projectId": "" }), Value::Null] {
            assert_eq!(
                fixture.call(tag, payload).await,
                Err(died(&format!("Invalid payload for {tag}"))),
                "{tag}"
            );
        }
    }
}

#[tokio::test]
async fn runs_a_clone_node_prepared() {
    let fixture = Fixture::here().await;
    let source = fixture.path("source");
    source_repository(&source);
    let started = fixture.start(&source).await.unwrap();
    assert_eq!(
        started,
        json!({
            "projectId": "p",
            "cwd": fixture.path("copy"),
            "remoteUrl": "https://example.test/a.git",
            "repository": null,
        })
    );
    let done = fixture.ended().await;
    assert_eq!(done["phase"], "done", "{done}");
    assert_eq!(fixture.clone().await["phase"], "done");
    assert!(Path::new(&fixture.path("copy")).join(".git").is_dir());
    let tags: Vec<_> = (fixture.node.asked().into_iter())
        .map(|(tag, _)| tag)
        .filter(|tag| tag.starts_with("projectClone"))
        .collect();
    assert_eq!(tags, ["projectCloneCreate", "projectCloneDone"]);
}

#[tokio::test]
async fn node_and_clients_see_one_list_of_clones() {
    let fixture = Fixture::here().await;
    let (listener, remote) = silent_host().await;
    fixture.start(&remote).await.unwrap();
    let connection = listener.accept().await.unwrap();
    let mut client = fixture.client();
    client.handle_value(&request("subscribeProjectClones", &json!({})));
    let FromServer::Chunk { values, .. } = client.next().await else {
        panic!("expected the list");
    };
    assert_eq!(values[0][0]["projectId"], "p");
    let FromServer::Chunk { values, .. } = fixture.ask(SUBSCRIBE, json!({})).await else {
        panic!("expected the list");
    };
    assert_eq!(values[0][0]["projectId"], "p");

    // A client cancels it, and Node sees that.
    client.handle_value(&request("projectClone.cancel", &project()));
    let answer = loop {
        if let FromServer::Exit { exit, .. } = client.next().await {
            break exit;
        }
    };
    assert_eq!(answer, Exit::Success(json!({ "applied": true })));
    drop(connection);
    assert_eq!(fixture.clone().await["phase"], "cancelled");
    assert_eq!(fixture.call(CANCEL, project()).await, Ok(json!(false)));
}

#[tokio::test]
async fn a_failed_clone_is_retried_with_the_url_node_gave() {
    let fixture = Fixture::here().await;
    let source = fixture.path("source");
    fixture.start(&source).await.unwrap();
    assert_eq!(fixture.ended().await["phase"], "failed");
    source_repository(&source);
    assert_eq!(fixture.call(RETRY, project()).await, Ok(json!(true)));
    assert_eq!(fixture.ended().await["phase"], "done");
    assert_eq!(fixture.call(RETRY, project()).await, Ok(json!(false)));
}

#[tokio::test]
async fn deleting_the_project_stops_its_clone_and_removes_what_it_wrote() {
    let fixture = Fixture::here().await;
    let (listener, remote) = silent_host().await;
    fixture.start(&remote).await.unwrap();
    let connection = listener.accept().await.unwrap();
    assert_eq!(fixture.clone().await["phase"], "running");
    assert_eq!(fixture.call(DISCARD, project()).await, Ok(Value::Null));
    drop(connection);
    assert_eq!(fixture.clone().await, Value::Null);
    assert!(!Path::new(&fixture.path("copy")).join(".git").exists());
}

#[tokio::test]
async fn closing_waits_for_git_and_starts_nothing_more() {
    let fixture = Fixture::here().await;
    let (listener, remote) = silent_host().await;
    fixture.start(&remote).await.unwrap();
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
    // The project is made, and its clone can be retried in the next run.
    fixture.start(&remote).await.unwrap();
    assert_eq!(fixture.clone().await["phase"], "cancelled");
    // Nothing to stop.
    Fixture::undecided().clones.close().await;
}

#[tokio::test]
async fn a_second_start_of_a_project_is_refused() {
    let fixture = Fixture::here().await;
    let (listener, remote) = silent_host().await;
    fixture.start(&remote).await.unwrap();
    let connection = listener.accept().await.unwrap();
    let Err(reasons) = fixture.start(&remote).await else {
        panic!("started twice");
    };
    let [CauseReason::Fail(error)] = &reasons[..] else {
        panic!("{reasons:?}");
    };
    assert_eq!(error["_tag"], "SourceControlRepositoryError");
    fixture.call(DISCARD, project()).await.unwrap();
    drop(connection);
}

#[tokio::test]
async fn an_invalid_start_does_not_quote_its_url() {
    let fixture = Fixture::here().await;
    let mut payload = prepared_start("https://octocat:s3cret@example.test/a.git", "/copy");
    payload["prepared"]["repository"] = json!("https://octocat:s3cret@example.test/a.git");
    let error = fixture.call(START, payload).await.unwrap_err();
    assert_eq!(error, died(&format!("Invalid payload for {START}")));
}

/// No client reaches these: its router has none of them, and it takes none for its own.
#[tokio::test]
async fn a_client_cannot_reach_the_internal_calls() {
    let fixture = Fixture::here().await;
    let mut client = fixture.client();
    for tag in TAGS {
        assert!(!client.handles(tag), "{tag}");
        let request = request(tag, &project());
        assert!(!crate::methods::is_local(&request, &client), "{tag}");
        let refused = FromServer::Exit {
            request_id: RequestId::String(tag.into()),
            exit: Exit::die(format!("Unknown request tag: {tag}")),
        };
        assert_eq!(client.handle_value(&request), [refused]);
    }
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
    let state = fixture.clones.serving().unwrap();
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
