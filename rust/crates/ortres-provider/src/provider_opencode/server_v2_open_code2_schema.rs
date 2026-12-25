#![allow(dead_code)]
//! The parts of `@opencode/schema` and `@opencode/protocol` 2.0.28 that
//! `OpenCode2Client.ts` decodes with: `OpenCodeEvent`, `PublicSessionMessage`,
//! `SessionMessagesResponse`, `ServerInfo`, and the payloads, responses and
//! declared errors of the calls `OpenCodeClient` has.
//! Decoding follows Effect's `Schema`: undeclared struct keys are dropped, an
//! optional key may be absent but not null, and the first failure is reported.

use std::fmt;
use std::sync::LazyLock;

use serde_json::{Map, Value};

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
/// The furthest instant a JavaScript `Date` holds, either side of 1970.
const MAX_DATE_MS: f64 = 8.64e15;

/// `Schema.SchemaError`.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaError {
    pub expected: String,
    /// `None` for a missing key.
    pub actual: Option<Value>,
    pub path: Vec<String>,
}

impl fmt::Display for SchemaError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.actual {
            Some(actual) => write!(formatter, "Expected {}, got {actual}", self.expected)?,
            None => formatter.write_str("Missing key")?,
        }
        if self.path.is_empty() {
            return Ok(());
        }
        write!(formatter, "\n  at {}", self.path.concat())
    }
}

impl std::error::Error for SchemaError {}

impl SchemaError {
    fn new(expected: impl Into<String>, actual: Value) -> Box<Self> {
        Box::new(Self {
            expected: expected.into(),
            actual: Some(actual),
            path: Vec::new(),
        })
    }

    fn under(mut self: Box<Self>, segment: String) -> Box<Self> {
        self.path.insert(0, segment);
        self
    }
}

type Decoded = Result<Value, Box<SchemaError>>;

enum Presence {
    Required,
    Optional,
    /// `Schema.withDecodingDefault`.
    Default(Value),
}

pub struct Field {
    name: &'static str,
    schema: Schema,
    presence: Presence,
}

pub enum Schema {
    Unknown,
    Text,
    TextWhere(&'static str, fn(&str) -> bool),
    StartsWith(&'static str),
    Number,
    Integer(i64, i64),
    /// `DateTimeUtcFromMillis`; kept as the number of milliseconds.
    DateMs,
    Boolean,
    Literal(Value),
    Literals(&'static [&'static str]),
    Array(Box<Schema>),
    NonEmptyArray(Box<Schema>),
    Record(Box<Schema>, Box<Schema>),
    Struct(Vec<Field>),
    /// `Schema.StructWithRest` with a `Record(String, Any)`: undeclared keys are kept.
    OpenStruct(Vec<Field>),
    Union(Vec<Schema>),
}

fn integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    if number.fract() != 0.0 || number.abs() > MAX_SAFE_INTEGER as f64 {
        return None;
    }
    Some(value.as_i64().unwrap_or(number as i64))
}

fn same_literal(literal: &Value, value: &Value) -> bool {
    literal == value || (literal.is_number() && literal.as_f64() == value.as_f64())
}

fn quoted(literals: &[&str]) -> String {
    let quoted: Vec<String> = literals.iter().map(|text| format!("\"{text}\"")).collect();
    quoted.join(" | ")
}

impl Schema {
    pub fn decode(&self, value: Value) -> Decoded {
        match self {
            Self::Unknown => Ok(value),
            Self::Text => match value {
                Value::String(_) => Ok(value),
                other => Err(SchemaError::new("string", other)),
            },
            Self::TextWhere(expected, accepts) => match value.as_str() {
                Some(text) if accepts(text) => Ok(value),
                _ => Err(SchemaError::new(*expected, value)),
            },
            Self::StartsWith(prefix) => match value.as_str() {
                Some(text) if text.starts_with(prefix) => Ok(value),
                _ => Err(SchemaError::new(
                    format!("a string starting with \"{prefix}\""),
                    value,
                )),
            },
            Self::Number => match value {
                Value::Number(_) => Ok(value),
                other => Err(SchemaError::new("number", other)),
            },
            Self::Integer(minimum, maximum) => match integer(&value) {
                Some(number) if (*minimum..=*maximum).contains(&number) => Ok(number.into()),
                _ => Err(SchemaError::new(
                    format!("an integer between {minimum} and {maximum}"),
                    value,
                )),
            },
            Self::DateMs => match value.as_f64() {
                Some(ms) if ms.abs() <= MAX_DATE_MS => Ok(value),
                _ => Err(SchemaError::new("a date in milliseconds", value)),
            },
            Self::Boolean => match value {
                Value::Bool(_) => Ok(value),
                other => Err(SchemaError::new("boolean", other)),
            },
            Self::Literal(literal) => {
                if same_literal(literal, &value) {
                    Ok(literal.clone())
                } else {
                    Err(SchemaError::new(literal.to_string(), value))
                }
            }
            Self::Literals(literals) => match value.as_str() {
                Some(text) if literals.contains(&text) => Ok(value),
                _ => Err(SchemaError::new(quoted(literals), value)),
            },
            Self::Array(item) => decode_items(item, value, 0),
            Self::NonEmptyArray(item) => decode_items(item, value, 1),
            Self::Record(key, item) => decode_record(key, item, value),
            Self::Struct(fields) => decode_struct(fields, value),
            Self::OpenStruct(fields) => decode_open_struct(fields, value),
            Self::Union(members) => decode_union(members, value),
        }
    }

    /// A struct whose literal fields or `type` prefix disagree with the value is not the member meant.
    fn may_be(&self, value: &Value) -> bool {
        let Self::Struct(fields) = self else {
            return true;
        };
        let Some(object) = value.as_object() else {
            return fields.is_empty();
        };
        fields.iter().all(|field| match &field.schema {
            Self::Literal(literal) => object
                .get(field.name)
                .is_some_and(|found| same_literal(literal, found)),
            Self::StartsWith(prefix) if field.name == "type" => object
                .get(field.name)
                .and_then(Value::as_str)
                .is_some_and(|found| found.starts_with(prefix)),
            _ => true,
        })
    }
}

