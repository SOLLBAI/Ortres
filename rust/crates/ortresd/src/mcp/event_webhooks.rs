//! Webhook delivery of MCP events (SEP-3415), as effect's internal/mcpWebhooks.ts does it for
//! Node: subscription identity, Standard Webhooks signing, the endpoint verification handshake
//! and the delivery loop. Subscriptions live in memory and every grant is finite.

use std::collections::{HashMap, HashSet, VecDeque};
use std::error::Error as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use hmac::{Hmac, Mac as _};
use ortres_shared::js_json::stringify;
use reqwest::Url;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use tokio::sync::{Notify, oneshot, watch};

use super::mcp_webhook_transport::McpWebhookTransport;
use crate::milestones::milestone_events::occurrence;
use crate::milestones::milestone_hub::MilestoneFollowItem;
use crate::payload_signer::base64url_decode;
use crate::terminal_wire::base64url as base64url_encode;

const MINUTE_MS: i64 = 60_000;
const MIN_TTL_MS: i64 = MINUTE_MS;
const MAX_TTL_MS: i64 = 60 * MINUTE_MS;
const DEFAULT_TTL_MS: i64 = 15 * MINUTE_MS;
const MAX_ATTEMPTS: u32 = 5;
/// Retries wait 30 s, 1, 2 and 4 minutes.
const FIRST_RETRY_MS: i64 = 30_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Deliveries signed with the old secret before a rotation still verify for this long.
const ROTATION_GRACE_MS: i64 = 5 * MINUTE_MS;
const VERIFIED_FOR_MS: i64 = MAX_TTL_MS;
/// A failed challenge is answered from here, so repeated subscribes cannot flood the endpoint.
const FAILED_FOR_MS: i64 = 5 * MINUTE_MS;
const VERIFICATIONS_PER_HOST_PER_MINUTE: usize = 10;
const MAX_SUBSCRIPTIONS_PER_PRINCIPAL: usize = 100;
const MAX_CHALLENGE_RESPONSE_BYTES: usize = 8_192;
const MAX_CURSORS_SINCE_GAP: usize = 1_024;
const SECRET_PREFIX: &str = "whsec_";

const INVALID_PARAMS: i32 = -32602;
pub const NOT_FOUND: i32 = -32023;
pub const FORBIDDEN: i32 = -32024;
const RESOURCE_EXHAUSTED: i32 = -32025;
const CALLBACK_ENDPOINT: i32 = -32027;

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
pub type Sleep = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;
/// What an event type's `stream` opens: where it starts, whether that skips some, and its items.
pub type Opened = (String, bool, BoxStream<'static, MilestoneFollowItem>);

/// The JSON-RPC error a client is told.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub code: i32,
    pub message: String,
    pub data: Option<Value>,
}

impl Refusal {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    /// `wireError`.
    pub fn wire(&self) -> Value {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(data) = &self.data {
            error["data"] = data.clone();
        }
        error
    }
}

/// What `events/subscribe` and `events/unsubscribe` ask.
pub struct Request<'a> {
    pub name: &'static str,
    pub arguments: &'a Map<String, Value>,
    pub delivery: &'a Map<String, Value>,
}

pub struct Subscribe<'a> {
    pub request: Request<'a>,
    pub cursor: Option<&'a str>,
    /// Absent suggests none, and `null` the longest.
    pub ttl_ms: Option<&'a Value>,
    /// The event type's argument codec, run before the endpoint is contacted.
    pub decode: &'a (dyn Fn() -> Result<Value, Refusal> + Send + Sync),
    /// The event type's `stream`, from the decoded filter.
    pub open: &'a (dyn Fn(Value) -> Opened + Send + Sync),
    /// Ends when the client's session does.
    pub ends: BoxFuture<'static, ()>,
}

struct Secret {
    text: String,
    key: Vec<u8>,
}

struct Subscription {
    id: String,
    principal: String,
    url: Url,
    state: Mutex<State>,
    deadline_moved: Notify,
}

/// The set, and the order they came in.
type CursorsSinceGap = (HashSet<Option<String>>, VecDeque<Option<String>>);

