#![allow(dead_code)]

//! Port of `apps/server/src/inference/InferenceServerRegistry.ts` lines 316–755: probing the
//! registered servers, and the service that keeps their snapshots.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _, join_all};
use futures::stream::{self, BoxStream, StreamExt as _};
use ortres_provider::provider_core::server_snapshot_probe::{Sleep, timeout_option};
use ortres_shared::background_activity_settings::{
    DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL, resolve_server_background_activity_settings,
};
use ortres_shared::js_text::js_trim;
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::{
    ENRICHMENT_TIMEOUT, Endpoint, InferenceServerRegistry, MODELS_TIMEOUT, OLLAMA_SHOW_REUSE_MS,
    PromptCacheCounters, PromptCacheReading, decode_json, display_name_of, parse_base_url,
    positive_int, read_llama_cpp_vision, read_lm_studio_vision, read_load, read_model_list,
    read_ollama_vision, read_omlx_load, read_prompt_cache, sum_metrics, text,
    with_configured_thinking_levels,
};
use crate::background::background_policy::{self, BackgroundScope};
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpRequest};
use crate::inference_image_verdicts::InferenceImageVerdicts;
use crate::secrets::secret_resolver::settings_secret_value;
use crate::server_secret_resolver::SecretResolver;
use crate::settings_secret_value::require_settings_secret;
use crate::usage::usage_limit_sources::{GetSettings, ShouldRunScopeWork};

/// The argument of `servedContextWindowForModel`.
pub struct ServedContextWindowInput<'a> {
    pub instance: Option<&'a Value>,
    pub inference_servers: &'a Value,
    pub snapshots: &'a [Value],
    pub model: &'a str,
}

/// What `servedContextWindowForModel` returns.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServedContextWindow {
    pub window: Option<Value>,
    /// The linked server, when it does not list the model.
    pub unmatched: Option<String>,
}

/// `servedContextWindowForModel`.
pub fn served_context_window_for_model(
    input: &ServedContextWindowInput<'_>,
) -> ServedContextWindow {
    let nothing = ServedContextWindow::default();
    let server_id = input
        .instance
        .and_then(|instance| text(instance, "inferenceServerId"));
    let Some(server_id) = server_id else {
        return nothing;
    };
    let config = input.inference_servers.get(server_id);
    if config.and_then(|config| config.get("enabled")) != Some(&json!(true)) {
        return nothing;
    }
    let snapshot = find_snapshot(input.snapshots, server_id);
    let Some(snapshot) = snapshot.filter(|snapshot| text(snapshot, "status") == Some("ready"))
    else {
        return nothing;
    };
    let models = snapshot.get("models").and_then(Value::as_array);
    let model = models.into_iter().flatten().find(|candidate| {
        text(candidate, "id").is_some_and(|id| {
            let prefix = input.model.strip_suffix(id);
            prefix.is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
        })
    });
    match model {
        Some(model) => ServedContextWindow {
            window: model.get("servedContextWindow").cloned(),
            unmatched: None,
        },
        None => ServedContextWindow {
            window: None,
            unmatched: Some(server_id.to_owned()),
        },
    }
}

pub(crate) fn find_snapshot<'a>(snapshots: &'a [Value], id: &str) -> Option<&'a Value> {
    snapshots
        .iter()
        .find(|snapshot| text(snapshot, "id") == Some(id))
}

pub const PROTOCOL_PATHS: [(&str, &str); 4] = [
    ("chat-completions", "chat/completions"),
    ("completions", "completions"),
    ("responses", "responses"),
    ("messages", "messages"),
];

/// `HttpClientRequest.get`, or `post` with a JSON `body`; an empty `api_key` sends none.
pub(crate) fn http_request(url: String, api_key: &str, body: Option<String>) -> HttpRequest {
    let mut headers = Vec::new();
    if body.is_some() {
        headers.push(("content-type".to_owned(), "application/json".to_owned()));
    }
    if !api_key.is_empty() {
        headers.push(("authorization".to_owned(), format!("Bearer {api_key}")));
    }
    HttpRequest {
        method: if body.is_some() {
            Method::POST
        } else {
            Method::GET
        },
        url,
        headers,
        body: body.map(String::into_bytes),
    }
}

