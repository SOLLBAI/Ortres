#![allow(dead_code)]
#![allow(clippy::result_large_err)]
//! Port of `packages/source-control-github/src/server/gitHubPullRequestEvents.ts`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures::StreamExt as _;
use futures::stream::{self, BoxStream};
use reqwest::{Method, Url};
use serde_json::{Value, json};

use super::server_git_hub_credentials::{BoxFuture, GitHubCredentialSource};
use super::server_git_hub_request_policy::{
    GitHubApiError, GitHubHeldCredential, GitHubRequestContext,
};
use super::server_git_hub_rest::{
    GitHubRest, GitHubRestInput, GitHubRestResponse, HttpClient, HttpRequest,
};
use crate::forge::source_control_azure_devops::server_azure_dev_ops_issue_json::encode_uri_component;
use crate::peer::peer_thread_relay::{SseDecoder, SseEvent};
use crate::server_pull_request_utils::normalize_host;

/// Readers fetch the pull request on every event, so check suites' conclusions go unused.
const EVENT_TYPES: [&str; 5] = [
    "com.github.pull_request.review.submitted.v1",
    "com.github.pull_request.head.changed.v1",
    "com.github.pull_request.state.changed.v1",
    "com.github.pull_request.merge_conflict.v1",
    "com.github.pull_request.check_suite.status.changed.v1",
];
const API_ORIGIN: &str = "https://api.github.com";
/// GitHub sends a keep-alive at least every 15 seconds while a stream is idle.
const SILENCE_LIMIT: Duration = Duration::from_secs(45);
/// A connection open this long was healthy, however it ended.
const HEALTHY_AFTER: Duration = Duration::from_secs(2 * 60);
/// GitHub enables event streams per account, so a refusal holds for a while.
const REFUSED_PAUSE: Duration = Duration::from_secs(60 * 60);
/// Another watch ending may free a slot under the per-account subscription limit.
const LIMIT_PAUSE: Duration = Duration::from_secs(10 * 60);
const MAX_FAILURES: u32 = 6;
const MAX_BACKOFF_MS: u64 = 60_000;

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Subscription {
    /// `String(id)`.
    id: String,
    events_url: String,
}

fn decode_subscription(body: &str) -> Option<Subscription> {
    let value: Value = serde_json::from_str(body).ok()?;
    let id = match value.get("id")? {
        Value::String(id) => id.clone(),
        Value::Number(id) => id.to_string(),
        _ => return None,
    };
    let events_url = value.get("events_url")?.as_str()?.to_string();
    Some(Subscription { id, events_url })
}

/// How a connection ended. `Renew` means the subscription expired or lost access, and `Personal`
/// that the app's token was refused where the user's own may still read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Reconnect,
    Renew,
    Personal,
    Stop,
}

fn ending_of(data: &str) -> Ending {
    let end: Option<Value> = serde_json::from_str(data).ok();
    let outcome = end.as_ref().and_then(|end| end.get("outcome")?.as_str());
    if outcome == Some("subscription_ended") {
        Ending::Renew
    } else {
        Ending::Reconnect
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestEventsInput {
    pub host: String,
    pub repository: String,
    pub number: u64,
}

/// The part of `GitHubRest` this reads.
pub trait PullRequestEventsRest: Send + Sync {
    fn rest(
        self: Arc<Self>,
        context: GitHubRequestContext,
        input: GitHubRestInput,
    ) -> BoxFuture<'static, Result<GitHubRestResponse, GitHubApiError>>;
    fn credential(
        self: Arc<Self>,
        context: GitHubRequestContext,
        host: String,
        personal: bool,
    ) -> BoxFuture<'static, Result<GitHubHeldCredential, GitHubApiError>>;
    /// Whether `appCredential` finds one.
    fn has_app_credential(self: Arc<Self>, host: String) -> BoxFuture<'static, bool>;
}

impl PullRequestEventsRest for GitHubRest {
    fn rest(
        self: Arc<Self>,
        context: GitHubRequestContext,
        input: GitHubRestInput,
    ) -> BoxFuture<'static, Result<GitHubRestResponse, GitHubApiError>> {
        Box::pin(async move { Self::rest(&self, &context, input).await })
    }

    fn credential(
        self: Arc<Self>,
        context: GitHubRequestContext,
        host: String,
        personal: bool,
    ) -> BoxFuture<'static, Result<GitHubHeldCredential, GitHubApiError>> {
        Box::pin(async move { Self::credential(&self, &context, &host, personal).await })
    }

    fn has_app_credential(self: Arc<Self>, host: String) -> BoxFuture<'static, bool> {
        Box::pin(async move { matches!(self.app_credential(&host).await, Ok(Some(_))) })
    }
}

