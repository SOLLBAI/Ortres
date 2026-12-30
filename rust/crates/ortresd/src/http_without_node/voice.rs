//! `/api/voice/*`: `apps/server/src/speech/http.ts`. Recordings are written down by a cloud
//! provider or by the server's own computer.

use std::sync::OnceLock;

use axum::body::{Body, Bytes, to_bytes};
use axum::http::{Method, StatusCode};
use ortres_shared::js_text::js_trim;
use serde_json::{Value, json};

use super::{Answer, Refusal, Request, answer_with, decoded, internal, invalid, json_answer};
use super::{trimmed, undecodable};
use crate::assets::asset_response::{AssetBody, AssetResponse};
use crate::assets::asset_route::request_header;
use crate::auth::environment_auth::http_routes::{Caller, internal_failure};
use crate::auth::owner::Answering;
use crate::git_without_node::ReadSettings;
use crate::proxy::status;
use crate::server_update_settings::scopes;
use crate::settings_secret_value::is_secret_reference;
use crate::speech::cloud_speech::{
    CloudSpeech, CloudSpeechError, CloudSpeechProvider, TranscribeError, is_api_key, is_model_id,
};
use crate::speech::local_speech::{LocalSpeech, SpeechError};
use crate::speech::post_processing;
use crate::speech::request::{
    MAX_OPTIONS_BYTES, MAX_SPEECH_BYTES, PostProcessingRequest, TranscriptionOptions,
    decode_speech_pcm_request,
};
use crate::texts_without_node::GetWriter;

const PREFIX: &str = "/api/voice/";
const MAX_TRANSCRIBE_BODY_BYTES: usize = MAX_SPEECH_BYTES + MAX_OPTIONS_BYTES + 4;
const OPERATE: &str = "orchestration:operate";
const SETTINGS: &str = "settings:write";
const FILES: &str = "filesystem:read";

/// An endpoint of `EnvironmentVoiceHttpApi`, with its `:provider` as the path has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceRoute {
    CloudKeys,
    SetCloudKey(String),
    CloudModels,
    TranscribeCloud(String),
    Status,
    PrepareModel,
    Models,
    /// Of the model that the payload names.
    ChangeModel(ModelChange),
    LinkModels,
    Acceleration,
    ModelUnloadTimeout,
    Transcribe,
    PostProcess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelChange {
    Download,
    Select,
    Cancel,
    Remove,
}

/// What the endpoints work with.
pub struct Voice {
    pub cloud: CloudSpeech,
    pub local: LocalSpeech,
    pub settings: ReadSettings,
    pub writer: GetWriter,
}

static VOICE: OnceLock<Voice> = OnceLock::new();

/// Lets the endpoints answer once this process owns the settings.
pub fn open(voice: Voice) {
    let _ = VOICE.set(voice);
}

pub(super) fn opened() -> Option<&'static Voice> {
    VOICE.get()
}

impl VoiceRoute {
    pub(super) fn of(method: &Method, path: &str) -> Option<Self> {
        let path = path.strip_prefix(PREFIX)?;
        if *method == Method::GET || *method == Method::HEAD {
            return Some(match path {
                "cloud/keys" => Self::CloudKeys,
                "cloud/openrouter/models" => Self::CloudModels,
                "status" => Self::Status,
                "models" => Self::Models,
                _ => return None,
            });
        }
        if *method != Method::POST {
            return None;
        }
        Some(match path {
            "models/prepare" => Self::PrepareModel,
            "models/download" => Self::ChangeModel(ModelChange::Download),
            "models/select" => Self::ChangeModel(ModelChange::Select),
            "models/cancel" => Self::ChangeModel(ModelChange::Cancel),
            "models/remove" => Self::ChangeModel(ModelChange::Remove),
            "models/link" => Self::LinkModels,
            "acceleration" => Self::Acceleration,
            "model-unload-timeout" => Self::ModelUnloadTimeout,
            "transcribe" => Self::Transcribe,
            "post-process" => Self::PostProcess,
            path => {
                let (provider, action) = path.strip_prefix("cloud/")?.split_once('/')?;
                if provider.is_empty() {
                    return None;
                }
                match action {
                    "key" => Self::SetCloudKey(provider.to_owned()),
                    "transcribe" => Self::TranscribeCloud(provider.to_owned()),
                    _ => return None,
                }
            }
        })
    }

