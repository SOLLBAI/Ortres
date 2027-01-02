//! The records of a transcript, and how they are read out of a file.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read as _};
use std::rc::Rc;

use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value};

use super::super::agent_session_importer::inputs::HistoryRole;
use super::files::{Identity, stats_of};
use super::parse::{ClaudeFields, claude_role, claude_visible_text};
use super::{
    MAX_IMPORT_HISTORY_BYTES, MAX_IMPORT_RECORDS, MAX_IMPORTED_MESSAGES,
    MAX_IMPORTED_TRANSCRIPT_BYTES,
};
use crate::agent_session_json::{
    JsonPath, JsonPathSegment, TranscriptJsonLimitError, TranscriptJsonReader,
    create_transcript_json_reader,
};
use crate::usage::usage_transcript_reader::read_chunks::{StringDecoder, ZstdFrame};

const TRANSCRIPT_PREFIX_BYTES: u64 = 32 * 1024;
const METADATA_READ_BYTES: u64 = 8 * 1024;
const MAX_TRANSCRIPT_SCAN_BYTES: u64 = 1024 * 1024;
const MAX_METADATA_RECORDS_PER_TRANSCRIPT: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Claude,
    Codex,
    Pi,
    OpenCode,
}

impl Source {
    pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Pi, Self::OpenCode];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claudeAgent",
            Self::Codex => "codex",
            Self::Pi => "pi",
            Self::OpenCode => "opencode",
        }
    }
}

/// `TranscriptContentBlock`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Block {
    pub kind: Option<String>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    Text(String),
    Blocks(Vec<Block>),
}

/// `TranscriptMessage`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Message {
    pub role: Option<String>,
    pub content: Option<Content>,
    pub model: Option<String>,
}

/// `TranscriptRecord.attachment`; Claude Code saves prompts sent during a turn as queued commands.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Attachment {
    pub kind: Option<String>,
    pub prompt: Option<Content>,
    pub command_mode: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Payload {
    pub id: Option<String>,
    pub session_id: Option<String>,
    pub kind: Option<String>,
    pub role: Option<String>,
    pub message: Option<String>,
    pub model: Option<String>,
    pub cwd: Option<String>,
    pub history_base: Option<Value>,
    pub content: Option<Content>,
    /// `internal_chat_message_metadata_passthrough`.
    pub metadata: Option<Value>,
}

/// `TranscriptRecord`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Record {
    pub kind: Option<String>,
    pub id: Option<String>,
    pub parent_id: Option<String>,
    pub name: Option<String>,
    pub timestamp: Option<String>,
    pub cwd: Option<String>,
    pub session_id: Option<String>,
    pub ai_title: Option<String>,
    pub custom_title: Option<String>,
    /// `isSidechain`, `isMeta` or `isCompactSummary`.
    pub is_hidden: bool,
    pub message: Option<Message>,
    pub attachment: Option<Attachment>,
    pub payload: Option<Payload>,
}

/// `Err` is a field of another type, with which nothing of the record decodes.
type Field<T> = Result<Option<T>, ()>;

fn text(fields: &Map<String, Value>, key: &str) -> Field<String> {
    match fields.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(()),
    }
}

fn flag(fields: &Map<String, Value>, key: &str) -> Result<bool, ()> {
    match fields.get(key) {
        None => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(()),
    }
}

fn object<'a>(fields: &'a Map<String, Value>, key: &str) -> Field<&'a Map<String, Value>> {
    match fields.get(key) {
        None => Ok(None),
        Some(Value::Object(object)) => Ok(Some(object)),
        Some(_) => Err(()),
    }
}

fn blocks(items: &[Value]) -> Result<Content, ()> {
    let blocks = items.iter().map(|item| {
        let block = item.as_object().ok_or(())?;
        Ok(Block {
            kind: text(block, "type")?,
            text: text(block, "text")?,
        })
    });
    blocks.collect::<Result<_, _>>().map(Content::Blocks)
}

fn content(fields: &Map<String, Value>, key: &str) -> Result<Option<Content>, ()> {
    match fields.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(Content::Text(text.clone()))),
        Some(Value::Array(items)) => blocks(items).map(Some),
        Some(_) => Err(()),
    }
}