fn decode_items(item: &Schema, value: Value, minimum: usize) -> Decoded {
    let items = match value {
        Value::Array(items) if items.len() >= minimum => items,
        other if minimum > 0 => return Err(SchemaError::new("a non-empty array", other)),
        other => return Err(SchemaError::new("array", other)),
    };
    items
        .into_iter()
        .enumerate()
        .map(|(index, value)| {
            item.decode(value)
                .map_err(|error| error.under(format!("[{index}]")))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

fn decode_record(key: &Schema, item: &Schema, value: Value) -> Decoded {
    let Value::Object(object) = value else {
        return Err(SchemaError::new("object", value));
    };
    let mut out = Map::new();
    for (name, value) in object {
        let at = format!("[{}]", Value::String(name.clone()));
        if !matches!(key, Schema::Text) {
            key.decode(Value::String(name.clone()))
                .map_err(|error| error.under(at.clone()))?;
        }
        let value = item.decode(value).map_err(|error| error.under(at))?;
        out.insert(name, value);
    }
    Ok(Value::Object(out))
}

fn decode_struct(fields: &[Field], value: Value) -> Decoded {
    // Effect's `Schema.Struct({})` accepts anything but null.
    if fields.is_empty() && !value.is_null() {
        return Ok(value);
    }
    let Value::Object(mut object) = value else {
        return Err(SchemaError::new("object", value));
    };
    let mut out = Map::new();
    for field in fields {
        let at = || format!("[\"{}\"]", field.name);
        match (object.swap_remove(field.name), &field.presence) {
            (Some(value), _) => {
                let value = field
                    .schema
                    .decode(value)
                    .map_err(|error| error.under(at()))?;
                out.insert(field.name.to_string(), value);
            }
            (None, Presence::Optional) => {}
            (None, Presence::Default(value)) => {
                out.insert(field.name.to_string(), value.clone());
            }
            (None, Presence::Required) => {
                return Err(Box::new(SchemaError {
                    expected: "a value".to_string(),
                    actual: None,
                    path: vec![at()],
                }));
            }
        }
    }
    Ok(Value::Object(out))
}

fn decode_open_struct(fields: &[Field], value: Value) -> Decoded {
    let mut decoded = decode_struct(fields, value.clone())?;
    if let (Value::Object(object), Value::Object(out)) = (value, &mut decoded) {
        for (name, value) in object {
            out.entry(name).or_insert(value);
        }
    }
    Ok(decoded)
}

fn decode_union(members: &[Schema], value: Value) -> Decoded {
    let mut candidates = members.iter().filter(|member| member.may_be(&value));
    let Some(mut candidate) = candidates.next() else {
        return Err(SchemaError::new("a known variant", value));
    };
    let mut first_error = None;
    for next in candidates {
        match candidate.decode(value.clone()) {
            Ok(decoded) => return Ok(decoded),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
        candidate = next;
    }
    candidate
        .decode(value)
        .map_err(|error| first_error.unwrap_or(error))
}

/// `JSON.parse`, with a lone surrogate escape read as U+FFFD: JavaScript keeps
/// half a pair in a string, and a streamed delta can end on one.
pub fn parse_json(text: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(text).or_else(|error| {
        replace_lone_surrogates(text).map_or(Err(error), |text| serde_json::from_str(&text))
    })
}

fn replace_lone_surrogates(text: &str) -> Option<String> {
    let unit = |at: usize| -> Option<u32> {
        let escape = text.get(at..at + 6)?;
        u32::from_str_radix(escape.strip_prefix("\\u")?, 16).ok()
    };
    let bytes = text.as_bytes();
    let mut out = String::new();
    let (mut copied, mut at) = (0, 0);
    while at < bytes.len() {
        if bytes[at] != b'\\' {
            at += 1;
            continue;
        }
        match unit(at) {
            Some(0xd800..=0xdbff) if matches!(unit(at + 6), Some(0xdc00..=0xdfff)) => at += 12,
            Some(0xd800..=0xdfff) => {
                out.push_str(&text[copied..at]);
                out.push('\u{fffd}');
                at += 6;
                copied = at;
            }
            _ => at += 2,
        }
    }
    if copied == 0 {
        return None;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

pub fn required(name: &'static str, schema: Schema) -> Field {
    Field {
        name,
        schema,
        presence: Presence::Required,
    }
}

pub fn optional(name: &'static str, schema: Schema) -> Field {
    Field {
        name,
        schema,
        presence: Presence::Optional,
    }
}

pub fn text(name: &'static str) -> Field {
    required(name, Schema::Text)
}

pub fn optional_text(name: &'static str) -> Field {
    optional(name, Schema::Text)
}

pub fn literal(name: &'static str, value: &'static str) -> Field {
    required(name, Schema::Literal(value.into()))
}

pub fn array(item: Schema) -> Schema {
    Schema::Array(Box::new(item))
}

fn non_empty(item: Schema) -> Schema {
    Schema::NonEmptyArray(Box::new(item))
}

/// `Schema.Record(Schema.String, Schema.Unknown | Schema.Json)`; parsed JSON is always `Json`.
pub(super) fn record() -> Schema {
    Schema::Record(Box::new(Schema::Text), Box::new(Schema::Unknown))
}

pub(super) fn natural() -> Schema {
    Schema::Integer(0, MAX_SAFE_INTEGER)
}

pub(super) fn positive() -> Schema {
    Schema::Integer(1, MAX_SAFE_INTEGER)
}

pub(super) fn session_id() -> Schema {
    Schema::StartsWith("ses")
}

pub(super) fn message_id() -> Schema {
    Schema::StartsWith("msg_")
}

fn is_base64(text: &str) -> bool {
    let body = text
        .strip_suffix("==")
        .or_else(|| text.strip_suffix('='))
        .unwrap_or(text);
    text.len().is_multiple_of(4)
        && body
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
}

fn is_slug(text: &str, first: fn(u8) -> bool, rest: &[u8]) -> bool {
    let bytes = text.as_bytes();
    bytes.first().copied().is_some_and(first)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || rest.contains(byte))
}

fn lower_or_digit(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit()
}

fn is_instruction_key(text: &str) -> bool {
    text.split_once('/').is_some_and(|(owner, name)| {
        is_slug(owner, lower_or_digit, b"._-") && is_slug(name, lower_or_digit, b"._/-")
    })
}

fn is_instruction_entry_key(text: &str) -> bool {
    is_slug(text, lower_or_digit, b"._-")
}

fn is_project_vcs(text: &str) -> bool {
    is_slug(text, |byte| byte.is_ascii_lowercase(), b"._-")
}

fn is_instruction_hash(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

pub(super) fn model_ref() -> Schema {
    Schema::Struct(vec![
        text("id"),
        text("providerID"),
        optional_text("variant"),
    ])
}

pub(super) fn location_ref() -> Schema {
    Schema::Struct(vec![
        text("directory"),
        optional("workspaceID", Schema::StartsWith("wrk")),
    ])
}

pub(super) fn public_location_ref() -> Schema {
    Schema::Struct(vec![text("directory")])
}

fn token_usage() -> Schema {
    Schema::Struct(vec![
        required("input", Schema::Number),
        required("output", Schema::Number),
        required("reasoning", Schema::Number),
        required(
            "cache",
            Schema::Struct(vec![
                required("read", Schema::Number),
                required("write", Schema::Number),
            ]),
        ),
    ])
}

fn session_error() -> Schema {
    Schema::Struct(vec![
        text("type"),
        text("message"),
        optional("status", Schema::Integer(100, 599)),
        optional("response", Schema::Struct(vec![text("body")])),
    ])
}

fn tool_content() -> Schema {
    Schema::Union(vec![
        Schema::Struct(vec![literal("type", "text"), text("text")]),
        Schema::Struct(vec![
            literal("type", "file"),
            text("uri"),
            text("mime"),
            optional_text("name"),
        ]),
    ])
}

fn finish_reason() -> Schema {
    Schema::Literals(&[
        "stop",
        "length",
        "tool-calls",
        "content-filter",
        "error",
        "unknown",
    ])
}

fn compaction_reason() -> Schema {
    Schema::Literals(&["auto", "manual"])
}

pub(super) fn delivery() -> Schema {
    Schema::Literals(&["steer", "queue"])
}

fn shell_status() -> Schema {
    Schema::Literals(&["running", "exited", "timeout", "killed"])
}

pub(super) fn shell_output() -> Schema {
    Schema::Struct(vec![
        text("output"),
        required("cursor", natural()),
        required("size", natural()),
        required("truncated", Schema::Boolean),
    ])
}

pub(super) fn shell_info() -> Schema {
    Schema::Struct(vec![
        required("id", Schema::StartsWith("sh_")),
        required("status", shell_status()),
        text("command"),
        text("cwd"),
        text("shell"),
        text("file"),
        optional("pid", natural()),
        optional("exit", Schema::Number),
        optional_text("signal"),
        required("metadata", record()),
        required(
            "time",
            Schema::Struct(vec![
                required("started", Schema::Number),
                optional("completed", Schema::Number),
            ]),
        ),
    ])
}

fn provider_context() -> Schema {
    Schema::Struct(vec![
        required("version", Schema::Literal(1.into())),
        required(
            "provenance",
            Schema::Struct(vec![
                text("providerID"),
                text("provider"),
                text("modelID"),
                text("route"),
                text("protocol"),
                text("endpoint"),
            ]),
        ),
        required("messages", Schema::Unknown),
    ])
}

fn mention() -> Field {
    optional(
        "mention",
        Schema::Struct(vec![
            required("start", Schema::Number),
            required("end", Schema::Number),
            text("text"),
        ]),
    )
}

pub(super) fn prompt_fields() -> Vec<Field> {
    let source = Schema::Union(vec![
        Schema::Struct(vec![literal("type", "inline")]),
        Schema::Struct(vec![literal("type", "uri"), text("uri")]),
    ]);
    let file = Schema::Struct(vec![
        required("data", Schema::TextWhere("base64 text", is_base64)),
        text("mime"),
        required("source", source),
        optional_text("name"),
        optional_text("description"),
        mention(),
    ]);
    let agent = Schema::Struct(vec![text("name"), mention()]);
    let skill = Schema::Struct(vec![
        text("id"),
        text("name"),
        optional_text("text"),
        mention(),
    ]);
    vec![
        text("text"),
        optional("files", array(file)),
        optional("agents", array(agent)),
        optional("skills", array(skill)),
    ]
}

/// A `Session.Message` variant: its base fields, `type`, then its own.
fn message_with_time(kind: &'static str, time: Vec<Field>, fields: Vec<Field>) -> Schema {
    let mut all = vec![
        required("id", message_id()),
        optional("metadata", record()),
        required("time", Schema::Struct(time)),
        literal("type", kind),
    ];
    all.extend(fields);
    Schema::Struct(all)
}

fn message(kind: &'static str, fields: Vec<Field>) -> Schema {
    message_with_time(kind, vec![required("created", Schema::DateMs)], fields)
}

fn created_completed() -> Vec<Field> {
    vec![
        required("created", Schema::DateMs),
        optional("completed", Schema::DateMs),
    ]
}

fn tool_state() -> Schema {
    Schema::Union(vec![
        Schema::Struct(vec![literal("status", "streaming"), text("input")]),
        Schema::Struct(vec![
            literal("status", "running"),
            required("input", record()),
            required("metadata", record()),
        ]),
        Schema::Struct(vec![
            literal("status", "completed"),
            required("input", record()),
            required("content", non_empty(tool_content())),
            optional("metadata", record()),
        ]),
        Schema::Struct(vec![
            literal("status", "error"),
            required("input", record()),
            required("error", session_error()),
            optional("content", non_empty(tool_content())),
            optional("metadata", record()),
        ]),
    ])
}

fn assistant_content() -> Schema {
    Schema::Union(vec![
        Schema::Struct(vec![
            literal("type", "text"),
            text("text"),
            optional("state", record()),
        ]),
        Schema::Struct(vec![
            literal("type", "reasoning"),
            text("text"),
            optional("state", record()),
            optional("time", Schema::Struct(created_completed())),
        ]),
        Schema::Struct(vec![
            literal("type", "tool"),
            text("id"),
            text("name"),
            optional("executed", Schema::Boolean),
            optional("providerState", record()),
            optional("providerResultState", record()),
            required("state", tool_state()),
            required(
                "time",
                Schema::Struct(vec![
                    required("created", Schema::DateMs),
                    optional("ran", Schema::DateMs),
                    optional("completed", Schema::DateMs),
                ]),
            ),
        ]),
    ])
}

fn assistant_message() -> Schema {
    message_with_time(
        "assistant",
        vec![
            required("created", Schema::DateMs),
            optional("streamed", Schema::DateMs),
            optional("completed", Schema::DateMs),
        ],
        vec![
            text("agent"),
            required("model", model_ref()),
            required("content", array(assistant_content())),
            optional(
                "snapshot",
                Schema::Struct(vec![
                    optional_text("start"),
                    optional_text("end"),
                    optional("files", array(Schema::Text)),
                ]),
            ),
            optional("finish", finish_reason()),
            optional_text("rawFinish"),
            optional("providerState", record()),
            optional("cost", Schema::Number),
            optional("tokens", token_usage()),
            optional("error", session_error()),
            optional(
                "retry",
                Schema::Struct(vec![
                    required("attempt", positive()),
                    required("at", Schema::DateMs),
                    required("error", session_error()),
                ]),
            ),
        ],
    )
}

/// `PublicSessionMessage`.
fn public_session_message() -> Schema {
    let moved = || {
        vec![
            required("location", public_location_ref()),
            optional_text("projectID"),
            optional_text("subpath"),
        ]
    };
    let mut switched = moved();
    switched.push(optional("previous", Schema::Struct(moved())));
    Schema::Union(vec![
        message(
            "agent-switched",
            vec![text("agent"), optional_text("previous")],
        ),
        message(
            "model-switched",
            vec![
                required("model", model_ref()),
                optional("previous", model_ref()),
            ],
        ),
        message("location-switched", switched),
        message("user", prompt_fields()),
        message(
            "synthetic",
            vec![text("text"), optional_text("description")],
        ),
        message("system", vec![text("text"), optional_text("description")]),
        message("skill", vec![text("skill"), text("name"), text("text")]),
        message_with_time(
            "shell",
            created_completed(),
            vec![
                required("shellID", Schema::StartsWith("sh_")),
                text("command"),
                required("status", shell_status()),
                optional("exit", Schema::Number),
                optional("output", shell_output()),
            ],
        ),
        assistant_message(),
        message(
            "compaction",
            vec![
                literal("status", "running"),
                required("reason", compaction_reason()),
                text("summary"),
                text("recent"),
            ],
        ),
        message(
            "compaction",
            vec![
                literal("status", "completed"),
                required("reason", compaction_reason()),
                optional("model", model_ref()),
                optional("providerState", record()),
                text("summary"),
                text("recent"),
                optional("providerContext", provider_context()),
                optional("cost", Schema::Number),
                optional("tokens", token_usage()),
            ],
        ),
        message(
            "compaction",
            vec![
                literal("status", "failed"),
                required("reason", compaction_reason()),
                required("error", session_error()),
                optional("cost", Schema::Number),
                optional("tokens", token_usage()),
            ],
        ),
        message(
            "idle",
            vec![
                required(
                    "outcome",
                    Schema::Literals(&["succeeded", "failed", "interrupted"]),
                ),
                optional("error", session_error()),
            ],
        ),
    ])
}

/// `SessionMessagesResponse`.
pub static SESSION_MESSAGES_RESPONSE: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        required("data", array(public_session_message())),
        required(
            "cursor",
            Schema::Struct(vec![optional_text("previous"), optional_text("next")]),
        ),
    ])
});

/// `ServerInfo`.
pub static SERVER_INFO: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        text("version"),
        required("pid", natural()),
        required("urls", array(Schema::Text)),
        required("paths", Schema::Struct(vec![text("tmp")])),
        optional(
            "capabilities",
            Schema::Struct(vec![optional("persistentPty", Schema::Boolean)]),
        ),
    ])
});