    pub(super) async fn answer(
        self,
        voice: Option<&Voice>,
        sign_in: &Answering,
        request: &Request,
        body: Body,
    ) -> Answer {
        let caller = request.admit_by(sign_in).await?;
        let caller = &caller;
        let voice = voice.ok_or_else(super::failed)?;
        // Node decodes the parameters and the payload before it checks a scope.
        match self {
            Self::CloudKeys => {
                caller.require(OPERATE)?;
                let keys = voice.cloud.configured().await;
                let keys = keys.ok_or_else(|| internal("internal_error", UNREADABLE))?;
                answer_with(move || keys).await
            }
            Self::SetCloudKey(provider) => {
                let provider = provider_of(&provider)?;
                let key = key_of(&request.json(body).await?)?;
                set_cloud_key(&voice.cloud, caller, provider, &key).await
            }
            Self::CloudModels => {
                caller.require(OPERATE)?;
                match voice.cloud.models().await {
                    Ok(models) => {
                        let models = models.iter();
                        let models =
                            models.map(|model| json!({ "id": model.id, "name": model.name }));
                        let models: Vec<Value> = models.collect();
                        answer_with(move || json!({ "models": models })).await
                    }
                    Err(error) => Ok(cloud_failure(error)),
                }
            }
            Self::TranscribeCloud(provider) => {
                refuse_a_longer_body(request)?;
                let provider = provider_of(&provider)?;
                let model = request.parameter("model")?;
                if model.as_deref().is_some_and(|model| !is_model_id(model)) {
                    return Err(undecodable());
                }
                let body = octets(request, body).await?;
                caller.require(OPERATE)?;
                let (options, pcm) = recording(&body)?;
                let text = voice
                    .cloud
                    .transcribe(provider, pcm, &options, model.as_deref());
                match text.await {
                    Ok(text) => answer_with(move || json!({ "text": text })).await,
                    Err(TranscribeError::Cloud(error)) => Ok(cloud_failure(error)),
                    Err(TranscribeError::InvalidAudio) => Err(invalid("invalid_audio")),
                    Err(TranscribeError::Settings) => Err(internal("internal_error", UNREADABLE)),
                }
            }
            Self::Status => {
                caller.require(OPERATE)?;
                told(voice.local.status().await).await
            }
            Self::PrepareModel => {
                caller.require(OPERATE)?;
                voice.local.prepare_model().await.map_err(local_failure)?;
                Ok(no_content())
            }
            Self::Models => {
                let benchmarks = request.parameter("benchmarks")?;
                if benchmarks.as_deref().is_some_and(|on| on != "1") {
                    return Err(undecodable());
                }
                caller.require(OPERATE)?;
                let models = voice.local.models(benchmarks.is_some()).await;
                told(models.map(|models| shown_to(caller, models))).await
            }
            Self::ChangeModel(change) => {
                let payload = request.json(body).await?;
                let id = text_of(&payload, "modelId", 1..=160)?;
                caller.require(SETTINGS)?;
                let models = match change {
                    ModelChange::Download => voice.local.download_model(id).await,
                    ModelChange::Select => voice.local.select_model(id).await,
                    ModelChange::Cancel => voice.local.cancel_download(id).await,
                    ModelChange::Remove => voice.local.remove_model(id).await,
                };
                told(models.map(|models| shown_to(caller, models))).await
            }
            Self::LinkModels => {
                let payload = request.json(body).await?;
                let path = trimmed(payload["path"].as_str().ok_or_else(undecodable)?)?;
                if path.encode_utf16().count() > 4096 {
                    return Err(undecodable());
                }
                caller.require(SETTINGS)?;
                caller.require(FILES)?;
                told(voice.local.link_models(&path).await).await
            }
            Self::Acceleration => {
                let payload = request.json(body).await?;
                let wanted = text_of(&payload, "acceleration", 0..=500)?;
                // `/^gpu:.+/`, whose dot matches no line break.
                let device = wanted.strip_prefix("gpu:").and_then(|id| id.chars().next());
                let is_line_break = |c: char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
                let is_device = device.is_some_and(|first| !is_line_break(first));
                if !is_device && !matches!(wanted, "auto" | "cpu") {
                    return Err(undecodable());
                }
                caller.require(SETTINGS)?;
                told(voice.local.update_acceleration(wanted).await).await
            }
            Self::ModelUnloadTimeout => {
                const TIMEOUTS: [&str; 7] = [
                    "never",
                    "immediately",
                    "min_2",
                    "min_5",
                    "min_10",
                    "min_15",
                    "hour_1",
                ];
                let payload = request.json(body).await?;
                let timeout = payload["timeout"].as_str();
                let timeout = timeout.filter(|timeout| TIMEOUTS.contains(timeout));
                let timeout = timeout.ok_or_else(undecodable)?;
                caller.require(SETTINGS)?;
                told(voice.local.update_unload_timeout(timeout).await).await
            }
            Self::Transcribe => {
                refuse_a_longer_body(request)?;
                let body = octets(request, body).await?;
                caller.require(OPERATE)?;
                let (options, pcm) = recording(&body)?;
                let text = voice.local.transcribe(pcm, options).await;
                told(text.map(|text| json!({ "text": text }))).await
            }
            Self::PostProcess => {
                let payload = request.json(body).await?;
                let wanted = PostProcessingRequest::decode(&payload).ok_or_else(undecodable)?;
                caller.require(OPERATE)?;
                let text = post_processing::process(&voice.settings, &voice.writer, &wanted).await;
                match text {
                    Ok(text) => answer_with(move || json!({ "text": text })).await,
                    Err(detail) => {
                        let error = detail.as_deref().unwrap_or("no model could be asked");
                        tracing::error!(error, "could not clean up a transcript");
                        let detail = detail.as_deref();
                        Err(Box::new(internal_failure("internal_error", detail)))
                    }
                }
            }
        }
    }
}