struct State {
    secret: Secret,
    previous: Option<(Vec<u8>, i64)>,
    expires_at: i64,
    /// Everything at or before it was acknowledged or given up on.
    watermark: Option<String>,
    last_delivery_at: Option<i64>,
    last_error: Option<&'static str>,
    /// After a gap whose envelope the endpoint never took: the cursors handed out since, any of
    /// which a refresh presents to say it saw past the gap. Until then each is truncated.
    cursors_since_gap: Option<CursorsSinceGap>,
}

struct Live {
    subscription: Arc<Subscription>,
    /// Dropped to end the delivering task.
    _stop: oneshot::Sender<()>,
}

type Verified = Option<Result<(), &'static str>>;

#[derive(Default)]
struct Kept {
    subscriptions: HashMap<String, Live>,
    /// Subscribes past the principal check that have not created their subscription yet.
    pending: HashMap<String, usize>,
    verified: HashMap<(String, String), i64>,
    failed: HashMap<(String, String), (i64, &'static str)>,
    verifying: HashMap<(String, String), watch::Receiver<Verified>>,
    by_host: HashMap<String, Vec<i64>>,
}

struct Inner {
    transport: McpWebhookTransport,
    client: reqwest::Client,
    clock: Clock,
    sleep: Sleep,
    kept: Mutex<Kept>,
}

/// The subscriptions end with the last clone.
struct Owner(Arc<Inner>);

impl Drop for Owner {
    fn drop(&mut self) {
        lock(&self.0.kept).subscriptions.clear();
    }
}

#[derive(Clone)]
pub struct Webhooks {
    owner: Arc<Owner>,
}

enum Outcome {
    Delivered(Option<String>),
    Failed {
        category: &'static str,
        retryable: bool,
    },
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The slot of a subscribe that has not made its subscription yet.
struct Slot<'a> {
    inner: &'a Inner,
    principal: &'a str,
    held: bool,
}

impl Slot<'_> {
    /// Under the lock that adds the subscription, so that nothing counts neither.
    fn give_back(mut self, kept: &mut Kept) {
        self.held = false;
        kept.free_slot(self.principal);
    }
}

impl Kept {
    fn free_slot(&mut self, principal: &str) {
        if let Some(held) = self.pending.get_mut(principal) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                self.pending.remove(principal);
            }
        }
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if self.held {
            lock(&self.inner.kept).free_slot(self.principal);
        }
    }
}

/// Gives up the handshake others wait for, also when its request is dropped.
struct Handshake<'a> {
    inner: &'a Inner,
    key: &'a (String, String),
}

impl Drop for Handshake<'_> {
    fn drop(&mut self) {
        lock(&self.inner.kept).verifying.remove(self.key);
    }
}

/// `canonicalJson`: object keys sorted, so equal arguments serialize equally.
fn canonical_json(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(canonical_json).collect();
            format!("[{}]", items.join(","))
        }
        Value::Object(fields) => {
            let mut entries: Vec<(&String, &Value)> = fields.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            let entries: Vec<String> = entries
                .into_iter()
                .map(|(key, value)| {
                    let key = stringify(&Value::from(key.as_str())).unwrap_or_default();
                    format!("{key}:{}", canonical_json(value))
                })
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        other => stringify(other).unwrap_or_else(|_| "null".to_owned()),
    }
}

fn parse_url(transport: &McpWebhookTransport, value: Option<&Value>) -> Result<Url, Refusal> {
    let Some(text) = value.and_then(Value::as_str) else {
        return Err(Refusal::invalid("delivery.url is required"));
    };
    let mut url =
        Url::parse(text).map_err(|_| Refusal::invalid("delivery.url is not a valid URL"))?;
    let plaintext = url.scheme() == "http" && transport.allows_plaintext(&url);
    if url.scheme() != "https" && !plaintext {
        return Err(Refusal::invalid("delivery.url must use https"));
    }
    if !url.username().is_empty() || url.password().is_some_and(|password| !password.is_empty()) {
        return Err(Refusal::invalid("delivery.url must not carry credentials"));
    }
    url.set_fragment(None);
    Ok(url)
}

