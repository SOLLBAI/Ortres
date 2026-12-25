#![allow(dead_code)]

//! Port of `apps/server/src/inference/InferenceServerRegistry.ts` lines 1–315: the shared types,
//! and reading what a server answers. Probing and the service itself are the rest of the file.
//! Snapshots, models and queues are the JSON of their contracts.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Url;
use serde_json::{Map, Value, json};

use crate::inference::js_number;

pub mod served_context_window_for_model;

/// `InferenceServerRegistry`.
pub trait InferenceServerRegistry: Send + Sync {
    fn current(&self) -> Vec<Value>;
    fn stream_changes(&self) -> BoxStream<'static, Vec<Value>>;
    /// Probes every enabled server, or only `id`, and returns every snapshot after it.
    fn refresh(&self, id: Option<&str>) -> BoxFuture<'_, Vec<Value>>;
    /// The gateway's view of its own requests to `id`, carried on that server's snapshot.
    fn publish_gateway_queue(&self, id: &str, queue: Value) -> BoxFuture<'_, ()>;
}

const MODELS_TIMEOUT: Duration = Duration::from_secs(5);
const ENRICHMENT_TIMEOUT: Duration = Duration::from_secs(3);

/// `Endpoint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    Usable {
        base: String,
        origin: String,
        display: String,
    },
    Refused {
        error: &'static str,
        display: String,
    },
}

/// Whether a credential pinned to `pinned` still routes where `current` would.
pub fn routes_alike(pinned: &Value, current: &Value) -> bool {
    let api_key = |config: &Value| config.get("apiKey").map(Value::to_string);
    pinned.get("baseUrl") == current.get("baseUrl")
        && api_key(pinned) == api_key(current)
        && pinned.get("fallbackServerId") == current.get("fallbackServerId")
}

/// `url.host`.
pub(crate) fn url_host(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

#[allow(clippy::expect_used)]
static CREDENTIALS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^([a-z][a-z0-9+.-]*://)?[^/@]*@").expect("the pattern is valid")
});

/// `parseBaseUrl`.
pub fn parse_base_url(raw: &str) -> Endpoint {
    let Ok(url) = Url::parse(raw) else {
        return Endpoint::Refused {
            error: "The base URL is not a valid URL.",
            display: CREDENTIALS.replace(raw, "${1}").into_owned(),
        };
    };
    let path = url.path().trim_end_matches('/');
    let display = format!("{}://{}{path}", url.scheme(), url_host(&url));
    let present = |part: Option<&str>| part.is_some_and(|part| !part.is_empty());
    let error = if !matches!(url.scheme(), "http" | "https") {
        "The base URL must start with http:// or https://."
    } else if !url.username().is_empty() || present(url.password()) {
        "Put credentials in the API key, not the base URL."
    } else if present(url.query()) || present(url.fragment()) {
        "The base URL cannot carry a query string; put credentials in the API key."
    } else {
        return Endpoint::Usable {
            base: display.clone(),
            origin: url.origin().ascii_serialization(),
            display,
        };
    };
    Endpoint::Refused { error, display }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn display_name_of(id: &str, config: &Value) -> String {
    if let Some(name) = text(config, "displayName").filter(|name| !name.is_empty()) {
        return name.to_owned();
    }
    let url = Url::parse(text(config, "baseUrl").unwrap_or_default()).ok();
    let hostname = url.as_ref().and_then(Url::host_str);
    let hostname = hostname.filter(|hostname| !hostname.is_empty());
    hostname.unwrap_or(id).to_owned()
}

/// `positiveInt`, written back as JSON.
fn positive_int(value: Option<&Value>) -> Option<Value> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && number > 0.0).then(|| js_number(number).or(value.cloned()))?
}