fn message(fields: &Map<String, Value>) -> Result<Message, ()> {
    Ok(Message {
        role: text(fields, "role")?,
        content: content(fields, "content")?,
        model: text(fields, "model")?,
    })
}

fn attachment(fields: &Map<String, Value>) -> Result<Attachment, ()> {
    Ok(Attachment {
        kind: text(fields, "type")?,
        prompt: content(fields, "prompt")?,
        command_mode: text(fields, "commandMode")?,
    })
}

fn payload(fields: &Map<String, Value>) -> Result<Payload, ()> {
    Ok(Payload {
        id: text(fields, "id")?,
        session_id: text(fields, "session_id")?,
        kind: text(fields, "type")?,
        role: text(fields, "role")?,
        message: text(fields, "message")?,
        model: text(fields, "model")?,
        cwd: text(fields, "cwd")?,
        history_base: fields.get("history_base").cloned(),
        content: match fields.get("content") {
            None => None,
            Some(Value::Array(items)) => Some(blocks(items)?),
            Some(_) => return Err(()),
        },
        metadata: fields
            .get("internal_chat_message_metadata_passthrough")
            .cloned(),
    })
}

fn parent_id(fields: &Map<String, Value>) -> Field<String> {
    match fields.get("parentId") {
        Some(Value::Null) => Ok(None),
        _ => text(fields, "parentId"),
    }
}

impl Record {
    fn decode(value: &Value) -> Result<Self, ()> {
        let fields = value.as_object().ok_or(())?;
        let hidden = [
            flag(fields, "isSidechain")?,
            flag(fields, "isMeta")?,
            flag(fields, "isCompactSummary")?,
        ];
        Ok(Self {
            kind: text(fields, "type")?,
            id: text(fields, "id")?,
            parent_id: parent_id(fields)?,
            name: text(fields, "name")?,
            timestamp: text(fields, "timestamp")?,
            cwd: text(fields, "cwd")?,
            session_id: text(fields, "sessionId")?,
            ai_title: text(fields, "aiTitle")?,
            custom_title: text(fields, "customTitle")?,
            is_hidden: hidden.contains(&true),
            message: object(fields, "message")?.map(message).transpose()?,
            attachment: object(fields, "attachment")?.map(attachment).transpose()?,
            payload: object(fields, "payload")?.map(payload).transpose()?,
        })
    }

    /// `decodePiEntryLinks`.
    fn decode_links(value: &Value) -> Result<Self, ()> {
        let fields = value.as_object().ok_or(())?;
        Ok(Self {
            kind: text(fields, "type")?,
            id: text(fields, "id")?,
            parent_id: parent_id(fields)?,
            ..Self::default()
        })
    }

    pub fn is(&self, kind: &str) -> bool {
        self.kind.as_deref() == Some(kind)
    }

    /// The payload of an item of this record type and payload type.
    pub fn payload_of(&self, kind: &str, payload_kind: &str) -> Option<&Payload> {
        let payload = self.payload.as_ref().filter(|_| self.is(kind))?;
        (payload.kind.as_deref() == Some(payload_kind)).then_some(payload)
    }

    /// `isPiConversationRecord`: the message and whether the user sent it.
    pub fn pi_message(&self) -> Option<(&Message, bool)> {
        let message = self.message.as_ref().filter(|_| self.is("message"))?;
        match message.role.as_deref() {
            Some("user") => Some((message, true)),
            Some("assistant") => Some((message, false)),
            _ => None,
        }
    }

    /// `extractDecodedCwd`.
    fn cwd(&self) -> Option<String> {
        let payload = self
            .payload
            .as_ref()
            .and_then(|payload| payload.cwd.as_deref());
        [self.cwd.as_deref(), payload]
            .into_iter()
            .flatten()
            .map(js_trim)
            .find(|cwd| !cwd.is_empty())
            .map(str::to_owned)
    }

    /// `shouldRetainDecodedRecord`.
    fn is_retained(&self, source: Source) -> bool {
        match source {
            // Any Pi entry can be a link on the active branch.
            Source::Pi => true,
            // Same rule as the parser, so Claude Code's own output never takes a window slot.
            Source::Claude => {
                !self.is_hidden
                    && claude_role(self).is_some()
                    && !claude_visible_text(self).0.is_empty()
            }
            Source::Codex => {
                let spoken = self.payload_of("response_item", "message");
                let role = spoken.and_then(|payload| payload.role.as_deref());
                self.cwd().is_some()
                    || self.is("session_meta")
                    || self.is("turn_context")
                    || self.payload_of("event_msg", "user_message").is_some()
                    || matches!(role, Some("user" | "assistant"))
            }
            Source::OpenCode => true,
        }
    }
}