/// `TextDecoder.decode`.
pub(crate) fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// `client.execute(request)`, then `response.text`.
pub(crate) async fn execute_text(
    client: &HttpClient,
    request: HttpRequest,
) -> Result<(u16, String), String> {
    let mut response = client(request).await?;
    let mut body = Vec::new();
    while let Some(chunk) = response.body.next().await {
        body.extend_from_slice(&chunk?);
    }
    Ok((response.status, decode_text(&body)))
}

pub(crate) fn is_ok(status: u16) -> bool {
    (200..300).contains(&status)
}

/// Whether the answer to an empty POST shows that the route is served.
pub(crate) fn rejects_only_the_body(status: u16) -> bool {
    status == 400 || status == 422 || is_ok(status)
}

/// `requireSettingsSecret(secrets, config.apiKey)`, trimmed; `None` when it cannot be read.
pub(crate) async fn read_api_key(secrets: &SecretResolver, config: &Value) -> Option<String> {
    let secret = settings_secret_value(config.get("apiKey"));
    let key = require_settings_secret(secrets, secret).await.ok()?;
    Some(js_trim(&key).to_owned())
}

enum Fetched {
    Response { status: u16, body: String },
    Unreachable { timed_out: bool },
}

/// The services `make` takes from its context.
pub struct InferenceServerRegistryServices {
    /// `fetch_http_client(direct_http_client())` on a real server.
    pub client: HttpClient,
    pub get_settings: GetSettings,
    /// `ServerSettingsService.streamChanges`.
    pub settings_changes: BoxStream<'static, Value>,
    /// The fields of the settings that `resolveServerBackgroundActivitySettings` reads.
    pub get_background_activity_settings: background_policy::GetSettings,
    pub should_run_scope_work: ShouldRunScopeWork,
    pub secrets: SecretResolver,
    pub image_verdicts: InferenceImageVerdicts,
    /// `Clock.currentTimeMillis`.
    pub now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub sleep: Sleep,
}

/// `stateRef`, `gatewayQueues`, and the subscribers of `changes`.
#[derive(Default)]
struct State {
    snapshots: Vec<Value>,
    gateway_queues: HashMap<String, Value>,
    subscribers: Vec<mpsc::UnboundedSender<Vec<Value>>>,
}

#[derive(Clone, Copy)]
struct OllamaShow {
    at_ms: i64,
    vision: Option<bool>,
}

struct Registry {
    client: HttpClient,
    get_settings: GetSettings,
    secrets: SecretResolver,
    image_verdicts: InferenceImageVerdicts,
    now_millis: Arc<dyn Fn() -> i64 + Send + Sync>,
    sleep: Sleep,
    state: Mutex<State>,
    cache_counters: Mutex<HashMap<String, PromptCacheCounters>>,
    ollama_shows: Mutex<HashMap<String, OllamaShow>>,
    /// Serialized so a slow probe of old settings cannot resurrect a removed server.
    refresh_lock: tokio::sync::Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn thinking_levels(config: &Value) -> Option<Vec<String>> {
    let levels = config.get("thinkingLevels")?.as_array()?;
    let levels = levels.iter().filter_map(Value::as_str);
    Some(levels.map(str::to_owned).collect())
}

fn is_enabled(config: &Value) -> bool {
    config.get("enabled") == Some(&json!(true))
}

/// The fields every snapshot of a server starts with.
fn snapshot_base(id: &str, config: &Value, display: &str) -> Value {
    json!({
        "id": id,
        "displayName": display_name_of(id, config),
        "baseUrl": display,
        "enabled": is_enabled(config),
        "models": [],
    })
}

fn display_url(config: &Value) -> String {
    match parse_base_url(text(config, "baseUrl").unwrap_or_default()) {
        Endpoint::Usable { display, .. } | Endpoint::Refused { display, .. } => display,
    }
}

impl State {
    /// `publish`: `snapshots` with the gateway's queues, sent out when they differ.
    fn publish(&mut self, mut snapshots: Vec<Value>) {
        for snapshot in &mut snapshots {
            let id = text(snapshot, "id").unwrap_or_default();
            let queue = self.gateway_queues.get(id).cloned();
            if let Some(fields) = snapshot.as_object_mut() {
                fields.shift_remove("gatewayQueue");
                if let Some(queue) = queue {
                    fields.insert("gatewayQueue".to_owned(), queue);
                }
            }
        }
        if self.snapshots != snapshots {
            self.snapshots = snapshots;
            let next = &self.snapshots;
            self.subscribers
                .retain(|subscriber| subscriber.send(next.clone()).is_ok());
        }
    }
}

impl Registry {
    async fn within<T>(&self, timeout: Duration, run: impl Future<Output = T>) -> Option<T> {
        timeout_option(&self.sleep, timeout.as_millis() as u64, run).await
    }

