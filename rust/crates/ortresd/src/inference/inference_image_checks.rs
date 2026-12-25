#![allow(dead_code)]

//! Port of `apps/server/src/inference/InferenceImageChecks.ts`: checks whether a model on a
//! registered server reads images, by asking it to name colours.

use std::sync::{Arc, LazyLock};

use ortres_provider::provider_core::server_snapshot_probe::{Sleep, timeout_option};
use ortres_shared::js_text::is_js_space;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::inference_admission::{AdmissionTicket, InferenceAdmission, InferenceRequestPurpose};
use super::inference_server_registry::served_context_window_for_model::{
    execute_text, find_snapshot, http_request, is_ok, read_api_key,
};
use super::inference_server_registry::{Endpoint, InferenceServerRegistry, parse_base_url};
use crate::auth_utils::base64_url_encode;
use crate::forge::source_control_github::server_git_hub_rest::HttpClient;
use crate::inference_image_verdicts::InferenceImageVerdicts;
use crate::server_secret_resolver::SecretResolver;
use crate::usage::usage_limit_sources::GetSettings;

const PALETTE: [(&str, [u8; 3]); 8] = [
    ("red", [230, 30, 30]),
    ("green", [30, 170, 60]),
    ("blue", [30, 70, 220]),
    ("yellow", [240, 220, 30]),
    ("black", [0, 0, 0]),
    ("white", [255, 255, 255]),
    ("orange", [245, 140, 20]),
    ("purple", [130, 40, 170]),
];

/// `COLOURS`, in the order of the palette.
pub const COLOURS: [&str; 8] = [
    "red", "green", "blue", "yellow", "black", "white", "orange", "purple",
];

#[allow(clippy::expect_used)]
static COLOUR_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i-u)\b({})\b", COLOURS.join("|"))).expect("the pattern is valid")
});

/// Four distinct colours out of eight: a model guessing blind passes once in 1680 checks.
const CHALLENGES: usize = 4;
const ANSWER_TOKENS: u32 = 64;
const CHECK_TIMEOUT_MS: u64 = 120_000;
/// Above the smallest input common vision encoders accept.
const IMAGE_SIZE: usize = 128;

static PROMPT: LazyLock<String> = LazyLock::new(|| {
    let colours = COLOURS.join(", ");
    format!("What single colour fills this image? Reply with one word: {colours}.")
});

/// `zlib.crc32`.
fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

fn adler32(data: impl Iterator<Item = u8>) -> u32 {
    let (low, high) = data.fold((1, 0), |(low, high), byte| {
        let low = (low + u32::from(byte)) % 65_521;
        (low, (high + low) % 65_521)
    });
    (high << 16) | low
}

/// Writes a deflate block, lowest bit of each byte first.
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    used: u32,
}

impl BitWriter {
    fn bit(&mut self, bit: bool) {
        if self.used == 0 {
            self.bytes.push(0);
        }
        if let Some(last) = self.bytes.last_mut() {
            *last |= u8::from(bit) << self.used;
        }
        self.used = (self.used + 1) % 8;
    }

    /// A Huffman code, which goes highest bit first.
    fn code(&mut self, code: u32, length: u32) {
        for at in (0..length).rev() {
            self.bit(code >> at & 1 == 1);
        }
    }

    fn literal(&mut self, byte: u8) {
        match u32::from(byte) {
            byte @ 0..144 => self.code(0x30 + byte, 8),
            byte => self.code(0x190 + byte - 144, 9),
        }
    }
}

/// A match copies at most this many bytes.
const LONGEST_MATCH: usize = 258;

/// `zlib.deflateSync` of `row` repeated [`IMAGE_SIZE`] times, as one fixed-Huffman block: the row,
/// then copies of the row before.
fn deflate_rows(row: &[u8; 1 + IMAGE_SIZE * 3]) -> Vec<u8> {
    let mut block = BitWriter::default();
    // The last block, with fixed codes.
    for bit in [true, true, false] {
        block.bit(bit);
    }
    for byte in row {
        block.literal(*byte);
    }
    let copied = row.len() * (IMAGE_SIZE - 1);
    for _ in 0..copied / LONGEST_MATCH {
        // Length 258, then distance 385: code 17 with seven extra bits of zero.
        block.code(0xC5, 8);
        block.code(17, 5);
        block.code(0, 7);
    }
    for at in copied - copied % LONGEST_MATCH..copied {
        block.literal(row[at % row.len()]);
    }
    // End of block.
    block.code(0, 7);
    let pixels = (0..IMAGE_SIZE).flat_map(|_| row.iter().copied());
    let mut stream = vec![0x78, 0x01];
    stream.extend(block.bytes);
    stream.extend(adler32(pixels).to_be_bytes());
    stream
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let typed = [kind.as_slice(), data].concat();
    let length = data.len() as u32;
    [
        length.to_be_bytes().as_slice(),
        &typed,
        &crc32(&typed).to_be_bytes(),
    ]
    .concat()
}

