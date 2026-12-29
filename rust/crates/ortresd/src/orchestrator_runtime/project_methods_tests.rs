//! The mutations over a project service on a migrated database and the clones ortresd has in
//! production. No test here lets ortresd run the threads.
#![allow(clippy::result_large_err)]

use std::path::{MAIN_SEPARATOR_STR, Path};
use std::time::Duration;

use ortres_orchestration::event_sink::write_effect::WriteWithEffectsInput;
use ortres_protocol::{Exit, FromServer, Session};
use pretty_assertions::assert_eq;

use super::*;
use crate::methods::{is_local, may_hand_back};
use crate::project::project_clone_host::tests::{Fixture as Clones, silent_host};
use crate::project::project_service::test_fixture::{
    Fixture, GatedSink, Icons, Repositories, native_thread_created, until,
};
use crate::project::project_service::{ProjectEventSink, ProjectServiceDeps, make};

fn projects() -> Fixture {
    let mut fixture = Fixture::with_metadata(
        Arc::new(Repositories(Box::new(|_| None))),
        Arc::new(Icons(Box::new(|_| Ok(None)))),
    );
    let paths = crate::workspace_paths::make("/nonexistent".to_owned());
    fixture.deps.normalize_workspace_root =
        Arc::new(move |root, create| paths.normalize_workspace_root(root, create));
    fixture
}

fn create(project_id: &str, workspace_root: &str) -> ProjectMutation {
    ProjectMutation::Create(ProjectCreateInput {
        command_id: format!("create:{project_id}"),
        project_id: project_id.to_owned(),
        title: "Copy".to_owned(),
        workspace_root: workspace_root.to_owned(),
        create_workspace_root_if_missing: Some(true),
        scripts: None,
        tracked_folders: None,
    })
}

fn delete(project_id: &str) -> ProjectMutation {
    ProjectMutation::Delete(ProjectDeleteInput {
        command_id: format!("delete:{project_id}"),
        project_id: project_id.to_owned(),
        force: None,
    })
}

async fn ask(clones: &Clones, method: &str, payload: &Value) -> Result<Value, Value> {
    let mut client = clones.client();
    client.handle_value(&json!({
        "_tag": "Request", "id": "1", "tag": method, "payload": payload, "headers": [],
    }));
    match client.next().await {
        FromServer::Exit { exit, .. } => match exit {
            Exit::Success(value) => Ok(value),
            failure => Err(failure.encode()["cause"].clone()),
        },
        other => panic!("{method} did not end: {other:?}"),
    }
}

/// The phase of the project's clone, `null` when it has none.
fn phase(clones: &Clones, project_id: &str) -> Value {
    let clone = clones.clones.snapshot(project_id).unwrap();
    clone.map_or(Value::Null, |clone| json!(clone.phase))
}

/// Makes the project as Node's hook does, and its clone from a host that never answers.
async fn start_silent_clone(
    service: &ProjectService,
    clones: &Clones,
) -> (tokio::net::TcpListener, tokio::net::TcpStream) {
    let (listener, remote) = silent_host().await;
    let copy = clones.path("copy");
    mutate(service, clones.clones, create("p", &copy))
        .await
        .unwrap();
    let start = json!({
        "projectId": "p", "title": "Copy", "createdAt": "2026-12-01T00:00:00.000Z",
        "remoteUrl": remote, "destinationPath": copy,
    });
    ask(clones, "projectClone.start", &start).await.unwrap();
    let (connection, _) = listener.accept().await.unwrap();
    assert_eq!(phase(clones, "p"), "running");
    (listener, connection)
}

fn payloads() -> [Value; 3] {
    [
        json!({ "type": "project.create", "commandId": "c", "projectId": "p", "title": "T", "workspaceRoot": "/p" }),
        json!({ "type": "project.update", "commandId": "c", "projectId": "p", "pinned": true }),
        json!({ "type": "project.delete", "commandId": "c", "projectId": "p" }),
    ]
}

#[test]
fn node_answers_while_it_runs_the_threads() {
    let router = routes(Router::new(), &Arc::default());
    let session = Session::new(Arc::new(router), Vec::new());
    for payload in payloads() {
        assert!(read(&payload).is_some(), "{payload}");
        assert!(!is_here(&payload), "{payload}");
        let request = json!({ "_tag": "Request", "id": "1", "tag": MUTATE, "payload": payload });
        assert!(!is_local(&request, &session));
    }
    assert!(!may_hand_back(MUTATE));
}

