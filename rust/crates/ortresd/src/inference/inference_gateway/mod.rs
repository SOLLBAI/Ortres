//! Port of `apps/server/src/inference/InferenceGateway.ts`: the requests of agents to the linked
//! inference servers. The gateway credential is the only key, as with `/mcp`.
//!
//! No server key, credential or upstream error text reaches a log or an answer.

mod json_text;
mod lease;
mod namespace_tools;
mod prepared_body;
mod reply;
pub mod request_log;
pub mod routing;
pub mod upstream;
mod usage_meter;
mod watchdog;

#[cfg(debug_assertions)]
pub use json_text::JsonText;
#[cfg(debug_assertions)]
pub use namespace_tools::{
    NamespaceNames, NamespacedName, ResponseRestorer, flatten_namespace_tools,
};
#[cfg(debug_assertions)]
pub use prepared_body::static_prefix;

use std::borrow::Cow;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, VARY,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Response, StatusCode, Uri};
use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_provider::provider_core::server_inference_gateway::InferenceApiProtocol;
use ortres_shared::js_text::js_trim;
use ortres_shared::thread_links::decode_uri_component;
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use self::lease::{Asked, Lease, Milestones, Served};
use self::prepared_body::{PreparedBody, recover_field};
use self::reply::{FIRST_CONTENT_TIMEOUT, Reply, ReplyOptions};
use self::request_log::{InferenceRequestStatus, InferenceSignal, RecordRequest};
use self::routing::{
    InferenceRouting, ReadApiKey, RouteRequest, RouteTarget, RoutingError, is_pre_dispatch_failure,
};
use self::upstream::{SendUpstream, UpstreamReply, UpstreamRequest, read_whole};
use self::usage_meter::UsageMeter;
use crate::assets::asset_route::request_header;
use crate::inference::inference_admission::{
    AdmissionTicket, InferenceAdmission, InferenceRequestPurpose,
};
use crate::inference::inference_server_registry::{Endpoint, parse_base_url};
use crate::inference_stops::{InferenceStopReason, InferenceStops};
use crate::mcp::mcp_session_registry::{
    InferenceCaller, McpSessionRegistry, McpSessionRegistryShape as _,
};

pub const ROUTE_PREFIX: &str = "/inference/";
/// Prompts with inline images can be large; anything past this is refused before buffering more.
const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
/// A larger answer to a request without a stream is passed on unread.
const MAX_RETRIED_BYTES: usize = 1024 * 1024;

/// Only what the protocols need crosses; cookies, client credentials and proxy headers never do.
const FORWARDED_REQUEST_HEADERS: [&str; 5] = [
    "content-type",
    "accept",
    "anthropic-version",
    "anthropic-beta",
    "openai-beta",
];
const DROPPED_RESPONSE_HEADERS: [&str; 6] = [
    "content-encoding",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "set-cookie",
];
/// OpenCode 2 sends its session id on every model request. Read only on an instance credential,
/// within that instance.
const HARNESS_SESSION_HEADER: &str = "x-opencode-session-id";

/// What the gateway reads of the threads, to say whose request it is.
pub trait GatewayThreads: Send + Sync {
    fn shell<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Option<Value>>;
    fn consumed_transfers<'a>(&'a self, thread_id: &'a str) -> BoxFuture<'a, Vec<Value>>;
    /// The run, and the messages of the user in it.
    fn run_and_messages<'a>(
        &'a self,
        thread_id: &'a str,
        run_id: &'a str,
    ) -> BoxFuture<'a, (Vec<Value>, Vec<Value>)>;
}

pub struct GatewayParts {
    pub credentials: McpSessionRegistry,
    pub routing: InferenceRouting,
    pub read_api_key: ReadApiKey,
    pub admission: Arc<dyn InferenceAdmission>,
    pub stops: Arc<InferenceStops>,
    pub threads: Arc<dyn GatewayThreads>,
    pub record: RecordRequest,
    pub upstream: SendUpstream,
    /// `Clock.currentTimeMillis`.
    pub now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
}

pub struct InferenceGateway {
    parts: GatewayParts,
    /// Keeps upstream affinity private and apart from another environment's thread and run ids.
    affinity_namespace: String,
}

