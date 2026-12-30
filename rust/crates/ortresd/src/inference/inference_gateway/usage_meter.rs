//! Port of `apps/server/src/inference/inferenceUsage.ts`: what a reply used, read as it passes.

use ortres_provider::provider_core::server_inference_gateway::InferenceApiProtocol;
use ortres_shared::js_json;
use ortres_shared::js_text::js_trim;
use serde_json::Value;

/// Accounting never holds more than this per SSE line or per non-streaming body, in UTF-16 units.
const MAX_LINE_UNITS: usize = 2 * 1024 * 1024;
const MAX_BODY_UNITS: usize = 4 * 1024 * 1024;
const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InferenceUsage {
    /// Every prompt token, cached ones included.
    pub prompt_tokens: Option<i64>,
    pub cached_prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
}

/// Where a piece of generated text goes: the answer, the model's reasoning, or a tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaChannel {
    Answer,
    Reasoning,
    Tool,
}

pub type OnDelta<'a> = &'a mut (dyn FnMut(DeltaChannel, &str) + Send);

#[derive(Default)]
struct Tally {
    usage: InferenceUsage,
    terminal: bool,
    response_id: Option<String>,
}

/// Counts what passes. Anything it cannot read reports as unknown, and an oversized line or body
/// is dropped rather than held.
pub struct UsageMeter {
    api: InferenceApiProtocol,
    streaming: bool,
    tally: Tally,
    /// Of the current line, or of the whole body when it does not stream.
    pending: Vec<u8>,
    pending_units: usize,
    /// The rest of a line or body that was too large is passed over.
    skipping: bool,
    at_start: bool,
    saw_content: bool,
}

/// How long the text is in JavaScript, wherever it was cut.
fn utf16_units(bytes: &[u8]) -> usize {
    let starts = bytes.iter().filter(|byte| **byte & 0xc0 != 0x80).count();
    starts + bytes.iter().filter(|byte| **byte >= 0xf0).count()
}

fn count(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&number))
        .then_some(number as i64)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

fn choices(value: &Value) -> &[Value] {
    value["choices"].as_array().map_or(&[], Vec::as_slice)
}

fn is_non_empty(value: &Value) -> bool {
    match value {
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        _ => false,
    }
}

fn keep(slot: &mut Option<i64>, value: &Value) {
    if let Some(counted) = count(value) {
        *slot = Some(counted);
    }
}

impl Tally {
    fn read_response_id(&mut self, response: &Value) {
        if let Some(id) = response["id"].as_str().filter(|id| !id.is_empty()) {
            self.response_id = Some(id.to_owned());
        }
    }

    /// OpenAI chat and legacy completions.
    fn read_open_ai(&mut self, usage: &Value) {
        let told = &mut self.usage;
        keep(&mut told.prompt_tokens, &usage["prompt_tokens"]);
        keep(&mut told.completion_tokens, &usage["completion_tokens"]);
        let cached = &usage["prompt_tokens_details"]["cached_tokens"];
        keep(&mut told.cached_prompt_tokens, cached);
        let reasoning = &usage["completion_tokens_details"]["reasoning_tokens"];
        keep(&mut told.reasoning_tokens, reasoning);
    }

    fn read_responses(&mut self, usage: &Value) {
        let told = &mut self.usage;
        keep(&mut told.prompt_tokens, &usage["input_tokens"]);
        keep(&mut told.completion_tokens, &usage["output_tokens"]);
        let cached = &usage["input_tokens_details"]["cached_tokens"];
        keep(&mut told.cached_prompt_tokens, cached);
        let reasoning = &usage["output_tokens_details"]["reasoning_tokens"];
        keep(&mut told.reasoning_tokens, reasoning);
    }

    /// Anthropic's `input_tokens` excludes cache reads and writes; the prompt is their sum.
    fn read_anthropic(&mut self, usage: &Value) {
        let read = count(&usage["cache_read_input_tokens"]);
        let written = count(&usage["cache_creation_input_tokens"]);
        if let Some(input) = count(&usage["input_tokens"]) {
            let cached = read.unwrap_or(0).saturating_add(written.unwrap_or(0));
            self.usage.prompt_tokens = Some(input.saturating_add(cached));
        }
        if read.is_some() {
            self.usage.cached_prompt_tokens = read;
        }
        keep(&mut self.usage.completion_tokens, &usage["output_tokens"]);
    }

    fn read_finish_reasons(&mut self, value: &Value) {
        if choices(value)
            .iter()
            .any(|choice| choice["finish_reason"].is_string())
        {
            self.terminal = true;
        }
    }