#[tokio::test]
async fn a_delete_goes_to_the_server_that_has_the_clones() {
    let elsewhere = Clones::undecided();
    elsewhere.clones.settle(None);
    let here = Clones::here().await;
    let [create, update, delete] = payloads();
    for payload in [&create, &update] {
        assert!(is_answerable(payload, elsewhere.clones, false));
    }
    assert!(!is_answerable(&delete, elsewhere.clones, false));
    assert!(is_answerable(&delete, elsewhere.clones, true));
    assert!(is_answerable(&delete, here.clones, false));
}

#[test]
fn leaves_what_nodes_schema_refuses_or_rewrites_to_node() {
    let clones = ProjectClones::new();
    let [create, update, delete] = payloads();
    for (payload, field, value) in [
        (&create, "type", json!("project.rename")),
        (&create, "title", json!(" ")),
        (&create, "workspaceRoot", Value::Null),
        (&create, "createWorkspaceRootIfMissing", Value::Null),
        (&create, "scripts", json!([{ "id": "dev" }])),
        (&update, "projectId", json!(1)),
        (&update, "title", Value::Null),
        (&update, "createWorkspaceRootIfMissing", json!("yes")),
        (&update, "trackFolders", json!([{ "path": "/a" }])),
        (
            &update,
            "trackFolders",
            json!(vec![json!({ "path": "/a", "name": "a" }); 129]),
        ),
        (&update, "untrackFolders", json!([""])),
        (&update, "projectIcon", json!({ "kind": "photo" })),
        (&delete, "commandId", json!("")),
        (&delete, "force", Value::Null),
    ] {
        let mut payload = payload.clone();
        payload[field] = value;
        assert!(!is_answerable(&payload, &clones, true), "{payload}");
    }
    assert!(!is_answerable(&Value::Null, &clones, true));
    // A field of the MCP tools only: Node's schema drops it.
    let mut unknown = update.clone();
    unknown["environmentId"] = json!(1);
    assert_eq!(read(&unknown), read(&update));
}

/// settings.test.ts, `requiredScopesForProjectMutation`.
#[test]
fn a_mutation_with_scripts_also_wants_the_settings_scope() {
    let operate = ["orchestration:operate".to_owned()];
    let both = [operate[0].clone(), "settings:write".to_owned()];
    let missing = |scope: &str| require_scope(&[], scope);
    for payload in payloads() {
        assert_eq!(authorize(&[], &payload), missing("orchestration:operate"));
        assert_eq!(authorize(&operate, &payload), Ok(()));
        if payload["type"] == "project.delete" {
            continue;
        }
        let mut payload = payload.clone();
        payload["scripts"] = json!([]);
        assert_eq!(authorize(&operate, &payload), missing("settings:write"));
        assert_eq!(authorize(&both, &payload), Ok(()));
    }
}

/// ProjectMutation.test.ts, "keeps the clone when deletion is rejected".
#[tokio::test]
async fn a_refused_delete_keeps_the_clone() {
    let (fixture, clones) = (projects(), Clones::here().await);
    let service = fixture.service();
    let connection = start_silent_clone(&service, &clones).await;
    let events = vec![native_thread_created("p", "t")];
    let write = WriteWithEffectsInput {
        events,
        ..Default::default()
    };
    fixture.sink.write(write).await.unwrap();
    let Err(Failure::Fail(error)) = mutate(&service, clones.clones, delete("p")).await else {
        panic!("a project with a thread is not deleted");
    };
    assert_eq!(error["message"], "Project p is not empty.");
    assert_eq!(phase(&clones, "p"), "running");
    clones.clones.close().await;
    drop(connection);
}

/// ProjectMutation.test.ts, "discards the clone record even when the caller disconnects
/// mid-delete".
#[tokio::test]
async fn a_client_that_leaves_during_the_delete_does_not_keep_the_clone() {
    let (fixture, clones) = (projects(), Clones::here().await);
    let gate = Arc::new(GatedSink::new(&fixture, |input| {
        input.command_id == "delete:p"
    }));
    let service = Arc::new(make(ProjectServiceDeps {
        event_sink: Arc::clone(&gate) as Arc<dyn ProjectEventSink>,
        ..fixture.deps.clone()
    }));
    let connection = start_silent_clone(&service, &clones).await;
    let request = mutate_to_the_end(Arc::clone(&service), clones.clones, delete("p"));
    let request = tokio::spawn(request);
    gate.reached.notified().await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(phase(&clones, "p"), "running");
    gate.release.notify_one();
    until(|| phase(&clones, "p").is_null()).await;
    drop(connection);
    assert!(!Path::new(&clones.path("copy")).join(".git").exists());
    assert!(service.get_by_id("p", false).await.unwrap().is_none());
}

fn recorded(name: &str) -> String {
    let folder =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/projects.mutate");
    std::fs::read_to_string(folder.join(name)).unwrap()
}