/// What `createTranscriptJsonSelector` reads of a schema.
enum Shape {
    Leaf,
    Any,
    Object(&'static [(&'static str, Shape)]),
    List(&'static Shape),
}

impl Shape {
    fn includes(&self, path: &[JsonPathSegment]) -> bool {
        let Some((first, rest)) = path.split_first() else {
            return true;
        };
        match self {
            Self::Leaf => false,
            Self::Any => true,
            Self::Object(properties) => {
                let JsonPathSegment::String(name) = first else {
                    return false;
                };
                let property = properties.iter().find(|(property, _)| property == name);
                property.is_some_and(|(_, shape)| shape.includes(rest))
            }
            Self::List(item) => !matches!(first, JsonPathSegment::Number(_)) || item.includes(rest),
        }
    }
}

static BLOCK: Shape = Shape::Object(&[("type", Shape::Leaf), ("text", Shape::Leaf)]);

static TRANSCRIPT_RECORD: Shape = Shape::Object(&[
    ("type", Shape::Leaf),
    ("id", Shape::Leaf),
    ("parentId", Shape::Leaf),
    ("name", Shape::Leaf),
    ("timestamp", Shape::Leaf),
    ("cwd", Shape::Leaf),
    ("sessionId", Shape::Leaf),
    ("aiTitle", Shape::Leaf),
    ("customTitle", Shape::Leaf),
    ("isSidechain", Shape::Leaf),
    ("isMeta", Shape::Leaf),
    ("isCompactSummary", Shape::Leaf),
    (
        "message",
        Shape::Object(&[
            ("role", Shape::Leaf),
            ("content", Shape::List(&BLOCK)),
            ("model", Shape::Leaf),
        ]),
    ),
    (
        "attachment",
        Shape::Object(&[
            ("type", Shape::Leaf),
            ("prompt", Shape::List(&BLOCK)),
            ("commandMode", Shape::Leaf),
        ]),
    ),
    (
        "payload",
        Shape::Object(&[
            ("id", Shape::Leaf),
            ("session_id", Shape::Leaf),
            ("type", Shape::Leaf),
            ("role", Shape::Leaf),
            ("message", Shape::Leaf),
            ("model", Shape::Leaf),
            ("cwd", Shape::Leaf),
            ("history_base", Shape::Any),
            ("content", Shape::List(&BLOCK)),
            ("internal_chat_message_metadata_passthrough", Shape::Any),
        ]),
    ),
]);

/// Only the fields `extract_cwd` reads, so a cwd record carrying a large image stays small.
static CWD_RECORD: Shape = Shape::Object(&[
    ("cwd", Shape::Leaf),
    ("type", Shape::Leaf),
    (
        "payload",
        Shape::Object(&[
            ("cwd", Shape::Leaf),
            (
                "source",
                Shape::Object(&[("subagent", Shape::Leaf), ("subAgent", Shape::Leaf)]),
            ),
        ]),
    ),
]);

fn selects(shape: &'static Shape) -> Box<dyn Fn(&JsonPath) -> bool> {
    Box::new(|path| shape.includes(path))
}

/// The bytes selected from one record, which may not pass `limit`.
#[derive(Clone)]
struct Budget {
    used: Rc<Cell<u64>>,
    limit: Rc<Cell<u64>>,
}

impl Budget {
    fn of(limit: u64) -> Self {
        Self {
            used: Rc::default(),
            limit: Rc::new(Cell::new(limit)),
        }
    }

    fn is_spent(&self) -> bool {
        self.used.get() > self.limit.get()
    }

    fn reserve(&self) -> Box<dyn FnMut(usize) -> Result<(), TranscriptJsonLimitError>> {
        let budget = self.clone();
        Box::new(move |bytes| {
            budget.used.set(budget.used.get() + bytes as u64);
            if budget.is_spent() {
                return Err(TranscriptJsonLimitError {
                    message: "The selected fields exceed the limit".to_owned(),
                });
            }
            Ok(())
        })
    }
}