    /// Reads one streamed event. Whether it carries generated content.
    fn read_event(&mut self, api: InferenceApiProtocol, event: &Value) -> bool {
        match api {
            InferenceApiProtocol::ChatCompletions | InferenceApiProtocol::Completions => {
                self.read_open_ai(&event["usage"]);
                self.read_finish_reasons(event);
                choices(event).iter().any(|choice| {
                    if api == InferenceApiProtocol::Completions {
                        is_non_empty(&choice["text"])
                    } else {
                        generates(&choice["delta"])
                    }
                })
            }
            InferenceApiProtocol::Responses => {
                let kind = text(&event["type"]);
                if matches!(kind, "response.created" | "response.completed") {
                    self.read_response_id(&event["response"]);
                }
                if matches!(
                    kind,
                    "response.completed" | "response.incomplete" | "response.failed"
                ) {
                    self.read_responses(&event["response"]["usage"]);
                    self.terminal = true;
                }
                kind.ends_with(".delta") && is_non_empty(&event["delta"])
            }
            InferenceApiProtocol::Messages => {
                match text(&event["type"]) {
                    "message_start" => self.read_anthropic(&event["message"]["usage"]),
                    // Cumulative output; `message_start` already carried the prompt.
                    "message_delta" => {
                        let output = &event["usage"]["output_tokens"];
                        keep(&mut self.usage.completion_tokens, output);
                    }
                    "message_stop" => self.terminal = true,
                    _ => {}
                }
                event["type"] == "content_block_delta"
            }
        }
    }

    /// Reads a whole reply. Whether it carries generated content.
    fn read_body(&mut self, api: InferenceApiProtocol, body: &Value) -> bool {
        match api {
            InferenceApiProtocol::Responses => {
                self.read_responses(&body["usage"]);
                self.read_response_id(body);
                if matches!(text(&body["status"]), "completed" | "incomplete" | "failed") {
                    self.terminal = true;
                }
                is_non_empty(&body["output_text"])
                    || body["output"].as_array().is_some_and(|it| !it.is_empty())
                    || self.read_event(api, body)
            }
            InferenceApiProtocol::Messages => {
                self.read_anthropic(&body["usage"]);
                if !text(&body["stop_reason"]).is_empty() {
                    self.terminal = true;
                }
                let blocks = body["content"].as_array();
                blocks.into_iter().flatten().any(|block| {
                    is_non_empty(&block["text"])
                        || is_non_empty(&block["thinking"])
                        || matches!(text(&block["type"]), "tool_use" | "server_tool_use")
                })
            }
            InferenceApiProtocol::ChatCompletions | InferenceApiProtocol::Completions => {
                self.read_open_ai(&body["usage"]);
                self.read_finish_reasons(body);
                choices(body).iter().any(|choice| {
                    if api == InferenceApiProtocol::Completions {
                        return is_non_empty(&choice["text"]);
                    }
                    let message = &choice["message"];
                    generates(if message.is_null() {
                        &choice["delta"]
                    } else {
                        message
                    })
                })
            }
        }
    }
}

fn generates(message: &Value) -> bool {
    ["content", "reasoning_content", "reasoning", "tool_calls"]
        .into_iter()
        .any(|field| is_non_empty(&message[field]))
}

/// Tells the generated text that one streamed event adds.
fn read_deltas(api: InferenceApiProtocol, event: &Value, on_delta: OnDelta<'_>) {
    let mut tell = |channel, piece: &str| {
        if !piece.is_empty() {
            on_delta(channel, piece);
        }
    };
    // A call counts even where it adds no text.
    let or_blank = |piece: &str| {
        let told = if piece.is_empty() { " " } else { piece };
        told.to_owned()
    };
    match api {
        InferenceApiProtocol::Completions => {
            for choice in choices(event) {
                tell(DeltaChannel::Answer, text(&choice["text"]));
            }
        }
        InferenceApiProtocol::ChatCompletions => {
            for choice in choices(event) {
                let delta = &choice["delta"];
                tell(DeltaChannel::Answer, text(&delta["content"]));
                let mut reasoning = text(&delta["reasoning_content"]).to_owned();
                reasoning.push_str(text(&delta["reasoning"]));
                tell(DeltaChannel::Reasoning, &reasoning);
                for call in delta["tool_calls"].as_array().into_iter().flatten() {
                    let arguments = or_blank(text(&call["function"]["arguments"]));
                    tell(DeltaChannel::Tool, &arguments);
                }
            }
        }
        InferenceApiProtocol::Responses => {
            let kind = text(&event["type"]);
            if !kind.ends_with(".delta") {
                return;
            }
            let channel = match kind {
                "response.output_text.delta" | "response.refusal.delta" => DeltaChannel::Answer,
                kind if kind.contains("reasoning") => DeltaChannel::Reasoning,
                _ => DeltaChannel::Tool,
            };
            tell(channel, text(&event["delta"]));
        }
        InferenceApiProtocol::Messages => {
            if event["type"] != "content_block_delta" {
                return;
            }
            let delta = &event["delta"];
            match text(&delta["type"]) {
                "text_delta" => tell(DeltaChannel::Answer, text(&delta["text"])),
                "thinking_delta" => tell(DeltaChannel::Reasoning, text(&delta["thinking"])),
                _ => tell(DeltaChannel::Tool, &or_blank(text(&delta["partial_json"]))),
            }
        }
    }
}

