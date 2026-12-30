//! `apps/server/src/speech/CloudSpeech.ts`: recordings that OpenAI, xAI or OpenRouter write down
//! with the key saved here. A key is only ever in the settings and in the request to its
//! provider; no error or log line holds it, nor what a provider answered.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use reqwest::Method;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout};

use super::custom_words::{apply_speech_aliases, speech_recognition_words};
use super::filler_words::remove_speech_filler_words;
use super::request::{TranscriptionOptions, decode_speech_pcm};
use crate::auth_utils::base64_url_encode;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpRequest};
use crate::forge_without_node::UpdateSettings;
use crate::git_without_node::ReadSettings;
use crate::secrets::secret_resolver::settings_secret_value;
use crate::server_secret_resolver::SecretResolver;
use crate::settings_secret_value::{SettingsSecretValue, to_resolver_references};

const OPENROUTER_CATALOG_URL: &str =
    "https://openrouter.ai/api/v1/models?output_modalities=transcription&zdr=true";
const CATALOG_TIMEOUT: Duration = Duration::from_secs(10);
const CATALOG_KEPT: Duration = Duration::from_secs(10 * 60);
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(2 * 60);
/// Far over any transcript or catalog.
const MAX_ANSWER_BYTES: usize = 16 * 1024 * 1024;
/// `cloudSpeechLanguages`: what all three understand as a hint.
const LANGUAGES: &str = "ar bg ca cs da de el en es fa fi fr hi hr hu id it ja ko mk ms nl pl pt ro ru sk sv th tr uk \
     ur vi zh";
const CREDENTIALS: &str = "cloudSpeechCredentials";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudSpeechProvider {
    OpenAi,
    Xai,
    OpenRouter,
}

impl CloudSpeechProvider {
    const ALL: [Self; 3] = [Self::OpenAi, Self::Xai, Self::OpenRouter];

    pub fn of(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Xai => "xai",
            Self::OpenRouter => "openrouter",
        }
    }

    fn url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1/audio/transcriptions",
            Self::Xai => "https://api.x.ai/v1/stt",
            Self::OpenRouter => "https://openrouter.ai/api/v1/audio/transcriptions",
        }
    }
}

/// `CloudSpeechError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloudSpeechError {
    pub provider: CloudSpeechProvider,
    pub reason: &'static str,
}

impl CloudSpeechError {
    pub fn encoded(self) -> Value {
        json!({
            "_tag": "CloudSpeechError",
            "provider": self.provider.name(),
            "reason": self.reason,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscribeError {
    Cloud(CloudSpeechError),
    InvalidAudio,
    /// The settings could not be read.
    Settings,
}

/// `CloudSpeechModel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudSpeechModel {
    pub id: String,
    pub name: String,
}

/// `CloudSpeechApiKey`, once trimmed. One that looks like a URL is a reference in the wrong field.
pub fn is_api_key(key: &str) -> bool {
    let is_url = key.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"+.-".contains(&c))
    });
    !key.is_empty() && key.len() <= 4096 && key.bytes().all(|c| c.is_ascii_graphic()) && !is_url
}

/// `CloudSpeechModelId`: an exact `author/model`, not a shortcut of the router.
pub fn is_model_id(id: &str) -> bool {
    let is_name = |name: &str, others: &[u8]| {
        name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || others.contains(&c))
    };
    id.len() <= 160
        && id.split_once('/').is_some_and(|(author, model)| {
            is_name(author, b".-")
                && is_name(model, b"._-")
                && !author.eq_ignore_ascii_case("openrouter")
        })
}

