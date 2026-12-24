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
//!
//! The same interpreter reads the thread payload table (`thread_decode`), which adds nodes for the
//! contract transformations: see `export-rust-thread-decode.ts`.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Number, Value};

use crate::claude_result_failure::iso_from_epoch_ms;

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
    MaxLength(usize),
    Pattern(Pattern),
    NonBlank,
    NonBlankAscii,
    Custom(Custom),
}

/// The contract patterns, named by what they allow.
#[derive(Debug, Clone, Copy)]
enum Pattern {
    Slug,
    LowerSlug,
    ProfileId,
    AttachmentId,
    ImageType,
    PngDataUrl,
    NotImageOrFile,
    ContextKind,
    UnclaimedContextKind,
    AppId,
}

/// The contract filters that are code.
#[derive(Debug, Clone, Copy)]
enum Custom {
    Accessibility,
    LineRange,
    IndexRange,
    JsonPayload,
    Citation,
    UniqueContextIds,
    RecordsSize,
}

/// What a `then` node does to the value between its two decoders.
#[derive(Debug, Clone, Copy)]
enum Op {
    Trim,
    TrimAscii,
    ModelSelection,
    OptionsObject,
    NotificationWire,
    BackgroundTask,
}

/// The elements an array drops instead of refusing.
#[derive(Debug)]
enum Skip {
    Nothing,
    /// Whatever does not decode.
    Failing,
    /// An element whose tag at `path` is a string this build does not name.
    Unknown {
        path: Vec<String>,
        known: HashSet<String>,
    },
}

#[derive(Debug)]
struct Prop {
    name: String,
    optional: bool,
    node: Node,
    /// The decoding default, and whether `null` takes it too.
    default: Option<(Value, bool)>,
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
    Array(Box<Node>, Skip),
    Object {
        props: Vec<Prop>,
        index: Vec<Node>,
    },
    Ref(usize),
    Then {
        of: Box<Node>,
        op: Option<Op>,
        to: Option<Box<Node>>,
    },
    Const {
        of: Box<Node>,
        value: Value,
    },
    Fallback {
        of: Box<Node>,
        value: Value,
    },
    DateTime(Box<Node>),
}

#[derive(Debug)]
struct Node {
    kind: Kind,
    checks: Vec<Check>,
}

