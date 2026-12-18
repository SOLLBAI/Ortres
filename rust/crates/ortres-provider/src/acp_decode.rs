//! Decode ACP wire JSON like the generated effect-acp Effect Schemas (v2 `schema-v2.0.0-alpha.3`,
//! v1 `schema-v1.21.0`) and the hand-written unions around them in effect-acp's `protocol.ts`,
//! `client.ts` and `rpc.ts`, and Antigravity's `decodeToolCallContent`.
//!
//! The decoders are table driven. `packages/effect-acp/scripts/export-rust-acp-decode.ts` walks
//! the Effect Schema ASTs and writes `rust/schema/acp-decode.json`; this module interprets it with
//! Effect's decoding rules:
//!
//! - `Struct`: unknown keys are dropped; output keys follow the schema's field order; missing
//!   `optionalKey` fields are left out; a present field must decode (an optional field does not
//!   accept `null` unless its type does). An empty `Struct({})` accepts any non-null value as is.
//! - `StructWithRest` / `Record`: every key also decodes through the index signature; keys that
//!   are not fields are kept, in input order.
//! - `Union`: members are tried in order; the first that decodes wins, with its output shape.
//! - Checks: `isInt` (safe integers), `isGreaterThanOrEqualTo`, `isLessThanOrEqualTo`,
//!   `isFinite`, `isMinLength` (UTF-16 units or items), and the two `isPattern` forms the schemas
//!   use (`notOneOf`, `^[A-Z]{3}$`).
//! - `Schema.Json` / `Unknown` copy values as they are.
//!
//! Outputs are what `JSON.stringify` gives for the TS result: objects list integer-like keys
//! first in ascending order (a JS object property order rule), and integral numbers are integers.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::{Map, Number, Value};

const TABLE_JSON: &str = include_str!("../../../schema/acp-decode.json");

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AcpDecodeError {
    #[error("no ACP decoder named {0}")]
    UnknownDecoder(String),
    #[error("the ACP decode table is invalid: {0}")]
    Table(String),
    #[error("ACP message does not match {0}")]
    Mismatch(String),
}

#[derive(Debug)]
enum Check {
    Int,
    Finite,
    Gte(f64),
    Lte(f64),
    MinLength(usize),
    NotOneOf(Vec<String>),
    Upper3,
}

#[derive(Debug)]
enum Kind {
    String,
    Number,
    Boolean,
    Null,
    Never,
    Unknown,
    Json,
    Literal(Value),
    Union(Vec<Node>),
    Array(Box<Node>),
    Object {
        props: Vec<(String, bool, Node)>,
        index: Vec<Node>,
    },
    Ref(usize),
}

#[derive(Debug)]
struct Node {
    kind: Kind,
    checks: Vec<Check>,
}

#[derive(Debug)]
struct Table {
    roots: HashMap<String, Node>,
    defs: Vec<Node>,
}

fn table() -> Result<&'static Table, AcpDecodeError> {
    static TABLE: OnceLock<Result<Table, String>> = OnceLock::new();
    TABLE
        .get_or_init(|| load_table(TABLE_JSON))
        .as_ref()
        .map_err(|error| AcpDecodeError::Table(error.clone()))
}

fn load_table(text: &str) -> Result<Table, String> {
    let json: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let defs_json = json
        .get("defs")
        .and_then(Value::as_object)
        .ok_or("missing defs")?;
    let ids: HashMap<&str, usize> = defs_json
        .keys()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index))
        .collect();
    let defs = defs_json
        .values()
        .map(|node| parse_node(node, &ids))
        .collect::<Result<Vec<_>, _>>()?;
    let roots = json
        .get("roots")
        .and_then(Value::as_object)
        .ok_or("missing roots")?
        .iter()
        .map(|(name, node)| Ok((name.clone(), parse_node(node, &ids)?)))
        .collect::<Result<HashMap<_, _>, String>>()?;
    Ok(Table { roots, defs })
}

fn parse_check(check: &Value) -> Result<Check, String> {
    let number = || {
        check
            .get("v")
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("check without a number: {check}"))
    };
    Ok(match check.get("t").and_then(Value::as_str) {
        Some("int") => Check::Int,
        Some("finite") => Check::Finite,
        Some("gte") => Check::Gte(number()?),
        Some("lte") => Check::Lte(number()?),
        Some("minLength") => Check::MinLength(number()? as usize),
        Some("upper3") => Check::Upper3,
        Some("notOneOf") => Check::NotOneOf(
            check
                .get("v")
                .and_then(Value::as_array)
                .ok_or("notOneOf without values")?
                .iter()
                .map(|value| value.as_str().map(str::to_owned).ok_or("notOneOf value"))
                .collect::<Result<_, _>>()?,
        ),
        _ => return Err(format!("unknown check {check}")),
    })
}