struct Refusal {
    status: StatusCode,
    kind: &'static str,
    message: Cow<'static, str>,
}

fn refusal(status: StatusCode, kind: &'static str, message: &'static str) -> Refusal {
    Refusal {
        status,
        kind,
        message: Cow::Borrowed(message),
    }
}

fn unreachable() -> Refusal {
    let message = "Could not reach the inference server.";
    refusal(StatusCode::BAD_GATEWAY, "upstream_error", message)
}

impl From<Refusal> for Response<Body> {
    fn from(refusal: Refusal) -> Self {
        let error = json!({ "type": refusal.kind, "message": refusal.message });
        let mut response = Response::new(Body::from(json!({ "error": error }).to_string()));
        *response.status_mut() = refusal.status;
        let headers = response.headers_mut();
        for (name, value) in [
            (CACHE_CONTROL, "no-store"),
            (CONTENT_TYPE, "application/json"),
            (VARY, "Accept-Encoding"),
            (ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        ] {
            headers.insert(name, HeaderValue::from_static(value));
        }
        response
    }
}

struct Route {
    server_id: String,
    /// Below the server's own base.
    path: String,
    /// `None` lists the models.
    protocol: Option<InferenceApiProtocol>,
}

fn route_of(uri: &Uri, method: &Method) -> Result<Route, Refusal> {
    let unknown = || {
        let message = "Unknown inference route.";
        refusal(StatusCode::NOT_FOUND, "not_found", message)
    };
    let target = uri.path_and_query().map_or("/", |target| target.as_str());
    let url = Url::parse("http://gateway").and_then(|base| base.join(target));
    let url = url.map_err(|_| unknown())?;
    let rest = url.path().strip_prefix(ROUTE_PREFIX);
    let (server_id, path) = rest
        .and_then(|rest| rest.split_once("/v1/"))
        .filter(|(id, path)| !id.is_empty() && !id.contains('/') && !path.is_empty())
        .ok_or_else(unknown)?;
    let protocol = match path {
        "models" => None,
        "chat/completions" => Some(InferenceApiProtocol::ChatCompletions),
        "completions" => Some(InferenceApiProtocol::Completions),
        "responses" => Some(InferenceApiProtocol::Responses),
        "messages" => Some(InferenceApiProtocol::Messages),
        _ => {
            let message = "T3's gateway does not forward this route.";
            return Err(refusal(StatusCode::NOT_FOUND, "not_found", message));
        }
    };
    let allowed = if protocol.is_none() {
        Method::GET
    } else {
        Method::POST
    };
    if *method != allowed {
        let status = StatusCode::METHOD_NOT_ALLOWED;
        return Err(refusal(status, "method_not_allowed", "Method not allowed."));
    }
    Ok(Route {
        server_id: decode_uri_component(server_id).ok_or_else(unknown)?,
        path: path.to_owned(),
        protocol,
    })
}

fn presented_token(headers: &HeaderMap) -> String {
    let authorization = request_header(headers, AUTHORIZATION.as_str()).unwrap_or_default();
    if let Some((scheme, token)) = authorization.split_at_checked(6)
        && scheme.eq_ignore_ascii_case("bearer")
        && token.starts_with(char::is_whitespace)
    {
        return js_trim(token).to_owned();
    }
    let key = request_header(headers, "x-api-key").unwrap_or_default();
    js_trim(&key).to_owned()
}

async fn read_bounded(body: Body) -> Result<Bytes, Refusal> {
    let mut body = body.into_data_stream();
    let mut whole = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.map_err(|_| {
            let message = "Could not read the request body.";
            refusal(StatusCode::BAD_REQUEST, "invalid_request_error", message)
        })?;
        if whole.len() + chunk.len() > MAX_REQUEST_BYTES {
            let message = "The request body is too large.";
            let status = StatusCode::PAYLOAD_TOO_LARGE;
            return Err(refusal(status, "request_too_large", message));
        }
        whole.extend_from_slice(&chunk);
    }
    Ok(whole.into())
}

fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// `None` for a key that no header can hold.
fn upstream_headers(request: &HeaderMap, api_key: &str) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    for name in FORWARDED_REQUEST_HEADERS {
        let value = request_header(request, name);
        if let Some(value) = value.and_then(|value| HeaderValue::try_from(value).ok()) {
            headers.insert(HeaderName::from_static(name), value);
        }
    }
    if !api_key.is_empty() {
        for (name, value) in [
            (AUTHORIZATION, format!("Bearer {api_key}")),
            (HeaderName::from_static("x-api-key"), api_key.to_owned()),
        ] {
            let mut value = HeaderValue::try_from(value).ok()?;
            value.set_sensitive(true);
            headers.insert(name, value);
        }
    }
    Some(headers)
}

fn response_headers(upstream: &HeaderMap, content_type: &'static str) -> HeaderMap {
    let mut kept = HeaderMap::new();
    for (name, value) in upstream {
        if !DROPPED_RESPONSE_HEADERS.contains(&name.as_str()) {
            kept.append(name.clone(), value.clone());
        }
    }
    // Generation streams must reach the agent token by token, never buffered or compressed.
    let cache_control = HeaderValue::from_static("no-store, no-transform");
    kept.insert(CACHE_CONTROL, cache_control);
    kept.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    kept.entry(CONTENT_TYPE)
        .or_insert(HeaderValue::from_static(content_type));
    kept
}

fn respond(status: StatusCode, headers: HeaderMap, body: Body) -> Response<Body> {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

struct Attribution {
    purpose: InferenceRequestPurpose,
    run_id: Option<String>,
    parent_run_id: Option<String>,
}

/// What of a generation request does not change from one try to the next.
struct Sending<'a> {
    path: &'a str,
    client: &'a HeaderMap,
    affinity: Vec<(HeaderName, HeaderValue)>,
    protocol: InferenceApiProtocol,
    streaming: bool,
    watching: bool,
}

/// The status and headers of the reply whose body is in the lease.
struct Answered {
    status: StatusCode,
    headers: HeaderMap,
    metered: bool,
}

impl InferenceGateway {
    pub fn new(parts: GatewayParts) -> Arc<Self> {
        Arc::new(Self {
            parts,
            affinity_namespace: uuid::Uuid::new_v4().to_string(),
        })
    }

    pub async fn handle(self: Arc<Self>, request: &Parts, body: Body) -> Response<Body> {
        let answered = self.answer(request, body).await;
        answered.unwrap_or_else(Response::from)
    }

    /// Who presents the request, with the thread of its harness session.
    fn caller_of(&self, headers: &HeaderMap) -> Option<InferenceCaller> {
        let credentials = &self.parts.credentials;
        let mut caller = credentials.resolve_inference(&presented_token(headers))?;
        if caller.thread_id.is_none()
            && let Some(instance_id) = &caller.provider_instance_id
            && let Some(session_id) = request_header(headers, HARNESS_SESSION_HEADER)
        {
            caller.thread_id = credentials.harness_session_thread(instance_id, &session_id);
        }
        Some(caller)
    }

    async fn answer(
        self: Arc<Self>,
        request: &Parts,
        body: Body,
    ) -> Result<Response<Body>, Refusal> {
        let received_at = (self.parts.now_millis)();
        let route = route_of(&request.uri, &request.method)?;
        let caller = self.caller_of(&request.headers).ok_or_else(|| {
            let message = "Missing or unknown gateway credential.";
            refusal(StatusCode::UNAUTHORIZED, "authentication_error", message)
        })?;
        if caller.server_id != route.server_id {
            let message = "This credential is for another server.";
            return Err(refusal(StatusCode::FORBIDDEN, "permission_error", message));
        }
        let base_url = caller.pinned["baseUrl"].as_str().unwrap_or_default();
        let Endpoint::Usable { base, .. } = parse_base_url(base_url) else {
            let message = "This inference server is off or not registered.";
            return Err(refusal(StatusCode::NOT_FOUND, "not_found", message));
        };
        let api_key = (self.parts.read_api_key)(caller.pinned.clone()).await;
        let api_key = api_key.ok_or_else(|| {
            let message = "Could not read the server's API key.";
            refusal(StatusCode::BAD_GATEWAY, "upstream_error", message)
        })?;
        let Some(protocol) = route.protocol else {
            let url = format!("{base}/{}", route.path);
            let listed = self.list_models(url, &request.headers, &api_key).await;
            return listed.ok_or_else(|| {
                let message = "The server did not answer.";
                refusal(StatusCode::BAD_GATEWAY, "upstream_error", message)
            });
        };
        let body = read_bounded(body).await?;
        self.generate(
            &route.path,
            protocol,
            caller,
            received_at,
            &request.headers,
            body,
        )
        .await
    }

