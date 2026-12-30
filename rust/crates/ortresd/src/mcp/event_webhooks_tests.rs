//! The webhook cases of `MilestoneEvents.test.ts`, against an endpoint on this machine.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use pretty_assertions::assert_eq;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot, watch};

use super::*;
use crate::milestones::milestone_hub::{self, MilestoneHub, MilestoneReadOptions};

pub const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
const OTHER_SECRET: &str = "whsec_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
pub const START_MS: i64 = 1_772_359_200_000;

/// A clock the test moves, and sleeps that end by it.
#[derive(Clone)]
pub struct Time {
    now: Arc<watch::Sender<i64>>,
    sleeping: Arc<watch::Sender<Vec<i64>>>,
}

impl Default for Time {
    fn default() -> Self {
        Self {
            now: Arc::new(watch::Sender::new(START_MS)),
            sleeping: Arc::new(watch::Sender::new(Vec::new())),
        }
    }
}

impl Time {
    pub fn now(&self) -> i64 {
        *self.now.borrow()
    }

    pub fn clock(&self) -> Clock {
        let time = self.clone();
        Arc::new(move || time.now())
    }

    pub fn sleep(&self) -> Sleep {
        let time = self.clone();
        Arc::new(move |duration| {
            let until = time.now() + i64::try_from(duration.as_millis()).unwrap();
            let mut now = time.now.subscribe();
            time.sleeping.send_modify(|sleeping| sleeping.push(until));
            Box::pin(async move {
                let _ = now.wait_for(|now| *now >= until).await;
            })
        })
    }

    /// Waits until something sleeps until `after` from now, then goes there.
    pub async fn pass_to_sleeper(&self, after: i64) {
        let until = self.now() + after;
        let mut sleeping = self.sleeping.subscribe();
        sleeping
            .wait_for(|sleeping| sleeping.contains(&until))
            .await
            .unwrap();
        self.advance(after);
    }

    pub fn advance(&self, by: i64) {
        self.now.send_modify(|now| *now += by);
    }
}

pub struct Delivery {
    pub headers: HeaderMap,
    pub body: String,
}