/// A square RGB PNG filled with one colour.
fn solid_colour_png(rgb: [u8; 3]) -> Vec<u8> {
    let side = (IMAGE_SIZE as u32).to_be_bytes();
    let header = [side.as_slice(), &side, &[8, 2, 0, 0, 0]].concat();
    // Each scanline starts with filter type 0.
    let mut row = [0; 1 + IMAGE_SIZE * 3];
    for pixel in row[1..].as_chunks_mut::<3>().0 {
        pixel.copy_from_slice(&rgb);
    }
    [
        vec![137, 80, 78, 71, 13, 10, 26, 10],
        png_chunk(b"IHDR", &header),
        png_chunk(b"IDAT", &deflate_rows(&row)),
        png_chunk(b"IEND", &[]),
    ]
    .concat()
}

/// `Buffer.toString("base64")`.
fn base64(bytes: &[u8]) -> String {
    let mut text = base64_url_encode(bytes).replace('-', "+").replace('_', "/");
    while !text.len().is_multiple_of(4) {
        text.push('=');
    }
    text
}

/// `challengeImageUrl`; `None` for a colour outside the palette.
pub fn challenge_image_url(colour: &str) -> Option<String> {
    let (_, rgb) = PALETTE.iter().find(|(name, _)| *name == colour)?;
    let image = base64(&solid_colour_png(*rgb));
    Some(format!("data:image/png;base64,{image}"))
}

fn last_colour(text: &str) -> Option<String> {
    let word = COLOUR_WORD.find_iter(text).last()?;
    Some(word.as_str().to_ascii_lowercase())
}

/// The colour a reply settles on: the last palette word of its answer, else of its reasoning.
fn read_colour_answer(answer: &str, reasoning: &str) -> Option<String> {
    last_colour(answer).or_else(|| last_colour(reasoning))
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Parts(Vec<Part>),
}

/// A field that may be absent, but not null.
fn present<'de, D: serde::Deserializer<'de>>(field: D) -> Result<Option<String>, D::Error> {
    String::deserialize(field).map(Some)
}

#[derive(Deserialize)]
struct Part {
    #[serde(default, deserialize_with = "present")]
    text: Option<String>,
}

#[derive(Deserialize)]
struct Message {
    content: Option<Content>,
    reasoning_content: Option<String>,
    reasoning: Option<String>,
}

#[derive(Deserialize)]
struct Choice {
    message: Message,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ChatReply {
    choices: Vec<Choice>,
}

/// `Reply`.
#[derive(Debug, PartialEq, Eq)]
enum Reply {
    Answered {
        answer: String,
        reasoning: String,
        truncated: bool,
    },
    Refused {
        status: u16,
        body: String,
    },
    Failed,
}

/// Reads a non-streamed chat completion; anything else counts as a failure to answer.
fn read_chat_reply(status: u16, body: String) -> Reply {
    if !is_ok(status) {
        return Reply::Refused { status, body };
    }
    let reply: Option<ChatReply> = serde_json::from_str(&body).ok();
    let Some(choice) = reply.and_then(|reply| reply.choices.into_iter().next()) else {
        return Reply::Failed;
    };
    let message = choice.message;
    Reply::Answered {
        answer: match message.content {
            Some(Content::Text(text)) => text,
            Some(Content::Parts(parts)) => parts.into_iter().filter_map(|part| part.text).collect(),
            None => String::new(),
        },
        reasoning: message
            .reasoning_content
            .or(message.reasoning)
            .unwrap_or_default(),
        truncated: choice.finish_reason.as_deref() == Some("length"),
    }
}

/// Busy or overloaded, not an answer about images.
const TRANSIENT_STATUSES: [u16; 6] = [408, 425, 429, 502, 503, 504];

fn quote(text: &str) -> String {
    let words = text.split(is_js_space).filter(|word| !word.is_empty());
    let flat = words.collect::<Vec<_>>().join(" ");
    let units: Vec<u16> = flat.encode_utf16().collect();
    match units.get(..60) {
        Some(start) if units.len() > 60 => format!("{}…", String::from_utf16_lossy(start)),
        _ => flat,
    }
}

/// `InferenceImageCheckInput` (`packages/contracts`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceImageCheckInput {
    pub server_id: String,
    pub model: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum InferenceImageCheckOutcome {
    Supported,
    Unsupported,
    Unknown,
}

/// `InferenceImageCheckResult` (`packages/contracts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InferenceImageCheckResult {
    pub outcome: InferenceImageCheckOutcome,
    pub detail: String,
}