    /// Listing costs no generation, so it bypasses admission and the request log.
    async fn list_models(
        &self,
        url: String,
        client: &HeaderMap,
        api_key: &str,
    ) -> Option<Response<Body>> {
        let reply = (self.parts.upstream)(UpstreamRequest {
            method: Method::GET,
            url,
            headers: upstream_headers(client, api_key)?,
            body: None,
        });
        let reply = reply.await.ok()?;
        let headers = response_headers(&reply.headers, "text/plain");
        let body = read_whole(reply.body).await.ok()?;
        Some(respond(reply.status, headers, Body::from(body)))
    }

    /// Server-side only: a run started by a scheduled task is scheduled, any other run interactive.
    /// A delegated child thread also names the parent run that spawned it.
    async fn attribute(&self, caller: &InferenceCaller) -> Attribution {
        let threads = &self.parts.threads;
        let Some(thread_id) = caller.thread_id.as_deref() else {
            // An instance-held credential serves a harness process shared by its threads' chats.
            let purpose = match caller.provider_instance_id {
                None => InferenceRequestPurpose::Background,
                Some(_) => InferenceRequestPurpose::Interactive,
            };
            return Attribution {
                purpose,
                run_id: None,
                parent_run_id: None,
            };
        };
        let shell = threads.shell(thread_id).await.unwrap_or_default();
        let run_id = shell["activeRunId"].as_str().map(str::to_owned);
        let parent_run_id = if shell["lineage"]["relationshipToParent"] == "subagent" {
            let transfers = threads.consumed_transfers(thread_id).await;
            let spawned = transfers.iter().rfind(|transfer| {
                transfer["type"] == "subagent_spawn" && transfer["targetThreadId"] == thread_id
            });
            spawned.and_then(|spawned| Some(spawned["sourcePoint"]["runId"].as_str()?.to_owned()))
        } else {
            None
        };
        let is_scheduled = match &run_id {
            None => false,
            Some(run_id) => {
                let (runs, messages) = threads.run_and_messages(thread_id, run_id).await;
                let run = runs.iter().find(|run| run["id"] == run_id.as_str());
                run.is_some_and(|run| {
                    messages.iter().any(|message| {
                        message["id"] == run["userMessageId"]
                            && message.get("scheduledTaskId").is_some()
                    })
                })
            }
        };
        Attribution {
            purpose: if is_scheduled {
                InferenceRequestPurpose::Scheduled
            } else {
                InferenceRequestPurpose::Interactive
            },
            run_id,
            parent_run_id,
        }
    }

    /// Made from authenticated thread state, never from the caller's own proxy headers. Without a
    /// known active run the request stays untracked rather than pinning unrelated work.
    fn affinity(&self, asked: &Asked) -> Vec<(HeaderName, HeaderValue)> {
        let mut headers = vec![("x-proxy-client", "t3code".to_owned())];
        if let (Some(thread_id), Some(run_id)) = (&asked.thread_id, &asked.run_id) {
            let units = thread_id.encode_utf16().count();
            let thread = format!("{}:{units}:{thread_id}", self.affinity_namespace);
            headers.push(("x-proxy-session-id", sha256_hex(&thread)));
            headers.push(("x-proxy-turn-id", sha256_hex(&format!("{thread}:{run_id}"))));
        }
        let headers = headers.into_iter().filter_map(|(name, value)| {
            let value = HeaderValue::try_from(value).ok()?;
            Some((HeaderName::from_static(name), value))
        });
        headers.collect()
    }