/// The bytes of padded standard base64.
fn base64_bytes(text: &str) -> Option<Vec<u8>> {
    let data = text.trim_end_matches('=');
    let padding = text.len() - data.len();
    let known = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'+' || byte == b'/';
    if !text.len().is_multiple_of(4) || padding > 2 || !data.bytes().all(known) {
        return None;
    }
    base64url_decode(&data.replace('+', "-").replace('/', "_"))
}

fn parse_secret(value: Option<&Value>) -> Result<Secret, Refusal> {
    let text = value.and_then(Value::as_str);
    let secret = text.and_then(|text| {
        let key = base64_bytes(text.strip_prefix(SECRET_PREFIX)?)?;
        (24..=64).contains(&key.len()).then(|| Secret {
            text: text.to_owned(),
            key,
        })
    });
    secret.ok_or_else(|| {
        Refusal::invalid("delivery.secret must be whsec_ and the base64 of 24 to 64 random bytes")
    })
}

/// `grantTtl`.
fn grant_ttl(suggested: Option<&Value>) -> i64 {
    match suggested {
        None => DEFAULT_TTL_MS,
        Some(value) => value.as_f64().map_or(MAX_TTL_MS, |ms| {
            ms.clamp(MIN_TTL_MS as f64, MAX_TTL_MS as f64) as i64
        }),
    }
}

fn hashed(text: &str) -> String {
    let mut id = base64url_encode(&Sha256::digest(text.as_bytes()));
    id.truncate(22);
    id
}

fn subscription_id(principal: &str, url: &Url, request: &Request<'_>) -> String {
    let identity = json!([principal, url.as_str(), request.name, request.arguments]);
    let digest = hex::encode(Sha256::digest(canonical_json(&identity).as_bytes()));
    format!("sub_{}", &digest[..32])
}

/// High entropy and unrelated to the event; a retry reuses it.
fn message_id(prefix: &str) -> Option<String> {
    let mut bytes = [0; 18];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{prefix}_{}", base64url_encode(&bytes)))
}

fn sign(keys: &[Vec<u8>], webhook_id: &str, timestamp: i64, body: &str) -> String {
    let signed = format!("{webhook_id}.{timestamp}.{body}");
    let tags = keys.iter().filter_map(|key| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
        mac.update(signed.as_bytes());
        let tag = mac.finalize().into_bytes();
        Some(format!(
            "v1,{}",
            crate::auth_mtls_pki::base64_encode_bytes(&tag)
        ))
    });
    tags.collect::<Vec<_>>().join(" ")
}

/// Only the kind of failure is read, never what the endpoint sent.
fn transport_category(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        return "timeout";
    }
    let mut cause = error.source();
    while let Some(current) = cause {
        let text = current.to_string();
        if ["certificate", "Certificate", "TLS", "tls handshake"]
            .iter()
            .any(|mark| text.contains(mark))
        {
            return "tls_error";
        }
        cause = current.source();
    }
    "connection_refused"
}

/// `None` for an answer past the cap, which is not read further.
async fn read_capped(response: reqwest::Response) -> Result<Option<String>, reqwest::Error> {
    let mut body = response.bytes_stream();
    let mut read = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        if read.len() + chunk.len() > MAX_CHALLENGE_RESPONSE_BYTES {
            return Ok(None);
        }
        read.extend_from_slice(&chunk);
    }
    Ok(Some(String::from_utf8_lossy(&read).into_owned()))
}

fn iso(millis: i64) -> String {
    crate::iso::format(millis as f64).unwrap_or_default()
}

fn callback_error(category: &str) -> Refusal {
    let message = format!("The callback endpoint failed verification: {category}");
    Refusal::new(CALLBACK_ENDPOINT, message).with(json!({ "reason": category }))
}

fn advance(subscription: &Subscription, cursor: Option<String>) {
    let mut state = lock(&subscription.state);
    state.watermark.clone_from(&cursor);
    if let Some((since, order)) = &mut state.cursors_since_gap
        && since.insert(cursor.clone())
    {
        order.push_back(cursor);
        if order.len() > MAX_CURSORS_SINCE_GAP
            && let Some(oldest) = order.pop_front()
        {
            since.remove(&oldest);
        }
    }
}