    async fn fetch_text(&self, url: String, api_key: &str, timeout: Duration) -> Fetched {
        let request = http_request(url, api_key, None);
        let answer = self.within(timeout, execute_text(&self.client, request));
        match answer.await {
            Some(Ok((status, body))) => Fetched::Response { status, body },
            Some(Err(_)) => Fetched::Unreachable { timed_out: false },
            None => Fetched::Unreachable { timed_out: true },
        }
    }

    /// An empty POST costs no generation: a served route rejects it as invalid (400/422), a
    /// missing one answers 404/405. Anything else proves nothing either way.
    async fn protocol_served(&self, url: String, api_key: &str) -> bool {
        let request = http_request(url, api_key, Some("{}".to_owned()));
        let answer = self.within(ENRICHMENT_TIMEOUT, (self.client)(request));
        matches!(answer.await, Some(Ok(response)) if rejects_only_the_body(response.status))
    }

    async fn enrichment_json(&self, url: String, api_key: &str) -> Option<Value> {
        match self.fetch_text(url, api_key, ENRICHMENT_TIMEOUT).await {
            Fetched::Response { status, body } if is_ok(status) => decode_json(&body),
            _ => None,
        }
    }

    async fn ollama_vision(&self, origin: &str, api_key: &str, model: &str) -> Option<bool> {
        let key = format!("{origin} {model}");
        let now = (self.now_millis)();
        let known = lock(&self.ollama_shows).get(&key).copied();
        if let Some(known) = known.filter(|known| now - known.at_ms < OLLAMA_SHOW_REUSE_MS) {
            return known.vision;
        }
        let body = json!({ "model": model }).to_string();
        let request = http_request(format!("{origin}/api/show"), api_key, Some(body));
        let answer = self.within(ENRICHMENT_TIMEOUT, execute_text(&self.client, request));
        let vision = match answer.await {
            Some(Ok((status, body))) if is_ok(status) => {
                decode_json(&body).and_then(|show| read_ollama_vision(&show))
            }
            _ => None,
        };
        lock(&self.ollama_shows).insert(key, OllamaShow { at_ms: now, vision });
        vision
    }

    /// Whether each model reads images, as its engine says; absent when the engine does not say.
    async fn reported_vision(
        &self,
        engine: Option<&str>,
        origin: &str,
        api_key: &str,
        models: &[Value],
    ) -> HashMap<String, bool> {
        let ids = || models.iter().filter_map(|model| text(model, "id"));
        match engine {
            Some("llama.cpp") => {
                let props = self.enrichment_json(format!("{origin}/props"), api_key);
                let vision = props.await.and_then(|props| read_llama_cpp_vision(&props));
                match vision {
                    Some(vision) => ids().map(|id| (id.to_owned(), vision)).collect(),
                    None => HashMap::new(),
                }
            }
            Some("LM Studio") => {
                let list = self.enrichment_json(format!("{origin}/api/v0/models"), api_key);
                let list = list.await;
                list.map(|list| read_lm_studio_vision(&list))
                    .unwrap_or_default()
            }
            Some("Ollama") => {
                let shows: Vec<BoxFuture<'_, Option<(String, bool)>>> = ids()
                    .map(|id| {
                        async move {
                            let vision = self.ollama_vision(origin, api_key, id).await?;
                            Some((id.to_owned(), vision))
                        }
                        .boxed()
                    })
                    .collect();
                let found: Vec<_> = stream::iter(shows).buffered(4).collect().await;
                found.into_iter().flatten().collect()
            }
            _ => HashMap::new(),
        }
    }