const UNREADABLE: &str = "the settings could not be read or written";

fn provider_of(segment: &str) -> Result<CloudSpeechProvider, Refusal> {
    let name = decoded(segment);
    name.and_then(|name| CloudSpeechProvider::of(&name))
        .ok_or_else(undecodable)
}

/// The key of a payload: none, a trimmed one, or a reference to one.
fn key_of(payload: &Value) -> Result<Value, Refusal> {
    match payload.get("key") {
        Some(Value::Null) => Ok(Value::Null),
        Some(Value::String(key)) if is_api_key(js_trim(key)) => Ok(json!(js_trim(key))),
        Some(key) => {
            let found = is_secret_reference(key).ok_or_else(undecodable)?;
            Ok(json!({
                "provider": js_trim(&found.provider),
                "reference": js_trim(&found.reference),
            }))
        }
        None => Err(undecodable()),
    }
}

/// The key is a setting, so saving it needs what the same patch of the settings would.
async fn set_cloud_key(
    cloud: &CloudSpeech,
    caller: &Caller,
    provider: CloudSpeechProvider,
    key: &Value,
) -> Answer {
    caller.require(SETTINGS)?;
    let value = if key.is_object() {
        key.clone()
    } else {
        json!("")
    };
    let mut patch = serde_json::Map::new();
    let credentials = json!({ provider.name(): value });
    patch.insert("cloudSpeechCredentials".to_owned(), credentials);
    for scope in scopes::required(&patch, false) {
        caller.require(scope)?;
    }
    let saved = cloud.set_key(provider, key).await;
    saved.map_err(|_| internal("internal_error", UNREADABLE))?;
    Ok(no_content())
}

fn no_content() -> AssetResponse {
    AssetResponse {
        status: 204,
        headers: Vec::new(),
        body: AssetBody::Empty,
    }
}

fn cloud_failure(error: CloudSpeechError) -> AssetResponse {
    json_answer(422, error.encoded().to_string().into_bytes())
}

async fn told(result: Result<Value, SpeechError>) -> Answer {
    let answer = result.map_err(local_failure)?;
    answer_with(move || answer).await
}

fn local_failure(error: SpeechError) -> Refusal {
    match error {
        SpeechError::InvalidAudio => invalid("invalid_audio"),
        SpeechError::Unsupported => invalid("speech_unavailable"),
        SpeechError::Busy | SpeechError::Cancelled => invalid("speech_busy"),
        SpeechError::ModelNotFound => invalid("invalid_command"),
        SpeechError::Operation(operation, cause) => {
            tracing::error!(operation, cause, "local speech failed");
            internal("internal_error", "local speech failed")
        }
    }
}

/// Where a linked model is on this computer is for who may read its files.
fn shown_to(caller: &Caller, mut models: Value) -> Value {
    if caller.require(FILES).is_err() {
        let models = models["models"].as_array_mut().into_iter().flatten();
        for model in models.filter_map(Value::as_object_mut) {
            model.remove("linkedFrom");
        }
    }
    models
}

/// `EnvironmentVoiceBodyLimit`, for a body whose length is known. [`octets`] has the other half.
fn refuse_a_longer_body(request: &Request) -> Result<(), Refusal> {
    let length = request_header(&request.parts.headers, "content-length");
    let length = length.and_then(|length| js_trim(&length).parse::<f64>().ok());
    if length.is_some_and(|length| length > MAX_TRANSCRIBE_BODY_BYTES as f64) {
        return Err(invalid("invalid_audio"));
    }
    Ok(())
}

async fn octets(request: &Request, body: Body) -> Result<Bytes, Refusal> {
    let kind = request_header(&request.parts.headers, "content-type").unwrap_or_default();
    let kind = kind.split(';').next().unwrap_or_default();
    if !js_trim(kind).eq_ignore_ascii_case("application/octet-stream") {
        return Err(Box::new(status(StatusCode::UNSUPPORTED_MEDIA_TYPE)));
    }
    let body = to_bytes(body, MAX_TRANSCRIBE_BODY_BYTES).await;
    body.map_err(|_| Box::new(status(StatusCode::PAYLOAD_TOO_LARGE)))
}

fn recording(body: &[u8]) -> Result<(TranscriptionOptions, &[u8]), Refusal> {
    decode_speech_pcm_request(body).ok_or_else(|| invalid("invalid_audio"))
}

/// A text member of `payload` whose UTF-16 length is in `length`.
fn text_of<'a>(
    payload: &'a Value,
    name: &str,
    length: std::ops::RangeInclusive<usize>,
) -> Result<&'a str, Refusal> {
    let text = payload[name].as_str();
    text.filter(|text| length.contains(&text.encode_utf16().count()))
        .ok_or_else(undecodable)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "voice_tests.rs"]
mod tests;