#[derive(Debug)]
pub(crate) struct Table {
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

pub(crate) fn load_table(text: &str) -> Result<Table, String> {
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
        Some("maxLength") => Check::MaxLength(number()? as usize),
        Some("nonBlank") => Check::NonBlank,
        Some("nonBlankAscii") => Check::NonBlankAscii,
        Some("pattern") => {
            let source = check.get("v").and_then(Value::as_str);
            let flags = check.get("flags").and_then(Value::as_str);
            Check::Pattern(
                match (source.unwrap_or_default(), flags.unwrap_or_default()) {
                    ("^[a-zA-Z][a-zA-Z0-9_-]*$", "") => Pattern::Slug,
                    ("^[a-z][a-z0-9-]*$", "") => Pattern::LowerSlug,
                    (r"^(?!(?:con|prn|aux|nul|com\d|lpt\d)$)[a-z0-9](?:[a-z0-9-]{0,47})$", "") => {
                        Pattern::ProfileId
                    }
                    ("^[a-z0-9_-]+$", "i") => Pattern::AttachmentId,
                    (r"^image\/", "i") => Pattern::ImageType,
                    (r"^data:image\/png;base64,", "i") => Pattern::PngDataUrl,
                    ("^(?!(?:image|file)$)", "") => Pattern::NotImageOrFile,
                    ("^[a-z][a-z0-9-]{0,39}$", "") => Pattern::ContextKind,
                    (
                        "^(?!(?:image|file|terminal|element|preview-annotation|review-comment|mention|skill|thread|environment|response)$)",
                        "",
                    ) => Pattern::UnclaimedContextKind,
                    ("^[A-Za-z0-9._-]+$", "u") => Pattern::AppId,
                    _ => return Err(format!("unknown pattern {check}")),
                },
            )
        }
        Some("custom") => Check::Custom(match check.get("name").and_then(Value::as_str) {
            Some("accessibility") => Custom::Accessibility,
            Some("lineRange") => Custom::LineRange,
            Some("indexRange") => Custom::IndexRange,
            Some("jsonPayload") => Custom::JsonPayload,
            Some("citation") => Custom::Citation,
            Some("uniqueContextIds") => Custom::UniqueContextIds,
            Some("recordsSize") => Custom::RecordsSize,
            _ => return Err(format!("unknown filter {check}")),
        }),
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
        Some("array") => {
            let skip = match node.get("skip") {
                None => Skip::Nothing,
                Some(Value::String(skip)) if skip == "failing" => Skip::Failing,
                Some(skip) => Skip::Unknown {
                    path: strings(skip.get("path"))?,
                    known: strings(skip.get("known"))?,
                },
            };
            Kind::Array(Box::new(parse_node(field("items")?, ids)?), skip)
        }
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
                    let default = prop.get(3).map(|default| {
                        let on_null = default["null"].as_bool().unwrap_or(false);
                        (default["v"].clone(), on_null)
                    });
                    Ok(Prop {
                        name: name.to_owned(),
                        optional,
                        node,
                        default,
                    })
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
        Some("then") => Kind::Then {
            of: Box::new(parse_node(field("of")?, ids)?),
            op: match node.get("op").map(|op| op.as_str().unwrap_or_default()) {
                None => None,
                Some("trim") => Some(Op::Trim),
                Some("trimAscii") => Some(Op::TrimAscii),
                Some("modelSelection") => Some(Op::ModelSelection),
                Some("optionsObject") => Some(Op::OptionsObject),
                Some("notificationWire") => Some(Op::NotificationWire),
                Some("backgroundTask") => Some(Op::BackgroundTask),
                Some(op) => return Err(format!("unknown op {op}")),
            },
            to: node
                .get("to")
                .map(|to| parse_node(to, ids).map(Box::new))
                .transpose()?,
        },
        Some("const") => Kind::Const {
            of: Box::new(parse_node(field("of")?, ids)?),
            value: field("v")?.clone(),
        },
        Some("fallback") => Kind::Fallback {
            of: Box::new(parse_node(field("of")?, ids)?),
            value: field("v")?.clone(),
        },
        Some("dateTime") => Kind::DateTime(Box::new(parse_node(field("of")?, ids)?)),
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

fn strings<C: FromIterator<String>>(value: Option<&Value>) -> Result<C, String> {
    value
        .and_then(Value::as_array)
        .ok_or("string list")?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or_else(|| "string".to_owned())
        })
        .collect()
}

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
        Check::MaxLength(maximum) => match value {
            // UTF-16 units never outnumber bytes, so a short string needs no count.
            Value::String(text) => text.len() <= *maximum || utf16_len(text) <= *maximum,
            Value::Array(items) => items.len() <= *maximum,
            _ => false,
        },
        Check::Pattern(pattern) => value
            .as_str()
            .is_some_and(|text| pattern_matches(*pattern, text)),
        Check::NonBlank => value.as_str().is_some_and(|text| !js_trim(text).is_empty()),
        Check::NonBlankAscii => value
            .as_str()
            .is_some_and(|text| !trim_ascii_whitespace(text).is_empty()),
        Check::Custom(custom) => custom_passes(*custom, value),
    }
}

/// Space and `\t` to `\r`, as `trimAsciiWhitespace`.
fn trim_ascii_whitespace(text: &str) -> &str {
    text.trim_matches(|c| matches!(c, ' ' | '\t'..='\r'))
}