    async fn served_protocols(&self, base: &str, api_key: &str) -> Vec<&'static str> {
        let checks = PROTOCOL_PATHS.map(|(protocol, path)| async move {
            let served = self.protocol_served(format!("{base}/{path}"), api_key);
            served.await.then_some(protocol)
        });
        join_all(checks).await.into_iter().flatten().collect()
    }

    async fn probe(&self, id: &str, config: &Value) -> Value {
        let endpoint = parse_base_url(text(config, "baseUrl").unwrap_or_default());
        let answered = |status: &str, checked_at: Value, message: &str| {
            let mut snapshot = snapshot_base(id, config, &display_url(config));
            snapshot["status"] = json!(status);
            snapshot["checkedAt"] = checked_at;
            snapshot["message"] = json!(message);
            snapshot
        };
        if !is_enabled(config) {
            return answered("unreachable", Value::Null, "Turned off.");
        }
        let checked_at = json!(crate::iso::format((self.now_millis)() as f64));
        let failed = |status: &str, message: &str| answered(status, checked_at.clone(), message);
        let (base, origin, display) = match endpoint {
            Endpoint::Refused { error, .. } => return failed("error", error),
            Endpoint::Usable {
                base,
                origin,
                display,
            } => (base, origin, display),
        };
        let Some(key) = read_api_key(&self.secrets, config).await else {
            return failed(
                "error",
                "Could not read the API key from its secret provider.",
            );
        };
        let key = key.as_str();

        let listed = self.fetch_text(format!("{base}/models"), key, MODELS_TIMEOUT);
        let body = match listed.await {
            Fetched::Unreachable { timed_out: true } => {
                return failed("unreachable", "The server did not answer in time.");
            }
            Fetched::Unreachable { timed_out: false } => {
                return failed("unreachable", "Could not connect to the server.");
            }
            Fetched::Response {
                status: 401 | 403, ..
            } => {
                return failed("error", "The server rejected the API key.");
            }
            Fetched::Response { status, .. } if !is_ok(status) => {
                let message = format!("The server answered {status} when listing models.");
                return failed("error", &message);
            }
            Fetched::Response { body, .. } => body,
        };
        let Some(list) = read_model_list(&body) else {
            return failed(
                "error",
                "The server's model list is not in the OpenAI format.",
            );
        };
        let owner_engine = list.engine;

        // Optional: a failure here never downgrades the model list above.
        let only_for = |engine: &str, path: &str| {
            let url = (owner_engine == Some(engine)).then(|| format!("{origin}{path}"));
            async move { self.enrichment_json(url?, key).await }
        };
        let (health, metrics_text, slots, omlx_status, protocols, reported) = futures::join!(
            only_for("TensorFold", "/health"),
            self.fetch_text(format!("{origin}/metrics"), key, ENRICHMENT_TIMEOUT),
            only_for("llama.cpp", "/slots"),
            // oMLX serves no /metrics; its status endpoint carries the same two counts.
            only_for("oMLX", "/api/status"),
            self.served_protocols(&base, key),
            self.reported_vision(owner_engine, &origin, key, &list.models),
        );
        let levels = thinking_levels(config);
        let checked_images = self.image_verdicts.for_address(&display);
        // T3's own check outranks what the engine says.
        let models = list.models.into_iter().map(|mut model| {
            let model_id = text(&model, "id").unwrap_or_default();
            let image = checked_images(model_id).or_else(|| {
                let vision = reported.get(model_id)?;
                Some(json!({ "supported": vision, "source": "reported" }))
            });
            if let Some(image) = image {
                model["capabilities"]["image"] = image;
            }
            with_configured_thinking_levels(model, levels.as_deref())
        });
        let models: Vec<Value> = models.collect();
        let totals = match metrics_text {
            Fetched::Response { status, body } if is_ok(status) => Some(sum_metrics(&body)),
            _ => None,
        };
        let metrics = totals.as_ref().and_then(read_load);
        let PromptCacheReading { cache, .. } = {
            let mut all = lock(&self.cache_counters);
            let reading = totals
                .as_ref()
                .map(|totals| read_prompt_cache(totals, all.get(id).copied()))
                .unwrap_or_default();
            match reading.counters {
                Some(counters) => all.insert(id.to_owned(), counters),
                None => all.remove(id),
            };
            reading
        };
        let engine = owner_engine.or(metrics.as_ref().map(|(engine, _)| *engine));
        let load = metrics.map(|(_, load)| load).or_else(|| {
            let status = omlx_status.filter(|_| engine == Some("oMLX"))?;
            read_omlx_load(&status)
        });
        // Batch size means concurrent requests only where that is verified for the engine.
        let max_concurrent_requests = match engine {
            Some("TensorFold") => positive_int(
                health
                    .as_ref()
                    .and_then(|health| health.get("max_batch_size")),
            ),
            Some("llama.cpp") => {
                let slots = slots.as_ref().and_then(Value::as_array).map(Vec::len);
                slots.filter(|slots| *slots > 0).map(|slots| json!(slots))
            }
            _ => None,
        };
        let mut snapshot = snapshot_base(id, config, &display);
        snapshot["status"] = json!("ready");
        snapshot["checkedAt"] = checked_at.clone();
        snapshot["models"] = Value::Array(models);
        let optional = [
            ("engine", engine.map(|engine| json!(engine))),
            ("load", load),
            ("maxConcurrentRequests", max_concurrent_requests),
            (
                "apiProtocols",
                (!protocols.is_empty()).then(|| json!(protocols)),
            ),
            ("promptCache", cache),
        ];
        for (field, value) in optional {
            if let Some(value) = value {
                snapshot[field] = value;
            }
        }
        snapshot
    }

