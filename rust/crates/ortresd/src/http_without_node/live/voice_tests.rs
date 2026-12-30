//! `stream.test.ts`, over a real socket.

use std::net::SocketAddr;
use std::sync::Mutex;

use axum::Router;
use axum::extract::{ConnectInfo, FromRequestParts as _, Request as HttpRequest, WebSocketUpgrade};
use pretty_assertions::assert_eq;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::{Error, Message as Frame};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use super::*;
use crate::auth::environment_auth::http_routes::tests::server;
use crate::auth::environment_auth::{EnvironmentAuth, IssueBearerSessionInput};
use crate::speech::request::tests::default_options;

const LIMIT: Duration = Duration::from_secs(10);

/// An engine whose recordings say what they are asked, and wait where a test says so.
#[derive(Default)]
struct Fake {
    heard: Mutex<Vec<f32>>,
    /// Every call that feeds a recording.
    fed: Notify,
    /// Lets the first of them answer, if it has to wait.
    go_on: Option<Notify>,
    released: Notify,
}

struct FakeRecording(Arc<Fake>);

impl Drop for FakeRecording {
    fn drop(&mut self) {
        self.0.released.notify_one();
    }
}

struct NoEngine;

impl Engine for NoEngine {
    fn start(
        &self,
        _options: TranscriptionOptions,
    ) -> BoxFuture<'_, Result<Box<dyn Recording>, String>> {
        std::future::ready(Err("no engine".to_owned())).boxed()
    }
}

struct FakeEngine(Arc<Fake>);

impl Engine for FakeEngine {
    fn start(
        &self,
        _options: TranscriptionOptions,
    ) -> BoxFuture<'_, Result<Box<dyn Recording>, String>> {
        let recording: Box<dyn Recording> = Box::new(FakeRecording(Arc::clone(&self.0)));
        std::future::ready(Ok(recording)).boxed()
    }
}

impl Recording for FakeRecording {
    fn feed(&mut self, samples: Bytes) -> BoxFuture<'_, Result<(u64, Value), String>> {
        let sample = f32::from_le_bytes(samples[..4].try_into().unwrap());
        async move {
            let count = {
                let mut heard = self.0.heard.lock().unwrap();
                heard.push(sample);
                heard.len()
            };
            self.0.fed.notify_one();
            if count == 1
                && let Some(go_on) = &self.0.go_on
            {
                go_on.notified().await;
            }
            let text = json!({ "committed": "hello ", "tentative": "world" });
            Ok((count as u64, text))
        }
        .boxed()
    }

    fn finish(&mut self) -> BoxFuture<'_, Result<String, String>> {
        let count = self.0.heard.lock().unwrap().len();
        std::future::ready(Ok(format!("{count} heard"))).boxed()
    }
}

/// A server, whose tasks end with the test's runtime.
struct Host {
    auth: EnvironmentAuth,
    port: u16,
}

type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

impl Host {
    async fn open(engine: Arc<dyn Engine>, idle: Duration) -> Self {
        let routes = server().await.routes;
        let auth = routes.auth().clone();
        let sign_in = Answering::Ortresd(Arc::new(routes));
        let limits = Limits { idle, ..LIMITS };
        let door = move |ConnectInfo(peer): ConnectInfo<SocketAddr>, request: HttpRequest| {
            let (sign_in, engine) = (sign_in.clone(), Arc::clone(&engine));
            async move {
                let (mut parts, body) = request.into_parts();
                let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &()).await;
                let rest = match upgrade {
                    Ok(upgrade) => Rest::Socket(Box::new(upgrade)),
                    Err(_) => Rest::Body(body),
                };
                let request = Request::read(parts, peer.ip());
                let request = request.map_err(|refusal| refusal.status()).unwrap();
                let answer = answer_with(&sign_in, &request, rest, engine, limits).await;
                answer.unwrap_or_else(|refusal| *refusal)
            }
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = Router::new().fallback(door);
        let app = app.into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self { auth, port }
    }

    /// A ticket of a session with these scopes, in the address as browsers send it.
    async fn url(&self, scopes: &[&str]) -> String {
        let input = IssueBearerSessionInput {
            scopes: Some(scopes.iter().map(|scope| (*scope).to_owned()).collect()),
            ..IssueBearerSessionInput::default()
        };
        let issued = self.auth.issue_session(input).await.unwrap();
        let media = Some(AuthWebSocketTicketUse::Media);
        let ticket = (self.auth).issue_web_socket_ticket(&issued.session_id, None, media);
        let ticket = ticket.unwrap().ticket.value().to_owned();
        format!("ws://127.0.0.1:{}{PATH}?wsTicket={ticket}", self.port)
    }

    async fn connect(&self) -> Client {
        let url = self.url(&[OPERATE]).await;
        connect_async(url).await.unwrap().0
    }

    async fn started(&self) -> Client {
        let mut client = self.connect().await;
        tell(&mut client, &start()).await;
        assert_eq!(event(&mut client).await, json!({ "type": "ready" }));
        client
    }
}

fn start() -> Value {
    json!({ "type": "start", "options": default_options() })
}

async fn tell(client: &mut Client, command: &Value) {
    let frame = Frame::Text(command.to_string().into());
    client.send(frame).await.unwrap();
}

async fn play(client: &mut Client, sample: f32) {
    let frame = Frame::Binary(sample.to_le_bytes().to_vec().into());
    client.send(frame).await.unwrap();
}

async fn frame(client: &mut Client) -> Frame {
    let frame = timeout(LIMIT, client.next()).await;
    frame.unwrap().unwrap().unwrap()
}