/// `PublicSessionInfo`.
pub(super) fn public_session_info() -> Schema {
    Schema::Struct(vec![
        required("id", session_id()),
        optional("parentID", session_id()),
        optional(
            "fork",
            Schema::Struct(vec![
                required("sessionID", session_id()),
                required("boundary", fork_boundary()),
            ]),
        ),
        text("projectID"),
        optional_text("agent"),
        optional("model", model_ref()),
        required("cost", Schema::Number),
        required("tokens", token_usage()),
        optional(
            "outcome",
            Schema::Literals(&["succeeded", "failed", "interrupted"]),
        ),
        required(
            "time",
            Schema::Struct(vec![
                required("created", Schema::DateMs),
                required("updated", Schema::DateMs),
                optional("idle", Schema::DateMs),
                optional("viewed", Schema::DateMs),
                optional("archived", Schema::DateMs),
            ]),
        ),
        optional_text("title"),
        optional_text("subpath"),
        optional("metadata", record()),
        optional("permissions", ruleset()),
        optional("revert", revert()),
        required("location", public_location_ref()),
    ])
}

/// The payload of `session.create`.
pub static SESSION_CREATE_PAYLOAD: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        optional("id", session_id()),
        optional("parentID", session_id()),
        optional_text("title"),
        optional_text("agent"),
        optional("model", model_ref()),
        optional("location", public_location_ref()),
        optional("metadata", record()),
        optional("permissions", ruleset()),
    ])
});