fn pattern_matches(pattern: Pattern, text: &str) -> bool {
    let all = |allowed: fn(char) -> bool| !text.is_empty() && text.chars().all(allowed);
    let starts = |first: fn(char) -> bool| text.chars().next().is_some_and(first);
    let prefix = |prefix: &str| {
        text.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    let lower_slug = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    match pattern {
        Pattern::Slug => starts(|c| c.is_ascii_alphabetic()) && text.chars().all(word),
        Pattern::LowerSlug => starts(|c| c.is_ascii_lowercase()) && text.chars().all(lower_slug),
        Pattern::ContextKind => {
            starts(|c| c.is_ascii_lowercase()) && text.len() <= 40 && text.chars().all(lower_slug)
        }
        Pattern::ProfileId => {
            let device = matches!(text, "con" | "prn" | "aux" | "nul")
                || ["com", "lpt"].iter().any(|port| {
                    text.strip_prefix(port)
                        .is_some_and(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit())
                });
            !device
                && starts(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                && text.len() <= 48
                && text.chars().all(lower_slug)
        }
        Pattern::AttachmentId => all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
        Pattern::AppId => all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
        Pattern::ImageType => prefix("image/"),
        Pattern::PngDataUrl => prefix("data:image/png;base64,"),
        Pattern::NotImageOrFile => !matches!(text, "image" | "file"),
        Pattern::UnclaimedContextKind => !matches!(
            text,
            "image"
                | "file"
                | "terminal"
                | "element"
                | "preview-annotation"
                | "review-comment"
                | "mention"
                | "skill"
                | "thread"
                | "environment"
                | "response"
        ),
    }
}

/// Whether `JSON.stringify(value).length` is at most `maximum`.
fn json_fits(value: &Value, maximum: usize) -> bool {
    serde_json::to_string(value)
        .is_ok_and(|text| text.len() <= maximum || utf16_len(&text) <= maximum)
}

const ACCESSIBILITY_MAX_NODES: usize = 10_000;
const ACCESSIBILITY_MAX_SERIALIZED_CHARS: usize = 32_000;
const CONTEXT_PAYLOAD_MAX_CHARS: usize = 64_000;
const CONTEXT_RECORDS_MAX_CHARS: usize = 16_000_000;

fn custom_passes(custom: Custom, value: &Value) -> bool {
    let ordered = |first: &str, last: &str| {
        value[last]
            .as_f64()
            .zip(value[first].as_f64())
            .is_some_and(|(last, first)| last >= first)
    };
    match custom {
        Custom::Accessibility => {
            if value["format"] == "flat-text" {
                return true;
            }
            let mut nodes = 0;
            let mut stack = vec![&value["root"]];
            while let Some(node) = stack.pop() {
                nodes += 1;
                if nodes > ACCESSIBILITY_MAX_NODES {
                    return false;
                }
                stack.extend(node["children"].as_array().into_iter().flatten());
            }
            json_fits(value, ACCESSIBILITY_MAX_SERIALIZED_CHARS)
        }
        Custom::LineRange => ordered("lineStart", "lineEnd"),
        Custom::IndexRange => ordered("startIndex", "endIndex"),
        Custom::JsonPayload => json_fits(value, CONTEXT_PAYLOAD_MAX_CHARS),
        Custom::Citation => {
            value["end"].as_f64() > value["start"].as_f64()
                && value["text"]
                    .as_str()
                    .is_some_and(|text| !js_trim(text).is_empty())
        }
        Custom::UniqueContextIds => value.as_array().is_some_and(|records| {
            let mut seen = HashSet::new();
            records
                .iter()
                .all(|record| seen.insert(record["contextId"].as_str()))
        }),
        Custom::RecordsSize => json_fits(value, CONTEXT_RECORDS_MAX_CHARS),
    }
}

/// `DateTime.make` of a string, then `formatIso`.
fn iso_date_time(text: &str) -> Option<String> {
    let millis = if is_date_only(text) || has_zone(text) {
        date_parse(text)
    } else {
        date_parse(&format!("{text}Z"))
    }?;
    Some(iso_from_epoch_ms(millis))
}

/// `YYYY`, `YYYY-MM` or `YYYY-MM-DD`, or the same with a signed six digit year.
fn is_date_only(text: &str) -> bool {
    fn digits(text: &str, count: usize) -> Option<&str> {
        let head = text.get(..count)?;
        head.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| &text[count..])
    }
    let year = match text.strip_prefix(['+', '-']) {
        Some(signed) => digits(signed, 6),
        None => digits(text, 4),
    };
    let Some(mut rest) = year else {
        return false;
    };
    for _ in 0..2 {
        if let Some(next) = rest.strip_prefix('-').and_then(|part| digits(part, 2)) {
            rest = next;
        }
    }
    rest.is_empty()
}

/// `hasZone` in Effect's `DateTime`: an offset sign or a zone name after the first number,
/// parenthesised comments aside.
fn has_zone(text: &str) -> bool {
    let text = without_comments(text);
    let text = js_trim(&text);
    if text.ends_with(']') {
        return true;
    }
    let Some(first) = text.find(|c: char| c.is_ascii_digit()) else {
        return false;
    };
    let date = text[first..].to_ascii_lowercase();
    let offset = date.char_indices().any(|(index, sign)| {
        let before = &date[..index];
        sign == '+'
            || (sign == '-'
                && (!before.ends_with(|c: char| c.is_ascii_alphanumeric())
                    || before.ends_with("am")
                    || before.ends_with("pm")
                    || ends_in_time(before)))
    });
    offset
        || date.split(|c: char| !c.is_ascii_lowercase()).any(|word| {
            matches!(
                word,
                "z" | "gmt"
                    | "ut"
                    | "utc"
                    | "est"
                    | "edt"
                    | "cst"
                    | "cdt"
                    | "mst"
                    | "mdt"
                    | "pst"
                    | "pdt"
            )
        })
}

/// `\d:\D*\d+(\.\d+)?` at the end of `text`, what a `-` offset follows.
fn ends_in_time(text: &str) -> bool {
    fn before_number(text: &str) -> Option<&str> {
        let head = text.trim_end_matches(|c: char| c.is_ascii_digit());
        (head.len() < text.len()).then_some(head)
    }
    let after_clock = |head: &str| {
        let hours = head.trim_end_matches(|c: char| !c.is_ascii_digit());
        !hours.is_empty() && head[hours.len()..].starts_with(':')
    };
    before_number(text).is_some_and(|head| {
        after_clock(head)
            || head
                .strip_suffix('.')
                .and_then(before_number)
                .is_some_and(after_clock)
    })
}

fn without_comments(text: &str) -> Cow<'_, str> {
    let Some(first) = text.find('(') else {
        return Cow::Borrowed(text);
    };
    let mut result = format!("{} ", &text[..first]);
    let mut depth = 1_i32;
    for c in text[first + 1..].chars() {
        match c {
            '(' => {
                if depth == 0 {
                    result.push(' ');
                }
                depth += 1;
            }
            _ if depth == 0 => result.push(c),
            ')' => depth -= 1,
            _ => {}
        }
    }
    Cow::Owned(result)
}