/// A WAV file of 16-bit samples at 16 kHz.
fn wave(samples: &[f32]) -> Vec<u8> {
    let sound = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX);
    let mut file = Vec::with_capacity(44 + samples.len() * 2);
    file.extend(b"RIFF");
    file.extend((sound.saturating_add(36)).to_le_bytes());
    file.extend(b"WAVEfmt ");
    file.extend(16_u32.to_le_bytes());
    // PCM, one channel.
    file.extend(1_u16.to_le_bytes());
    file.extend(1_u16.to_le_bytes());
    file.extend(16_000_u32.to_le_bytes());
    file.extend(32_000_u32.to_le_bytes());
    file.extend(2_u16.to_le_bytes());
    file.extend(16_u16.to_le_bytes());
    file.extend(b"data");
    file.extend(sound.to_le_bytes());
    for sample in samples {
        let sample = f64::from(*sample);
        let scaled = sample * if sample < 0.0 { 32_768.0 } else { 32_767.0 };
        // `Math.round`: a half goes up, also below zero.
        file.extend(((scaled + 0.5).floor() as i16).to_le_bytes());
    }
    file
}

/// A request body with the headers that describe it.
struct Content {
    kind: String,
    body: Vec<u8>,
}

/// `multipart/form-data` with a file at its end.
fn form(boundary: &str, fields: &[(&str, &str)], audio: &[u8]) -> Content {
    let mut body = Vec::with_capacity(audio.len() + 1024);
    for (name, value) in fields {
        // As `FormData` sends a line break.
        let value = value.replace("\r\n", "\n").replace(['\r', '\n'], "\r\n");
        let part = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        );
        body.extend(part.bytes());
    }
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
         filename=\"dictation.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    );
    body.extend(head.bytes());
    body.extend(audio);
    body.extend(format!("\r\n--{boundary}--\r\n").bytes());
    Content {
        kind: format!("multipart/form-data; boundary={boundary}"),
        body,
    }
}

fn audio_form(
    is_openai: bool,
    audio: &[u8],
    language: &str,
    options: &TranscriptionOptions,
) -> Content {
    let is_known = language != "auto";
    let keeps_fillers = !options.remove_filler_words
        || (options.correction_word.as_ref()).is_some_and(|cue| !cue.is_empty());
    let (model, language_field, term_field) = if is_openai {
        ("gpt-transcribe", "languages[]", "keywords[]")
    } else {
        ("grok-voice-transcribe-2.0", "language", "keyterm")
    };
    let mut fields = vec![("model", model)];
    if is_known {
        fields.push((language_field, language));
    }
    let terms = speech_recognition_words(&options.hints, &options.custom_words);
    let is_taken = |term: &&str| !(is_openai && term.contains(['<', '>', '\r', '\n']));
    let terms = terms.into_iter().filter(is_taken);
    fields.extend(terms.map(|term| (term_field, term)));
    if !is_openai {
        if is_known {
            fields.push(("format", "true"));
        }
        fields.push(("filler_words", if keeps_fillers { "true" } else { "false" }));
        if !options.silence_filtering {
            fields.push(("vad_threshold", "0"));
        }
    }
    // xAI ignores options that follow the file.
    let boundary = format!("----ortres-{}", uuid::Uuid::new_v4().simple());
    form(&boundary, &fields, audio)
}

fn open_router_json(model: &str, audio: &[u8], language: &str) -> Content {
    let mut data = base64_url_encode(audio).replace('-', "+").replace('_', "/");
    data.extend(std::iter::repeat_n('=', (4 - data.len() % 4) % 4));
    let mut body = json!({
        "model": model,
        "input_audio": { "data": data, "format": "wav" },
        "provider": { "zdr": true },
    });
    if language != "auto" {
        body["language"] = json!(language);
    }
    Content {
        kind: "application/json".to_owned(),
        body: body.to_string().into_bytes(),
    }
}

/// `effectiveSpeechLanguage` for a cloud provider.
fn effective_language(wanted: &str) -> &str {
    let is_known = LANGUAGES.split(' ').any(|language| language == wanted);
    if is_known { wanted } else { "auto" }
}

fn catalog_of(answer: &Value) -> Option<Vec<CloudSpeechModel>> {
    let mut models = Vec::new();
    for entry in answer.get("data")?.as_array()? {
        let id = entry.get("id")?.as_str()?;
        let name = match entry.get("name") {
            Some(name) => js_trim(name.as_str()?),
            None => "",
        };
        if is_model_id(id) {
            models.push(CloudSpeechModel {
                id: id.to_owned(),
                name: if name.is_empty() { id } else { name }.to_owned(),
            });
        }
    }
    Some(models)
}