/// The response of `session.create`.
pub static SESSION_CREATE_RESPONSE: LazyLock<Schema> =
    LazyLock::new(|| Schema::Struct(vec![required("data", public_session_info())]));

/// The payload of `session.prompt`. Its files name a `uri`; the server reads their data.
pub static SESSION_PROMPT_PAYLOAD: LazyLock<Schema> = LazyLock::new(|| {
    let file = Schema::Struct(vec![
        text("uri"),
        optional_text("name"),
        optional_text("description"),
        mention(),
    ]);
    let agent = Schema::Struct(vec![text("name"), mention()]);
    let skill = Schema::Struct(vec![text("id"), mention()]);
    Schema::Struct(vec![
        optional("id", message_id()),
        text("text"),
        optional("files", array(file)),
        optional("agents", array(agent)),
        optional("skills", array(skill)),
        optional("metadata", record()),
        optional("delivery", delivery()),
        optional("resume", Schema::Boolean),
    ])
});

/// The response of `session.prompt`: a `Session.Inbox.User`.
pub static SESSION_PROMPT_RESPONSE: LazyLock<Schema> = LazyLock::new(|| {
    let mut payload = prompt_fields();
    payload.push(optional("metadata", record()));
    let user = Schema::Struct(vec![
        required("id", message_id()),
        required("sessionID", session_id()),
        required(
            "time",
            Schema::Struct(vec![required("created", Schema::DateMs)]),
        ),
        literal("type", "user"),
        required("payload", Schema::Struct(payload)),
        required("delivery", delivery()),
    ]);
    Schema::Struct(vec![required("data", user)])
});

/// `SessionInterruptResponse`.
pub static SESSION_INTERRUPT_RESPONSE: LazyLock<Schema> =
    LazyLock::new(|| Schema::Struct(vec![required("interrupted", Schema::Boolean)]));

/// The payload of `session.permission.reply`.
pub static PERMISSION_REPLY_PAYLOAD: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        required("decision", Schema::Literals(&["once", "always", "reject"])),
        optional_text("message"),
    ])
});

pub(super) fn text_record() -> Schema {
    Schema::Record(Box::new(Schema::Text), Box::new(Schema::Text))
}

/// `Schema.Int`.
fn safe_integer() -> Schema {
    Schema::Integer(-MAX_SAFE_INTEGER, MAX_SAFE_INTEGER)
}

/// `Model.Overlays`.
fn model_overlays() -> Vec<Field> {
    overlays(vec![compaction(), encoding()])
}

fn overlays(settings: Vec<Field>) -> Vec<Field> {
    vec![
        optional("settings", Schema::OpenStruct(settings)),
        optional("headers", text_record()),
        optional("body", record()),
    ]
}

fn compaction() -> Field {
    let kind = |kind: &'static str| Schema::Struct(vec![literal("type", kind)]);
    optional(
        "compaction",
        Schema::Union(vec![kind("summary"), kind("native")]),
    )
}

fn encoding() -> Field {
    optional("encoding", Schema::Literals(&["zstd", "gzip", "none"]))
}

/// `Model.Compatibility`.
fn model_compatibility() -> Schema {
    let mut fields = provider_compatibility();
    fields.extend(
        ["supportsThinkingBlockBinding", "supportsEffortUpdates"]
            .map(|name| optional(name, Schema::Boolean)),
    );
    Schema::Struct(fields)
}

/// The fields of `Provider.Compatibility`.
fn provider_compatibility() -> Vec<Field> {
    let flag = |name: &'static str| optional(name, Schema::Boolean);
    vec![
        optional_text("reasoningField"),
        flag("requireReasoning"),
        optional(
            "maxTokensField",
            Schema::Literals(&["max_completion_tokens", "max_tokens"]),
        ),
        flag("requireFinishReason"),
        flag("requireAssistantAfterTool"),
        flag("supportsPromptCacheKey"),
        optional("cacheFormat", Schema::Literals(&["anthropic", "alibaba"])),
    ]
}

/// `Provider.Info`.
fn provider_info() -> Schema {
    let timeout = |name: &'static str| {
        let off = Schema::Literal(Value::Bool(false));
        optional(name, Schema::Union(vec![Schema::Number, off]))
    };
    let mut fields = vec![
        text("id"),
        optional_text("canonical"),
        optional_text("integrationID"),
        text("name"),
        required(
            "activation",
            Schema::Literals(&["auto", "enabled", "disabled"]),
        ),
        text("package"),
        optional("compatibility", Schema::Struct(provider_compatibility())),
    ];
    fields.extend(overlays(vec![
        timeout("timeout"),
        timeout("headerTimeout"),
        timeout("chunkTimeout"),
        compaction(),
        optional("transport", Schema::Literals(&["http", "websocket"])),
        encoding(),
    ]));
    Schema::Struct(fields)
}

/// `Model.Info`.
fn model_info() -> Schema {
    let mut variant = vec![text("id")];
    variant.extend(model_overlays());
    let tier = Schema::Struct(vec![
        literal("type", "context"),
        required("size", safe_integer()),
    ]);
    let cost = Schema::Struct(vec![
        optional("tier", tier),
        required("input", Schema::Number),
        required("output", Schema::Number),
        required(
            "cache",
            Schema::Struct(vec![
                required("read", Schema::Number),
                required("write", Schema::Number),
            ]),
        ),
    ]);
    let mut fields = vec![
        text("id"),
        text("modelID"),
        text("providerID"),
        optional_text("canonical"),
        optional_text("family"),
        text("name"),
        optional("compatibility", model_compatibility()),
        optional_text("package"),
    ];
    fields.extend(model_overlays());
    fields.extend([
        required(
            "capabilities",
            Schema::Struct(vec![
                required("tools", Schema::Boolean),
                required("input", array(Schema::Text)),
                required("output", array(Schema::Text)),
            ]),
        ),
        required("variants", array(Schema::Struct(variant))),
        required(
            "time",
            Schema::Struct(vec![required("released", Schema::Number)]),
        ),
        required("cost", array(cost)),
        required(
            "status",
            Schema::Literals(&["alpha", "beta", "deprecated", "active"]),
        ),
        required("enabled", Schema::Boolean),
        required(
            "limit",
            Schema::Struct(vec![
                required("context", safe_integer()),
                optional("input", safe_integer()),
                required("output", safe_integer()),
            ]),
        ),
    ]);
    Schema::Struct(fields)
}

/// The response of `model.list`.
pub static MODEL_LIST_RESPONSE: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        required("location", public_location_ref()),
        required("data", array(model_info())),
    ])
});

/// The response of `provider.list`.
pub static PROVIDER_LIST_RESPONSE: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        required("location", public_location_ref()),
        required("data", array(provider_info())),
    ])
});

/// The response of `skill.list`, with the fields a workspace reads.
pub static SKILL_LIST_RESPONSE: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        required("location", public_location_ref()),
        required(
            "data",
            array(Schema::Struct(vec![
                text("id"),
                text("name"),
                text("path"),
                optional_text("description"),
            ])),
        ),
    ])
});