fn exceeded(error: TranscriptJsonLimitError) -> io::Error {
    io::Error::other(error.message)
}

/// One line on its way through the JSON reader. `TextDecoder` drops a byte order mark.
struct Line {
    reader: TranscriptJsonReader,
    decoder: StringDecoder,
    is_at_start: bool,
}

impl Line {
    fn new(reader: TranscriptJsonReader) -> Self {
        Self {
            reader,
            decoder: StringDecoder::default(),
            is_at_start: true,
        }
    }

    fn write_text(&mut self, text: &str) -> io::Result<()> {
        let mut text = text;
        if self.is_at_start && !text.is_empty() {
            self.is_at_start = false;
            text = text.strip_prefix('\u{feff}').unwrap_or(text);
        }
        self.reader.write(text).map_err(exceeded)
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let text = self.decoder.write(bytes);
        self.write_text(&text)
    }

    /// `None` is a line that is not JSON.
    fn finish(mut self, budget: &Budget) -> io::Result<Option<Value>> {
        let rest = std::mem::take(&mut self.decoder).end();
        self.write_text(&rest)?;
        let value = self.reader.finish();
        if budget.is_spent() {
            return Err(io::Error::other("The selected fields exceed the limit"));
        }
        Ok(value)
    }
}

pub fn is_compressed(file_path: &str) -> bool {
    file_path.ends_with(".jsonl.zst")
}

enum Bytes {
    Plain(File),
    Zstd(ZstdFrame),
}

impl Bytes {
    fn open(file: File, file_path: &str) -> io::Result<Self> {
        if is_compressed(file_path) {
            return ZstdFrame::open(file_path).map(Self::Zstd);
        }
        Ok(Self::Plain(file))
    }

    /// Up to `size` bytes; none at the end of the file.
    fn read(&mut self, size: u64) -> io::Result<Vec<u8>> {
        let mut chunk = vec![0; usize::try_from(size).map_err(io::Error::other)?];
        let filled = match self {
            Self::Plain(file) => file.read(&mut chunk)?,
            Self::Zstd(frame) => frame.fill(&mut chunk)?,
        };
        chunk.truncate(filled);
        Ok(chunk)
    }
}

/// `MetadataReadBudget`.
pub struct MetadataBudget {
    pub bytes: u64,
    pub operations: usize,
    pub records: usize,
    pub truncated: bool,
}

/// `extractCwd`.
#[derive(Debug, PartialEq, Eq)]
pub enum Cwd {
    Unknown,
    /// A subagent's rollout, whatever its later records say.
    Excluded,
    At(String),
}

fn extract_cwd(record: Option<&Value>, source: Source) -> Cwd {
    let cwd = |fields: &Map<String, Value>| {
        let cwd = fields.get("cwd")?.as_str()?;
        (!js_trim(cwd).is_empty()).then(|| cwd.to_owned())
    };
    let Some(Value::Object(record)) = record else {
        return Cwd::Unknown;
    };
    if let Some(cwd) = cwd(record) {
        return Cwd::At(cwd);
    }
    let Some(Value::Object(payload)) = record.get("payload") else {
        return Cwd::Unknown;
    };
    if source == Source::Codex
        && record.get("type").and_then(Value::as_str) == Some("session_meta")
        && let Some(Value::Object(from)) = payload.get("source")
        && (from.contains_key("subagent") || from.contains_key("subAgent"))
    {
        return Cwd::Excluded;
    }
    cwd(payload).map_or(Cwd::Unknown, Cwd::At)
}

struct CwdReader<'a> {
    source: Source,
    budget: &'a mut MetadataBudget,
    selected: Budget,
    /// Claude writes cwd before message, so a record with a large image need not be read to its end.
    top_level: Rc<Cell<Option<String>>>,
    line: Line,
    started: bool,
    records_read: usize,
}

impl<'a> CwdReader<'a> {
    fn new(source: Source, budget: &'a mut MetadataBudget) -> Self {
        let selected = Budget::of(MAX_TRANSCRIPT_SCAN_BYTES);
        let top_level = Rc::new(Cell::new(None));
        Self {
            line: Self::line(&selected, &top_level),
            source,
            budget,
            selected,
            top_level,
            started: false,
            records_read: 0,
        }
    }

