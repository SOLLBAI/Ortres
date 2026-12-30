//! `prepareBody` of `apps/server/src/inference/InferenceGateway.ts`, and what `InferenceRetry.ts`
//! takes out of a body that a server refused.

use axum::body::Bytes;
use ortres_provider::provider_core::server_inference_gateway::InferenceApiProtocol;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::json_text::JsonText;
use super::namespace_tools::{NamespaceNames, flatten_namespace_tools};

const STATIC_PREFIX_DIGITS: usize = 16;
const UNKNOWN_MODEL: &str = "unknown";

const OPTIONAL_FIELDS: [&str; 23] = [
    "stream_options",
    "metadata",
    "store",
    "parallel_tool_calls",
    "response_format",
    "text",
    "include",
    "prompt_cache_key",
    "safety_identifier",
    "reasoning",
    "reasoning_effort",
    "verbosity",
    "service_tier",
    "user",
    "seed",
    "logprobs",
    "top_logprobs",
    "logit_bias",
    "n",
    "modalities",
    "audio",
    "prediction",
    "web_search_options",
];

/// Model and stream flag for accounting, plus the body to send: OpenAI streams ask for usage.
pub struct PreparedBody {
    pub model: String,
    pub streaming: bool,
    pub body: Bytes,
    /// Short hash of the part a server can cache across turns: system text and tools.
    pub static_prefix_hash: Option<String>,
    pub previous_response_id: Option<String>,
    pub context_tokens: f64,
    pub namespaces: Option<NamespaceNames>,
}

fn token_count(value: Option<&Value>) -> f64 {
    let count = value.and_then(Value::as_f64).unwrap_or(0.0);
    if count > 0.0 { count } else { 0.0 }
}

/// The canonical static prefix that is hashed for prompt cache health.
pub fn static_prefix(
    protocol: InferenceApiProtocol,
    json: &JsonText,
    body: &Map<String, Value>,
) -> Option<String> {
    let field = |name: &str| body.get(name).cloned().unwrap_or_default();
    let prefix = match protocol {
        InferenceApiProtocol::ChatCompletions => {
            let messages = body.get("messages").and_then(Value::as_array);
            let is_system = |message: &&Value| {
                let role = message["role"].as_str();
                matches!(role, Some("system" | "developer"))
            };
            let messages = messages.into_iter().flatten();
            let system: Vec<Value> = messages.take_while(is_system).cloned().collect();
            json!({ "system": system, "tools": field("tools") })
        }
        InferenceApiProtocol::Responses => {
            json!({ "instructions": field("instructions"), "tools": field("tools") })
        }
        InferenceApiProtocol::Messages => {
            json!({ "system": field("system"), "tools": field("tools") })
        }
        InferenceApiProtocol::Completions => return None,
    };
    json.canonical(&prefix)
}

/// Whether the usage of a stream has to be asked for, which a client may have done itself.
fn asks_for_no_usage(protocol: InferenceApiProtocol, body: &Map<String, Value>) -> bool {
    let is_open_ai = matches!(
        protocol,
        InferenceApiProtocol::ChatCompletions | InferenceApiProtocol::Completions
    );
    is_open_ai
        && match body.get("stream_options") {
            None => true,
            Some(Value::Object(options)) => !options.contains_key("include_usage"),
            Some(_) => false,
        }
}

impl PreparedBody {
    pub fn new(protocol: InferenceApiProtocol, raw: Bytes) -> Self {
        // A cheap upper bound: about four bytes per token.
        let context_tokens = raw.len().div_ceil(4) as f64;
        let mut prepared = Self {
            model: UNKNOWN_MODEL.to_owned(),
            streaming: false,
            body: raw,
            static_prefix_hash: None,
            previous_response_id: None,
            context_tokens,
            namespaces: None,
        };
        let Some(mut json) = JsonText::parse(&String::from_utf8_lossy(&prepared.body)) else {
            return prepared;
        };
        let Value::Object(mut body) = json.value.take() else {
            return prepared;
        };
        let model = body.get("model").and_then(Value::as_str).map(js_trim);
        if let Some(model) = model.filter(|model| !model.is_empty()) {
            prepared.model = model.to_owned();
        }
        prepared.streaming = body.get("stream") == Some(&Value::Bool(true));
        prepared.static_prefix_hash = static_prefix(protocol, &json, &body).map(|prefix| {
            let mut hash = hex::encode(Sha256::digest(prefix.as_bytes()));
            hash.truncate(STATIC_PREFIX_DIGITS);
            hash
        });
        prepared.context_tokens += ["max_tokens", "max_completion_tokens", "max_output_tokens"]
            .into_iter()
            .map(|name| token_count(body.get(name)))
            .fold(0.0, f64::max);
        let changed = if protocol == InferenceApiProtocol::Responses {
            let previous = body.get("previous_response_id").and_then(Value::as_str);
            prepared.previous_response_id = previous.map(str::to_owned);
            prepared.namespaces = flatten_namespace_tools(&mut body);
            prepared.namespaces.is_some()
        } else {
            let adds = prepared.streaming && asks_for_no_usage(protocol, &body);
            if adds {
                let options = body.entry("stream_options").or_insert_with(|| json!({}));
                options["include_usage"] = json!(true);
            }
            adds
        };
        if changed && let Some(text) = json.stringify(&Value::Object(body)) {
            prepared.body = text.into();
        }
        prepared
    }
}

/// `body` without the one field that `error` names. Only exact structured rejection evidence
/// allows removing one optional top-level field.
pub fn recover_field(error: &[u8], body: &[u8]) -> Option<Bytes> {
    let error = JsonText::parse(&String::from_utf8_lossy(error))?.value;
    let detail = Some(&error["error"]).filter(|detail| detail.is_object());
    let detail = detail.unwrap_or(&error).as_object()?;
    let mut json = JsonText::parse(&String::from_utf8_lossy(body))?;
    let Value::Object(mut fields) = json.value.take() else {
        return None;
    };
    let location = detail.get("loc").and_then(Value::as_array);
    let named = [
        detail.get("param"),
        location.and_then(|location| location.last()),
    ];
    let field = named
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|field| OPTIONAL_FIELDS.contains(field) && fields.contains_key(*field))?;
    fields.shift_remove(field);
    // Also takes out the injected usage request with a rejected `stream_options` object.
    Some(json.stringify(&Value::Object(fields))?.into())
}