/// The response of `command.list`, with the fields a workspace reads.
pub static COMMAND_LIST_RESPONSE: LazyLock<Schema> = LazyLock::new(|| {
    Schema::Struct(vec![
        required("location", public_location_ref()),
        required(
            "data",
            array(Schema::Struct(vec![
                text("name"),
                optional_text("description"),
            ])),
        ),
    ])
});

/// The errors the client's calls declare, with their HTTP status.
pub static DECLARED_ERRORS: LazyLock<Vec<(u16, &'static str, Schema)>> = LazyLock::new(|| {
    let tagged = |tag: &'static str, mut fields: Vec<Field>| {
        fields.insert(0, literal("_tag", tag));
        fields.push(text("message"));
        Schema::Struct(fields)
    };
    vec![
        (
            401,
            "UnauthorizedError",
            tagged("UnauthorizedError", vec![]),
        ),
        (
            400,
            "InvalidRequestError",
            tagged(
                "InvalidRequestError",
                vec![optional_text("kind"), optional_text("field")],
            ),
        ),
        (
            400,
            "InvalidCursorError",
            tagged("InvalidCursorError", vec![]),
        ),
        (
            404,
            "SessionNotFoundError",
            tagged("SessionNotFoundError", vec![text("sessionID")]),
        ),
        (
            500,
            "UnknownError",
            tagged("UnknownError", vec![optional_text("ref")]),
        ),
        (
            404,
            "LocationNotFoundError",
            tagged(
                "LocationNotFoundError",
                vec![required("location", public_location_ref())],
            ),
        ),
        (
            404,
            "PermissionNotFoundError",
            tagged("PermissionNotFoundError", vec![text("requestID")]),
        ),
        (
            409,
            "ConflictError",
            tagged("ConflictError", vec![optional_text("resource")]),
        ),
        (
            503,
            "ServiceUnavailableError",
            tagged("ServiceUnavailableError", vec![optional_text("service")]),
        ),
        (
            413,
            "InstructionEntryValueTooLargeError",
            tagged(
                "InstructionEntryValueTooLargeError",
                vec![
                    required("actualBytes", safe_integer()),
                    required("maxBytes", safe_integer()),
                ],
            ),
        ),
        (
            400,
            "RpcError",
            tagged(
                "RpcError",
                vec![text("type"), optional("data", Schema::Unknown)],
            ),
        ),
        (
            500,
            "RpcInternalError",
            tagged(
                "RpcInternalError",
                vec![
                    required(
                        "type",
                        Schema::Literals(&["rpc.internal", "rpc.invalid_output"]),
                    ),
                    optional("data", Schema::Unknown),
                ],
            ),
        ),
        (
            404,
            "ShellNotFoundError",
            tagged("ShellNotFoundError", vec![text("id")]),
        ),
        (
            409,
            "SessionBusyError",
            tagged("SessionBusyError", vec![text("sessionID")]),
        ),
        (
            404,
            "AgentNotFoundError",
            tagged("AgentNotFoundError", vec![text("agentID")]),
        ),
        (
            404,
            "MessageNotFoundError",
            tagged(
                "MessageNotFoundError",
                vec![text("sessionID"), text("messageID")],
            ),
        ),
        (
            404,
            "SkillNotFoundError",
            tagged("SkillNotFoundError", vec![text("skill")]),
        ),
        (
            404,
            "McpServerNotFoundError",
            tagged("McpServerNotFoundError", vec![text("server")]),
        ),
        (
            404,
            "CommandNotFoundError",
            tagged("CommandNotFoundError", vec![text("command")]),
        ),
        (
            500,
            "CommandExecutionError",
            tagged("CommandExecutionError", vec![text("command")]),
        ),
        (
            404,
            "FormNotFoundError",
            tagged("FormNotFoundError", vec![text("id")]),
        ),
        (
            409,
            "FormAlreadySettledError",
            tagged("FormAlreadySettledError", vec![text("id")]),
        ),
        (
            400,
            "FormInvalidAnswerError",
            tagged("FormInvalidAnswerError", vec![text("id")]),
        ),
    ]
});

fn envelope(kind: &'static str, durable: Option<i64>, data: Vec<Field>) -> Schema {
    let mut fields = vec![
        literal("type", kind),
        required("id", Schema::StartsWith("evt_")),
        required("created", Schema::Number),
        optional("metadata", record()),
    ];
    if let Some(version) = durable {
        fields.push(required(
            "durable",
            Schema::Struct(vec![
                text("aggregateID"),
                required("seq", natural()),
                required("version", Schema::Literal(version.into())),
            ]),
        ));
    }
    fields.push(optional("location", location_ref()));
    fields.push(required("data", Schema::Struct(data)));
    Schema::Struct(fields)
}

/// `Event.ephemeral`.
fn ephemeral(kind: &'static str, data: Vec<Field>) -> Schema {
    envelope(kind, None, data)
}

fn session_data(fields: Vec<Field>) -> Vec<Field> {
    let mut data = vec![required("sessionID", session_id())];
    data.extend(fields);
    data
}

/// `Event.durable`; every public one but `worktree.resolved` belongs to a session.
fn session_event(kind: &'static str, version: i64, fields: Vec<Field>) -> Schema {
    envelope(kind, Some(version), session_data(fields))
}

fn live_session_event(kind: &'static str, fields: Vec<Field>) -> Schema {
    ephemeral(kind, session_data(fields))
}

pub(super) fn ruleset() -> Schema {
    array(Schema::Struct(vec![
        text("action"),
        text("resource"),
        required("effect", Schema::Literals(&["allow", "deny", "ask"])),
    ]))
}

pub(super) fn inbox_item() -> Schema {
    let item = |kind: &'static str, payload: Vec<Field>| {
        Schema::Struct(vec![
            literal("type", kind),
            required("payload", Schema::Struct(payload)),
            required("delivery", delivery()),
        ])
    };
    let mut user = prompt_fields();
    user.push(optional("metadata", record()));
    Schema::Union(vec![
        item("user", user),
        item(
            "synthetic",
            vec![text("text"), optional("metadata", record())],
        ),
        item("compaction", vec![]),
        item("move", move_payload()),
    ])
}

fn move_payload() -> Vec<Field> {
    vec![
        required("location", location_ref()),
        text("projectID"),
        optional_text("subpath"),
    ]
}

pub(super) fn revert() -> Schema {
    let file = Schema::Struct(vec![
        text("file"),
        text("patch"),
        required("additions", natural()),
        required("deletions", natural()),
        required(
            "status",
            Schema::Literals(&["added", "deleted", "modified"]),
        ),
    ]);
    Schema::Struct(vec![
        required("messageID", message_id()),
        optional_text("partID"),
        optional_text("snapshot"),
        optional("files", array(file)),
    ])
}

/// `Session.ForkBoundary`.
fn fork_boundary() -> Schema {
    let boundary = |kind: &'static str| {
        Schema::Struct(vec![
            literal("type", kind),
            required("messageID", message_id()),
        ])
    };
    Schema::Union(vec![boundary("before"), boundary("through")])
}