fn non_empty_strings(value: Option<&Value>) -> Vec<String> {
    let entries = value.and_then(Value::as_array).into_iter().flatten();
    entries
        .filter_map(Value::as_str)
        .map(js_trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `decodeJson`.
fn decode_json(body: &str) -> Option<Value> {
    serde_json::from_str(body).ok()
}

/// Most OpenAI-compatible servers do not list the reasoning efforts a model accepts, so the
/// user can declare them per server; what the server reports itself always wins.
pub fn with_configured_thinking_levels(
    mut model: Value,
    thinking_levels: Option<&[String]>,
) -> Value {
    let reported = model.get("reasoningEfforts").and_then(Value::as_array);
    if reported.is_none_or(Vec::is_empty)
        && let Some(levels) = thinking_levels.filter(|levels| !levels.is_empty())
    {
        model["reasoningEfforts"] = json!(levels);
    }
    model
}

fn read_model(raw: &Value) -> Option<Value> {
    let id = js_trim(text(raw, "id")?);
    if id.is_empty() {
        return None;
    }
    let mut model = Map::new();
    model.insert("id".to_owned(), json!(id));
    let served =
        positive_int(raw.get("context_length")).or_else(|| positive_int(raw.get("max_model_len")));
    if let Some(served) = served {
        model.insert("servedContextWindow".to_owned(), served);
    }
    // llama.cpp reports what the weights were trained for, not the --ctx-size it serves.
    if let Some(trained) = positive_int(raw.pointer("/meta/n_ctx_train")) {
        model.insert("trainedContextWindow".to_owned(), trained);
    }
    let efforts = non_empty_strings(raw.pointer("/reasoning/supported_efforts"));
    if !efforts.is_empty() {
        model.insert("reasoningEfforts".to_owned(), json!(efforts));
    }
    Some(Value::Object(model))
}

const ENGINE_BY_OWNER: [(&str, &str); 8] = [
    ("tensorfold", "TensorFold"),
    ("vllm", "vLLM"),
    ("llamacpp", "llama.cpp"),
    ("library", "Ollama"),
    ("organization_owner", "LM Studio"),
    ("omlx", "oMLX"),
    ("osaurus", "Osaurus"),
    ("locals", "Locals"),
];

/// llama.cpp's /props: one loaded model, with or without a vision projector.
fn read_llama_cpp_vision(props: &Value) -> Option<bool> {
    props.get("modalities")?.get("vision")?.as_bool()
}

/// LM Studio's native model list types vision models "vlm".
fn read_lm_studio_vision(list: &Value) -> HashMap<String, bool> {
    let models = list.get("data").and_then(Value::as_array);
    let typed = models.into_iter().flatten().filter_map(|model| {
        let id = text(model, "id")?;
        match text(model, "type")? {
            "vlm" => Some((id.to_owned(), true)),
            "llm" => Some((id.to_owned(), false)),
            _ => None,
        }
    });
    typed.collect()
}

/// Ollama's /api/show lists what a model can do.
fn read_ollama_vision(show: &Value) -> Option<bool> {
    let capabilities = show.get("capabilities")?.as_array()?;
    Some(capabilities.iter().any(|capability| capability == "vision"))
}

/// Ollama answers /api/show per model, so its answers are reused across probes for a while.
const OLLAMA_SHOW_REUSE_MS: i64 = 10 * 60_000;

/// What `readModelList` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelList {
    pub models: Vec<Value>,
    pub engine: Option<&'static str>,
}

/// An OpenAI-format model list and the engine its owner names; `None` when the body is not one.
pub fn read_model_list(body: &str) -> Option<ModelList> {
    let list = decode_json(body)?;
    let data = list.get("data")?.as_array()?;
    let first = data.iter().find(|entry| entry.is_object());
    let owner = first.and_then(|entry| text(entry, "owned_by"));
    let engine = ENGINE_BY_OWNER
        .iter()
        .find(|(name, _)| Some(*name) == owner)
        .map(|(_, engine)| *engine);
    Some(ModelList {
        models: data.iter().filter_map(read_model).collect(),
        engine,
    })
}

struct MetricFamily {
    engine: &'static str,
    running: &'static str,
    waiting: &'static str,
}

const METRICS: [MetricFamily; 3] = [
    MetricFamily {
        engine: "TensorFold",
        running: "tensorfold:requests_running",
        waiting: "tensorfold:requests_waiting",
    },
    MetricFamily {
        engine: "vLLM",
        running: "vllm:num_requests_running",
        waiting: "vllm:num_requests_waiting",
    },
    MetricFamily {
        engine: "llama.cpp",
        running: "llamacpp:requests_processing",
        waiting: "llamacpp:requests_deferred",
    },
];

#[allow(clippy::expect_used)]
static SERIES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([a-zA-Z_:][a-zA-Z0-9_:]*)(?:\{[^}]*\})?\s+(\S+)").expect("the pattern is valid")
});

/// `Number(value)` when it is finite and not negative.
fn sample_value(value: &str) -> Option<f64> {
    let radix = match value.as_bytes() {
        [b'0', b'x' | b'X', ..] => Some(16),
        [b'0', b'o' | b'O', ..] => Some(8),
        [b'0', b'b' | b'B', ..] => Some(2),
        _ => None,
    };
    let number = match radix {
        Some(radix) => {
            let digits = value[2..].chars().map(|digit| digit.to_digit(radix));
            let digits: Option<Vec<u32>> = digits.collect();
            let digits = digits.filter(|digits| !digits.is_empty())?;
            digits.iter().fold(0.0, |total, digit| {
                total * f64::from(radix) + f64::from(*digit)
            })
        }
        None => value.parse().ok()?,
    };
    (number.is_finite() && number >= 0.0).then_some(number)
}

/// Sums each series across its labels.
fn sum_metrics(text: &str) -> HashMap<String, f64> {
    let mut totals = HashMap::new();
    for line in text.split('\n') {
        let Some(matched) = SERIES.captures(js_trim(line)) else {
            continue;
        };
        if let Some(value) = sample_value(&matched[2]) {
            *totals.entry(matched[1].to_owned()).or_insert(0.0) += value;
        }
    }
    totals
}