impl Webhooks {
    pub fn new(
        transport: McpWebhookTransport,
        clock: Clock,
        sleep: Sleep,
    ) -> reqwest::Result<Self> {
        let client = transport.client()?;
        Ok(Self {
            owner: Arc::new(Owner(Arc::new(Inner {
                transport,
                client,
                clock,
                sleep,
                kept: Mutex::default(),
            }))),
        })
    }

    pub async fn subscribe(
        &self,
        principal: &str,
        subscribe: Subscribe<'_>,
    ) -> Result<Value, Refusal> {
        let request = &subscribe.request;
        let delivery = request.delivery;
        if delivery.get("mode").is_some_and(|mode| mode != "webhook") {
            return Err(Refusal::invalid("delivery.mode must be 'webhook'"));
        }
        let inner = &self.owner.0;
        let url = parse_url(&inner.transport, delivery.get("url"))?;
        let secret = parse_secret(delivery.get("secret"))?;
        let id = subscription_id(principal, &url, request);
        let now = (inner.clock)();
        let expires_at = now + grant_ttl(subscribe.ttl_ms);
        let slot = {
            let mut kept = lock(&inner.kept);
            if let Some(live) = kept.subscriptions.get(&id) {
                let live = &live.subscription;
                return Ok(refresh(live, secret, expires_at, now, subscribe.cursor));
            }
            // The slot is taken before anything waits, so that concurrent subscribes cannot
            // pass the cap.
            let of_principal = kept.subscriptions.values();
            let of_principal = of_principal
                .filter(|live| live.subscription.principal == principal)
                .count();
            let pending = kept.pending.get(principal).copied().unwrap_or_default();
            if pending + of_principal >= MAX_SUBSCRIPTIONS_PER_PRINCIPAL {
                return Err(
                    Refusal::new(RESOURCE_EXHAUSTED, "Too many webhook subscriptions").with(
                        json!({ "limit": "subscriptions", "max": MAX_SUBSCRIPTIONS_PER_PRINCIPAL }),
                    ),
                );
            }
            *kept.pending.entry(principal.to_owned()).or_default() += 1;
            Slot {
                inner,
                principal,
                held: true,
            }
        };
        // One answer whether the host is private or does not resolve, so it reveals neither.
        if inner.transport.check(&url).await.is_err() {
            return Err(Refusal::invalid("delivery.url is not allowed"));
        }
        let subscription = Arc::new(Subscription {
            id: id.clone(),
            principal: principal.to_owned(),
            url,
            state: Mutex::new(State {
                secret,
                previous: None,
                expires_at,
                watermark: subscribe.cursor.map(str::to_owned),
                last_delivery_at: None,
                last_error: None,
                cursors_since_gap: None,
            }),
            deadline_moved: Notify::new(),
        });
        let filter = (subscribe.decode)()?;
        self.verify(&subscription).await?;
        let mut kept = lock(&inner.kept);
        slot.give_back(&mut kept);
        // A concurrent subscribe for the same key may have finished while this one verified.
        if let Some(live) = kept.subscriptions.get(&id) {
            let secret = lock(&subscription.state).secret.text.clone();
            let secret = parse_secret(Some(&Value::from(secret)))?;
            let live = &live.subscription;
            return Ok(refresh(live, secret, expires_at, now, subscribe.cursor));
        }
        let (cursor, truncated, items) = (subscribe.open)(filter);
        lock(&subscription.state).watermark = Some(cursor.clone());
        let (stop, stopped) = oneshot::channel();
        let delivering = lifetime(
            Arc::clone(inner),
            Arc::clone(&subscription),
            request.name,
            items,
            subscribe.ends,
        );
        tokio::spawn(async move {
            tokio::select! {
                _ = stopped => {}
                () = delivering => {}
            }
        });
        let live = Live {
            subscription,
            _stop: stop,
        };
        kept.subscriptions.insert(id.clone(), live);
        Ok(json!({
            "id": id,
            "refreshBefore": iso(expires_at),
            "cursor": cursor,
            "truncated": truncated,
        }))
    }

