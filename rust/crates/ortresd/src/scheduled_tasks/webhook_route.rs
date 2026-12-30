//! `apps/server/src/scheduledTasks/webhookRoute.ts` with the routes of `EnvironmentWebhooksHttpApi`,
//! for a server without Node. The URL holds a token, so no path and no query is ever logged.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, Response, header};
use axum::middleware::Next;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::js_text::js_trim;
use ortres_shared::managed_policy_file::run::decode_text;
use serde_json::{Map, Value, json};

use super::relay_delivery_proof;
use super::scheduled_task_service::{
    ScheduledTaskError, WEBHOOK_ROUTE_PREFIX, WebhookTriggerRequest, WebhookTriggerResult,
};
use crate::assets::asset_response::{AssetBody, AssetResponse};
use crate::assets::asset_route::{request_header, send};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::net::{SIDECAR_E2EE_HEADER, SIDECAR_HEADER};
use crate::settings_plain::utf16_len;
use crate::webhook_template::WebhookRequest;
use crate::workflows::workflows::{Delivery, StartResult, WorkflowError};

/// The relay enforces the same cap.
const WEBHOOK_MAX_BODY_BYTES: usize = 1024 * 1024;
/// How much of a refused body is still taken, so that its sender hears the refusal instead of a
/// closed connection.
const DISCARDED_BODY_BYTES: usize = 16 * WEBHOOK_MAX_BODY_BYTES;
/// The relay records this outcome header.
const WEBHOOK_OUTCOME_HEADER: &str = "x-t3-hook-outcome";
/// `HOOK_PREFIX` of Workflows.ts.
const WORKFLOW_HOOK_PREFIX: &str = "wf-";
/// The router's `maxParamLength`.
const MAX_PARAM_LENGTH: usize = 100;
/// The headers of which `node:http` keeps the first; it joins the others.
const FIRST_ONLY: [&str; 18] = [
    "age",
    "authorization",
    "content-length",
    "content-type",
    "etag",
    "expires",
    "from",
    "host",
    "if-modified-since",
    "if-unmodified-since",
    "last-modified",
    "location",
    "max-forwards",
    "proxy-authorization",
    "referer",
    "retry-after",
    "server",
    "user-agent",
];

/// `None` while the scheduled tasks do not run here.
pub type Trigger = Arc<
    dyn Fn(
            WebhookTriggerRequest,
        ) -> BoxFuture<'static, Option<Result<WebhookTriggerResult, ScheduledTaskError>>>
        + Send
        + Sync,
>;

/// `None` while the workflows do not run here.
pub type DeliverToWorkflow = Arc<
    dyn Fn(Delivery) -> BoxFuture<'static, Option<Result<Option<StartResult>, WorkflowError>>>
        + Send
        + Sync,
>;

pub struct WebhookRoute {
    pub secrets: Arc<ServerSecretStore>,
    pub environment_id: Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>,
    pub trigger: Trigger,
    pub workflow: DeliverToWorkflow,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

/// What the router makes of a request below `/api/hooks`.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    Nothing,
    /// A parameter that its schema refuses.
    Invalid,
    Hook {
        hook_id: String,
        token: String,
    },
}

/// Answers the hooks and leaves every other request to `next`.
pub async fn layer(
    State(route): State<Arc<WebhookRoute>>,
    request: Request,
    next: Next,
) -> Response<Body> {
    match find(request.method(), request.uri().path()) {
        Some(found) => route.answer(found, request).await,
        None => next.run(request).await,
    }
}

/// `None` for another route's path, and for a preflight, which is the same for every path.
pub fn find(method: &Method, path: &str) -> Option<Found> {
    if *method == Method::OPTIONS {
        return None;
    }
    let path = path.split(';').next().unwrap_or(path);
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    for expected in WEBHOOK_ROUTE_PREFIX.split('/').skip(1) {
        let segment = decode_uri_component(segments.next()?)?;
        if segment.to_lowercase() != expected {
            return None;
        }
    }
    let (hook_id, token) = (segments.next(), segments.next());
    let (Some(hook_id), Some(token), None) = (hook_id, token, segments.next()) else {
        return Some(Found::Nothing);
    };
    let is_routed = [
        Method::GET,
        Method::HEAD,
        Method::POST,
        Method::PUT,
        Method::PATCH,
    ]
    .contains(method);
    let decoded = (decode_uri_component(hook_id), decode_uri_component(token));
    let (Some(hook_id), Some(token)) = decoded else {
        return Some(Found::Nothing);
    };
    let is_long = |param: &str| utf16_len(param) > MAX_PARAM_LENGTH;
    if !is_routed || is_long(&hook_id) || is_long(&token) {
        return Some(Found::Nothing);
    }
    let (hook_id, token) = (js_trim(&hook_id), js_trim(&token));
    if hook_id.is_empty() || token.is_empty() {
        return Some(Found::Invalid);
    }
    Some(Found::Hook {
        hook_id: hook_id.to_owned(),
        token: token.to_owned(),
    })
}