fn literal_matches(literal: &Value, value: &Value) -> bool {
    match (literal, value) {
        (Value::Number(left), Value::Number(right)) => left.as_f64() == right.as_f64(),
        _ => literal == value,
    }
}

impl Table {
    /// The decoder `name` applied to `value`: `None` without such a decoder, `Some(None)` when
    /// the value does not match it.
    pub(crate) fn decode_root(&self, name: &str, value: &Value) -> Option<Option<Value>> {
        let root = self.roots.get(name)?;
        Some(self.decode(root, value).map(as_js))
    }

    fn decode(&self, node: &Node, value: &Value) -> Option<Value> {
        let decoded = match &node.kind {
            Kind::String => value.is_string().then(|| value.clone()),
            Kind::Number => value.is_number().then(|| value.clone()),
            Kind::Boolean => value.is_boolean().then(|| value.clone()),
            Kind::Null => value.is_null().then_some(Value::Null),
            Kind::Never => None,
            Kind::Unknown | Kind::Json => Some(value.clone()),
            Kind::Literal(literal) => literal_matches(literal, value).then(|| literal.clone()),
            Kind::Union(members) => members
                .iter()
                .filter(|member| self.may_match(member, value))
                .find_map(|member| self.decode(member, value)),
            Kind::Array(items, skip) => {
                let input = value.as_array()?;
                let decode = |item: &Value| self.decode(items, item);
                match skip {
                    Skip::Nothing => input.iter().map(decode).collect::<Option<Vec<_>>>(),
                    Skip::Failing => Some(input.iter().filter_map(decode).collect()),
                    Skip::Unknown { path, known } => input
                        .iter()
                        .filter_map(|item| {
                            let tag = path
                                .iter()
                                .try_fold(item, |value, key| value.get(key))
                                .and_then(Value::as_str);
                            match (tag, path.as_slice()) {
                                // A row is dropped for its item only when the rest of it reads.
                                (Some(tag), [member, _]) if !known.contains(tag) => {
                                    (!self.decodes_beside(items, item, member)).then_some(None)
                                }
                                (Some(tag), _) if !known.contains(tag) => None,
                                _ => Some(decode(item)),
                            }
                        })
                        .collect(),
                }
                .map(Value::Array)
            }
            Kind::Object { props, index } if props.is_empty() && index.is_empty() => {
                // `Struct({})` is "any non-nullish value", returned as it is.
                (!value.is_null()).then(|| value.clone())
            }
            Kind::Object { props, index } => {
                let input = value.as_object()?;
                let mut output = Map::new();
                for prop in props {
                    let entry = input.get(&prop.name).filter(|entry| {
                        !(entry.is_null() && prop.default.as_ref().is_some_and(|d| d.1))
                    });
                    match (entry, &prop.default) {
                        (Some(entry), _) => {
                            output.insert(prop.name.clone(), self.decode(&prop.node, entry)?);
                        }
                        (None, Some((default, _))) => {
                            output.insert(prop.name.clone(), default.clone());
                        }
                        (None, None) if prop.optional => {}
                        (None, None) => return None,
                    }
                }
                for signature in index {
                    for (key, entry) in input {
                        let decoded = self.decode(signature, entry)?;
                        if !props.iter().any(|prop| prop.name == *key) {
                            output.insert(key.clone(), decoded);
                        }
                    }
                }
                Some(Value::Object(output))
            }
            Kind::Ref(id) => self.decode(self.defs.get(*id)?, value),
            Kind::Then { of, op, to } => {
                let mut decoded = self.decode(of, value)?;
                if let Some(op) = op {
                    decoded = apply(*op, decoded)?;
                }
                match to {
                    Some(to) => self.decode(to, &decoded),
                    None => Some(decoded),
                }
            }
            Kind::Const {
                of,
                value: constant,
            } => self.decode(of, value).map(|_| constant.clone()),
            Kind::Fallback {
                of,
                value: fallback,
            } => Some(self.decode(of, value).unwrap_or_else(|| fallback.clone())),
            Kind::DateTime(of) => {
                iso_date_time(self.decode(of, value)?.as_str()?).map(Value::String)
            }
        }?;
        node.checks
            .iter()
            .all(|check| passes(check, &decoded))
            .then_some(decoded)
    }