type Sleep = Box<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

pub struct GitHubPullRequestEvents {
    rest: Arc<dyn PullRequestEventsRest>,
    http_client: HttpClient,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
    sleep: Sleep,
    /// Keyed by host for account-wide refusals, and by pull request for one it cannot read.
    paused_until: Mutex<HashMap<String, i64>>,
}

impl GitHubPullRequestEvents {
    pub fn make(rest: Arc<GitHubRest>, http_client: HttpClient) -> Self {
        Self {
            rest,
            http_client,
            now: Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, millis)
            }),
            sleep: Box::new(|duration| Box::pin(tokio::time::sleep(duration))),
            paused_until: Mutex::default(),
        }
    }

    async fn subscribe(
        &self,
        context: &GitHubRequestContext,
        input: &PullRequestEventsInput,
    ) -> Option<Subscription> {
        let resource_url = format!(
            "https://{}/{}/pull/{}",
            input.host, input.repository, input.number
        );
        let now = (self.now)();
        {
            let paused = self
                .paused_until
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let until = |key: &str| paused.get(key).copied().unwrap_or(0);
            if until(&input.host).max(until(&resource_url)) > now {
                return None;
            }
        }
        let pause = |key: &str, duration: Duration| {
            self.paused_until
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key.to_string(), now + millis(duration));
        };
        let response = Arc::clone(&self.rest)
            .rest(
                context.clone(),
                GitHubRestInput {
                    host: input.host.clone(),
                    operation: "subscribePullRequestEvents".to_string(),
                    method: Some(Method::POST),
                    path: "event-subscriptions".to_string(),
                    body: Some(json!({
                        "resource_url": resource_url,
                        "event_types": EVENT_TYPES,
                    })),
                    ..GitHubRestInput::default()
                },
            )
            .await;
        let response = match response {
            Ok(response) => response,
            Err(GitHubApiError::NotFound(_)) => {
                pause(&resource_url, REFUSED_PAUSE);
                return None;
            }
            Err(GitHubApiError::Response(error)) => {
                match error.status {
                    403 => pause(&input.host, REFUSED_PAUSE),
                    422 => pause(&input.host, LIMIT_PAUSE),
                    _ => {}
                }
                return None;
            }
            Err(error) => {
                tracing::debug!(%error, "pull request event subscription failed");
                return None;
            }
        };
        // The stream request carries the token, so its URL must stay on GitHub's API.
        decode_subscription(&response.body).filter(|subscription| {
            Url::parse(&subscription.events_url)
                .is_ok_and(|url| url.origin().ascii_serialization() == API_ORIGIN)
        })
    }

    async fn unsubscribe(&self, context: &GitHubRequestContext, host: &str, id: &str) {
        let _ = Arc::clone(&self.rest)
            .rest(
                context.clone(),
                GitHubRestInput {
                    host: host.to_string(),
                    operation: "unsubscribePullRequestEvents".to_string(),
                    method: Some(Method::DELETE),
                    path: format!("event-subscriptions/{}", encode_uri_component(id)),
                    ..GitHubRestInput::default()
                },
            )
            .await;
    }

    async fn backoff(&self, failures: u32) {
        let jitter =
            getrandom::u64().map_or(1.0, |random| (random >> 11) as f64 / (1u64 << 53) as f64);
        (self.sleep)(backoff_delay(failures, jitter)).await;
    }

    /// Emits when a connection opens, so a reader catches up on what it missed, then once per
    /// change GitHub reports. Ends quietly when GitHub refuses the subscription; the caller polls
    /// meanwhile.
    ///
    /// This is the function `make` returns. Dropping the stream needs a runtime, which then
    /// deletes the subscription.
    pub fn events(
        self: &Arc<Self>,
        context: &GitHubRequestContext,
        input: &PullRequestEventsInput,
    ) -> BoxStream<'static, ()> {
        let target = PullRequestEventsInput {
            host: normalize_host(&input.host),
            ..input.clone()
        };
        if target.host != "github.com" {
            return stream::empty().boxed();
        }
        let follow = Follow {
            events: Arc::clone(self),
            context: context.clone(),
            target,
            held: None,
            personal: false,
            failures: 0,
            phase: Phase::SignIn,
        };
        stream::unfold(follow, |mut follow| async move {
            follow.next().await.map(|changed| (changed, follow))
        })
        .boxed()
    }
}