/// `None` where `decodeURIComponent` throws.
fn decode_uri_component(value: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    let digit = |byte: Option<u8>| char::from(byte?).to_digit(16);
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let (high, low) = (digit(bytes.next())?, digit(bytes.next())?);
            decoded.push(u8::try_from(high * 16 + low).ok()?);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

/// The headers as `node:http` hands them on, less what a hook must not read: senders use no
/// cookies, and ortresd's own headers are a secret of this process.
fn hook_headers(headers: &HeaderMap) -> Vec<(String, String)> {
    let is_kept = |name: &str| !["cookie", SIDECAR_HEADER, SIDECAR_E2EE_HEADER].contains(&name);
    let names = headers.keys().filter(|name| is_kept(name.as_str()));
    names
        .map(|name| {
            let latin1 = |bytes: &[u8]| bytes.iter().copied().map(char::from).collect::<String>();
            let values = headers.get_all(name).iter();
            let count = if FIRST_ONLY.contains(&name.as_str()) {
                1
            } else {
                usize::MAX
            };
            let values: Vec<String> = values
                .take(count)
                .map(|value| latin1(value.as_bytes()))
                .collect();
            (name.as_str().to_owned(), values.join(", "))
        })
        .collect()
}

fn empty(status: u16) -> AssetResponse {
    AssetResponse {
        status,
        headers: Vec::new(),
        body: AssetBody::Empty,
    }
}

fn json_response(status: u16, body: &Value, outcome: &str) -> AssetResponse {
    let mut response = AssetResponse::text(status, &body.to_string());
    response.set("content-type", "application/json");
    response.set(WEBHOOK_OUTCOME_HEADER, outcome);
    response
}

fn refused(status: u16, error: &str, outcome: &str) -> AssetResponse {
    json_response(status, &json!({ "error": error }), outcome)
}

/// Reads all of the body and keeps it only up to the cap.
async fn read_body(body: Body) -> Option<Vec<u8>> {
    let mut chunks = body.into_data_stream();
    let mut kept = Vec::new();
    let mut size = 0_usize;
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.ok()?;
        size = size.saturating_add(chunk.len());
        if size <= WEBHOOK_MAX_BODY_BYTES {
            kept.extend_from_slice(&chunk);
        } else {
            kept = Vec::new();
            if size > DISCARDED_BODY_BYTES {
                break;
            }
        }
    }
    (size <= WEBHOOK_MAX_BODY_BYTES).then_some(kept)
}

impl WebhookRoute {
    pub async fn answer(&self, found: Found, request: Request) -> Response<Body> {
        let head = request.method() == Method::HEAD;
        let accept_encoding = request_header(request.headers(), "accept-encoding");
        let response = match found {
            Found::Nothing => empty(404),
            Found::Invalid => empty(400),
            // Link checkers probe with HEAD.
            Found::Hook { .. } if head => {
                let mut response = refused(405, "method_not_allowed", "method_not_allowed");
                response.set("allow", "GET, POST, PUT, PATCH");
                response
            }
            Found::Hook { hook_id, token } => self.deliver(hook_id, token, request).await,
        };
        send(response, head, accept_encoding.as_deref())
    }