async fn event(client: &mut Client) -> Value {
    serde_json::from_str(frame(client).await.to_text().unwrap()).unwrap()
}

async fn close_code(client: &mut Client) -> u16 {
    match frame(client).await {
        Frame::Close(Some(close)) => close.code.into(),
        other => panic!("not a close: {other}"),
    }
}

fn update(revision: u64) -> Value {
    let text = json!({ "committed": "hello ", "tentative": "world" });
    json!({ "type": "update", "revision": revision, "text": text })
}

async fn happens(what: &Notify) {
    timeout(LIMIT, what.notified()).await.unwrap();
}

#[tokio::test]
async fn acknowledges_audio_and_returns_the_finished_text() {
    let fake = Arc::<Fake>::default();
    let host = Host::open(Arc::new(FakeEngine(Arc::clone(&fake))), LIMIT).await;
    let mut client = host.started().await;
    for (sample, revision) in [(0.25, 1), (0.5, 2)] {
        play(&mut client, sample).await;
        assert_eq!(event(&mut client).await, update(revision));
    }
    tell(&mut client, &json!({ "type": "finish" })).await;
    let finished = json!({ "type": "finished", "text": "2 heard" });
    assert_eq!(event(&mut client).await, finished);
    assert_eq!(close_code(&mut client).await, 1000);
    assert_eq!(*fake.heard.lock().unwrap(), [0.25, 0.5]);
    happens(&fake.released).await;
}

#[tokio::test]
async fn releases_a_recording_in_work_once_the_client_leaves() {
    let fake = Arc::new(Fake {
        go_on: Some(Notify::new()),
        ..Fake::default()
    });
    let host = Host::open(Arc::new(FakeEngine(Arc::clone(&fake))), LIMIT).await;
    let mut client = host.started().await;
    play(&mut client, 0.25).await;
    happens(&fake.fed).await;
    client.close(None).await.unwrap();
    happens(&fake.released).await;
}

#[tokio::test]
async fn takes_audio_that_came_before_the_finish_first() {
    let fake = Arc::new(Fake {
        go_on: Some(Notify::new()),
        ..Fake::default()
    });
    let host = Host::open(Arc::new(FakeEngine(Arc::clone(&fake))), LIMIT).await;
    let mut client = host.started().await;
    play(&mut client, 0.25).await;
    happens(&fake.fed).await;
    play(&mut client, 0.5).await;
    tell(&mut client, &json!({ "type": "finish" })).await;
    fake.go_on.as_ref().unwrap().notify_one();
    assert_eq!(event(&mut client).await, update(1));
    assert_eq!(event(&mut client).await, update(2));
    let finished = json!({ "type": "finished", "text": "2 heard" });
    assert_eq!(event(&mut client).await, finished);
}

#[tokio::test]
async fn releases_the_recording_of_a_client_that_went_silent() {
    let fake = Arc::<Fake>::default();
    let idle = Duration::from_millis(100);
    let host = Host::open(Arc::new(FakeEngine(Arc::clone(&fake))), idle).await;
    let _client = host.started().await;
    happens(&fake.released).await;
}

#[tokio::test]
async fn ends_the_stream_at_a_wrong_command() {
    let host = Host::open(Arc::new(FakeEngine(Arc::default())), LIMIT).await;
    let finish = json!({ "type": "finish" }).to_string();
    let long = " ".repeat(MAX_OPTIONS_BYTES + 1);
    let silence = |bytes: usize| Frame::Binary(vec![0; bytes].into());
    for (is_started, wrong, message) in [
        (
            true,
            Frame::Text(start().to_string().into()),
            "Speech stream already started.",
        ),
        (
            false,
            Frame::Text(finish.into()),
            "Start speech transcription before finishing.",
        ),
        (
            false,
            Frame::Text(long.into()),
            "Invalid speech stream command.",
        ),
        (false, Frame::Text("{}".into()), FAILED),
        (
            false,
            silence(4),
            "Start speech transcription before sending audio.",
        ),
        (
            true,
            silence(MAX_CHUNK_BYTES + 1),
            "Speech audio chunk is too large.",
        ),
    ] {
        let mut client = if is_started {
            host.started().await
        } else {
            host.connect().await
        };
        client.send(wrong).await.unwrap();
        let error = json!({ "type": "error", "message": message });
        assert_eq!(event(&mut client).await, error);
        assert_eq!(close_code(&mut client).await, 1008, "{message}");
    }
}

#[tokio::test]
async fn a_server_without_an_engine_says_that_it_failed() {
    let host = Host::open(Arc::new(NoEngine), LIMIT).await;
    let mut client = host.connect().await;
    tell(&mut client, &start()).await;
    let error = json!({ "type": "error", "message": FAILED });
    assert_eq!(event(&mut client).await, error);
    assert_eq!(close_code(&mut client).await, 1008);
}

#[tokio::test]
async fn takes_only_who_may_dictate() {
    let host = Host::open(Arc::new(NoEngine), LIMIT).await;
    let nobody = format!("ws://127.0.0.1:{}{PATH}", host.port);
    let reader = host.url(&["orchestration:read"]).await;
    for (url, expected) in [(nobody, 401), (reader, 403)] {
        let Err(Error::Http(refusal)) = connect_async(url).await else {
            panic!("not refused with {expected}");
        };
        assert_eq!(refusal.status(), expected);
        assert!(refusal.body().as_ref().is_none_or(Vec::is_empty));
    }
}