    pub fn unsubscribe(&self, principal: &str, request: &Request<'_>) -> Result<(), Refusal> {
        let inner = &self.owner.0;
        let url = parse_url(&inner.transport, request.delivery.get("url"))?;
        let id = subscription_id(principal, &url, request);
        if lock(&inner.kept).subscriptions.remove(&id).is_none() {
            return Err(Refusal::new(NOT_FOUND, "No webhook subscription matches")
                .with(json!({ "kind": "subscription" })));
        }
        Ok(())
    }

    /// Cached per principal and URL either way; concurrent subscribes share one handshake.
    async fn verify(&self, subscription: &Subscription) -> Result<(), Refusal> {
        let inner = &self.owner.0;
        let key = (
            subscription.principal.clone(),
            subscription.url.as_str().to_owned(),
        );
        loop {
            let waiting = {
                let now = (inner.clock)();
                let mut kept = lock(&inner.kept);
                kept.verified.retain(|_, until| *until > now);
                kept.failed.retain(|_, (until, _)| *until > now);
                if kept.verified.contains_key(&key) {
                    return Ok(());
                }
                if let Some((_, category)) = kept.failed.get(&key) {
                    return Err(callback_error(category));
                }
                match kept.verifying.get(&key) {
                    Some(running) => Ok(running.clone()),
                    None => {
                        let host = subscription.url.host_str().unwrap_or_default().to_owned();
                        kept.by_host.retain(|_, times| {
                            times.retain(|at| *at > now - MINUTE_MS);
                            !times.is_empty()
                        });
                        let recent = kept.by_host.entry(host).or_default();
                        if recent.len() >= VERIFICATIONS_PER_HOST_PER_MINUTE {
                            let message = "Too many callback verifications for this host";
                            return Err(Refusal::new(RESOURCE_EXHAUSTED, message).with(json!({
                                "limit": "verifications",
                                "max": VERIFICATIONS_PER_HOST_PER_MINUTE,
                            })));
                        }
                        recent.push(now);
                        let (done, running) = watch::channel(None);
                        kept.verifying.insert(key.clone(), running);
                        Err(done)
                    }
                }
            };
            match waiting {
                Ok(mut running) => {
                    // Given up with its request when the channel closes without an answer.
                    let answered = running.wait_for(Option::is_some).await;
                    let answered = answered.ok().and_then(|answer| *answer);
                    if let Some(answer) = answered {
                        return answer.map_err(callback_error);
                    }
                }
                Err(done) => {
                    let handshake = Handshake { inner, key: &key };
                    let answer = handshake_with(inner, subscription).await;
                    let now = (inner.clock)();
                    {
                        let mut kept = lock(&inner.kept);
                        match answer {
                            Ok(()) => {
                                kept.verified.insert(key.clone(), now + VERIFIED_FOR_MS);
                            }
                            Err(category) => {
                                let until = (now + FAILED_FOR_MS, category);
                                kept.failed.insert(key.clone(), until);
                            }
                        }
                    }
                    drop(handshake);
                    let _ = done.send(Some(answer));
                    return answer.map_err(callback_error);
                }
            }
        }
    }
}

fn refresh(
    subscription: &Subscription,
    secret: Secret,
    expires_at: i64,
    now: i64,
    cursor: Option<&str>,
) -> Value {
    let mut state = lock(&subscription.state);
    if state.secret.text != secret.text {
        let old = std::mem::replace(&mut state.secret, secret);
        state.previous = Some((old.key, now + ROTATION_GRACE_MS));
    }
    state.expires_at = expires_at;
    subscription.deadline_moved.notify_one();
    // Kept until the client shows a cursor from past the gap, so a lost response hides nothing.
    let cursor = cursor.map(str::to_owned);
    if let Some((since, _)) = &state.cursors_since_gap
        && since.contains(&cursor)
    {
        state.cursors_since_gap = None;
    }
    json!({
        "id": subscription.id,
        "refreshBefore": iso(expires_at),
        "cursor": state.watermark,
        "truncated": state.cursors_since_gap.is_some(),
        "deliveryStatus": {
            "active": true,
            "lastDeliveryAt": state.last_delivery_at.map(iso),
            "lastError": state.last_error,
        },
    })
}