impl UsageMeter {
    pub fn new(api: InferenceApiProtocol, streaming: bool) -> Self {
        Self {
            api,
            streaming,
            tally: Tally::default(),
            pending: Vec::new(),
            pending_units: 0,
            skipping: false,
            at_start: true,
            saw_content: false,
        }
    }

    fn hold(&mut self, bytes: &[u8], limit: usize) {
        if self.skipping {
            return;
        }
        self.pending_units += utf16_units(bytes);
        if self.pending_units > limit {
            self.skipping = true;
            self.release();
        } else {
            self.pending.extend_from_slice(bytes);
        }
    }

    fn release(&mut self) -> Vec<u8> {
        self.pending_units = 0;
        std::mem::take(&mut self.pending)
    }

    fn without_mark<'a>(&mut self, bytes: &'a [u8]) -> &'a [u8] {
        if std::mem::replace(&mut self.at_start, false) {
            bytes.strip_prefix(BYTE_ORDER_MARK).unwrap_or(bytes)
        } else {
            bytes
        }
    }

    fn read_line(&mut self, line: &str, on_delta: OnDelta<'_>) -> bool {
        let Some(data) = line.strip_prefix("data:") else {
            return false;
        };
        let data = js_trim(data);
        if data == "[DONE]" {
            self.tally.terminal = true;
        }
        if data.is_empty() || data == "[DONE]" {
            return false;
        }
        let Some(event) = js_json::parse(data) else {
            return false;
        };
        read_deltas(self.api, &event, on_delta);
        self.tally.read_event(self.api, &event)
    }

    /// Whether this chunk carried the reply's first generated content. `on_delta` sees each piece
    /// of generated text in it.
    pub fn push(&mut self, chunk: &[u8], on_delta: OnDelta<'_>) -> bool {
        if !self.streaming {
            self.hold(chunk, MAX_BODY_UNITS);
            return false;
        }
        let mut content = false;
        let mut rest = chunk;
        while let Some(newline) = rest.iter().position(|byte| *byte == b'\n') {
            let (piece, after) = rest.split_at(newline);
            rest = after.get(1..).unwrap_or_default();
            let mut line = self.release();
            if std::mem::replace(&mut self.skipping, false) {
                self.at_start = false;
                continue;
            }
            line.extend_from_slice(piece);
            let line = self.without_mark(&line);
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            content |= self.read_line(&String::from_utf8_lossy(line), &mut *on_delta);
        }
        self.hold(rest, MAX_LINE_UNITS);
        content && !std::mem::replace(&mut self.saw_content, true)
    }

    /// Whether a stream reached its protocol's terminal event; clients may disconnect right after
    /// it.
    pub fn finished(&self) -> bool {
        self.tally.terminal
    }

    /// True only for a terminal reply without an answer, reasoning, or tool work.
    pub fn empty(&self) -> bool {
        self.tally.terminal && !self.saw_content
    }

    /// The upstream's id for a Responses API reply, which later requests may reference.
    pub fn response_id(&self) -> Option<&str> {
        self.tally.response_id.as_deref()
    }

    /// Reads what is still held.
    pub fn finish(&mut self) -> InferenceUsage {
        let rest = self.release();
        if !rest.is_empty() {
            let rest = self.without_mark(&rest);
            let rest = String::from_utf8_lossy(rest);
            if self.streaming {
                self.read_line(js_trim(&rest), &mut |_, _| {});
            } else if let Some(body) = js_json::parse(&rest)
                && self.tally.read_body(self.api, &body)
            {
                self.saw_content = true;
            }
        }
        self.tally.usage
    }
}
