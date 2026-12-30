//! Against what Node's route answered and stored over HTTP
//! (rust/fixtures/golden/webhook_route/node.json), one request after another.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, Method, Response};
use pretty_assertions::assert_eq;
use regex::Regex;
use rusqlite::params_from_iter;
use rusqlite::types::Value as Column;

use super::*;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::net::{SIDECAR_E2EE_HEADER, SIDECAR_HEADER};
use crate::scheduled_tasks::webhook_route::{Found, WebhookRoute, find};
use crate::without_node::web_app::{self, WebApp};
use crate::workflows::workflows::{WorkflowError, WorkflowInputError};

const NODE: &str = include_str!("../../../../../../fixtures/golden/webhook_route/node.json");
const NO_ENGINE: &str = "Workflows need Node to run, and this server runs without it.";

struct Server {
    world: World,
    service: Arc<ScheduledTaskService>,
    route: WebhookRoute,
    launched: usize,
    last_delivery: i64,
}

impl Server {
    async fn new(tasks: &Value) -> Self {
        let world = World::new();
        for task in tasks.as_array().unwrap() {
            insert(&world, task.as_object().unwrap()).await;
        }
        let service = Arc::new(world.service().await);
        let (hosted, now) = (Arc::clone(&service), Arc::clone(&world.now));
        let route = WebhookRoute {
            secrets: Arc::new(ServerSecretStore::in_memory()),
            environment_id: Arc::new(|| async { Some("environment-1".to_owned()) }.boxed()),
            trigger: Arc::new(move |request| {
                let service = Arc::clone(&hosted);
                async move { Some(service.trigger_webhook(request).await) }.boxed()
            }),
            workflow: Arc::new(|_| {
                let refused = WorkflowInputError {
                    problem: NO_ENGINE.to_owned(),
                };
                async move { Some(Err(WorkflowError::Input(refused))) }.boxed()
            }),
            now: Arc::new(move || now.load(Ordering::SeqCst)),
        };
        Self {
            world,
            service,
            route,
            launched: 0,
            last_delivery: 0,
        }
    }

    /// With what stands behind the route (`stand_in_nodes_place`).
    async fn send(&self, request: Request) -> Response<Body> {
        let answer = match find(request.method(), request.uri().path()) {
            Some(found) => self.route.answer(found, request).await,
            None => web_app::answer(State(Arc::new(WebApp::open(None))), request).await,
        };
        self.service.settle().await;
        answer
    }

    /// The prompts of the runs since the last call.
    fn new_launches(&mut self) -> Value {
        let launches = self.world.launches();
        let new = launches[self.launched..].iter();
        let texts =
            new.map(|launch| short(&masked(&launch.initial_message.as_ref().unwrap().text)));
        let texts = texts.collect();
        self.launched = launches.len();
        texts
    }

    async fn new_deliveries(&mut self) -> Value {
        let columns = [
            "delivery_id",
            "task_id",
            "received_at",
            "method",
            "query",
            "headers_json",
            "body",
            "body_bytes",
            "body_truncated",
            "outcome",
            "signature_verified",
            "error",
        ];
        let query = format!(
            "SELECT rowid, {} FROM scheduled_task_webhook_deliveries WHERE rowid > {} ORDER BY rowid",
            columns.join(", "),
            self.last_delivery
        );
        let read = self.world.sql.read(|connection| {
            let mut statement = connection.prepare(&query).unwrap();
            let rows = statement.query_map([], |row| {
                let mut delivery = serde_json::Map::new();
                for (index, column) in columns.iter().enumerate() {
                    let value = json_of(row.get(index + 1)?);
                    let value = match (*column, value.as_str()) {
                        ("delivery_id", Some(text)) => json!(masked(text)),
                        ("body", Some(text)) => short(text),
                        _ => value,
                    };
                    delivery.insert((*column).to_owned(), value);
                }
                Ok((row.get::<_, i64>(0)?, Value::Object(delivery)))
            });
            rows.unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
        });
        let rows = read.await;
        self.last_delivery = rows.last().map_or(self.last_delivery, |(row, _)| *row);
        rows.into_iter().map(|(_, delivery)| delivery).collect()
    }