fn parse_node(node: &Value, ids: &HashMap<&str, usize>) -> Result<Node, String> {
    let field = |key: &str| {
        node.get(key)
            .ok_or_else(|| format!("{key} missing in {node}"))
    };
    let kind = match node.get("t").and_then(Value::as_str) {
        Some("string") => Kind::String,
        Some("number") => Kind::Number,
        Some("boolean") => Kind::Boolean,
        Some("null") => Kind::Null,
        Some("never") => Kind::Never,
        Some("unknown") => Kind::Unknown,
        Some("json") => Kind::Json,
        Some("literal") => Kind::Literal(field("v")?.clone()),
        Some("union") => Kind::Union(
            field("of")?
                .as_array()
                .ok_or("union members")?
                .iter()
                .map(|member| parse_node(member, ids))
                .collect::<Result<_, _>>()?,
        ),
        Some("array") => Kind::Array(Box::new(parse_node(field("items")?, ids)?)),
        Some("object") => Kind::Object {
            props: field("props")?
                .as_array()
                .ok_or("object props")?
                .iter()
                .map(|prop| {
                    let name = prop.get(0).and_then(Value::as_str).ok_or("prop name")?;
                    let optional = prop
                        .get(1)
                        .and_then(Value::as_bool)
                        .ok_or("prop optional")?;
                    let node = parse_node(prop.get(2).ok_or("prop type")?, ids)?;
                    Ok((name.to_owned(), optional, node))
                })
                .collect::<Result<_, String>>()?,
            index: field("index")?
                .as_array()
                .ok_or("object index")?
                .iter()
                .map(|index| parse_node(index, ids))
                .collect::<Result<_, _>>()?,
        },
        Some("ref") => {
            let name = field("name")?.as_str().ok_or("ref name")?;
            Kind::Ref(*ids.get(name).ok_or_else(|| format!("unknown ref {name}"))?)
        }
        _ => return Err(format!("unknown node {node}")),
    };
    let checks = match node.get("checks") {
        None => Vec::new(),
        Some(checks) => checks
            .as_array()
            .ok_or("checks")?
            .iter()
            .map(parse_check)
            .collect::<Result<_, _>>()?,
    };
    Ok(Node { kind, checks })
}

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn passes(check: &Check, value: &Value) -> bool {
    match check {
        Check::Int => value
            .as_f64()
            .is_some_and(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER),
        Check::Finite => value.as_f64().is_some_and(f64::is_finite),
        Check::Gte(minimum) => value.as_f64().is_some_and(|n| n >= *minimum),
        Check::Lte(maximum) => value.as_f64().is_some_and(|n| n <= *maximum),
        Check::MinLength(minimum) => match value {
            Value::String(text) => utf16_len(text) >= *minimum,
            Value::Array(items) => items.len() >= *minimum,
            _ => false,
        },
        Check::NotOneOf(values) => value
            .as_str()
            .is_some_and(|text| !values.iter().any(|excluded| excluded == text)),
        Check::Upper3 => value.as_str().is_some_and(|text| {
            text.chars().count() == 3 && text.chars().all(|c| c.is_ascii_uppercase())
        }),
    }
}

fn literal_matches(literal: &Value, value: &Value) -> bool {
    match (literal, value) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        _ => literal == value,
    }
}

impl Table {
    fn decode(&self, node: &Node, value: &Value) -> Option<Value> {
        let decoded = match &node.kind {
            Kind::String => value.is_string().then(|| value.clone()),
            Kind::Number => value.is_number().then(|| value.clone()),
            Kind::Boolean => value.is_boolean().then(|| value.clone()),
            Kind::Null => value.is_null().then_some(Value::Null),
            Kind::Never => None,
            Kind::Unknown | Kind::Json => Some(value.clone()),
            Kind::Literal(literal) => literal_matches(literal, value).then(|| literal.clone()),
            Kind::Union(members) => members.iter().find_map(|member| self.decode(member, value)),
            Kind::Array(items) => value
                .as_array()?
                .iter()
                .map(|item| self.decode(items, item))
                .collect::<Option<Vec<_>>>()
                .map(Value::Array),
            Kind::Object { props, index } if props.is_empty() && index.is_empty() => {
                // `Struct({})` is "any non-nullish value", returned as it is.
                (!value.is_null()).then(|| value.clone())
            }
            Kind::Object { props, index } => {
                let input = value.as_object()?;
                let mut output = Map::new();
                for (name, optional, field) in props {
                    match input.get(name) {
                        Some(entry) => {
                            output.insert(name.clone(), self.decode(field, entry)?);
                        }
                        None if *optional => {}
                        None => return None,
                    }
                }
                for signature in index {
                    for (key, entry) in input {
                        let decoded = self.decode(signature, entry)?;
                        if !props.iter().any(|(name, _, _)| name == key) {
                            output.insert(key.clone(), decoded);
                        }
                    }
                }
                Some(Value::Object(output))
            }
            Kind::Ref(id) => self.decode(self.defs.get(*id)?, value),
        }?;
        node.checks
            .iter()
            .all(|check| passes(check, &decoded))
            .then_some(decoded)
    }
}