fn unknown(detail: impl Into<String>) -> InferenceImageCheckResult {
    InferenceImageCheckResult {
        outcome: InferenceImageCheckOutcome::Unknown,
        detail: detail.into(),
    }
}

fn verdict(supported: bool, detail: String) -> InferenceImageCheckResult {
    InferenceImageCheckResult {
        outcome: if supported {
            InferenceImageCheckOutcome::Supported
        } else {
            InferenceImageCheckOutcome::Unsupported
        },
        detail,
    }
}

/// `Random.shuffle(COLOURS)`, as far as the challenges read it.
fn shuffled_colours() -> [&'static str; CHALLENGES] {
    // Bytes 6 and 8 of a version 4 UUID are not wholly random.
    let random = uuid::Uuid::new_v4().into_bytes();
    let mut colours = COLOURS;
    std::array::from_fn(|at| {
        let draw = u16::from_be_bytes([random[at], random[9 + at]]);
        let left = colours.len() - at;
        colours.swap(at, at + usize::from(draw) % left);
        colours[at]
    })
}

/// The services `make` takes from its context.
pub struct InferenceImageChecksServices {
    /// `fetch_http_client(direct_http_client())` on a real server.
    pub client: HttpClient,
    pub get_settings: GetSettings,
    pub secrets: SecretResolver,
    pub registry: Arc<dyn InferenceServerRegistry>,
    pub admission: Arc<dyn InferenceAdmission>,
    pub verdicts: InferenceImageVerdicts,
    pub sleep: Sleep,
}

/// `InferenceImageChecks`.
pub struct InferenceImageChecks {
    services: InferenceImageChecksServices,
}

/// `make`.
pub fn make(services: InferenceImageChecksServices) -> InferenceImageChecks {
    InferenceImageChecks { services }
}

/// A server and model that passed the checks before any question is asked.
struct Subject<'a> {
    server_id: &'a str,
    model: &'a str,
    name: &'a str,
    base: &'a str,
    api_key: &'a str,
}

impl InferenceImageChecks {
    async fn ask(&self, subject: &Subject<'_>, colour: Option<&str>) -> Reply {
        let mut content = vec![json!({ "type": "text", "text": *PROMPT })];
        if let Some(url) = colour.and_then(challenge_image_url) {
            content.push(json!({ "type": "image_url", "image_url": { "url": url } }));
        }
        let body = json!({
            "model": subject.model,
            "messages": [{ "role": "user", "content": content }],
            "max_tokens": ANSWER_TOKENS,
            "temperature": 0,
            "stream": false,
            // Thinking would spend the short answer; engines without the field ignore it.
            "chat_template_kwargs": { "enable_thinking": false },
        });
        let url = format!("{}/chat/completions", subject.base);
        let request = http_request(url, subject.api_key, Some(body.to_string()));
        match execute_text(&self.services.client, request).await {
            Ok((status, body)) => read_chat_reply(status, body),
            Err(_) => Reply::Failed,
        }
    }