/// `Math.round`, for a count.
fn rounded(value: f64) -> Value {
    let floor = value.floor();
    let rounded = if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
    };
    js_number(rounded).unwrap_or_else(|| json!(rounded))
}

/// oMLX's `/api/status`: requests generating now and requests queued behind them.
fn read_omlx_load(status: &Value) -> Option<Value> {
    let count = |key: &str| {
        let count = status.get(key)?.as_f64()?;
        (count.is_finite() && count >= 0.0).then(|| rounded(count))
    };
    let (running, waiting) = (count("active_requests")?, count("waiting_requests")?);
    Some(json!({ "running": running, "waiting": waiting }))
}

/// The first engine whose two load gauges are present, and its `InferenceServerLoad`.
fn read_load(totals: &HashMap<String, f64>) -> Option<(&'static str, Value)> {
    METRICS.iter().find_map(|family| {
        let running = rounded(*totals.get(family.running)?);
        let waiting = rounded(*totals.get(family.waiting)?);
        let load = json!({ "running": running, "waiting": waiting });
        Some((family.engine, load))
    })
}

/// Cumulative prompt-token counters from the previous probe, and the share they last produced.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PromptCacheCounters {
    pub hits: f64,
    pub queries: f64,
    pub share: Option<f64>,
    pub falling: Option<bool>,
}

/// What `readPromptCache` returns: an `InferenceServerPromptCache` and the counters to pass next.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PromptCacheReading {
    pub cache: Option<Value>,
    pub counters: Option<PromptCacheCounters>,
}

const FALLING_MARGIN: f64 = 0.1;
const SATURATED_SHARE: f64 = 0.95;

fn next_counters(
    hits: f64,
    queries: f64,
    previous: Option<PromptCacheCounters>,
) -> PromptCacheCounters {
    let reset = previous.is_some_and(|previous| hits < previous.hits || queries < previous.queries);
    let base = if reset {
        Some((0.0, 0.0))
    } else {
        previous.map(|previous| (previous.hits, previous.queries))
    };
    if let Some((base_hits, base_queries)) = base
        && queries - base_queries > 0.0
    {
        let share = ((hits - base_hits) / (queries - base_queries)).clamp(0.0, 1.0);
        let before = previous.and_then(|previous| previous.share);
        return PromptCacheCounters {
            hits,
            queries,
            share: Some(share),
            falling: Some(before.is_some_and(|before| share < before - FALLING_MARGIN)),
        };
    }
    let kept = previous.filter(|_| !reset);
    PromptCacheCounters {
        hits,
        queries,
        share: kept.and_then(|kept| kept.share),
        falling: kept.and_then(|kept| kept.falling),
    }
}

/// TensorFold's prompt cache, with the cached share of the prompt tokens queried since
/// `previous`. Counters below `previous` mean the server restarted, so they count from zero.
pub fn read_prompt_cache(
    totals: &HashMap<String, f64>,
    previous: Option<PromptCacheCounters>,
) -> PromptCacheReading {
    let total = |name: &str| totals.get(name).copied();
    let Some(budget) = total("tensorfold:prompt_cache_budget_bytes") else {
        return PromptCacheReading::default();
    };
    let budget_bytes = rounded(budget);
    if budget_bytes == 0 {
        return PromptCacheReading {
            cache: Some(json!({ "budgetBytes": budget_bytes, "status": "none" })),
            counters: None,
        };
    }
    let retained = total("tensorfold:prompt_cache_bytes");
    let states = total("tensorfold:prompt_cache_states");
    let hits = total("tensorfold:prefix_cache_hits_total");
    let queries = total("tensorfold:prefix_cache_queries_total");
    let counters = hits
        .zip(queries)
        .map(|(hits, queries)| next_counters(hits, queries, previous));

    // Full once there is no room for another state; without its size, past a fixed share.
    let room = total("tensorfold:prompt_cache_minimum_state_bytes").filter(|room| *room > 0.0);
    let room = room.unwrap_or(budget * (1.0 - SATURATED_SHARE));
    let saturated = retained.is_some_and(|retained| budget - retained < room);
    let falling = counters.is_some_and(|counters| counters.falling == Some(true));

    let mut cache = json!({ "budgetBytes": budget_bytes });
    if let Some(retained) = retained {
        cache["retainedBytes"] = rounded(retained);
    }
    if let Some(states) = states {
        cache["states"] = rounded(states);
    }
    if let Some(share) = counters.and_then(|counters| counters.share) {
        cache["recentCachedShare"] = js_number(share).unwrap_or_else(|| json!(share));
    }
    cache["status"] = json!(if saturated && falling {
        "saturated-falling"
    } else {
        "ok"
    });
    PromptCacheReading {
        cache: Some(cache),
        counters,
    }
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod read_tests;

#[cfg(test)]
#[path = "test_support_tests.rs"]
pub(crate) mod test_support;