fn backoff_delay(failures: u32, jitter: f64) -> Duration {
    let base = MAX_BACKOFF_MS.min(1_000u64.saturating_mul(2u64.saturating_pow(failures)));
    Duration::from_secs_f64(base as f64 * (0.5 + jitter / 2.0) / 1_000.0)
}

/// A subscription, deleted when this ends.
struct Held {
    events: Arc<GitHubPullRequestEvents>,
    context: GitHubRequestContext,
    host: String,
    subscription: Subscription,
    released: bool,
}

impl Held {
    async fn release(mut self) {
        // Set after the request, so that a stream dropped meanwhile still deletes it.
        self.events
            .unsubscribe(&self.context, &self.host, &self.subscription.id)
            .await;
        self.released = true;
    }
}

impl Drop for Held {
    /// The reader stopped listening.
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let events = Arc::clone(&self.events);
        let (context, host) = (self.context.clone(), self.host.clone());
        let id = self.subscription.id.clone();
        runtime.spawn(async move { events.unsubscribe(&context, &host, &id).await });
    }
}

struct Open {
    body: BoxStream<'static, Result<Vec<u8>, String>>,
    decoder: SseDecoder,
    frames: VecDeque<SseEvent>,
    /// Why the connection ends, once the frames before it are passed on.
    failure: Option<String>,
    opened_at: i64,
    /// The first change is the opening.
    changes: u64,
}

enum Phase {
    SignIn,
    Subscribe,
    Connect,
    Read(Box<Open>),
    /// `healthy` when an event or a long life proves the connection worked.
    Ended {
        ending: Ending,
        healthy: bool,
    },
    Stopped,
}

/// Its methods take `&mut self`: the open body is not `Sync`, so a shared borrow held across an
/// await would make the stream not `Send`.
struct Follow {
    events: Arc<GitHubPullRequestEvents>,
    context: GitHubRequestContext,
    target: PullRequestEventsInput,
    held: Option<Held>,
    personal: bool,
    failures: u32,
    phase: Phase,
}

impl Follow {
    /// The next change, or `None` once the stream is over.
    async fn next(&mut self) -> Option<()> {
        loop {
            let phase = std::mem::replace(&mut self.phase, Phase::Stopped);
            let (phase, changed) = match phase {
                Phase::SignIn => (self.sign_in().await, false),
                Phase::Subscribe => (self.subscribe().await, false),
                Phase::Connect => match self.connect().await {
                    Ok(open) => (Phase::Read(open), true),
                    Err(ended) => (ended, false),
                },
                Phase::Read(open) => self.read(open).await,
                Phase::Ended { ending, healthy } => (self.ended(ending, healthy).await, false),
                Phase::Stopped => {
                    if let Some(held) = self.held.take() {
                        held.release().await;
                    }
                    return None;
                }
            };
            self.phase = phase;
            if changed {
                return Some(());
            }
        }
    }

    /// Event streams are a GitHub preview, so only the app sign-in, itself opt-in, uses them.
    async fn sign_in(&mut self) -> Phase {
        let rest = Arc::clone(&self.events.rest);
        if rest.has_app_credential(self.target.host.clone()).await {
            Phase::Subscribe
        } else {
            Phase::Stopped
        }
    }

    async fn subscribe(&mut self) -> Phase {
        let subscription = self.events.subscribe(&self.context, &self.target).await;
        let Some(subscription) = subscription else {
            return Phase::Stopped;
        };
        self.held = Some(Held {
            events: Arc::clone(&self.events),
            context: self.context.clone(),
            host: self.target.host.clone(),
            subscription,
            released: false,
        });
        self.personal = false;
        self.failures = 0;
        Phase::Connect
    }