    /// Whether every member of an object other than `skipped` decodes.
    fn decodes_beside(&self, node: &Node, value: &Value, skipped: &str) -> bool {
        match &node.kind {
            Kind::Ref(id) => self
                .defs
                .get(*id)
                .is_some_and(|node| self.decodes_beside(node, value, skipped)),
            Kind::Object { props, .. } => {
                props
                    .iter()
                    .filter(|prop| prop.name != skipped)
                    .all(|prop| match value.get(&prop.name) {
                        Some(entry) => self.decode(&prop.node, entry).is_some(),
                        None => prop.optional || prop.default.is_some(),
                    })
            }
            _ => false,
        }
    }

    /// Whether `value` passes the literals an object member requires, so a tagged union does not
    /// decode its way through every other member.
    fn may_match(&self, node: &Node, value: &Value) -> bool {
        match &node.kind {
            Kind::Ref(id) => self
                .defs
                .get(*id)
                .is_none_or(|node| self.may_match(node, value)),
            Kind::Object { props, .. } => props.iter().all(|prop| {
                let Kind::Literal(literal) = &prop.node.kind else {
                    return true;
                };
                prop.optional
                    || value
                        .get(&prop.name)
                        .is_some_and(|entry| literal_matches(literal, entry))
            }),
            _ => true,
        }
    }
}

fn apply(op: Op, value: Value) -> Option<Value> {
    match op {
        Op::Trim | Op::TrimAscii => {
            let Value::String(text) = value else {
                return None;
            };
            let trimmed = match op {
                Op::TrimAscii => trim_ascii_whitespace(&text),
                _ => js_trim(&text),
            };
            Some(Value::String(if trimmed.len() == text.len() {
                text
            } else {
                trimmed.to_owned()
            }))
        }
        Op::ModelSelection => {
            let Value::Object(mut raw) = value else {
                return None;
            };
            let instance = raw
                .remove("instanceId")
                .or_else(|| raw.remove("provider").filter(Value::is_string));
            let mut output = Map::new();
            if let Some(instance) = instance {
                output.insert("instanceId".to_owned(), instance);
            }
            if let Some(model) = raw.remove("model") {
                output.insert("model".to_owned(), model);
            }
            if let Some(options) = raw.remove("options").filter(|options| !options.is_null()) {
                output.insert("options".to_owned(), options);
            }
            Some(Value::Object(output))
        }
        Op::OptionsObject => {
            let Value::Object(record) = value else {
                return None;
            };
            let selections = record
                .into_iter()
                .filter_map(|(key, value)| {
                    let id = js_trim(&key);
                    let value = match value {
                        Value::String(text) => Some(js_trim(&text))
                            .filter(|text| !text.is_empty())
                            .map(|text| Value::String(text.to_owned())),
                        Value::Bool(flag) => Some(Value::Bool(flag)),
                        _ => None,
                    }?;
                    (!id.is_empty()).then(|| serde_json::json!({ "id": id, "value": value }))
                })
                .collect();
            Some(Value::Array(selections))
        }
        Op::NotificationWire => Some(match value["kind"].as_str() {
            Some("subagent") => {
                let mut output =
                    serde_json::json!({ "kind": "background_task", "work": "subagent" });
                if let Some(child) = value.get("childThreadId") {
                    output["childThreadId"] = child.clone();
                }
                output
            }
            Some("command") => serde_json::json!({ "kind": "background_command" }),
            _ => value,
        }),
        Op::BackgroundTask => {
            let Value::Object(mut task) = value else {
                return None;
            };
            task.retain(|key, _| matches!(key.as_str(), "taskId" | "description" | "parentTaskId"));
            task.insert(
                "kind".to_owned(),
                Value::String("background_task".to_owned()),
            );
            Some(Value::Object(task))
        }
    }
}