    async fn claims(&self) -> Value {
        let claims = self.world.value(
            "SELECT json_group_array(relay_delivery_id) FROM (
               SELECT relay_delivery_id FROM scheduled_task_webhook_relay_deliveries
               ORDER BY relay_delivery_id)",
        );
        serde_json::from_str(claims.await.as_str().unwrap()).unwrap()
    }
}

fn json_of(column: Column) -> Value {
    match column {
        Column::Null => Value::Null,
        Column::Integer(number) => json!(number),
        Column::Real(number) => json!(number),
        Column::Text(text) => json!(text),
        Column::Blob(_) => panic!("no column holds bytes"),
    }
}

async fn insert(world: &World, row: &serde_json::Map<String, Value>) {
    let names: Vec<&str> = row.keys().map(String::as_str).collect();
    let marks = vec!["?"; names.len()].join(", ");
    let statement = format!(
        "INSERT INTO scheduled_tasks ({}) VALUES ({marks})",
        names.join(", ")
    );
    let values = row.values().map(|value| match value {
        Value::Null => Column::Null,
        Value::Number(number) => Column::Integer(number.as_i64().unwrap()),
        other => Column::Text(other.as_str().unwrap().to_owned()),
    });
    let inserted = (world.sql)
        .run(|connection| connection.execute(&statement, params_from_iter(values)))
        .await;
    inserted.unwrap();
}

/// What differs in every recording.
fn masked(text: &str) -> String {
    static DELIVERY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("delivery:[0-9a-f]{8}-[0-9a-f-]{27}").unwrap());
    static FRAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("<(/?)webhook-data-[0-9a-f]{12}").unwrap());
    let text = DELIVERY.replace_all(text, "delivery:<id>");
    FRAME
        .replace_all(&text, "<${1}webhook-data-<frame>")
        .into_owned()
}

fn short(text: &str) -> Value {
    let characters = text.encode_utf16().count();
    if characters > 2_000 {
        json!({ "characters": characters })
    } else {
        json!(text)
    }
}

fn body_of(step: &Value) -> Option<Vec<u8>> {
    let body = step.get("body")?;
    if let Some(text) = body["text"].as_str() {
        return Some(text.as_bytes().to_vec());
    }
    if let Some(hex) = body["hex"].as_str() {
        let bytes = (0..hex.len()).step_by(2);
        let bytes = bytes.map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap());
        return Some(bytes.collect());
    }
    let times = usize::try_from(body["times"].as_u64().unwrap()).unwrap();
    Some(body["repeat"].as_str().unwrap().repeat(times).into_bytes())
}

/// The request as the recorder sent it.
fn request_of(step: &Value) -> Request {
    let method = step["method"].as_str().unwrap_or("GET");
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(step["target"].as_str().unwrap())
        .body(Body::empty())
        .unwrap();
    let mut headers = vec![
        ("host".to_owned(), "127.0.0.1:3773".to_owned()),
        ("connection".to_owned(), "close".to_owned()),
    ];
    for header in step["headers"].as_array().into_iter().flatten() {
        let part = |index: usize| header[index].as_str().unwrap().to_owned();
        headers.push((part(0), part(1)));
    }
    if let Some(body) = body_of(step) {
        headers.push(if step["chunked"] == true {
            ("transfer-encoding".to_owned(), "chunked".to_owned())
        } else {
            ("content-length".to_owned(), body.len().to_string())
        });
        let parts = body.chunks(65_536).map(<[u8]>::to_vec);
        let parts: Vec<_> = parts.map(Ok::<_, std::io::Error>).collect();
        *request.body_mut() = Body::from_stream(futures::stream::iter(parts));
    }
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes()).unwrap();
        let latin1: Vec<u8> = value.chars().map(|it| u8::try_from(it).unwrap()).collect();
        let value = HeaderValue::from_bytes(&latin1).unwrap();
        request.headers_mut().append(name, value);
    }
    request
}

async fn read(response: Response<Body>) -> Value {
    let (parts, body) = response.into_parts();
    let headers = parts.headers.iter();
    let headers: BTreeMap<_, _> = headers
        .map(|(name, value)| (name.as_str().to_owned(), value.to_str().unwrap().to_owned()))
        .collect();
    let body = to_bytes(body, usize::MAX).await.unwrap();
    json!({
        "status": parts.status.as_u16(),
        "headers": headers,
        "body": masked(std::str::from_utf8(&body).unwrap()),
    })
}