async fn handshake_with(inner: &Inner, subscription: &Subscription) -> Result<(), &'static str> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| "challenge_failed")?;
    let challenge = base64url_encode(&bytes);
    let body = json!({ "type": "verification", "challenge": challenge }).to_string();
    let webhook_id = message_id("msg_verification").ok_or("challenge_failed")?;
    let echoed = match send(inner, subscription, &body, &webhook_id, true).await {
        Outcome::Failed { category, .. } => return Err(category),
        Outcome::Delivered(body) => body,
    };
    let echoed = echoed.and_then(|body| serde_json::from_str::<Value>(&body).ok());
    let echoed = echoed.as_ref().and_then(|body| body["challenge"].as_str());
    let same = echoed.is_some_and(|echoed| echoed.as_bytes().ct_eq(challenge.as_bytes()).into());
    if same {
        Ok(())
    } else {
        Err("challenge_failed")
    }
}

/// One POST. The timestamp and signature are fresh on every attempt.
async fn send(
    inner: &Inner,
    subscription: &Subscription,
    body: &str,
    webhook_id: &str,
    reads_body: bool,
) -> Outcome {
    if inner.transport.check(&subscription.url).await.is_err() {
        return Outcome::Failed {
            category: "connection_refused",
            retryable: true,
        };
    }
    let now = (inner.clock)();
    let timestamp = now.div_euclid(1000);
    let keys = {
        let state = lock(&subscription.state);
        let previous = state.previous.as_ref().filter(|(_, until)| now < *until);
        std::iter::once(state.secret.key.clone())
            .chain(previous.map(|(key, _)| key.clone()))
            .collect::<Vec<_>>()
    };
    let request = inner
        .client
        .post(subscription.url.clone())
        .header("webhook-id", webhook_id)
        .header("webhook-timestamp", timestamp.to_string())
        .header(
            "webhook-signature",
            sign(&keys, webhook_id, timestamp, body),
        )
        .header("x-mcp-subscription-id", &subscription.id)
        .header("content-type", "application/json")
        .body(body.to_owned());
    let posted = async move {
        let response = request.send().await?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Ok(Outcome::Failed {
                category: if status >= 500 {
                    "http_5xx"
                } else {
                    "http_4xx"
                },
                retryable: status != 410 && status != 413,
            });
        }
        // Dropping the response aborts its body, so a delivery never downloads it.
        Ok::<_, reqwest::Error>(Outcome::Delivered(if reads_body {
            read_capped(response).await?
        } else {
            None
        }))
    };
    match tokio::time::timeout(REQUEST_TIMEOUT, posted).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => Outcome::Failed {
            category: transport_category(&error),
            retryable: true,
        },
        Err(_) => Outcome::Failed {
            category: "timeout",
            retryable: true,
        },
    }
}

/// Retries with backoff; gives up after a 410, a 413 or the last attempt. True once delivered.
async fn deliver(
    inner: &Inner,
    subscription: &Arc<Subscription>,
    body: &str,
    webhook_id: &str,
) -> bool {
    let mut attempt = 1;
    loop {
        // A subscription that ended may have been replaced under its id.
        let replaced = lock(&inner.kept)
            .subscriptions
            .get(&subscription.id)
            .is_some_and(|live| !Arc::ptr_eq(&live.subscription, subscription));
        if replaced {
            return false;
        }
        let started_at = (inner.clock)();
        match send(inner, subscription, body, webhook_id, false).await {
            Outcome::Delivered(_) => {
                let mut state = lock(&subscription.state);
                state.last_delivery_at = Some((inner.clock)());
                state.last_error = None;
                return true;
            }
            Outcome::Failed {
                category,
                retryable,
            } => {
                lock(&subscription.state).last_error = Some(category);
                if !retryable || attempt >= MAX_ATTEMPTS {
                    return false;
                }
            }
        }
        // Counted from the attempt's start, so a slow endpoint does not stretch the window.
        let wait = started_at + (FIRST_RETRY_MS << (attempt - 1)) - (inner.clock)();
        if let Ok(wait) = u64::try_from(wait)
            && wait > 0
        {
            (inner.sleep)(Duration::from_millis(wait)).await;
        }
        attempt += 1;
    }
}