/// A canonical array index (`"0"`, `"17"`, …, up to 2^32 - 2): JS objects list these first.
fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    key.parse::<u32>().ok().filter(|index| *index != u32::MAX)
}

/// What `JSON.stringify` writes for the decoded JS value: integer-like keys first, ascending,
/// then the others in order; integral numbers as integers.
fn as_js(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut indexed = Vec::new();
            let mut named = Vec::new();
            for (key, entry) in map {
                match array_index(&key) {
                    Some(index) => indexed.push((index, key, as_js(entry))),
                    None => named.push((key, as_js(entry))),
                }
            }
            indexed.sort_by_key(|(index, _, _)| *index);
            let mut output = Map::new();
            for (_, key, entry) in indexed {
                output.insert(key, entry);
            }
            for (key, entry) in named {
                output.insert(key, entry);
            }
            Value::Object(output)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(as_js).collect()),
        Value::Number(number) => Value::Number(js_number(number)),
        other => other,
    }
}

fn js_number(number: Number) -> Number {
    if number.is_i64() || number.is_u64() {
        return number;
    }
    match number.as_f64() {
        Some(float) if float.fract() == 0.0 && float.abs() <= MAX_SAFE_INTEGER => {
            Number::from(float as i64)
        }
        _ => number,
    }
}

/// Decodes `value` with the decoder named `decoder` in `rust/schema/acp-decode.json`.
pub fn decode_acp(decoder: &str, value: &Value) -> Result<Value, AcpDecodeError> {
    let table = table()?;
    let root = table
        .roots
        .get(decoder)
        .ok_or_else(|| AcpDecodeError::UnknownDecoder(decoder.to_owned()))?;
    table
        .decode(root, value)
        .map(as_js)
        .ok_or_else(|| AcpDecodeError::Mismatch(decoder.to_owned()))
}

/// The decoder names, sorted.
pub fn acp_decoders() -> Result<Vec<&'static str>, AcpDecodeError> {
    let mut names: Vec<&'static str> = table()?.roots.keys().map(String::as_str).collect();
    names.sort_unstable();
    Ok(names)
}

/// `session/update` params (protocol.ts `decodeSessionUpdate`: Claude ACP idle with an error,
/// fx `command_result`, then v2 and v1 `SessionNotification`).
pub fn decode_session_update(value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp("session_update", value)
}

/// `elicitation/complete` params (protocol.ts `decodeElicitationComplete`).
pub fn decode_elicitation_complete(value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp("elicitation_complete", value)
}

/// `elicitation/create` params (client.ts `decodeElicitationRequest`: v2, then v1).
pub fn decode_elicitation_request(value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp("elicitation_request", value)
}

/// An unknown session update read as a notice (client.ts `decodeNoticeUpdate`).
pub fn decode_notice_update(value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp("notice_update", value)
}

/// `mcp/message` notification params (client.ts `decodeMessageMcpNotification`).
pub fn decode_message_mcp_notification(value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp("message_mcp_notification", value)
}

/// v1 `ToolCallContent` (AntigravityProtocol.ts `decodeToolCallContent`).
pub fn decode_tool_call_content_v1(value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp("tool_call_content_v1", value)
}

/// A JSON-RPC error object, v2 `Error`.
pub fn decode_error_v2(value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp("error_v2", value)
}

/// A JSON-RPC error object, v1 `Error`.
pub fn decode_error_v1(value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp("error_v1", value)
}

/// The result of an agent method (`CompatAgentRpcs` success schema), e.g. `session/new`.
pub fn decode_agent_response(method: &str, value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp(&format!("response:{method}"), value)
}

/// The params of a client method the agent calls (`CompatClientRpcs` payload schema), e.g.
/// `session/request_permission`.
pub fn decode_client_request(method: &str, value: &Value) -> Result<Value, AcpDecodeError> {
    decode_acp(&format!("request:{method}"), value)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
#[path = "acp_decode_tests.rs"]
mod tests;