    /// Opens one SSE connection, or says how it ended.
    async fn connect(&mut self) -> Result<Box<Open>, Phase> {
        let opened_at = (self.events.now)();
        let ended = |ending| Phase::Ended {
            ending,
            healthy: (self.events.now)() - opened_at >= millis(HEALTHY_AFTER),
        };
        let failed = |cause: String| {
            tracing::debug!(%cause, "pull request event stream failed");
            ended(Ending::Reconnect)
        };
        let Some(held) = &self.held else {
            return Err(Phase::Stopped);
        };
        let credential = Arc::clone(&self.events.rest)
            .credential(
                self.context.clone(),
                self.target.host.clone(),
                self.personal,
            )
            .await
            .map_err(|error| failed(error.message()))?;
        let header = |name: &str, value: String| (name.to_string(), value);
        let request = HttpRequest {
            method: Method::GET,
            url: held.subscription.events_url.clone(),
            headers: vec![
                header("accept", "text/event-stream".to_string()),
                header("x-github-api-version", "2022-11-28".to_string()),
                header("user-agent", "t3code".to_string()),
                header(
                    "authorization",
                    format!("Bearer {}", credential.token.value()),
                ),
            ],
            body: None,
        };
        let response = (self.events.http_client)(request).await.map_err(failed)?;
        match response.status {
            200 => Ok(Box::new(Open {
                body: response.body,
                decoder: SseDecoder::default(),
                frames: VecDeque::new(),
                failure: None,
                opened_at,
                changes: 1,
            })),
            403 | 404 if credential.source == Some(GitHubCredentialSource::App) => {
                Err(ended(Ending::Personal))
            }
            403 | 404 => Err(ended(Ending::Stop)),
            _ => Err(ended(Ending::Reconnect)),
        }
    }

    /// Reads up to the next change or the end; true for a change.
    async fn read(&mut self, mut open: Box<Open>) -> (Phase, bool) {
        let ending = loop {
            if let Some(frame) = open.frames.pop_front() {
                if frame.event == "github.stream.end" {
                    break ending_of(&frame.data);
                }
                open.changes += 1;
                return (Phase::Read(open), true);
            }
            if let Some(cause) = open.failure.take() {
                tracing::debug!(%cause, "pull request event stream failed");
                break Ending::Reconnect;
            }
            let chunk = tokio::select! {
                biased;
                chunk = open.body.next() => chunk,
                () = (self.events.sleep)(SILENCE_LIMIT) => Some(Err("silent".to_string())),
            };
            match chunk {
                Some(Ok(chunk)) => {
                    let Open {
                        decoder, frames, ..
                    } = &mut *open;
                    open.failure = decoder.feed(&chunk, frames).err();
                }
                Some(Err(cause)) => open.failure = Some(cause),
                // A close without GitHub's end frame is reconnected like one with it.
                None => break Ending::Reconnect,
            }
        };
        let lasted = (self.events.now)() - open.opened_at;
        let healthy = open.changes > 1 || lasted >= millis(HEALTHY_AFTER);
        (Phase::Ended { ending, healthy }, false)
    }