pub type GetSecrets = Arc<dyn Fn() -> Option<Arc<SecretResolver>> + Send + Sync>;
/// `cloudSpeechCredentials[provider]`: a key, or where to read it.
type Credential = SettingsSecretValue;

pub struct Inputs {
    pub settings: ReadSettings,
    pub update_settings: UpdateSettings,
    pub secrets: GetSecrets,
    /// Must follow no redirect: the next server would get the recording.
    pub http: HttpClient,
}

pub struct CloudSpeech {
    inputs: Inputs,
    /// OpenRouter's catalog and when it was read. It is public, so no key or consent is in it.
    catalog: Mutex<Option<(Instant, Arc<Vec<CloudSpeechModel>>)>>,
}

impl CloudSpeech {
    pub fn new(inputs: Inputs) -> Self {
        Self {
            inputs,
            catalog: Mutex::default(),
        }
    }

    async fn credential(&self, provider: CloudSpeechProvider) -> Option<Credential> {
        let settings = (self.inputs.settings)().await?;
        let credentials = settings.get(CREDENTIALS);
        Some(settings_secret_value(
            credentials.and_then(|credentials| credentials.get(provider.name())),
        ))
    }

    /// `CloudSpeechKeys`; `None` when the settings cannot be read.
    pub async fn configured(&self) -> Option<Value> {
        let mut keys = json!({});
        for provider in CloudSpeechProvider::ALL {
            let credential = self.credential(provider).await?;
            keys[provider.name()] = json!(!is_missing(&credential));
        }
        Some(keys)
    }