    async fn generate(
        self: Arc<Self>,
        path: &str,
        protocol: InferenceApiProtocol,
        caller: InferenceCaller,
        received_at: i64,
        client: &HeaderMap,
        body: Bytes,
    ) -> Result<Response<Body>, Refusal> {
        let prepared = PreparedBody::new(protocol, body);
        let attribution = self.attribute(&caller).await;
        let asked = Asked {
            request_id: uuid::Uuid::new_v4().to_string(),
            model: prepared.model,
            thread_id: caller.thread_id,
            run_id: attribution.run_id,
            parent_run_id: attribution.parent_run_id,
            purpose: attribution.purpose,
            static_prefix_hash: prepared.static_prefix_hash,
            received_at,
        };
        let is_watched = caller.pinned["watchdog"]["enabled"] != false;
        let sending = Sending {
            path,
            client,
            affinity: self.affinity(&asked),
            protocol,
            streaming: prepared.streaming,
            // Only streamed replies can run away; a turned-off watchdog leaves the server to its
            // limits.
            watching: prepared.streaming && is_watched,
        };
        let mut lease = Lease {
            gateway: Arc::clone(&self),
            asked,
            served: Served {
                server_id: caller.server_id.clone(),
                fallback_from: None,
            },
            slot: None,
            upstream: None,
            meter: UsageMeter::new(protocol, prepared.streaming),
            marks: Milestones::default(),
            upstream_status: None,
            signal: None,
            replying: false,
            settled: false,
        };
        // A harness retrying the reply the watchdog just stopped would only run it away again.
        if let Some(run_id) = lease.asked.run_id.clone()
            && (self.parts.stops)
                .refuses_retry(&run_id, received_at as f64)
                .await
        {
            lease.finish(InferenceRequestStatus::Rejected, None).await;
            let message = "Ortres stopped this run's last reply. Send a new message to continue.";
            let kind = "t3_watchdog_stopped";
            return Err(refusal(StatusCode::BAD_REQUEST, kind, message));
        }

        let model = lease.asked.model.clone();
        let request = RouteRequest {
            primary: &caller.server_id,
            pinned: &caller.pinned,
            protocol,
            model: &model,
            previous_response_id: prepared.previous_response_id.as_deref(),
            context_tokens: prepared.context_tokens,
        };
        let targets = match self.parts.routing.plan(&request).await {
            Ok(targets) => targets,
            Err(error) => {
                lease.finish(InferenceRequestStatus::Rejected, None).await;
                let (status, kind) = match error {
                    RoutingError::NotRegistered => (StatusCode::NOT_FOUND, "not_found"),
                    RoutingError::AffinityUnavailable(_) | RoutingError::SecretUnreadable => {
                        (StatusCode::SERVICE_UNAVAILABLE, "server_unavailable")
                    }
                };
                return Err(Refusal {
                    status,
                    kind,
                    message: Cow::Owned(error.message()),
                });
            }
        };

        let answered = self
            .try_targets(&mut lease, &sending, targets.into(), prepared.body)
            .await?;
        if answered.status.is_redirection() {
            lease.finish(InferenceRequestStatus::Failed, None).await;
            let message = "The inference server answered with a redirect.";
            return Err(refusal(StatusCode::BAD_GATEWAY, "upstream_error", message));
        }
        let headers = response_headers(&answered.headers, "application/octet-stream");
        let reply = Reply::new(
            lease,
            ReplyOptions {
                protocol,
                succeeded: answered.status.as_u16() < 400,
                streaming: prepared.streaming,
                metered: answered.metered,
                watching: sending.watching,
                namespaces: prepared.namespaces,
            },
        );
        Ok(respond(answered.status, headers, reply.into_body()))
    }