fn session_lifecycle_events() -> Vec<Schema> {
    let instruction_hash = || Schema::TextWhere("a SHA-256 hash", is_instruction_hash);
    let inbox = |fields: Vec<Field>| {
        let mut all = vec![required("inboxID", message_id())];
        all.extend(fields);
        all
    };
    vec![
        session_event(
            "session.created",
            1,
            vec![
                text("projectID"),
                required("location", location_ref()),
                optional_text("subpath"),
                optional("parentID", session_id()),
                text("slug"),
                optional_text("title"),
                optional_text("agent"),
                optional("model", model_ref()),
                optional("metadata", record()),
                optional("permissions", ruleset()),
                text("version"),
            ],
        ),
        session_event(
            "session.agent.selected",
            1,
            vec![text("agent"), optional_text("previous")],
        ),
        session_event(
            "session.model.selected",
            1,
            vec![
                required("model", model_ref()),
                optional("previous", model_ref()),
            ],
        ),
        session_event("session.moved", 1, move_payload()),
        session_event("session.renamed", 1, vec![text("title")]),
        session_event(
            "session.metadata.updated",
            1,
            vec![required("metadata", record())],
        ),
        session_event(
            "session.permissions",
            1,
            vec![required("permissions", ruleset())],
        ),
        session_event("session.viewed", 1, vec![required("idle", Schema::Number)]),
        live_session_event(
            "session.usage.updated",
            vec![
                required("cost", Schema::Number),
                required("tokens", token_usage()),
            ],
        ),
        session_event("session.deleted", 2, vec![]),
        session_event(
            "session.forked",
            2,
            vec![
                required("parentID", session_id()),
                required("boundary", fork_boundary()),
                optional(
                    "instructions",
                    Schema::Record(
                        Box::new(Schema::TextWhere("an instruction key", is_instruction_key)),
                        Box::new(instruction_hash()),
                    ),
                ),
                optional(
                    "instructionEntries",
                    array(Schema::Struct(vec![
                        required(
                            "key",
                            Schema::TextWhere("an instruction entry key", is_instruction_entry_key),
                        ),
                        required("value", Schema::Unknown),
                        required("removed", Schema::Boolean),
                    ])),
                ),
            ],
        ),
        session_event("session.inbox.delivered", 1, inbox(vec![])),
        session_event(
            "session.inbox.enqueued",
            1,
            inbox(vec![required("item", inbox_item())]),
        ),
        session_event("session.inbox.cancelled", 1, inbox(vec![])),
        session_event(
            "session.inbox.delivery.changed",
            1,
            inbox(vec![required("delivery", delivery())]),
        ),
        session_event("session.execution.started", 1, vec![]),
        session_event("session.execution.succeeded", 1, vec![]),
        session_event(
            "session.execution.failed",
            1,
            vec![required("error", session_error())],
        ),
        session_event(
            "session.execution.interrupted",
            1,
            vec![required(
                "reason",
                Schema::Literals(&["user", "shutdown", "superseded", "inactivity"]),
            )],
        ),
        session_event(
            "session.instructions.updated",
            2,
            vec![
                required(
                    "delta",
                    Schema::Record(
                        Box::new(Schema::Text),
                        Box::new(Schema::Union(vec![
                            instruction_hash(),
                            Schema::Literal("removed".into()),
                        ])),
                    ),
                ),
                optional_text("text"),
            ],
        ),
        session_event(
            "session.synthetic",
            1,
            vec![text("text"), optional("metadata", record())],
        ),
        session_event(
            "session.skill.activated",
            1,
            vec![text("id"), text("name"), text("text")],
        ),
        session_event(
            "session.shell.started",
            1,
            vec![required("shell", shell_info())],
        ),
        session_event(
            "session.shell.ended",
            1,
            vec![
                required("shell", shell_info()),
                required("output", shell_output()),
            ],
        ),
        session_event(
            "session.revert.staged",
            1,
            vec![required("revert", revert())],
        ),
        session_event("session.revert.cleared", 1, vec![]),
        session_event(
            "session.revert.committed",
            1,
            vec![required("to", message_id())],
        ),
    ]
}

/// The events of one assistant message.
fn session_step_events() -> Vec<Schema> {
    let step = |fields: Vec<Field>| {
        let mut all = vec![required("assistantMessageID", message_id())];
        all.extend(fields);
        all
    };
    let part = |fields: Vec<Field>| {
        let mut all = step(vec![required("ordinal", natural())]);
        all.extend(fields);
        all
    };
    let tool = |fields: Vec<Field>| {
        let mut all = step(vec![text("id")]);
        all.extend(fields);
        all
    };
    let state = || optional("state", record());
    let compaction = |fields: Vec<Field>| {
        let mut all = vec![required("reason", compaction_reason())];
        all.extend(fields);
        all.push(optional("cost", Schema::Number));
        all.push(optional("tokens", token_usage()));
        all
    };
    vec![
        session_event(
            "session.step.started",
            1,
            step(vec![
                text("agent"),
                required("model", model_ref()),
                optional_text("snapshot"),
                required("started", natural()),
            ]),
        ),
        session_event("session.step.streamed", 1, step(vec![])),
        session_event(
            "session.step.ended",
            1,
            step(vec![
                required("finish", finish_reason()),
                optional_text("rawFinish"),
                optional("providerState", record()),
                required("cost", Schema::Number),
                required("tokens", token_usage()),
                optional_text("snapshot"),
                optional("files", array(Schema::Text)),
            ]),
        ),
        session_event(
            "session.step.failed",
            1,
            step(vec![
                required("error", session_error()),
                optional("finish", Schema::Literals(&["content-filter"])),
                optional_text("rawFinish"),
                optional("providerState", record()),
                optional("cost", Schema::Number),
                optional("tokens", token_usage()),
                optional_text("snapshot"),
                optional("files", array(Schema::Text)),
            ]),
        ),
        session_event("session.text.started", 1, part(vec![])),
        live_session_event("session.text.delta", part(vec![text("delta")])),
        session_event("session.text.ended", 1, part(vec![text("text"), state()])),
        session_event("session.reasoning.started", 1, part(vec![state()])),
        live_session_event("session.reasoning.delta", part(vec![text("delta")])),
        session_event(
            "session.reasoning.ended",
            1,
            part(vec![text("text"), state()]),
        ),
        session_event("session.tool.input.started", 1, tool(vec![text("name")])),
        live_session_event("session.tool.input.delta", tool(vec![text("delta")])),
        session_event("session.tool.input.ended", 1, tool(vec![text("text")])),
        session_event(
            "session.tool.called",
            1,
            tool(vec![
                required("input", record()),
                required("executed", Schema::Boolean),
                state(),
            ]),
        ),
        live_session_event(
            "session.tool.progress",
            tool(vec![required("metadata", record())]),
        ),
        session_event(
            "session.tool.success",
            2,
            tool(vec![
                required("content", non_empty(tool_content())),
                optional("metadata", record()),
                required("executed", Schema::Boolean),
                optional("resultState", record()),
            ]),
        ),
        session_event(
            "session.tool.failed",
            2,
            tool(vec![
                required("error", session_error()),
                optional("content", non_empty(tool_content())),
                optional("metadata", record()),
                required("executed", Schema::Boolean),
                optional("resultState", record()),
            ]),
        ),
        session_event(
            "session.retry.scheduled",
            1,
            step(vec![
                required("attempt", positive()),
                required("at", natural()),
                required("error", session_error()),
            ]),
        ),
        session_event(
            "session.compaction.started",
            1,
            vec![
                required("reason", compaction_reason()),
                text("recent"),
                optional("inputID", message_id()),
            ],
        ),
        live_session_event("session.compaction.delta", vec![text("text")]),
        session_event(
            "session.compaction.ended",
            1,
            compaction(vec![
                optional("model", model_ref()),
                optional("providerState", record()),
                optional("providerContext", provider_context()),
                text("text"),
                text("recent"),
            ]),
        ),
        session_event(
            "session.compaction.failed",
            1,
            compaction(vec![
                required("error", session_error()),
                optional("inputID", message_id()),
            ]),
        ),
    ]
}