    /// Saves a checked key or reference, or removes the one that is there. The failure does not
    /// say what was saved.
    pub fn set_key(
        &self,
        provider: CloudSpeechProvider,
        key: &Value,
    ) -> BoxFuture<'static, Result<(), String>> {
        let key = if key.is_null() {
            json!("")
        } else {
            key.clone()
        };
        (self.inputs.update_settings)(json!({ CREDENTIALS: { provider.name(): key } }))
    }

    /// The status and, when that is a good one, the JSON of the answer.
    async fn ask(&self, request: HttpRequest) -> Option<(u16, Value)> {
        let mut response = (self.inputs.http)(request).await.ok()?;
        if !(200..300).contains(&response.status) {
            return Some((response.status, Value::Null));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.body.next().await {
            body.extend(chunk.ok()?);
            if body.len() > MAX_ANSWER_BYTES {
                return None;
            }
        }
        let answer = serde_json::from_slice(&body).ok()?;
        Some((response.status, answer))
    }

    async fn fetch_catalog(&self) -> Option<Vec<CloudSpeechModel>> {
        let request = HttpRequest {
            method: Method::GET,
            url: OPENROUTER_CATALOG_URL.to_owned(),
            headers: Vec::new(),
            body: None,
        };
        let (_, answer) = self.ask(request).await?;
        catalog_of(&answer)
    }

    /// OpenRouter's models for speech, read again after a while or a failure.
    pub async fn models(&self) -> Result<Arc<Vec<CloudSpeechModel>>, CloudSpeechError> {
        // Held while it is read, so that callers at once share one request.
        let mut catalog = self.catalog.lock().await;
        if let Some((read_at, models)) = &*catalog
            && read_at.elapsed() < CATALOG_KEPT
        {
            return Ok(Arc::clone(models));
        }
        let read = timeout(CATALOG_TIMEOUT, self.fetch_catalog()).await;
        let models = Arc::new(read.ok().flatten().ok_or(CloudSpeechError {
            provider: CloudSpeechProvider::OpenRouter,
            reason: "unavailable",
        })?);
        *catalog = Some((Instant::now(), Arc::clone(&models)));
        Ok(models)
    }

    async fn read_key(&self, credential: &Credential) -> Option<String> {
        let key = match credential {
            SettingsSecretValue::Literal(key) => key.clone(),
            SettingsSecretValue::Reference(reference) => {
                let references = to_resolver_references(std::slice::from_ref(reference));
                let secrets = (self.inputs.secrets)()?;
                // A vault that locked since the last recording must not authorize a new upload.
                secrets.invalidate(Some(&references)).await;
                secrets.read(&references, false).await.pop()??
            }
        };
        is_api_key(&key).then_some(key)
    }

    /// The words of `pcm`. `model` is for OpenRouter, which has no usual one.
    pub async fn transcribe(
        &self,
        provider: CloudSpeechProvider,
        pcm: &[u8],
        options: &TranscriptionOptions,
        model: Option<&str>,
    ) -> Result<String, TranscribeError> {
        let work = self.transcribe_in_time(provider, pcm, options, model);
        let late = TranscribeError::Cloud(CloudSpeechError {
            provider,
            reason: "unavailable",
        });
        timeout(TRANSCRIBE_TIMEOUT, work).await.unwrap_or(Err(late))
    }

    async fn transcribe_in_time(
        &self,
        provider: CloudSpeechProvider,
        pcm: &[u8],
        options: &TranscriptionOptions,
        model: Option<&str>,
    ) -> Result<String, TranscribeError> {
        let failed = |reason| TranscribeError::Cloud(CloudSpeechError { provider, reason });
        let credential = self.credential(provider).await;
        let credential = credential.ok_or(TranscribeError::Settings)?;
        if is_missing(&credential) {
            return Err(failed("missing-key"));
        }
        let is_open_router = provider == CloudSpeechProvider::OpenRouter;
        let model = model.filter(|model| is_model_id(model));
        if is_open_router && model.is_none() {
            return Err(failed("model-unavailable"));
        }
        let samples = decode_speech_pcm(pcm).ok_or(TranscribeError::InvalidAudio)?;
        let language = effective_language(&options.language);
        if is_open_router {
            let models = self.models().await.map_err(TranscribeError::Cloud)?;
            if !models
                .iter()
                .any(|listed| Some(listed.id.as_str()) == model)
            {
                return Err(failed("model-unavailable"));
            }
        }
        let key = self.read_key(&credential).await;
        let key = key.ok_or_else(|| failed("unreadable-key"))?;
        let audio = wave(&samples);
        let content = match (is_open_router, model) {
            (true, Some(model)) => open_router_json(model, &audio, language),
            _ => audio_form(
                provider == CloudSpeechProvider::OpenAi,
                &audio,
                language,
                options,
            ),
        };
        // Reading the catalog or a vault may have outlived the key it started with.
        let current = self.credential(provider).await;
        let current = current.ok_or(TranscribeError::Settings)?;
        if current != credential {
            let is_gone = is_missing(&current);
            return Err(failed(if is_gone {
                "missing-key"
            } else {
                "key-changed"
            }));
        }
        let request = HttpRequest {
            method: Method::POST,
            url: provider.url().to_owned(),
            headers: vec![
                ("authorization".to_owned(), format!("Bearer {key}")),
                ("content-type".to_owned(), content.kind),
            ],
            body: Some(content.body),
        };
        let answer = self.ask(request).await;
        let (status, answer) = answer.ok_or_else(|| failed("unavailable"))?;
        let refused = match status {
            200..300 => None,
            429 => Some("rate-limit"),
            401..=403 => Some("rejected-key"),
            404 if is_open_router => Some("model-unavailable"),
            _ => Some("unavailable"),
        };
        if let Some(reason) = refused {
            return Err(failed(reason));
        }
        let text = answer.get("text").and_then(Value::as_str);
        let text = text.ok_or_else(|| failed("unavailable"))?;
        let mut text = apply_speech_aliases(text, &options.custom_words);
        if options.remove_filler_words {
            let cue = options.correction_word.as_deref();
            text = remove_speech_filler_words(&text, language, cue);
        }
        Ok(js_trim(&text).to_owned())
    }
}

fn is_missing(credential: &Credential) -> bool {
    matches!(credential, SettingsSecretValue::Literal(key) if key.is_empty())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "cloud_speech_tests.rs"]
pub(crate) mod tests;