    fn line(selected: &Budget, top_level: &Rc<Cell<Option<String>>>) -> Line {
        let found = Rc::clone(top_level);
        let on_string = move |key: &str, value: &str| {
            if key == "cwd" && !js_trim(value).is_empty() {
                let first = found.take().unwrap_or_else(|| value.to_owned());
                found.set(Some(first));
            }
        };
        Line::new(create_transcript_json_reader(
            selected.reserve(),
            selects(&CWD_RECORD),
            None,
            Some(Box::new(on_string)),
        ))
    }

    fn reserve_record(&mut self) -> bool {
        if self.records_read == MAX_METADATA_RECORDS_PER_TRANSCRIPT || self.budget.records == 0 {
            self.budget.truncated = true;
            return false;
        }
        self.records_read += 1;
        self.budget.records -= 1;
        true
    }

    fn finish_record(&mut self) -> io::Result<Cwd> {
        let next = Self::line(&self.selected, &self.top_level);
        let line = std::mem::replace(&mut self.line, next);
        let value = line.finish(&self.selected)?;
        self.started = false;
        self.selected.used.set(0);
        Ok(extract_cwd(value.as_ref(), self.source))
    }

    /// `None` asks for the next chunk.
    fn scan(&mut self, chunk: &[u8]) -> io::Result<Option<Cwd>> {
        let mut rest = chunk;
        while !rest.is_empty() {
            let newline = rest.iter().position(|byte| *byte == b'\n');
            let (segment, after) = rest.split_at(newline.unwrap_or(rest.len()));
            if !segment.is_empty() {
                self.started = true;
                self.line.write(segment)?;
                if let Some(cwd) = self.top_level.take() {
                    return Ok(Some(if self.reserve_record() {
                        Cwd::At(cwd)
                    } else {
                        Cwd::Unknown
                    }));
                }
            }
            if newline.is_none() {
                return Ok(None);
            }
            if !self.reserve_record() {
                return Ok(Some(Cwd::Unknown));
            }
            let cwd = self.finish_record()?;
            if cwd != Cwd::Unknown {
                return Ok(Some(cwd));
            }
            rest = after.get(1..).unwrap_or_default();
        }
        Ok(None)
    }

    fn last_record(&mut self) -> io::Result<Cwd> {
        if !self.started || !self.reserve_record() {
            return Ok(Cwd::Unknown);
        }
        self.finish_record()
    }

    fn read(&mut self, file_path: &str, size: u64) -> io::Result<Cwd> {
        let mut bytes = Bytes::open(File::open(file_path)?, file_path)?;
        let size = if is_compressed(file_path) {
            u64::MAX
        } else {
            size
        };
        let max_bytes = size.min(MAX_TRANSCRIPT_SCAN_BYTES);
        let mut bytes_read = 0;
        while bytes_read < max_bytes {
            if self.budget.bytes == 0 || self.budget.operations == 0 {
                self.budget.truncated = true;
                return Ok(Cwd::Unknown);
            }
            let wanted = METADATA_READ_BYTES
                .min(max_bytes - bytes_read)
                .min(self.budget.bytes);
            self.budget.operations -= 1;
            self.budget.bytes -= wanted;
            let chunk = bytes.read(wanted)?;
            if chunk.is_empty() {
                return self.last_record();
            }
            bytes_read += chunk.len() as u64;
            if let Some(cwd) = self.scan(&chunk)? {
                return Ok(cwd);
            }
        }
        if bytes_read < size {
            self.budget.truncated = true;
            return Ok(Cwd::Unknown);
        }
        self.last_record()
    }
}