pub(super) fn form_field() -> Schema {
    let value = || Schema::Union(vec![Schema::Text, Schema::Number, Schema::Boolean]);
    let option = || {
        Schema::Struct(vec![
            text("value"),
            text("label"),
            optional_text("description"),
        ])
    };
    let field = |kind: &'static str, fields: Vec<Field>| {
        let when = Schema::Struct(vec![
            text("key"),
            required("op", Schema::Literals(&["eq", "neq"])),
            required("value", value()),
        ]);
        let mut all = vec![
            literal("type", kind),
            text("key"),
            optional_text("title"),
            optional_text("description"),
            optional("required", Schema::Boolean),
            optional("hidden", Schema::Boolean),
            optional("when", array(when)),
        ];
        all.extend(fields);
        Schema::Struct(all)
    };
    let numeric = || {
        vec![
            optional("minimum", Schema::Number),
            optional("maximum", Schema::Number),
            optional("default", Schema::Number),
        ]
    };
    Schema::Union(vec![
        field(
            "string",
            vec![
                optional(
                    "format",
                    Schema::Literals(&["email", "uri", "date", "date-time"]),
                ),
                optional("minLength", natural()),
                optional("maxLength", natural()),
                optional_text("pattern"),
                optional_text("placeholder"),
                optional_text("default"),
                optional("options", array(option())),
                optional("custom", Schema::Boolean),
            ],
        ),
        field("number", numeric()),
        field("integer", numeric()),
        field("boolean", vec![optional("default", Schema::Boolean)]),
        field(
            "multiselect",
            vec![
                required("options", array(option())),
                optional("minItems", natural()),
                optional("maxItems", natural()),
                optional("custom", Schema::Boolean),
                optional("default", array(Schema::Text)),
            ],
        ),
        Schema::Struct(vec![
            literal("type", "external"),
            text("key"),
            text("url"),
            optional_text("title"),
            optional_text("description"),
        ]),
    ])
}

fn form_events() -> Vec<Schema> {
    let form_id = || required("id", Schema::StartsWith("frm_"));
    let answer = Schema::Union(vec![
        Schema::Text,
        Schema::Number,
        Schema::Boolean,
        array(Schema::Text),
    ]);
    vec![
        ephemeral(
            "form.created",
            vec![required(
                "form",
                Schema::Struct(vec![
                    form_id(),
                    text("sessionID"),
                    text("title"),
                    optional("metadata", record()),
                    required("fields", non_empty(form_field())),
                ]),
            )],
        ),
        ephemeral(
            "form.replied",
            vec![
                form_id(),
                text("sessionID"),
                required(
                    "answer",
                    Schema::Record(Box::new(Schema::Text), Box::new(answer)),
                ),
            ],
        ),
        ephemeral("form.cancelled", vec![form_id(), text("sessionID")]),
    ]
}

fn pty_info_fields() -> Vec<Field> {
    vec![
        required("id", Schema::StartsWith("pty")),
        text("title"),
        text("command"),
        required("args", array(Schema::Text)),
        text("cwd"),
        required("status", Schema::Literals(&["running", "exited"])),
        required("pid", natural()),
        optional("exitCode", natural()),
    ]
}

fn terminal_events() -> Vec<Schema> {
    let pty_id = |name: &'static str| required(name, Schema::StartsWith("pty"));
    let shell_id = || required("id", Schema::StartsWith("sh_"));
    let pair = |first: &'static str, second: &'static str, schema: fn() -> Schema| {
        Schema::Struct(vec![required(first, schema()), required(second, schema())])
    };
    let mut persistent = pty_info_fields();
    persistent.extend([
        required("sessionID", session_id()),
        required(
            "foregroundProcess",
            Schema::Union(vec![Schema::Text, Schema::Literal(Value::Null)]),
        ),
        required("size", pair("cols", "rows", positive)),
        required("output", pair("head", "tail", natural)),
    ]);
    vec![
        ephemeral(
            "pty.created",
            vec![required("info", Schema::Struct(pty_info_fields()))],
        ),
        ephemeral(
            "pty.updated",
            vec![required("info", Schema::Struct(pty_info_fields()))],
        ),
        ephemeral(
            "pty.exited",
            vec![pty_id("id"), required("exitCode", natural())],
        ),
        ephemeral("pty.deleted", vec![pty_id("id")]),
        live_session_event(
            "persistent-pty.added",
            vec![required("terminal", Schema::Struct(persistent))],
        ),
        live_session_event("persistent-pty.removed", vec![pty_id("ptyID")]),
        ephemeral("shell.created", vec![required("info", shell_info())]),
        ephemeral(
            "shell.exited",
            vec![
                shell_id(),
                optional("exit", Schema::Number),
                required("status", shell_status()),
            ],
        ),
        ephemeral("shell.deleted", vec![shell_id()]),
    ]
}

fn project_events() -> Vec<Schema> {
    vec![
        ephemeral(
            "project.updated",
            vec![
                text("id"),
                text("canonical"),
                optional("vcs", Schema::TextWhere("a VCS name", is_project_vcs)),
                optional_text("name"),
                optional(
                    "icon",
                    Schema::Struct(vec![
                        optional_text("url"),
                        optional_text("override"),
                        optional_text("color"),
                    ]),
                ),
                optional("commands", Schema::Struct(vec![optional_text("start")])),
                required(
                    "time",
                    Schema::Struct(vec![
                        required("created", natural()),
                        required("updated", natural()),
                        required("active", natural()),
                        optional("archived", natural()),
                    ]),
                ),
                required("sandboxes", array(Schema::Text)),
            ],
        ),
        ephemeral("worktree.updated", vec![text("projectID")]),
        envelope(
            "worktree.resolved",
            Some(1),
            vec![
                text("projectID"),
                text("directory"),
                text("previous"),
                optional("adopted", array(Schema::Text)),
            ],
        ),
    ]
}

fn permission_events() -> Vec<Schema> {
    let request_id = |name: &'static str| required(name, Schema::StartsWith("per"));
    vec![
        ephemeral(
            "permission.asked",
            vec![
                request_id("id"),
                required("sessionID", session_id()),
                text("action"),
                required("resources", array(Schema::Text)),
                optional("save", array(Schema::Text)),
                optional("metadata", record()),
                optional(
                    "source",
                    Schema::Struct(vec![literal("type", "tool"), text("messageID"), text("id")]),
                ),
                optional_text("message"),
            ],
        ),
        live_session_event(
            "permission.replied",
            vec![
                request_id("requestID"),
                required("reply", Schema::Literals(&["once", "always", "reject"])),
            ],
        ),
    ]
}

/// Events the terminal UI consumes from the public stream.
fn interface_events() -> Vec<Schema> {
    let status = Schema::Union(vec![
        Schema::Struct(vec![literal("type", "idle")]),
        Schema::Struct(vec![
            literal("type", "retry"),
            required("attempt", natural()),
            text("message"),
            optional(
                "action",
                Schema::Struct(vec![
                    text("reason"),
                    text("provider"),
                    text("title"),
                    text("message"),
                    text("label"),
                    optional_text("link"),
                ]),
            ),
            required("next", natural()),
        ]),
        Schema::Struct(vec![literal("type", "busy")]),
    ]);
    vec![
        live_session_event("session.status", vec![required("status", status)]),
        live_session_event("session.idle", vec![]),
        ephemeral("tui.prompt.append", vec![text("text")]),
        ephemeral("tui.command.execute", vec![text("command")]),
        ephemeral(
            "tui.toast.show",
            vec![
                optional_text("title"),
                text("message"),
                required(
                    "variant",
                    Schema::Literals(&["info", "success", "warning", "error"]),
                ),
                Field {
                    name: "duration",
                    schema: positive(),
                    presence: Presence::Default(5000.into()),
                },
            ],
        ),
        live_session_event("tui.session.select", vec![]),
        ephemeral("installation.updated", vec![text("version")]),
        ephemeral("installation.update-available", vec![text("version")]),
        ephemeral("vcs.branch.updated", vec![optional_text("branch")]),
        ephemeral("mcp.status.changed", vec![text("server")]),
        ephemeral("mcp.resources.changed", vec![text("server")]),
    ]
}