    fn current(&self) -> Vec<Value> {
        lock(&self.state).snapshots.clone()
    }

    fn publish_gateway_queue(&self, id: &str, queue: Value) {
        let is_empty = |key: &str| {
            let entries = queue.get(key).and_then(Value::as_array);
            entries.is_none_or(Vec::is_empty)
        };
        let idle = is_empty("active") && is_empty("waiting");
        let mut state = lock(&self.state);
        if idle {
            state.gateway_queues.remove(id);
        } else {
            state.gateway_queues.insert(id.to_owned(), queue);
        }
        let snapshots = state.snapshots.clone();
        state.publish(snapshots);
    }

    async fn refresh(&self, only: Option<&str>) -> Vec<Value> {
        let _permit = self.refresh_lock.lock().await;
        let Some(settings) = (self.get_settings)().await else {
            return self.current();
        };
        let previous = self.current();
        let servers = settings.get("inferenceServers").and_then(Value::as_object);
        let entries: Vec<(&String, &Value)> = servers.into_iter().flatten().collect();
        // New servers show as checking until their first probe lands.
        let checking = entries.iter().map(|(id, config)| {
            find_snapshot(&previous, id).cloned().unwrap_or_else(|| {
                let mut snapshot = snapshot_base(id, config, &display_url(config));
                snapshot["status"] = json!("checking");
                snapshot["checkedAt"] = Value::Null;
                snapshot
            })
        });
        let checking = checking.collect();
        lock(&self.state).publish(checking);
        let probes: Vec<BoxFuture<'_, Value>> = entries
            .iter()
            .map(|(id, config)| {
                let kept = find_snapshot(&previous, id)
                    .filter(|_| only.is_some_and(|only| only != id.as_str()));
                match kept {
                    Some(kept) => std::future::ready(kept.clone()).boxed(),
                    None => self.probe(id, config).boxed(),
                }
            })
            .collect();
        let snapshots: Vec<Value> = stream::iter(probes).buffered(4).collect().await;
        lock(&self.state).publish(snapshots.clone());
        snapshots
    }
}