/// `readCwd`.
pub fn read_cwd(source: Source, identity: &Identity, budget: &mut MetadataBudget) -> Cwd {
    if identity.size == 0 {
        return Cwd::Unknown;
    }
    if source == Source::OpenCode {
        if budget.bytes == 0 || budget.operations < 2 || budget.records == 0 {
            budget.truncated = true;
            return Cwd::Unknown;
        }
        budget.operations -= 1;
        let Ok(raw) = std::fs::read(&identity.file_path) else {
            return Cwd::Unknown;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&raw) else {
            return Cwd::Unknown;
        };
        let directory = value["directory"]
            .as_str()
            .or_else(|| value["worktree"].as_str())
            .map(js_trim)
            .filter(|directory| !directory.is_empty());
        return directory
            .map(|directory| Cwd::At(directory.to_owned()))
            .unwrap_or(Cwd::Unknown);
    }
    if budget.bytes == 0 || budget.operations < 2 || budget.records == 0 {
        budget.truncated = true;
        return Cwd::Unknown;
    }
    budget.operations -= 1;
    let mut reader = CwdReader::new(source, budget);
    let cwd = reader.read(&identity.file_path, identity.size);
    cwd.unwrap_or(Cwd::Unknown)
}

/// `createClaudeHistoryWindow`: the import shows only the first user message and the latest
/// messages, so a long session holds just those and counts the rest as dropped.
#[derive(Default)]
struct ClaudeWindow {
    recent: VecDeque<(Record, u64)>,
    /// The first user message once it left `recent`.
    first_user: Option<Record>,
    /// Where the first user message is in `recent`.
    first_user_at: Option<usize>,
    dropped: usize,
}

impl ClaudeWindow {
    /// The bytes it released.
    fn push(&mut self, record: Record, bytes: u64) -> u64 {
        let has_user = self.first_user.is_some() || self.first_user_at.is_some();
        if !has_user && claude_role(&record) == Some(HistoryRole::User) {
            self.first_user_at = Some(self.recent.len());
        }
        self.recent.push_back((record, bytes));
        if self.recent.len() <= MAX_IMPORTED_MESSAGES {
            return 0;
        }
        let Some((evicted, bytes)) = self.recent.pop_front() else {
            return 0;
        };
        if self.first_user_at == Some(0) {
            self.first_user_at = None;
            self.first_user = Some(evicted);
            return 0;
        }
        self.first_user_at = self.first_user_at.map(|at| at - 1);
        self.dropped += 1;
        bytes
    }

    fn into_records(self) -> Vec<Record> {
        let recent = self.recent.into_iter().map(|(record, _)| record);
        self.first_user.into_iter().chain(recent).collect()
    }
}

/// What `readTranscript` read.
pub struct Snapshot {
    pub records: Vec<Record>,
    pub dropped_message_count: usize,
    pub cwd: Option<String>,
    pub claude_fields: ClaudeFields,
    pub history_bytes: u64,
}

/// The part of a rollout that a rewound one inherits.
#[derive(Clone, Copy)]
pub struct Prefix {
    pub end_byte_offset: u64,
    pub history_bytes: u64,
}

struct HistoryReader {
    source: Source,
    records: Vec<Record>,
    window: ClaudeWindow,
    cwd: Option<String>,
    claude_fields: ClaudeFields,
    history_bytes: u64,
    selected: Budget,
    line: Line,
}

impl HistoryReader {
    fn line(selected: &Budget) -> Line {
        let shape = selects(&TRANSCRIPT_RECORD);
        let reader = create_transcript_json_reader(selected.reserve(), shape, None, None);
        Line::new(reader)
    }

    fn new(source: Source, history_bytes: u64) -> Self {
        let selected = Budget::of(MAX_IMPORT_HISTORY_BYTES.saturating_sub(history_bytes));
        Self {
            source,
            records: Vec::new(),
            window: ClaudeWindow::default(),
            cwd: None,
            claude_fields: ClaudeFields::default(),
            history_bytes,
            line: Self::line(&selected),
            selected,
        }
    }

    fn keep(&mut self, value: &Value, bytes: u64) {
        let Ok(mut record) = Record::decode(value) else {
            // Pi accepts messages this schema rejects, such as null content; keep their tree links.
            if self.source == Source::Pi {
                self.records.extend(Record::decode_links(value).ok());
            }
            return;
        };
        if self.cwd.is_none() {
            self.cwd = record.cwd();
        }
        if self.source == Source::Claude {
            self.claude_fields.fold(&record);
        }
        if !record.is_retained(self.source) {
            return;
        }
        if self.source == Source::Claude {
            let released = self.window.push(record, bytes);
            self.history_bytes = (self.history_bytes + bytes).saturating_sub(released);
        } else if self.source == Source::Pi && record.is("message") && record.pi_message().is_none()
        {
            // Tool output can dwarf the conversation; keep only the tree links.
            record.message = None;
            self.records.push(record);
        } else {
            self.records.push(record);
            self.history_bytes += bytes;
        }
    }