/// Events that only say something changed.
const EMPTY_EVENTS: [&str; 13] = [
    "location.shutdown",
    "models-dev.refreshed",
    "credential.updated",
    "integration.updated",
    "provider.updated",
    "model.updated",
    "agent.updated",
    "reference.updated",
    "plugin.updated",
    "command.updated",
    "config.updated",
    "skill.updated",
    "websearch.updated",
];

/// `OpenCodeEvent`: `EventManifest.ServerDefinitions`, plugin RPC events and `server.connected`.
pub static OPEN_CODE_EVENT: LazyLock<Schema> = LazyLock::new(|| {
    let mut events: Vec<Schema> = EMPTY_EVENTS
        .iter()
        .map(|kind| ephemeral(kind, vec![]))
        .collect();
    events.push(ephemeral(
        "credential.switched",
        vec![
            text("integrationID"),
            required(
                "credentialID",
                Schema::Union(vec![Schema::Text, Schema::Literal(Value::Null)]),
            ),
        ],
    ));
    events.push(ephemeral(
        "filesystem.changed",
        vec![
            text("file"),
            required("event", Schema::Literals(&["add", "change", "unlink"])),
        ],
    ));
    events.extend(session_lifecycle_events());
    events.extend(session_step_events());
    events.extend(permission_events());
    events.extend(project_events());
    events.extend(terminal_events());
    events.extend(form_events());
    events.extend(interface_events());
    events.push(Schema::Struct(vec![
        required("type", Schema::StartsWith("rpc.")),
        required("id", Schema::StartsWith("evt_")),
        required("created", Schema::Number),
        optional("metadata", record()),
        required("location", public_location_ref()),
        required("data", record()),
    ]));
    events.push(Schema::Struct(vec![
        literal("type", "server.connected"),
        required("id", Schema::StartsWith("evt_")),
        optional("metadata", record()),
        optional("location", public_location_ref()),
        required("data", Schema::Struct(vec![])),
    ]));
    Schema::Union(events)
});

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(kind: &str, data: Value) -> Value {
        json!({ "id": "evt_1", "created": 1, "type": kind, "data": data })
    }

    fn durable(kind: &str, version: i64, data: Value) -> Value {
        let mut event = event(kind, data);
        event["durable"] = json!({ "aggregateID": "ses_1", "seq": 0, "version": version });
        event
    }

    fn decode_event(value: Value) -> Result<Value, String> {
        OPEN_CODE_EVENT
            .decode(value)
            .map_err(|error| error.to_string())
    }

    #[test]
    fn decodes_session_events_and_drops_undeclared_keys() {
        let mut delta = event(
            "session.text.delta",
            json!({
                "sessionID": "ses_1",
                "assistantMessageID": "msg_1",
                "ordinal": 0,
                "delta": "hi",
                "future": true,
            }),
        );
        let decoded = decode_event(delta.clone()).expect("decodes");
        delta["data"]
            .as_object_mut()
            .expect("data")
            .remove("future");
        assert_eq!(decoded, delta);
    }

    #[test]
    fn a_durable_event_needs_its_own_version() {
        let data = json!({ "sessionID": "ses_1" });
        assert!(decode_event(durable("session.deleted", 2, data.clone())).is_ok());
        assert_eq!(
            decode_event(durable("session.deleted", 1, data.clone())),
            Err("Expected 2, got 1\n  at [\"durable\"][\"version\"]".to_string())
        );
        assert_eq!(
            decode_event(event("session.deleted", data)),
            Err("Missing key\n  at [\"durable\"]".to_string())
        );
    }

    #[test]
    fn decodes_server_connected_rpc_and_defaulted_events() {
        let connected = json!({ "id": "evt_1", "type": "server.connected", "data": {} });
        assert_eq!(decode_event(connected.clone()), Ok(connected));
        let mut rpc = event("rpc.acme.changed", json!({ "any": [1] }));
        assert!(decode_event(rpc.clone()).is_err());
        rpc["location"] = json!({ "directory": "/work" });
        assert_eq!(decode_event(rpc.clone()), Ok(rpc));
        let toast = event(
            "tui.toast.show",
            json!({ "message": "Saved", "variant": "info" }),
        );
        assert_eq!(
            decode_event(toast).expect("toast")["data"]["duration"],
            5000
        );
        assert!(decode_event(event("mcp.tools.changed", json!({ "server": "a" }))).is_err());
        assert!(decode_event(json!([])).is_err());
    }

    #[test]
    fn an_optional_key_may_be_absent_but_not_null() {
        assert!(decode_event(event("vcs.branch.updated", json!({}))).is_ok());
        assert_eq!(
            decode_event(event("vcs.branch.updated", json!({ "branch": null }))),
            Err("Expected string, got null\n  at [\"data\"][\"branch\"]".to_string())
        );
    }

    #[test]
    fn checks_the_patterns_the_schemas_name() {
        assert!(is_base64("") && is_base64("iVBORw0KGgo=") && is_base64("Zg=="));
        assert!(!is_base64("Zg=") && !is_base64("====") && !is_base64("Z-=="));
        assert!(is_instruction_key("core/agents.md/x") && !is_instruction_key("core/"));
        assert!(!is_instruction_key("Core/a") && !is_instruction_key("core"));
        assert!(is_instruction_entry_key("a.b_c-1") && !is_instruction_entry_key("-a"));
        assert!(is_project_vcs("git") && !is_project_vcs("1git"));
        assert!(is_instruction_hash(&"a0".repeat(32)) && !is_instruction_hash(&"g0".repeat(32)));
    }

    #[test]
    fn a_listed_model_keeps_the_settings_its_schema_does_not_name() {
        let model = json!({
            "id": "big-pickle",
            "modelID": "big-pickle",
            "providerID": "opencode",
            "name": "Big Pickle",
            "settings": { "encoding": "zstd", "effort": { "level": 3 } },
            "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
            "variants": [{ "id": "high", "body": { "any": [1] } }],
            "time": { "released": 1.5 },
            "cost": [{ "input": 0, "output": 0, "cache": { "read": 0, "write": 0 } }],
            "status": "active",
            "enabled": true,
            "limit": { "context": 200_000, "output": 32_000 },
        });
        let mut future = model.clone();
        future["future"] = json!(true);
        assert_eq!(model_info().decode(future), Ok(model.clone()));

        let mut encoded = model.clone();
        encoded["settings"]["encoding"] = json!("br");
        let error = model_info().decode(encoded).expect_err("unknown encoding");
        assert_eq!(error.path, ["[\"settings\"]", "[\"encoding\"]"]);
        let mut unpriced = model;
        unpriced["cost"][0]["tier"] = json!({ "type": "tokens", "size": 1 });
        assert!(model_info().decode(unpriced).is_err());
    }

    #[test]
    fn integers_follow_number_is_safe_integer() {
        assert_eq!(natural().decode(json!(2.0)), Ok(json!(2)));
        assert!(natural().decode(json!(2.5)).is_err());
        assert!(natural().decode(json!(-1)).is_err());
        assert!(natural().decode(json!(9_007_199_254_740_992_i64)).is_err());
        assert!(Schema::DateMs.decode(json!(8.64e15)).is_ok());
        assert!(Schema::DateMs.decode(json!(8.65e15)).is_err());
    }

    #[test]
    fn reads_a_lone_surrogate_escape() {
        assert_eq!(parse_json(r#""a\ud83d""#).expect("high"), "a\u{fffd}");
        assert_eq!(
            parse_json(r#""\ude00 \ud83d\ude00 \\ud83d""#).expect("mixed"),
            "\u{fffd} \u{1f600} \\ud83d"
        );
        assert!(parse_json("{").is_err());
    }
}