/// `Stream.changes`.
fn distinct<T: Clone + PartialEq + Send + 'static>(
    items: BoxStream<'static, T>,
) -> BoxStream<'static, T> {
    let mut last: Option<T> = None;
    items
        .filter_map(move |item| {
            let changed = last.as_ref() != Some(&item);
            if changed {
                last = Some(item.clone());
            }
            std::future::ready(changed.then_some(item))
        })
        .boxed()
}

/// What `make` returns; dropping it ends its fibers.
struct Service {
    registry: Arc<Registry>,
    _fibers: JoinSet<()>,
}

impl InferenceServerRegistry for Service {
    fn current(&self) -> Vec<Value> {
        self.registry.current()
    }

    fn stream_changes(&self) -> BoxStream<'static, Vec<Value>> {
        let (subscriber, changes) = mpsc::unbounded_channel();
        let snapshot = {
            let mut state = lock(&self.registry.state);
            state.subscribers.push(subscriber);
            state.snapshots.clone()
        };
        let changes = stream::unfold(changes, |mut changes| async move {
            Some((changes.recv().await?, changes))
        });
        distinct(stream::iter([snapshot]).chain(changes).boxed())
    }

    fn refresh(&self, id: Option<&str>) -> BoxFuture<'_, Vec<Value>> {
        let id = id.map(str::to_owned);
        async move { self.registry.refresh(id.as_deref()).await }.boxed()
    }

    fn publish_gateway_queue(&self, id: &str, queue: Value) -> BoxFuture<'_, ()> {
        self.registry.publish_gateway_queue(id, queue);
        std::future::ready(()).boxed()
    }
}

/// `make`. Must run inside a Tokio runtime.
pub fn make(services: InferenceServerRegistryServices) -> Arc<dyn InferenceServerRegistry> {
    let sleep = services.sleep.clone();
    let registry = Arc::new(Registry {
        client: services.client,
        get_settings: services.get_settings,
        secrets: services.secrets,
        image_verdicts: services.image_verdicts,
        now_millis: services.now_millis,
        sleep: services.sleep,
        state: Mutex::default(),
        cache_counters: Mutex::default(),
        ollama_shows: Mutex::default(),
        refresh_lock: tokio::sync::Mutex::default(),
    });
    let mut fibers = JoinSet::new();

    let changed = registry.clone();
    let configured = services
        .settings_changes
        .map(|settings| settings.get("inferenceServers").cloned());
    let mut configured = distinct(configured.boxed());
    fibers.spawn(async move {
        while configured.next().await.is_some() {
            changed.refresh(None).await;
        }
    });

    let polled = registry.clone();
    let get_settings = services.get_background_activity_settings;
    let should_run_scope_work = services.should_run_scope_work;
    fibers.spawn(async move {
        let interval = async || match get_settings().await {
            Some(settings) => {
                resolve_server_background_activity_settings(&settings)
                    .provider_health_refresh_interval
            }
            None => DEFAULT_PROVIDER_HEALTH_REFRESH_INTERVAL,
        };
        loop {
            let wait = interval().await;
            let wait = if wait > 0.0 { wait } else { 60_000.0 };
            sleep(Duration::from_millis(wait as u64)).await;
            let scope = BackgroundScope::ProviderStatus { instance_id: None };
            if interval().await > 0.0 && should_run_scope_work(scope).await {
                polled.refresh(None).await;
            }
        }
    });

    // Startup never waits on a server that may be asleep or gone.
    let first = registry.clone();
    fibers.spawn(async move {
        first.refresh(None).await;
    });
    Arc::new(Service {
        registry,
        _fibers: fibers,
    })
}

#[cfg(test)]
#[path = "registry_probe_tests.rs"]
mod registry_probe_tests;