const MAX_SUMMARY_ISSUES: usize = 3;
const MAX_SUMMARY_PATH_SEGMENTS: usize = 8;

#[derive(Clone, Copy)]
enum PathSegment<'a> {
    Key(&'a str),
    Index(usize),
}

fn summary_path_segment(segment: &PathSegment<'_>) -> String {
    match segment {
        PathSegment::Index(index) => index.to_string(),
        PathSegment::Key(key) => {
            let mut bytes = key.bytes();
            let plain = bytes
                .next()
                .is_some_and(|first| first.is_ascii_alphabetic() || first == b'_')
                && key.len() <= 64
                && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            if plain {
                (*key).to_owned()
            } else {
                "*".to_owned()
            }
        }
    }
}

fn summary_path(path: &[PathSegment<'_>]) -> String {
    if path.is_empty() {
        return "payload".to_owned();
    }
    let shown = path
        .iter()
        .take(MAX_SUMMARY_PATH_SEGMENTS)
        .map(summary_path_segment)
        .collect::<Vec<_>>()
        .join(".");
    if path.len() > MAX_SUMMARY_PATH_SEGMENTS {
        format!("{shown}\u{2026}")
    } else {
        shown
    }
}

fn add_issue(entries: &mut Vec<String>, path: &[PathSegment<'_>], reason: &str) {
    let entry = format!("{} {reason}", summary_path(path));
    if !entries.contains(&entry) {
        entries.push(entry);
    }
}

impl Table {
    fn resolve<'a>(&'a self, mut node: &'a Node) -> &'a Node {
        while let Kind::Ref(id) = &node.kind {
            match self.defs.get(*id) {
                Some(next) => node = next,
                None => break,
            }
        }
        node
    }

    /// Effect's `getCandidateIndex`: the union members whose failures it reports.
    fn is_candidate(&self, member: &Node, value: &Value) -> bool {
        let member = self.resolve(member);
        match &member.kind {
            Kind::String => value.is_string(),
            Kind::Number => value.is_number(),
            Kind::Boolean => value.is_boolean(),
            Kind::Null => value.is_null(),
            Kind::Never => false,
            Kind::Unknown | Kind::Json | Kind::Ref(_) => true,
            Kind::Literal(literal) => literal_matches(literal, value),
            Kind::Union(members) => members
                .iter()
                .any(|member| self.is_candidate(member, value)),
            Kind::Array(..) => value.is_array(),
            Kind::Then { of, .. }
            | Kind::Const { of, .. }
            | Kind::Fallback { of, .. }
            | Kind::DateTime(of) => self.is_candidate(of, value),
            Kind::Object { props, index } if props.is_empty() && index.is_empty() => {
                !value.is_null()
            }
            Kind::Object { props, .. } => {
                let Some(input) = value.as_object() else {
                    return false;
                };
                let mut sentinels = props
                    .iter()
                    .filter(|prop| !prop.optional)
                    .filter_map(|prop| match &prop.node.kind {
                        Kind::Literal(literal) => Some((&prop.name, literal)),
                        _ => None,
                    })
                    .peekable();
                if sentinels.peek().is_none() {
                    return true;
                }
                let mut matched = false;
                for (name, literal) in sentinels {
                    match input.get(name) {
                        Some(entry) if literal_matches(literal, entry) => matched = true,
                        Some(_) => return false,
                        None => {}
                    }
                }
                matched
            }
        }
    }

    /// ACP unions end in a member titled "other" that excludes the known discriminators.
    fn is_catch_all(&self, member: &Node) -> bool {
        match &self.resolve(member).kind {
            Kind::Object { props, .. } => props.iter().any(|prop| {
                prop.node
                    .checks
                    .iter()
                    .any(|check| matches!(check, Check::NotOneOf(_)))
            }),
            _ => false,
        }
    }

    fn collect_issues<'a>(
        &'a self,
        node: &'a Node,
        value: &'a Value,
        path: &mut Vec<PathSegment<'a>>,
        entries: &mut Vec<String>,
    ) {
        match &node.kind {
            Kind::Ref(id) => {
                if let Some(next) = self.defs.get(*id)
                    && self.decode(next, value).is_none()
                {
                    return self.collect_issues(next, value, path, entries);
                }
            }
            Kind::Union(members) => {
                let candidates: Vec<&Node> = members
                    .iter()
                    .filter(|member| self.is_candidate(member, value))
                    .collect();
                if !candidates
                    .iter()
                    .any(|member| self.decode(member, value).is_some())
                {
                    let known: Vec<&Node> = candidates
                        .iter()
                        .copied()
                        .filter(|member| !self.is_catch_all(member))
                        .collect();
                    let children = if known.is_empty() { candidates } else { known };
                    if children.is_empty() {
                        add_issue(entries, path, "invalid");
                    }
                    for child in children {
                        self.collect_issues(child, value, path, entries);
                    }
                    return;
                }
            }
            Kind::Array(items, skip) => match value.as_array() {
                None => return add_issue(entries, path, "wrong type"),
                Some(values) => {
                    let failed = values
                        .iter()
                        .enumerate()
                        .filter(|_| matches!(skip, Skip::Nothing))
                        .find(|(_, item)| self.decode(items, item).is_none());
                    if let Some((position, item)) = failed {
                        path.push(PathSegment::Index(position));
                        self.collect_issues(items, item, path, entries);
                        path.pop();
                        return;
                    }
                }
            },
            Kind::Object { props, index } if !(props.is_empty() && index.is_empty()) => {
                let Some(input) = value.as_object() else {
                    return add_issue(entries, path, "wrong type");
                };
                for prop in props {
                    let (name, field) = (&prop.name, &prop.node);
                    match input.get(name) {
                        None if prop.optional || prop.default.is_some() => {}
                        Some(Value::Null) if prop.default.as_ref().is_some_and(|d| d.1) => {}
                        None => {
                            path.push(PathSegment::Key(name));
                            add_issue(entries, path, "missing");
                            path.pop();
                            return;
                        }
                        Some(entry) if self.decode(field, entry).is_none() => {
                            path.push(PathSegment::Key(name));
                            self.collect_issues(field, entry, path, entries);
                            path.pop();
                            return;
                        }
                        Some(_) => {}
                    }
                }
                for signature in index {
                    for (key, entry) in input {
                        if self.decode(signature, entry).is_none() {
                            path.push(PathSegment::Key(key));
                            self.collect_issues(signature, entry, path, entries);
                            path.pop();
                            return;
                        }
                    }
                }
            }
            Kind::Then { of, .. } | Kind::Const { of, .. } | Kind::DateTime(of)
                if self.decode(of, value).is_none() =>
            {
                return self.collect_issues(of, value, path, entries);
            }
            Kind::Then { .. } | Kind::Const { .. } | Kind::Fallback { .. } | Kind::DateTime(_) => {}
            Kind::String if value.is_string() => {}
            Kind::Number if value.is_number() => {}
            _ => return add_issue(entries, path, "wrong type"),
        }
        add_issue(entries, path, "invalid");
    }
}

/// `schemaIssueSummary` of `packages/effect-acp/src/errors.ts` for a value the named decoder
/// rejects: where and why, never the value. `None` when the value decodes.
pub fn acp_decode_issue_summary(decoder: &str, value: &Value) -> Option<String> {
    let table = table().ok()?;
    let root = table.roots.get(decoder)?;
    if table.decode(root, value).is_some() {
        return None;
    }
    let mut entries = Vec::new();
    table.collect_issues(root, value, &mut Vec::new(), &mut entries);
    let hidden = entries.len().saturating_sub(MAX_SUMMARY_ISSUES);
    entries.truncate(MAX_SUMMARY_ISSUES);
    let shown = entries.join(", ");
    Some(if hidden > 0 {
        format!("{shown} (+{hidden} more)")
    } else {
        shown
    })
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

pub(crate) fn js_number(number: Number) -> Number {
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