    /// Whether the transcript is still within the limit on records.
    fn finish_record(&mut self) -> io::Result<bool> {
        let next = Self::line(&self.selected);
        let line = std::mem::replace(&mut self.line, next);
        let value = line.finish(&self.selected)?;
        let bytes = self.selected.used.replace(0);
        if let Some(value) = value {
            self.keep(&value, bytes);
        }
        let left = MAX_IMPORT_HISTORY_BYTES.saturating_sub(self.history_bytes);
        self.selected.limit.set(left);
        Ok(self.records.len() <= MAX_IMPORT_RECORDS)
    }

    fn into_snapshot(self) -> Snapshot {
        let dropped_message_count = self.window.dropped;
        let records = match self.source {
            Source::Claude => self.window.into_records(),
            _ => self.records,
        };
        Snapshot {
            records,
            dropped_message_count,
            cwd: self.cwd,
            claude_fields: self.claude_fields,
            history_bytes: self.history_bytes,
        }
    }
}

fn read_history(
    expected: &Identity,
    source: Source,
    prefix: Option<Prefix>,
) -> io::Result<Option<Snapshot>> {
    let file_path = &expected.file_path;
    let compressed = is_compressed(file_path);
    let end = prefix.map(|prefix| prefix.end_byte_offset);
    let whole = if compressed {
        MAX_IMPORTED_TRANSCRIPT_BYTES
    } else {
        expected.size
    };
    let read_bytes = end.unwrap_or(whole);
    if (!compressed && read_bytes > expected.size) || read_bytes > MAX_IMPORTED_TRANSCRIPT_BYTES {
        return Ok(None);
    }
    let file = File::open(file_path)?;
    let is_expected = || -> io::Result<bool> {
        Ok(expected.is_same(&Identity::of(file_path, &stats_of(&file)?)))
    };
    if !is_expected()? {
        return Ok(None);
    }
    let mut bytes = Bytes::open(file.try_clone()?, file_path)?;
    #[cfg(test)]
    opened::tell(file_path);
    let mut history = HistoryReader::new(source, prefix.map_or(0, |prefix| prefix.history_bytes));
    let mut started = false;
    let mut bytes_read = 0;
    while bytes_read < read_bytes {
        let chunk = bytes.read(TRANSCRIPT_PREFIX_BYTES.min(read_bytes - bytes_read))?;
        if chunk.is_empty() {
            // A compressed rollout's decompressed length is only known at its end.
            if compressed && prefix.is_none() {
                break;
            }
            return Ok(None);
        }
        bytes_read += chunk.len() as u64;
        let mut rest = chunk.as_slice();
        while !rest.is_empty() {
            let newline = rest.iter().position(|byte| *byte == b'\n');
            let (segment, after) = rest.split_at(newline.unwrap_or(rest.len()));
            started = true;
            history.line.write(segment)?;
            if newline.is_none() {
                break;
            }
            if !history.finish_record()? {
                return Ok(None);
            }
            started = false;
            rest = after.get(1..).unwrap_or_default();
        }
    }
    if started && !history.finish_record()? {
        return Ok(None);
    }
    Ok(is_expected()?.then(|| history.into_snapshot()))
}

/// `readTranscript`; `None` for a file that changed, passes a limit or cannot be read.
pub fn read_transcript(
    expected: &Identity,
    source: Source,
    prefix: Option<Prefix>,
) -> Option<Snapshot> {
    if source == Source::OpenCode {
        return read_opencode_transcript(expected).or_else(|| {
            tracing::warn!(
                file_path = expected.file_path,
                "Could not read imported OpenCode session"
            );
            None
        });
    }
    read_history(expected, source, prefix).unwrap_or_else(|cause| {
        tracing::warn!(file_path = expected.file_path, %cause, "Could not read imported transcript");
        None
    })
}