#[tokio::test]
async fn answers_and_stores_as_nodes_route_does() {
    let recorded: Value = serde_json::from_str(NODE).unwrap();
    assert_eq!(recorded["now"], START);
    let mut server = Server::new(&recorded["tasks"]).await;
    for step in recorded["steps"].as_array().unwrap() {
        let name = step["name"].as_str().unwrap();
        for (secret, value) in step["secrets"].as_object().into_iter().flatten() {
            let secrets = &server.route.secrets;
            match value.as_str() {
                Some(value) => secrets.set(secret, value.as_bytes()).unwrap(),
                None => secrets.remove(secret).unwrap(),
            }
        }
        server.world.adjust(step["passes"].as_i64().unwrap_or(0));
        if let Some(statement) = step["sql"].as_str() {
            server.world.execute(statement).await;
        }
        let mut answer = None;
        for _ in 0..step["times"].as_u64().unwrap_or(1) {
            answer = Some(server.send(request_of(step)).await);
        }
        assert_eq!(read(answer.unwrap()).await, step["answer"], "{name}");
        assert_eq!(server.new_launches(), step["launches"], "{name}");
        assert_eq!(server.new_deliveries().await, step["deliveries"], "{name}");
        assert_eq!(server.claims().await, step["claims"], "{name}");
    }
}

/// The step `relay: first`, whose proof a second request may not use again.
fn relayed(recorded: &Value) -> &Value {
    let mut steps = recorded["steps"].as_array().unwrap().iter();
    steps.find(|step| step["name"] == "relay: first").unwrap()
}

#[tokio::test]
async fn a_delivery_before_the_threads_run_is_held_and_not_lost() {
    let recorded: Value = serde_json::from_str(NODE).unwrap();
    let step = relayed(&recorded);
    let mut server = Server::new(&recorded["tasks"]).await;
    for (secret, value) in step["secrets"].as_object().unwrap() {
        let value = value.as_str().unwrap().as_bytes();
        server.route.secrets.set(secret, value).unwrap();
    }
    server
        .world
        .threads
        .are_missing
        .store(true, Ordering::SeqCst);
    let refused = server.send(request_of(step)).await;
    // One of the answers after which the relay sends the delivery again.
    assert_eq!(refused.status(), 503);
    assert_eq!(refused.headers()["retry-after"], "5");
    assert_eq!(server.new_launches(), json!([]));
    assert_eq!(server.new_deliveries().await, json!([]));
    assert_eq!(server.claims().await, json!([]));

    server
        .world
        .threads
        .are_missing
        .store(false, Ordering::SeqCst);
    let accepted = server.send(request_of(step)).await;
    assert_eq!(read(accepted).await, step["answer"]);
    assert_eq!(server.new_launches(), step["launches"]);
}

#[tokio::test]
async fn a_delivery_before_the_tasks_are_here_is_held() {
    let recorded: Value = serde_json::from_str(NODE).unwrap();
    let mut server = Server::new(&recorded["tasks"]).await;
    server.route.trigger = Arc::new(|_| async { None }.boxed());
    let refused = server.send(request_of(relayed(&recorded))).await;
    assert_eq!(refused.status(), 503);
}

/// Node lets them through to the stored delivery and the prompt.
#[tokio::test]
async fn the_secret_of_this_process_reaches_no_task() {
    let recorded: Value = serde_json::from_str(NODE).unwrap();
    let mut server = Server::new(&recorded["tasks"]).await;
    let step = &recorded["steps"][0];
    let mut request = request_of(step);
    for name in [SIDECAR_HEADER, SIDECAR_E2EE_HEADER] {
        let value = HeaderValue::from_static("made-up");
        request.headers_mut().insert(name, value);
    }
    server.send(request).await;
    assert_eq!(server.new_launches(), step["launches"]);
    assert_eq!(server.new_deliveries().await, step["deliveries"]);
}

#[test]
fn leaves_other_paths_alone() {
    for path in [
        "/",
        "/api",
        "/api/hook/a/b",
        "/hooks/a/b",
        "/api/%E0/a/b",
        "/api%2Fhooks/a/b",
    ] {
        assert_eq!(find(&Method::POST, path), None, "{path}");
    }
    assert_eq!(find(&Method::GET, "/api/hooks"), Some(Found::Nothing));
}