impl Delivery {
    pub fn header(&self, name: &str) -> &str {
        self.headers[name].to_str().unwrap()
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

/// How the endpoint answers a verification.
#[derive(Clone, Copy, Default)]
pub enum Challenge {
    #[default]
    Echo,
    Wrong,
    /// The right answer in a body of this many bytes.
    Sized(usize),
    /// A body past the cap that never ends.
    Endless,
}

#[derive(Clone)]
struct Receiving {
    got: mpsc::UnboundedSender<Delivery>,
    status: Arc<AtomicU16>,
    challenge: Arc<Mutex<Challenge>>,
}

async fn receive(
    State(receiving): State<Receiving>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Body) {
    let body = String::from_utf8(body.to_vec()).unwrap();
    let message: Value = serde_json::from_str(&body).unwrap();
    let _ = receiving.got.send(Delivery { headers, body });
    if message["type"] == "verification" {
        let echoed = json!({ "challenge": message["challenge"] }).to_string();
        let reply = match *receiving.challenge.lock().unwrap() {
            Challenge::Echo => Body::from(echoed),
            Challenge::Wrong => Body::from(r#"{"challenge":"wrong"}"#),
            Challenge::Sized(size) => Body::from(format!("{echoed:<size$}")),
            Challenge::Endless => {
                let start = Bytes::from(format!("{echoed:<9000}"));
                let start = futures::stream::iter([Ok::<_, std::io::Error>(start)]);
                Body::from_stream(start.chain(futures::stream::pending()))
            }
        };
        return (StatusCode::OK, reply);
    }
    let status = receiving.status.load(Ordering::SeqCst);
    (StatusCode::from_u16(status).unwrap(), Body::empty())
}

/// An endpoint that echoes each challenge and answers the rest with `status`.
pub struct Receiver {
    pub url: String,
    pub got: mpsc::UnboundedReceiver<Delivery>,
    pub status: Arc<AtomicU16>,
    pub challenge: Arc<Mutex<Challenge>>,
}

impl Receiver {
    pub async fn listen() -> Self {
        let (got, received) = mpsc::unbounded_channel();
        let status = Arc::new(AtomicU16::new(200));
        let challenge = Arc::<Mutex<Challenge>>::default();
        let receiving = Receiving {
            got,
            status: Arc::clone(&status),
            challenge: Arc::clone(&challenge),
        };
        let app = Router::new().fallback(receive).with_state(receiving);
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let url = format!("http://{}/hook", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            url,
            got: received,
            status,
            challenge,
        }
    }

    pub async fn next(&mut self) -> Delivery {
        self.got.recv().await.unwrap()
    }
}

struct Fixture {
    webhooks: Webhooks,
    hub: MilestoneHub,
    time: Time,
    receiver: Receiver,
}

fn milestone(id: &str) -> Value {
    json!({
        "id": id,
        "type": "thread.run_settled",
        "occurredAt": "2026-03-01T10:00:00.000Z",
        "threadId": "thread-1",
    })
}

impl Fixture {
    async fn new() -> Self {
        let time = Time::default();
        let transport = McpWebhookTransport::new(&["127.0.0.1".to_owned()]);
        let webhooks = Webhooks::new(transport, time.clock(), time.sleep()).unwrap();
        let hub = milestone_hub::make(time.clock());
        Self {
            webhooks,
            hub,
            time,
            receiver: Receiver::listen().await,
        }
    }

    async fn subscribe_with(
        &self,
        principal: &str,
        url: &str,
        secret: &str,
        ttl_ms: Option<&Value>,
        ends: BoxFuture<'static, ()>,
    ) -> Result<Value, Refusal> {
        let delivery = (principal, url, secret);
        self.ask(delivery, ttl_ms, ends, Map::new(), None).await
    }

    async fn ask(
        &self,
        (principal, url, secret): (&str, &str, &str),
        ttl_ms: Option<&Value>,
        ends: BoxFuture<'static, ()>,
        arguments: Map<String, Value>,
        cursor: Option<&str>,
    ) -> Result<Value, Refusal> {
        let delivery = json!({ "mode": "webhook", "url": url, "secret": secret });
        let decode = || Ok(json!({ "types": ["thread.run_settled"] }));
        let hub = self.hub.clone();
        let open = move |filter| {
            hub.follow(&MilestoneReadOptions {
                filter: Some(filter),
                ..Default::default()
            })
        };
        let subscribe = Subscribe {
            request: Request {
                name: "thread.run_settled",
                arguments: &arguments,
                delivery: delivery.as_object().unwrap(),
            },
            cursor,
            ttl_ms,
            decode: &decode,
            open: &open,
            ends,
        };
        self.webhooks.subscribe(principal, subscribe).await
    }

    async fn subscribe(&self) -> Result<Value, Refusal> {
        let url = self.receiver.url.clone();
        let ends = Box::pin(std::future::pending());
        self.subscribe_with("client-session", &url, SECRET, None, ends)
            .await
    }
}

fn signed(secret: &str, delivery: &Delivery) -> String {
    let key = base64_bytes(secret.strip_prefix(SECRET_PREFIX).unwrap()).unwrap();
    let timestamp = delivery.header("webhook-timestamp").parse().unwrap();
    sign(
        &[key],
        delivery.header("webhook-id"),
        timestamp,
        &delivery.body,
    )
}

#[test]
fn signs_as_standard_webhooks_does() {
    let key = base64_bytes("MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw").unwrap();
    let signature = sign(
        &[key],
        "msg_p5jXN8AQM9LWM0D4loKWxJek",
        1_614_265_330,
        r#"{"test": 2432232314}"#,
    );
    assert_eq!(signature, "v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=");
}

#[test]
fn takes_only_a_whsec_secret_of_24_to_64_bytes() {
    let secret = |text: &str| parse_secret(Some(&json!(text))).map(|secret| secret.key.len());
    assert_eq!(secret(SECRET).unwrap(), 24);
    for refused in [
        "whsec_c2hvcnQ=",
        "MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
        "whsec_!!",
    ] {
        assert_eq!(secret(refused).unwrap_err().code, -32602, "{refused}");
    }
}

#[test]
fn grants_a_finite_time_within_its_limits() {
    for (suggested, granted) in [
        (Some(json!(1000)), MIN_TTL_MS),
        (Some(Value::Null), MAX_TTL_MS),
        (Some(json!(86_400_000)), MAX_TTL_MS),
        (None, DEFAULT_TTL_MS),
    ] {
        assert_eq!(grant_ttl(suggested.as_ref()), granted, "{suggested:?}");
    }
}

#[tokio::test]
async fn verifies_then_delivers_each_event_signed_and_retries() {
    let mut fixture = Fixture::new().await;
    let subscribed = fixture.subscribe().await.unwrap();
    let id = subscribed["id"].as_str().unwrap();
    assert!(id.starts_with("sub_") && id.len() == 36, "{id}");
    assert_eq!(subscribed["truncated"], false);
    let verification = fixture.receiver.next().await;
    assert!(
        verification
            .header("webhook-id")
            .starts_with("msg_verification_")
    );
    assert_eq!(verification.header("x-mcp-subscription-id"), id);
    assert_eq!(
        verification.header("webhook-signature"),
        signed(SECRET, &verification)
    );

    fixture.receiver.status.store(500, Ordering::SeqCst);
    fixture.hub.publish(milestone("one"));
    let first = fixture.receiver.next().await;
    assert_eq!(first.json()["name"], "thread.run_settled");
    assert_eq!(first.json()["eventId"], first.header("webhook-id"));
    assert_eq!(first.json()["data"], milestone("one"));
    assert_eq!(first.header("webhook-signature"), signed(SECRET, &first));
    fixture.receiver.status.store(200, Ordering::SeqCst);
    fixture.time.pass_to_sleeper(FIRST_RETRY_MS).await;
    let again = fixture.receiver.next().await;
    assert_eq!(again.header("webhook-id"), first.header("webhook-id"));
    assert!(again.header("webhook-timestamp") != first.header("webhook-timestamp"));

    // A rotation signs with both until the grace ends.
    let url = fixture.receiver.url.clone();
    let ends = Box::pin(std::future::pending());
    let refreshed = fixture
        .subscribe_with("client-session", &url, OTHER_SECRET, None, ends)
        .await
        .unwrap();
    assert_eq!(refreshed["id"], id);
    assert_eq!(refreshed["deliveryStatus"]["active"], true);
    fixture.hub.publish(milestone("two"));
    let both = fixture.receiver.next().await;
    let signatures = format!("{} {}", signed(OTHER_SECRET, &both), signed(SECRET, &both));
    assert_eq!(both.header("webhook-signature"), signatures);
}

#[tokio::test]
async fn gives_up_after_five_attempts_and_goes_on() {
    let mut fixture = Fixture::new().await;
    fixture.subscribe().await.unwrap();
    fixture.receiver.next().await;
    fixture.receiver.status.store(503, Ordering::SeqCst);
    fixture.hub.publish(milestone("one"));
    fixture.hub.publish(milestone("two"));
    let first = fixture.receiver.next().await;
    for wait in [30_000, 60_000, 120_000, 240_000] {
        fixture.time.pass_to_sleeper(wait).await;
        let again = fixture.receiver.next().await;
        assert_eq!(again.header("webhook-id"), first.header("webhook-id"));
    }
    assert_eq!(fixture.receiver.next().await.json()["data"]["id"], "two");
}

#[tokio::test]
async fn gives_up_at_once_on_a_410() {
    let mut fixture = Fixture::new().await;
    fixture.subscribe().await.unwrap();
    fixture.receiver.next().await;
    fixture.receiver.status.store(410, Ordering::SeqCst);
    fixture.hub.publish(milestone("one"));
    fixture.hub.publish(milestone("two"));
    assert_eq!(fixture.receiver.next().await.json()["data"]["id"], "one");
    assert_eq!(fixture.receiver.next().await.json()["data"]["id"], "two");
}

#[tokio::test]
async fn tells_the_endpoint_when_the_session_ends_and_forgets_the_subscription() {
    let mut fixture = Fixture::new().await;
    let (end, ended) = oneshot::channel::<()>();
    let url = fixture.receiver.url.clone();
    let ends = Box::pin(async move {
        let _ = ended.await;
    });
    fixture
        .subscribe_with("client-session", &url, SECRET, None, ends)
        .await
        .unwrap();
    fixture.receiver.next().await;
    end.send(()).unwrap();
    let terminated = fixture.receiver.next().await;
    assert!(
        terminated
            .header("webhook-id")
            .starts_with("msg_terminated_")
    );
    assert_eq!(
        terminated.json(),
        json!({
            "type": "terminated",
            "error": {
                "code": -32024,
                "message": "Access revoked",
                "data": { "reason": "Access revoked" },
            },
        })
    );
    assert!(
        lock(&fixture.webhooks.owner.0.kept)
            .subscriptions
            .is_empty()
    );
}

#[tokio::test]
async fn refuses_what_it_may_not_reach_or_keep() {
    let fixture = Fixture::new().await;
    let subscribe = async |url: &str| {
        let ends = Box::pin(std::future::pending());
        let refused = fixture.subscribe_with("client-session", url, SECRET, None, ends);
        refused.await.unwrap_err().message
    };
    assert_eq!(
        subscribe("http://example.com/hook").await,
        "delivery.url must use https"
    );
    assert_eq!(
        subscribe("https://10.0.0.1/hook").await,
        "delivery.url is not allowed"
    );
    assert_eq!(
        subscribe("https://a:b@example.com/").await,
        "delivery.url must not carry credentials"
    );
    assert_eq!(
        subscribe("nowhere").await,
        "delivery.url is not a valid URL"
    );

    let url = &fixture.receiver.url;
    for number in 0..MAX_SUBSCRIPTIONS_PER_PRINCIPAL {
        let ends = Box::pin(std::future::pending());
        let url = format!("{url}?n={number}");
        let subscribed = fixture.subscribe_with("client-session", &url, SECRET, None, ends);
        // Past ten handshakes a minute the host is left alone.
        if let Err(refusal) = subscribed.await {
            assert_eq!(
                refusal.message,
                "Too many callback verifications for this host"
            );
            fixture.time.advance(MINUTE_MS);
            let ends = Box::pin(std::future::pending());
            fixture
                .subscribe_with("client-session", &url, SECRET, None, ends)
                .await
                .unwrap();
        }
    }
    let ends = Box::pin(std::future::pending());
    let one_more = fixture.subscribe_with("client-session", url, SECRET, None, ends);
    let refusal = one_more.await.unwrap_err();
    assert_eq!(refusal.code, -32025);
    assert_eq!(
        refusal.data,
        Some(json!({ "limit": "subscriptions", "max": 100 }))
    );
}

fn never() -> BoxFuture<'static, ()> {
    Box::pin(std::future::pending())
}

/// Each number is a subscription of its own to one URL.
fn numbered(number: usize) -> Map<String, Value> {
    let mut arguments = Map::new();
    arguments.insert("n".to_owned(), json!(number));
    arguments
}

impl Fixture {
    async fn lasting(&self, ttl_ms: u64) -> Result<Value, Refusal> {
        let url = self.receiver.url.clone();
        let ttl_ms = json!(ttl_ms);
        self.subscribe_with("client-session", &url, SECRET, Some(&ttl_ms), never())
            .await
    }

    fn kept(&self) -> usize {
        lock(&self.webhooks.owner.0.kept).subscriptions.len()
    }

    /// Lets the delivery tasks run until the subscriptions are gone.
    async fn gone(&self) {
        while self.kept() > 0 {
            tokio::task::yield_now().await;
        }
    }
}

#[tokio::test]
async fn refuses_a_wrong_challenge_and_answers_it_from_memory_for_a_while() {
    let mut fixture = Fixture::new().await;
    *fixture.receiver.challenge.lock().unwrap() = Challenge::Wrong;
    let refusal = fixture.subscribe().await.unwrap_err();
    assert_eq!(refusal.code, -32027);
    assert_eq!(refusal.data, Some(json!({ "reason": "challenge_failed" })));
    fixture.receiver.next().await;

    *fixture.receiver.challenge.lock().unwrap() = Challenge::Echo;
    assert_eq!(fixture.subscribe().await.unwrap_err().code, -32027);
    assert!(fixture.receiver.got.try_recv().is_err());

    fixture.time.advance(FAILED_FOR_MS);
    fixture.subscribe().await.unwrap();
}

#[tokio::test]
async fn reads_no_more_of_a_challenge_answer_than_8192_bytes() {
    for (challenge, accepted) in [
        (Challenge::Sized(8_192), true),
        (Challenge::Sized(8_193), false),
        (Challenge::Endless, false),
    ] {
        let fixture = Fixture::new().await;
        *fixture.receiver.challenge.lock().unwrap() = challenge;
        assert_eq!(fixture.subscribe().await.is_ok(), accepted);
    }
}

#[tokio::test]
async fn says_it_left_a_gap_until_the_client_shows_it_saw_past_it() {
    let mut fixture = Fixture::new().await;
    let url = fixture.receiver.url.clone();
    fixture.subscribe().await.unwrap();
    fixture.receiver.next().await;
    fixture.receiver.status.store(410, Ordering::SeqCst);
    // More than the follower keeps, before it runs.
    for number in 0..300 {
        let mut elsewhere = milestone(&number.to_string());
        elsewhere["type"] = json!("thread.needs_input");
        fixture.hub.publish(elsewhere);
    }
    let gap = fixture.receiver.next().await;
    assert!(gap.header("webhook-id").starts_with("msg_gap_"));
    assert_eq!(gap.json()["type"], "gap");
    let cursor = gap.json()["cursor"].as_str().unwrap().to_owned();

    let delivery = ("client-session", url.as_str(), SECRET);
    let refresh = async |cursor: Option<&str>| {
        let refreshed = fixture.ask(delivery, None, never(), Map::new(), cursor);
        refreshed.await.unwrap()
    };
    // The task keeps the gap once it has read the 410.
    let mut refreshed = refresh(None).await;
    while refreshed["truncated"] == false {
        tokio::task::yield_now().await;
        refreshed = refresh(None).await;
    }
    assert_eq!(refresh(None).await["truncated"], true);
    assert_eq!(refresh(Some(&cursor)).await["truncated"], false);
}

#[tokio::test]
async fn gives_each_subscription_its_own_delivery_id() {
    let mut fixture = Fixture::new().await;
    let url = fixture.receiver.url.clone();
    for number in [1, 2] {
        let delivery = ("client-session", url.as_str(), SECRET);
        let subscribed = fixture.ask(delivery, None, never(), numbered(number), None);
        subscribed.await.unwrap();
    }
    fixture.receiver.next().await;
    fixture.hub.publish(milestone("one"));
    let first = fixture.receiver.next().await;
    let second = fixture.receiver.next().await;
    assert_eq!(first.json()["data"], second.json()["data"]);
    assert_ne!(first.header("webhook-id"), second.header("webhook-id"));
}

#[tokio::test]
async fn ends_a_subscription_when_its_time_runs_out() {
    let fixture = Fixture::new().await;
    fixture.lasting(1_000).await.unwrap();
    fixture.time.pass_to_sleeper(MIN_TTL_MS).await;
    fixture.gone().await;
}

#[tokio::test]
async fn follows_a_deadline_that_a_refresh_moves() {
    let fixture = Fixture::new().await;
    fixture.lasting(120_000).await.unwrap();
    fixture.lasting(60_000).await.unwrap();
    fixture.time.pass_to_sleeper(60_000).await;
    fixture.gone().await;

    // A refresh at the deadline keeps it.
    fixture.lasting(60_000).await.unwrap();
    fixture.time.advance(60_000);
    fixture.lasting(60_000).await.unwrap();
    fixture.time.advance(30_000);
    tokio::task::yield_now().await;
    assert_eq!(fixture.kept(), 1);
}

#[tokio::test]
async fn holds_the_cap_against_subscribes_at_once() {
    let fixture = Fixture::new().await;
    let url = fixture.receiver.url.clone();
    let delivery = ("client-session", url.as_str(), SECRET);
    for number in 0..MAX_SUBSCRIPTIONS_PER_PRINCIPAL - 1 {
        let subscribed = fixture.ask(delivery, None, never(), numbered(number), None);
        subscribed.await.unwrap();
    }
    // A new URL, so that both wait for its handshake.
    let other = format!("{url}?other");
    let delivery = ("client-session", other.as_str(), SECRET);
    let (one, two) = tokio::join!(
        fixture.ask(delivery, None, never(), numbered(100), None),
        fixture.ask(delivery, None, never(), numbered(101), None),
    );
    assert!(one.is_ok() != two.is_ok());
    assert_eq!(one.and(two).unwrap_err().code, -32025);
    assert_eq!(fixture.kept(), MAX_SUBSCRIPTIONS_PER_PRINCIPAL);
}