async fn control(inner: &Inner, subscription: &Arc<Subscription>, kind: &str, body: Value) -> bool {
    let Some(webhook_id) = message_id(&format!("msg_{kind}")) else {
        return false;
    };
    deliver(inner, subscription, &body.to_string(), &webhook_id).await
}

/// One delivery is in flight at a time, so the watermark only moves forward once everything
/// before it is resolved.
async fn run(
    inner: &Inner,
    subscription: &Arc<Subscription>,
    name: &str,
    mut items: BoxStream<'static, MilestoneFollowItem>,
) {
    while let Some(item) = items.next().await {
        match item {
            MilestoneFollowItem::Milestone { event, cursor } => {
                let event = occurrence(event);
                let event_id = event["eventId"].as_str().unwrap_or_default();
                // An event's `webhook-id` is its `eventId`, derived per subscription so that
                // two of one URL never share it.
                let delivery_id = hashed(&format!("{}\0{event_id}", subscription.id));
                let delivery_id = format!("evt_{delivery_id}");
                let body = json!({
                    "eventId": delivery_id,
                    "name": name,
                    "timestamp": event["timestamp"],
                    "data": event["data"],
                    "cursor": cursor,
                });
                deliver(inner, subscription, &body.to_string(), &delivery_id).await;
                advance(subscription, Some(cursor));
            }
            MilestoneFollowItem::Position { cursor } => advance(subscription, Some(cursor)),
            MilestoneFollowItem::Gap { cursor } => {
                let body = json!({ "type": "gap", "cursor": cursor });
                if !control(inner, subscription, "gap", body).await {
                    lock(&subscription.state).cursors_since_gap = Some(Default::default());
                }
                advance(subscription, Some(cursor));
            }
        }
    }
}

/// Returns once the grant has run out and the subscription is gone.
async fn expiry(inner: &Inner, subscription: &Arc<Subscription>) {
    loop {
        let left = {
            // A refresh holds this lock, so none comes between the last look and the removal.
            let mut kept = lock(&inner.kept);
            let left = lock(&subscription.state).expires_at - (inner.clock)();
            let left = u64::try_from(left).ok().filter(|left| *left > 0);
            if left.is_none() {
                drop(remove(&mut kept, subscription));
            }
            left
        };
        let Some(left) = left else {
            return;
        };
        tokio::select! {
            () = (inner.sleep)(Duration::from_millis(left)) => {}
            () = subscription.deadline_moved.notified() => {}
        }
    }
}

fn forget(inner: &Inner, subscription: &Arc<Subscription>) -> Option<Live> {
    remove(&mut lock(&inner.kept), subscription)
}

/// Not one that has replaced it under its id.
fn remove(kept: &mut Kept, subscription: &Arc<Subscription>) -> Option<Live> {
    let is_this = kept
        .subscriptions
        .get(&subscription.id)
        .is_some_and(|live| Arc::ptr_eq(&live.subscription, subscription));
    is_this
        .then(|| kept.subscriptions.remove(&subscription.id))
        .flatten()
}

/// Delivers until the grant runs out or the client's session ends, which the endpoint is told.
async fn lifetime(
    inner: Arc<Inner>,
    subscription: Arc<Subscription>,
    name: &'static str,
    items: BoxStream<'static, MilestoneFollowItem>,
    ends: BoxFuture<'static, ()>,
) {
    let delivering = async {
        tokio::select! {
            biased;
            // Also in the middle of a delivery: nothing more goes out for this session.
            () = ends => {}
            () = run(&inner, &subscription, name, items) => return,
        }
        // Ended before it says so, so a refresh meanwhile starts afresh. Held until then, for
        // dropping it ends this task.
        let _held = forget(&inner, &subscription);
        let error =
            Refusal::new(FORBIDDEN, "Access revoked").with(json!({ "reason": "Access revoked" }));
        let body = json!({ "type": "terminated", "error": error.wire() });
        control(&inner, &subscription, "terminated", body).await;
    };
    tokio::select! {
        biased;
        () = expiry(&inner, &subscription) => {}
        () = delivering => {}
    }
    drop(forget(&inner, &subscription));
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "event_webhooks_tests.rs"]
pub mod tests;