    /// Only failures before the request reaches a server move it to the next target.
    async fn try_targets(
        &self,
        lease: &mut Lease,
        sending: &Sending<'_>,
        mut targets: Vec<RouteTarget>,
        mut body: Bytes,
    ) -> Result<Answered, Refusal> {
        targets.reverse();
        let mut retried = false;
        while let Some(target) = targets.pop() {
            let is_last = targets.is_empty();
            if !is_last && !target.ready {
                continue;
            }
            lease.served = Served {
                server_id: target.server_id.clone(),
                fallback_from: target.fallback_from.clone(),
            };
            let admitted = self.parts.admission.admit(AdmissionTicket {
                server_id: target.server_id.clone(),
                purpose: lease.asked.purpose,
                thread_id: lease.asked.thread_id.clone(),
            });
            match admitted.await {
                Ok(slot) => lease.slot = Some(slot),
                Err(error) => {
                    lease.finish(InferenceRequestStatus::Rejected, None).await;
                    return Err(Refusal {
                        status: StatusCode::SERVICE_UNAVAILABLE,
                        kind: "overloaded_error",
                        message: Cow::Owned(error.message),
                    });
                }
            }
            lease.marks.admitted_at = Some((self.parts.now_millis)());
            let sent = self.send(&target, sending, body.clone());
            // A server holding back its headers holds the slot too, so the first-content limit
            // runs from dispatch.
            let answered = if sending.watching {
                match tokio::time::timeout(FIRST_CONTENT_TIMEOUT, sent).await {
                    Ok(answered) => answered,
                    Err(_) => {
                        let idle = InferenceSignal::Watchdog(InferenceStopReason::Idle);
                        let failed = InferenceRequestStatus::Failed;
                        lease.finish(failed, Some(idle)).await;
                        let message = "Ortres stopped this reply: the inference server sent nothing for 5 minutes.";
                        let status = StatusCode::GATEWAY_TIMEOUT;
                        return Err(refusal(status, "t3_watchdog_idle", message));
                    }
                }
            } else {
                sent.await
            };
            let reply = match answered {
                Ok(reply) => reply,
                Err(code) if !is_last && is_pre_dispatch_failure(&code) => {
                    lease.slot = None;
                    continue;
                }
                Err(_) => break,
            };
            lease.upstream_status = Some(reply.status.as_u16());
            let answered = |metered| Answered {
                status: reply.status,
                headers: reply.headers,
                metered,
            };
            if sending.streaming || retried {
                lease.upstream = Some(reply.body);
                return Ok(answered(false));
            }
            let Ok(raw) = read_whole(reply.body).await else {
                let transport = Some(InferenceSignal::Transport);
                let failed = InferenceRequestStatus::Failed;
                lease.finish(failed, transport).await;
                let message = "Could not read the inference server's reply.";
                return Err(refusal(StatusCode::BAD_GATEWAY, "upstream_error", message));
            };
            lease.meter.push(&raw, &mut |_, _| {});
            let usage = lease.meter.finish();
            let failed = reply.status.as_u16() >= 400;
            let empty = !failed && lease.meter.empty();
            let again = if raw.len() > MAX_RETRIED_BYTES {
                None
            } else if empty {
                Some(body.clone())
            } else if failed {
                recover_field(&raw, &body)
            } else {
                None
            };
            let Some(again) = again else {
                lease.upstream = Some(stream::iter([Ok(raw)]).boxed());
                return Ok(answered(true));
            };
            let cause = if empty {
                "empty-completed"
            } else {
                "unsupported-field"
            };
            lease.record_retried(cause, usage).await;
            lease.meter = UsageMeter::new(sending.protocol, sending.streaming);
            targets.push(RouteTarget {
                ready: true,
                ..target
            });
            body = again;
            retried = true;
        }
        let transport = Some(InferenceSignal::Transport);
        lease
            .finish(InferenceRequestStatus::Failed, transport)
            .await;
        Err(unreachable())
    }

    fn send(
        &self,
        target: &RouteTarget,
        sending: &Sending<'_>,
        body: Bytes,
    ) -> BoxFuture<'static, Result<UpstreamReply, String>> {
        let Some(mut headers) = upstream_headers(sending.client, &target.api_key) else {
            return std::future::ready(Err("Invalid header".to_owned())).boxed();
        };
        headers.extend(sending.affinity.iter().cloned());
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        (self.parts.upstream)(UpstreamRequest {
            method: Method::POST,
            url: format!("{}/{}", target.base, sending.path),
            headers,
            body: Some(body),
        })
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "gateway_tests.rs"]
mod tests;