    async fn deliver(&self, hook_id: String, token: String, request: Request) -> AssetResponse {
        let (parts, body) = request.into_parts();
        let length = parts.headers.get(header::CONTENT_LENGTH);
        let is_too_large = length.is_some_and(|length| {
            let length = length
                .to_str()
                .ok()
                .and_then(|text| text.parse::<usize>().ok());
            length.is_none_or(|length| length > WEBHOOK_MAX_BODY_BYTES)
        });
        let body = read_body(body).await;
        if is_too_large {
            return refused(413, "body_too_large", "body_too_large");
        }
        let Some(body) = body else {
            return refused(413, "body_too_large_or_unreadable", "body_too_large");
        };
        let headers = hook_headers(&parts.headers);
        let relay = self.relay_delivery(&headers, &hook_id).await;
        let (relay_delivery_id, received_at) = relay
            .map(|relay| (relay.delivery_id, relay.received_at))
            .unzip();
        if hook_id.starts_with(WORKFLOW_HOOK_PREFIX) {
            let headers: Map<String, Value> = headers
                .into_iter()
                .map(|(name, value)| (name, json!(value)))
                .collect();
            let delivery = Delivery {
                hook_id: hook_id.clone(),
                token,
                request: json!({
                    "method": parts.method.as_str(),
                    "headers": headers,
                    "query": parts.uri.query().unwrap_or_default(),
                    "body": decode_text(&body),
                }),
                delivery_id: relay_delivery_id.map(|id| format!("relay:{id}")),
            };
            return match (self.workflow)(delivery).await {
                Some(started) => answer_of_workflow(&hook_id, started),
                None => not_ready(),
            };
        }
        let request = WebhookTriggerRequest {
            request: WebhookRequest {
                method: parts.method.as_str().to_owned(),
                path: format!("{WEBHOOK_ROUTE_PREFIX}/{}", encode_uri_component(&hook_id)),
                query: parts.uri.query().unwrap_or_default().to_owned(),
                headers,
                body_text: decode_text(&body),
            },
            hook_id: hook_id.clone(),
            token,
            body,
            relay_delivery_id,
            received_at,
        };
        match (self.trigger)(request).await {
            Some(Ok(result)) => answer_of(&result),
            None => not_ready(),
            Some(Err(cause)) => {
                tracing::warn!(%hook_id, "Webhook delivery failed");
                tracing::debug!(%cause, "Webhook delivery failure cause");
                refused(500, "internal_error", "error")
            }
        }
    }

    async fn relay_delivery(
        &self,
        headers: &[(String, String)],
        hook_id: &str,
    ) -> Option<relay_delivery_proof::RelayDelivery> {
        if !relay_delivery_proof::is_relayed(headers) {
            return None;
        }
        let environment_id = (self.environment_id)().await?;
        let now = (self.now)();
        relay_delivery_proof::verify(&self.secrets, headers, hook_id, &environment_id, now)
    }
}

/// The relay holds a request answered with 503 and sends it again.
fn not_ready() -> AssetResponse {
    let mut response = refused(503, "not_ready", "not_ready");
    response.set("retry-after", "5");
    response
}

fn answer_of_workflow(
    hook_id: &str,
    started: Result<Option<StartResult>, WorkflowError>,
) -> AssetResponse {
    match started {
        Ok(Some(run)) => json_response(202, &json!({ "runId": run.run_id }), "accepted"),
        Ok(None) => refused(404, "hook_not_found", "not_found"),
        Err(WorkflowError::Input(error)) => {
            let refusal = json!({ "error": "invalid_request", "problem": error.problem });
            json_response(400, &refusal, "invalid")
        }
        Err(WorkflowError::HookBusy(_)) => {
            let mut response = refused(429, "rate_limited", "rate_limited");
            response.set("retry-after", "60");
            response
        }
        Err(_) => {
            tracing::warn!(%hook_id, "Workflow hook delivery failed");
            refused(500, "internal_error", "error")
        }
    }
}

fn answer_of(result: &WebhookTriggerResult) -> AssetResponse {
    match result {
        WebhookTriggerResult::Accepted {
            delivery_id,
            outcome,
        } => json_response(202, &json!({ "deliveryId": delivery_id }), outcome),
        WebhookTriggerResult::NotReady => not_ready(),
        WebhookTriggerResult::NotFound => refused(404, "hook_not_found", "not_found"),
        WebhookTriggerResult::RejectedSignature => {
            refused(401, "invalid_signature", "rejected_signature")
        }
        WebhookTriggerResult::Disabled => refused(409, "hook_disabled", "disabled"),
        WebhookTriggerResult::BlockedByPolicy => {
            refused(403, "blocked_by_policy", "blocked_by_policy")
        }
        WebhookTriggerResult::RateLimited { outcome } => refused(429, outcome, outcome),
        WebhookTriggerResult::Expired => refused(410, "delivery_too_old", "expired"),
    }
}