    async fn ended(&mut self, ending: Ending, healthy: bool) -> Phase {
        match ending {
            Ending::Stop => Phase::Stopped,
            Ending::Renew => {
                if let Some(held) = self.held.take() {
                    held.release().await;
                }
                self.events.backoff(0).await;
                Phase::Subscribe
            }
            Ending::Personal if self.personal => Phase::Stopped,
            Ending::Personal => {
                self.personal = true;
                Phase::Connect
            }
            Ending::Reconnect => {
                self.failures = if healthy { 0 } else { self.failures + 1 };
                if self.failures > MAX_FAILURES {
                    return Phase::Stopped;
                }
                self.events.backoff(self.failures).await;
                Phase::Connect
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use pretty_assertions::assert_eq;
    use tokio::sync::watch;

    use super::super::server_git_hub_credentials::Redacted;
    use super::super::server_git_hub_request_policy::{
        GitHubApiNotFoundError, GitHubApiResponseError,
    };
    use super::super::server_git_hub_rest::HttpResponse;
    use super::*;

    type Subscribed = Result<String, GitHubApiError>;

    struct FakeRest {
        subscribe: Box<dyn Fn(usize) -> Subscribed + Send + Sync>,
        signed_in: bool,
        posts: Mutex<Vec<Value>>,
        deletes: watch::Sender<Vec<String>>,
    }

    impl FakeRest {
        fn posts(&self) -> usize {
            self.posts.lock().unwrap().len()
        }
    }

    impl PullRequestEventsRest for FakeRest {
        fn rest(
            self: Arc<Self>,
            _: GitHubRequestContext,
            input: GitHubRestInput,
        ) -> BoxFuture<'static, Result<GitHubRestResponse, GitHubApiError>> {
            let answer = |status, body| GitHubRestResponse {
                status,
                headers: HashMap::new(),
                body,
                truncated: false,
                invalid_utf8: false,
            };
            let result = if input.method == Some(Method::DELETE) {
                self.deletes.send_modify(|deletes| deletes.push(input.path));
                Ok(answer(204, String::new()))
            } else {
                let count = {
                    let mut posts = self.posts.lock().unwrap();
                    posts.push(input.body.unwrap());
                    posts.len()
                };
                (self.subscribe)(count).map(|body| answer(201, body))
            };
            Box::pin(async move { result })
        }

        fn credential(
            self: Arc<Self>,
            _: GitHubRequestContext,
            _: String,
            personal: bool,
        ) -> BoxFuture<'static, Result<GitHubHeldCredential, GitHubApiError>> {
            let (token, fingerprint, source) = if personal {
                ("user-token", "user", GitHubCredentialSource::Gh)
            } else {
                ("app-token", "app", GitHubCredentialSource::App)
            };
            Box::pin(async move {
                Ok(GitHubHeldCredential {
                    source: Some(source),
                    token: Redacted::make(token.to_string()),
                    fingerprint: fingerprint.to_string(),
                })
            })
        }

        fn has_app_credential(self: Arc<Self>, _: String) -> BoxFuture<'static, bool> {
            Box::pin(async move { self.signed_in })
        }
    }

    fn fake_rest(
        subscribe: impl Fn(usize) -> Subscribed + Send + Sync + 'static,
        signed_in: bool,
    ) -> Arc<FakeRest> {
        Arc::new(FakeRest {
            subscribe: Box::new(subscribe),
            signed_in,
            posts: Mutex::default(),
            deletes: watch::Sender::default(),
        })
    }

    fn subscription(id: usize) -> Subscribed {
        let events_url = format!("https://api.github.com/event-subscriptions/{id}/events");
        Ok(json!({ "id": id, "events_url": events_url }).to_string())
    }

    /// Waiting takes no time, but moves the clock.
    fn events_of(
        rest: &Arc<FakeRest>,
        http_client: HttpClient,
    ) -> (Arc<GitHubPullRequestEvents>, Arc<AtomicI64>) {
        let clock = Arc::new(AtomicI64::new(0));
        let (time, slept) = (Arc::clone(&clock), Arc::clone(&clock));
        let events = GitHubPullRequestEvents {
            rest: Arc::clone(rest) as Arc<dyn PullRequestEventsRest>,
            http_client,
            now: Box::new(move || time.load(Ordering::SeqCst)),
            sleep: Box::new(move |duration| {
                let clock = Arc::clone(&slept);
                Box::pin(async move {
                    clock.fetch_add(millis(duration), Ordering::SeqCst);
                })
            }),
            paused_until: Mutex::default(),
        };
        (Arc::new(events), clock)
    }

    fn target(number: u64) -> PullRequestEventsInput {
        PullRequestEventsInput {
            host: "github.com".to_string(),
            repository: "pingdotgg/t3code".to_string(),
            number,
        }
    }

    fn sse(frames: &[(&str, &str)]) -> String {
        frames
            .iter()
            .map(|(event, data)| format!("event: {event}\ndata: {data}\n\n"))
            .collect()
    }

    fn response(status: u16, body: String) -> HttpResponse {
        HttpResponse {
            status,
            headers: HashMap::new(),
            body: stream::iter([Ok(body.into_bytes())]).boxed(),
        }
    }