/// `value` with the names of the recording for what differs between two runs.
fn redact(value: Value, names: &[(String, &str)]) -> Value {
    match value {
        Value::String(text) => {
            let text = names
                .iter()
                .fold(text, |text, (from, to)| text.replace(from, to));
            json!(if text.contains("<ROOT>") {
                text.replace('\\', "/")
            } else {
                text
            })
        }
        Value::Array(items) => items.into_iter().map(|item| redact(item, names)).collect(),
        Value::Object(fields) => (fields.into_iter())
            .map(|(name, value)| match name.as_str() {
                "createdAt" | "updatedAt" | "pinnedAt" | "archivedAt" | "deletedAt"
                    if value.is_string() =>
                {
                    (name, json!("<TIME>"))
                }
                _ => (name, redact(value, names)),
            })
            .collect(),
        other => other,
    }
}

/// Replays rust/fixtures/golden/projects.mutate, clones included.
#[tokio::test]
async fn answers_clients_as_node_did() {
    let (fixture, clones) = (projects(), Clones::here().await);
    let service = fixture.service();
    clones.bare_repository("files/owner/ok.git");
    for folder in ["plain", "extra", "other"] {
        std::fs::create_dir(clones.path(folder)).unwrap();
    }
    let (listener, _) = silent_host().await;
    let port = listener.local_addr().unwrap().port().to_string();
    let root = clones.path("");
    let root = root.trim_end_matches(['/', '\\']).to_owned();
    let names = [
        (root.clone(), "<ROOT>"),
        (root.replace('\\', "/"), "<ROOT>"),
        (format!(":{port}"), ":<PORT>"),
    ];
    let place = |value: &Value| {
        let root = root.replace('\\', "/");
        let text = value.to_string().replace("<ROOT>", &root);
        serde_json::from_str::<Value>(&text.replace("<PORT>", &port)).unwrap()
    };

    let cases: Vec<Value> = serde_json::from_str(&recorded("cases.json")).unwrap();
    let answers: Vec<Value> = (recorded("node.ndjson").lines())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(cases.len(), answers.len());
    let mut connections = Vec::new();
    let mut compared = 0;
    for (case, node) in cases.iter().zip(&answers) {
        let name = case["name"].as_str().unwrap();
        assert_eq!(node["name"], name);
        let payload = place(&case["payload"]);
        let answer = match case["method"].as_str().unwrap() {
            MUTATE if case["node"] == true => {
                assert_eq!(read(&payload), None, "{name}");
                continue;
            }
            MUTATE => {
                compared += 1;
                let mutation = read(&payload).unwrap_or_else(|| panic!("{name} is not read"));
                match mutate(&service, clones.clones, mutation).await {
                    Ok(value) => json!({ "ok": value }),
                    Err(Failure::Fail(error)) => {
                        json!({ "err": [{ "_tag": "Fail", "error": error }] })
                    }
                    Err(defect) => panic!("{name}: {defect:?}"),
                }
            }
            "orchestration.dispatchCommand" => {
                let id = |key: &str| payload[key].as_str().unwrap();
                let events = vec![native_thread_created(id("projectId"), id("threadId"))];
                let write = WriteWithEffectsInput {
                    events,
                    ..Default::default()
                };
                fixture.sink.write(write).await.unwrap();
                continue;
            }
            method => {
                if method == "projectClone.start" {
                    let id = payload["projectId"].as_str().unwrap();
                    let copy = payload["destinationPath"].as_str().unwrap();
                    let copy = copy.replace('/', MAIN_SEPARATOR_STR);
                    mutate(&service, clones.clones, create(id, &copy))
                        .await
                        .unwrap();
                }
                match ask(&clones, method, &payload).await {
                    Ok(value) => json!({ "ok": value }),
                    Err(cause) => json!({ "err": cause }),
                }
            }
        };
        for (id, reached) in case["then"].as_object().into_iter().flatten() {
            if reached == "running" {
                connections.push(listener.accept().await.unwrap());
            }
            let waiting = async {
                while phase(&clones, id) != *reached {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            };
            let waited = tokio::time::timeout(Duration::from_secs(60), waiting).await;
            assert!(waited.is_ok(), "{name}: {}", phase(&clones, id));
        }
        for (path, exists) in node["folders"].as_object().into_iter().flatten() {
            let path = path.replace("<ROOT>", &root);
            assert_eq!(json!(Path::new(&path).exists()), *exists, "{name}: {path}");
        }
        assert_eq!(
            redact(answer, &names),
            redact(node["exit"].clone(), &names),
            "{name}"
        );
    }
    assert_eq!(compared, 24);
}