    async fn challenge(&self, subject: &Subject<'_>) -> InferenceImageCheckResult {
        let Subject { name, model, .. } = subject;
        let admitted = self.services.admission.admit(AdmissionTicket {
            server_id: subject.server_id.to_owned(),
            purpose: InferenceRequestPurpose::Interactive,
            thread_id: None,
        });
        let _scope = match admitted.await {
            Ok(scope) => scope,
            Err(error) => return unknown(error.message),
        };
        for colour in shuffled_colours() {
            let (answer, reasoning, truncated) = match self.ask(subject, Some(colour)).await {
                Reply::Failed => return unknown(format!("{name} did not answer the check.")),
                Reply::Refused { status, .. } if TRANSIENT_STATUSES.contains(&status) => {
                    return unknown(format!("{name} is busy ({status}). Try again."));
                }
                Reply::Refused { status, body } => {
                    // Only a server that answers the same question without the image refused the
                    // image.
                    return match self.ask(subject, None).await {
                        Reply::Answered { .. } => verdict(
                            false,
                            format!("{name} refuses images for {model} but answers text."),
                        ),
                        _ => unknown(format!("{name} answered {status}: {}", quote(&body))),
                    };
                }
                Reply::Answered {
                    answer,
                    reasoning,
                    truncated,
                } => (answer, reasoning, truncated),
            };
            // Reasoning cut off mid-thought may name any colour; only a finished one is graded.
            if truncated && last_colour(&answer).is_none() {
                return unknown(format!(
                    "{model} spent its whole answer reasoning. Try again."
                ));
            }
            if read_colour_answer(&answer, &reasoning).as_deref() == Some(colour) {
                continue;
            }
            let said = if answer.is_empty() {
                &reasoning
            } else {
                &answer
            };
            let said = quote(said);
            return verdict(
                false,
                format!("Shown a {colour} image, {model} answered \"{said}\"."),
            );
        }
        verdict(
            true,
            format!("{model} named the colour of {CHALLENGES} test images."),
        )
    }

    /// `check`.
    pub async fn check(&self, input: &InferenceImageCheckInput) -> InferenceImageCheckResult {
        let InferenceImageCheckInput { server_id, model } = input;
        let settings = (self.services.get_settings)().await;
        let servers = settings
            .as_ref()
            .and_then(|settings| settings.get("inferenceServers"));
        let Some(config) = servers.and_then(|servers| servers.get(server_id)) else {
            return unknown("This model server is no longer registered.");
        };
        let current = self.services.registry.current();
        let snapshot = find_snapshot(&current, server_id);
        let field = |key: &str| snapshot?.get(key);
        let name = field("displayName")
            .and_then(Value::as_str)
            .unwrap_or(server_id);
        if config.get("enabled") != Some(&json!(true)) {
            return unknown(format!("{name} is turned off."));
        }
        if field("status") != Some(&json!("ready")) {
            return unknown(format!("{name} is not ready."));
        }
        let models = field("models").and_then(Value::as_array);
        let mut models = models.into_iter().flatten();
        if !models.any(|served| served.get("id") == Some(&json!(model))) {
            return unknown(format!("{name} does not serve {model} any more."));
        }
        let protocols = field("apiProtocols").and_then(Value::as_array);
        if !protocols.is_some_and(|protocols| protocols.contains(&json!("chat-completions"))) {
            return unknown(format!(
                "{name} does not serve the Chat Completions API the check uses."
            ));
        }
        let base_url = config.get("baseUrl").and_then(Value::as_str);
        let (base, display) = match parse_base_url(base_url.unwrap_or_default()) {
            Endpoint::Refused { error, .. } => return unknown(error),
            Endpoint::Usable { base, display, .. } => (base, display),
        };
        let Some(api_key) = read_api_key(&self.services.secrets, config).await else {
            return unknown("Could not read the API key from its secret provider.");
        };
        let subject = Subject {
            server_id,
            model,
            name,
            base: &base,
            api_key: &api_key,
        };
        let challenge = self.challenge(&subject);
        let result = timeout_option(&self.services.sleep, CHECK_TIMEOUT_MS, challenge).await;
        let result = result.unwrap_or_else(|| {
            unknown(format!("{name} did not finish the check within 2 minutes."))
        });
        if result.outcome != InferenceImageCheckOutcome::Unknown {
            let supported = result.outcome == InferenceImageCheckOutcome::Supported;
            self.services.verdicts.record(&display, model, supported);
            self.services.registry.refresh(Some(server_id)).await;
        }
        result
    }
}

#[cfg(test)]
#[path = "inference_image_checks_tests.rs"]
mod inference_image_checks_tests;