    /// Answers each connection with the next of `answers`, and records it.
    fn http(answers: Vec<(u16, String)>) -> (HttpClient, Arc<Mutex<Vec<String>>>) {
        let connections = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&connections);
        let client: HttpClient = Arc::new(move |request| {
            let authorization = request
                .headers
                .iter()
                .find(|(name, _)| name == "authorization")
                .map(|(_, value)| value.clone())
                .unwrap();
            let mut seen = seen.lock().unwrap();
            let (status, body) = answers[seen.len()].clone();
            seen.push(format!("{} {authorization}", request.url));
            Box::pin(async move { Ok(response(status, body)) })
        });
        (client, connections)
    }

    fn no_stream() -> HttpClient {
        Arc::new(|_| panic!("no stream without a subscription"))
    }

    async fn count(events: &Arc<GitHubPullRequestEvents>, input: &PullRequestEventsInput) -> usize {
        events
            .events(&GitHubRequestContext::default(), input)
            .count()
            .await
    }

    // gitHubPullRequestEvents.test.ts:77
    #[tokio::test]
    async fn follows_a_pull_request_across_a_refused_app_token_reconnects_and_renewals() {
        let rest = fake_rest(subscription, true);
        let (client, connections) = http(vec![
            // The app is not installed on this repository; the user's own token reads it.
            (404, String::new()),
            (
                200,
                sse(&[
                    ("com.github.pull_request.head.changed.v1", "{}"),
                    (
                        "github.stream.end",
                        r#"{"outcome":"reconnect","reason":"shutdown"}"#,
                    ),
                ]),
            ),
            (
                200,
                sse(&[(
                    "github.stream.end",
                    r#"{"outcome":"subscription_ended","reason":"expired"}"#,
                )]),
            ),
            (200, ": heartbeat\n\n".to_string()),
        ]);
        let (events, _) = events_of(&rest, client);
        // An open per connection plus the head change.
        let changes = events
            .events(&GitHubRequestContext::default(), &target(15))
            .take(4)
            .count()
            .await;
        assert_eq!(changes, 4);
        assert_eq!(
            *connections.lock().unwrap(),
            [
                "https://api.github.com/event-subscriptions/1/events Bearer app-token",
                "https://api.github.com/event-subscriptions/1/events Bearer user-token",
                "https://api.github.com/event-subscriptions/1/events Bearer user-token",
                "https://api.github.com/event-subscriptions/2/events Bearer app-token",
            ]
        );
        assert_eq!(
            rest.posts.lock().unwrap()[0],
            json!({
                "resource_url": "https://github.com/pingdotgg/t3code/pull/15",
                "event_types": [
                    "com.github.pull_request.review.submitted.v1",
                    "com.github.pull_request.head.changed.v1",
                    "com.github.pull_request.state.changed.v1",
                    "com.github.pull_request.merge_conflict.v1",
                    "com.github.pull_request.check_suite.status.changed.v1",
                ],
            })
        );
        let mut deletes = rest.deletes.subscribe();
        let deletes = deletes.wait_for(|deletes| deletes.len() == 2).await;
        assert_eq!(
            *deletes.unwrap(),
            ["event-subscriptions/1", "event-subscriptions/2"]
        );
    }

    // gitHubPullRequestEvents.test.ts:130
    #[tokio::test]
    async fn gives_up_on_a_silent_stream_and_deletes_its_subscription() {
        let rest = fake_rest(subscription, true);
        let connections = Arc::new(AtomicI64::new(0));
        let counted = Arc::clone(&connections);
        // Answers, then never sends a byte, not even a keep-alive.
        let client: HttpClient = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {
                Ok(HttpResponse {
                    status: 200,
                    headers: HashMap::new(),
                    body: stream::pending().boxed(),
                })
            })
        });
        let (events, clock) = events_of(&rest, client);
        // One catch-up read per connection.
        assert_eq!(count(&events, &target(15)).await, 7);
        assert_eq!(connections.load(Ordering::SeqCst), 7);
        assert_eq!(rest.posts(), 1);
        assert_eq!(*rest.deletes.borrow(), ["event-subscriptions/1"]);
        assert!(clock.load(Ordering::SeqCst) <= 15 * 60_000);
    }

    // gitHubPullRequestEvents.test.ts:152
    #[tokio::test]
    async fn leaves_users_without_the_app_sign_in_other_hosts_and_refusals_to_polling() {
        let signed_out = fake_rest(subscription, false);
        let (events, _) = events_of(&signed_out, no_stream());
        assert_eq!(count(&events, &target(15)).await, 0);
        assert_eq!(signed_out.posts(), 0);

        let signed_in = fake_rest(subscription, true);
        let (events, _) = events_of(&signed_in, no_stream());
        let enterprise = PullRequestEventsInput {
            host: "ghe.example.com".to_string(),
            ..target(15)
        };
        assert_eq!(count(&events, &enterprise).await, 0);
        assert_eq!(signed_in.posts(), 0);

        let refused = fake_rest(|_| Err(refusal(403)), true);
        let (events, clock) = events_of(&refused, no_stream());
        assert_eq!(count(&events, &target(15)).await, 0);
        assert_eq!(count(&events, &target(16)).await, 0);
        // A refused account is not asked again for an hour.
        assert_eq!(refused.posts(), 1);
        clock.fetch_add(61 * 60_000, Ordering::SeqCst);
        assert_eq!(count(&events, &target(15)).await, 0);
        assert_eq!(refused.posts(), 2);

        let missing = fake_rest(
            |_| {
                Err(GitHubApiError::NotFound(GitHubApiNotFoundError {
                    host: "github.com".to_string(),
                    operation: "subscribePullRequestEvents".to_string(),
                    github_errors: None,
                    credential: None,
                }))
            },
            true,
        );
        let (events, _) = events_of(&missing, no_stream());
        assert_eq!(count(&events, &target(15)).await, 0);
        assert_eq!(count(&events, &target(15)).await, 0);
        // A pull request it cannot see is not asked again.
        assert_eq!(missing.posts(), 1);
        // Other pull requests on the host still subscribe.
        assert_eq!(count(&events, &target(16)).await, 0);
        assert_eq!(missing.posts(), 2);
    }

    fn refusal(status: u16) -> GitHubApiError {
        GitHubApiError::Response(GitHubApiResponseError {
            host: "github.com".to_string(),
            operation: "subscribePullRequestEvents".to_string(),
            status,
            github_errors: None,
            github_error_types: None,
        })
    }

    #[tokio::test]
    async fn pauses_ten_minutes_at_the_subscription_limit_and_not_at_all_for_other_failures() {
        for (status, after) in [(422, 1), (500, 2)] {
            let rest = fake_rest(move |_| Err(refusal(status)), true);
            let (events, clock) = events_of(&rest, no_stream());
            count(&events, &target(15)).await;
            clock.fetch_add(millis(LIMIT_PAUSE) - 1, Ordering::SeqCst);
            count(&events, &target(16)).await;
            assert_eq!(rest.posts(), after);
            clock.fetch_add(1, Ordering::SeqCst);
            count(&events, &target(16)).await;
            assert_eq!(rest.posts(), after + 1);
        }
    }

    #[tokio::test]
    async fn sends_the_token_to_githubs_api_only() {
        for url in [
            "https://api.github.com.example.com/x",
            "http://api.github.com/x",
            "https://api.github.com:8443/x",
            "nonsense",
        ] {
            let body = json!({ "id": "a", "events_url": url }).to_string();
            let rest = fake_rest(move |_| Ok(body.clone()), true);
            let (events, _) = events_of(&rest, no_stream());
            assert_eq!(count(&events, &target(15)).await, 0);
            assert_eq!(rest.posts(), 1);
        }
    }

    #[tokio::test]
    async fn stops_when_the_users_own_token_is_refused_too() {
        let rest = fake_rest(subscription, true);
        let (client, connections) = http(vec![(403, String::new()), (404, String::new())]);
        let (events, _) = events_of(&rest, client);
        assert_eq!(count(&events, &target(15)).await, 0);
        assert_eq!(connections.lock().unwrap().len(), 2);
        assert_eq!(*rest.deletes.borrow(), ["event-subscriptions/1"]);
    }

    #[test]
    fn backs_off_between_half_and_all_of_a_doubling_delay() {
        assert_eq!(backoff_delay(0, 0.0), Duration::from_millis(500));
        assert_eq!(backoff_delay(1, 1.0), Duration::from_secs(2));
        assert_eq!(backoff_delay(6, 1.0), Duration::from_secs(60));
    }
}