fn read_opencode_transcript(expected: &Identity) -> Option<Snapshot> {
    let path = std::path::Path::new(&expected.file_path);
    let raw = std::fs::read(path).ok()?;
    if raw.len() as u64 > MAX_IMPORTED_TRANSCRIPT_BYTES {
        return None;
    }
    let stats = stats_of(&File::open(path).ok()?).ok()?;
    if !expected.is_same(&Identity::of(&expected.file_path, &stats)) {
        return None;
    }
    let session: Value = serde_json::from_slice(&raw).ok()?;
    let session_id = session["id"].as_str().map(str::to_owned).or_else(|| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_owned)
    })?;
    let directory = session["directory"]
        .as_str()
        .or_else(|| session["worktree"].as_str())
        .map(js_trim)
        .filter(|directory| !directory.is_empty())?
        .to_owned();
    let timestamp_ms = |value: &Value| value.as_i64().or_else(|| value.as_f64().map(|v| v as i64));
    let created = timestamp_ms(&session["time"]["created"])
        .or_else(|| timestamp_ms(&session["time"]["updated"]));
    let iso_time = |ms: Option<i64>| ms.and_then(super::format_iso);
    let mut records = vec![Record {
        kind: Some("opencode_session".to_owned()),
        id: Some(session_id.clone()),
        cwd: Some(directory.clone()),
        timestamp: iso_time(created),
        custom_title: session["title"]
            .as_str()
            .map(js_trim)
            .filter(|title| !title.is_empty())
            .map(str::to_owned),
        ..Record::default()
    }];
    let storage = path.parent()?.parent()?.parent()?;
    let mut message_files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(storage.join("message").join(&session_id)) {
        message_files.extend(
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "json")),
        );
    }
    message_files.sort();
    for message_file in message_files {
        let Ok(bytes) = std::fs::read(&message_file) else {
            continue;
        };
        let Ok(message) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let info = message.get("info").unwrap_or(&message);
        let role = info["role"].as_str().or_else(|| message["role"].as_str());
        let Some(role @ ("user" | "assistant")) = role else {
            continue;
        };
        let message_id = message["id"]
            .as_str()
            .or_else(|| info["id"].as_str())
            .or_else(|| message_file.file_stem().and_then(|stem| stem.to_str()))
            .unwrap_or_default();
        let mut part_files = Vec::new();
        if let Ok(entries) = std::fs::read_dir(storage.join("part").join(message_id)) {
            part_files.extend(
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().is_some_and(|ext| ext == "json")),
            );
        }
        part_files.sort();
        let mut text = String::new();
        for part_file in part_files {
            let Ok(bytes) = std::fs::read(&part_file) else {
                continue;
            };
            let Ok(part) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            if part["type"] == "text"
                && let Some(chunk) = part["text"].as_str()
            {
                text.push_str(chunk);
            }
        }
        let text = js_trim(&text).to_owned();
        if text.is_empty() {
            continue;
        }
        let time = info.get("time").unwrap_or(&message["time"]);
        let message_created =
            timestamp_ms(&time["created"]).or_else(|| timestamp_ms(&time["completed"]));
        let model = info["modelID"]
            .as_str()
            .or_else(|| message["modelID"].as_str())
            .map(str::to_owned);
        records.push(Record {
            kind: Some("opencode_message".to_owned()),
            id: Some(message_id.to_owned()),
            timestamp: iso_time(message_created),
            message: Some(Message {
                role: Some(role.to_owned()),
                content: Some(Content::Text(text)),
                model,
            }),
            ..Record::default()
        });
    }
    Some(Snapshot {
        records,
        dropped_message_count: 0,
        cwd: Some(directory),
        claude_fields: ClaudeFields::default(),
        history_bytes: raw.len() as u64,
    })
}

/// Lets a test change a transcript between its opening and its reading.
#[cfg(test)]
pub mod opened {
    use std::sync::Mutex;

    type Change = fn(&str);

    static CHANGE: Mutex<Option<(String, Change)>> = Mutex::new(None);

    pub fn change_once(file_name: &str, change: Change) {
        *super::super::lock(&CHANGE) = Some((file_name.to_owned(), change));
    }

    pub fn is_pending() -> bool {
        super::super::lock(&CHANGE).is_some()
    }

    pub fn tell(file_path: &str) {
        let taken = super::super::lock(&CHANGE).take_if(|(name, _)| file_path.ends_with(&**name));
        if let Some((_, change)) = taken {
            change(file_path);
        }
    }
}
