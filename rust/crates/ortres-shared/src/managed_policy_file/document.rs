#![allow(dead_code)]
//! `ManagedPolicyDocument` (`packages/contracts/src/managedPolicy.ts`), decoded as
//! `decodeDocument` of `managedPolicyFile.ts` does with `onExcessProperty: "error"`: a key the
//! schema does not know refuses the policy, since dropping it could hide a restriction.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::js_text::js_trim;

type Check = fn(&str) -> Option<&'static str>;

enum Schema {
    Unknown,
    /// `Schema.String`: kept as written.
    Text,
    /// `TrimmedNonEmptyString` with further checks, in their order.
    Trimmed(&'static [Check]),
    Boolean,
    One,
    Literals(&'static [&'static str]),
    Array(&'static Schema),
    NonEmptyArray(&'static Schema),
    Record(&'static Schema, &'static Schema),
    Struct(&'static [Field]),
}

struct Field {
    name: &'static str,
    required: bool,
    schema: Schema,
}

const fn required(name: &'static str, schema: Schema) -> Field {
    Field {
        name,
        required: true,
        schema,
    }
}

const fn optional(name: &'static str, schema: Schema) -> Field {
    Field {
        name,
        required: false,
        schema,
    }
}

const TRIMMED_NON_EMPTY: Schema = Schema::Trimmed(&[]);

fn longer_than(text: &str, maximum: usize) -> bool {
    text.encode_utf16().count() > maximum
}

fn is_name(text: &str, first: fn(char) -> bool, rest: fn(char) -> bool) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(first) && chars.all(rest)
}

/// `ProviderDriverKind`.
static DRIVER: Schema = Schema::Trimmed(&[
    |text| longer_than(text, 64).then_some("a value with a length of at most 64"),
    |text| {
        let valid = is_name(
            text,
            |c| c.is_ascii_alphabetic(),
            |c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'),
        );
        (!valid).then_some("a string matching the RegExp ^[a-zA-Z][a-zA-Z0-9_-]*$")
    },
]);

/// `ProviderInstanceEnvironmentVariableName`.
const ENVIRONMENT_NAME: Schema = Schema::Trimmed(&[
    |text| longer_than(text, 128).then_some("a value with a length of at most 128"),
    |text| {
        let valid = is_name(
            text,
            |c| c.is_ascii_alphabetic() || c == '_',
            |c| c.is_ascii_alphanumeric() || c == '_',
        );
        (!valid).then_some("a string matching the RegExp ^[a-zA-Z_][a-zA-Z0-9_]*$")
    },
]);

/// `/^https:\/\/[^\s/]+/i`; `\s` of JavaScript takes U+FEFF and not U+0085.
static HTTPS: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^(?i:https)://(?:[^\s\u{FEFF}/]|\u{85})").ok());

fn https_url(text: &str) -> Option<&'static str> {
    let valid = HTTPS.as_ref().is_some_and(|pattern| pattern.is_match(text));
    (!valid).then_some("an https URL")
}

static TEXT: Schema = Schema::Text;

static MANAGED_SETTING: Schema = Schema::Struct(&[
    required("value", Schema::Unknown),
    required("locked", Schema::Boolean),
]);

static CLIENT: Schema = Schema::Literals(&["desktop", "local-browser", "remote"]);

static ENVIRONMENT_VARIABLE: Schema = Schema::Struct(&[
    required("name", ENVIRONMENT_NAME),
    required("value", Schema::Text),
]);

static PROVIDER_INSTANCE: Schema = Schema::Struct(&[
    required("locked", Schema::Boolean),
    optional("environment", Schema::Array(&ENVIRONMENT_VARIABLE)),
    optional("binaryPath", TRIMMED_NON_EMPTY),
    optional("launchArgs", TRIMMED_NON_EMPTY),
]);

static DOCUMENT: Schema = Schema::Struct(&[
    required("schemaVersion", Schema::One),
    required("organization", TRIMMED_NON_EMPTY),
    optional("supportUrl", TRIMMED_NON_EMPTY),
    optional("settings", Schema::Record(&TEXT, &MANAGED_SETTING)),
    optional(
        "limits",
        Schema::Struct(&[
            optional(
                "maxRuntimeMode",
                Schema::Literals(&[
                    "approval-required",
                    "auto-accept-edits",
                    "auto",
                    "full-access",
                ]),
            ),
            optional("clients", Schema::NonEmptyArray(&CLIENT)),
            optional("connect", Schema::Boolean),
            optional("webhookTasks", Schema::Boolean),
            optional("browserCookieImport", Schema::Boolean),
            optional("previewTunnel", Schema::Boolean),
            optional("worktreeLayoutCommands", Schema::Boolean),
            optional(
                "providers",
                Schema::Struct(&[
                    optional("allowedDrivers", Schema::NonEmptyArray(&DRIVER)),
                    optional("instances", Schema::Record(&DRIVER, &PROVIDER_INSTANCE)),
                ]),
            ),
            optional(
                "updates",
                Schema::Struct(&[
                    required("mode", Schema::Literals(&["auto", "off"])),
                    optional("feedUrl", Schema::Trimmed(&[https_url])),
                    optional("allowNightly", Schema::Boolean),
                ]),
            ),
        ]),
    ),
]);

/// What `Schema.SchemaError` reports: only the first failure.
struct Issue {
    message: String,
    path: String,
}

impl Issue {
    fn expected(what: &str) -> Self {
        Self {
            message: format!("Expected {what}"),
            path: String::new(),
        }
    }

    fn at(message: &str, segment: String) -> Self {
        Self {
            message: message.to_string(),
            path: segment,
        }
    }

    fn under(mut self, segment: &str) -> Self {
        self.path.insert_str(0, segment);
        self
    }
}

fn key_segment(key: &str) -> String {
    format!("[{}]", Value::from(key))
}

impl Schema {
    fn decode(&self, value: &Value) -> Result<Value, Issue> {
        match self {
            Self::Unknown => Ok(value.clone()),
            Self::Text => text(value).map(Value::from),
            Self::Trimmed(checks) => {
                let trimmed = js_trim(text(value)?);
                if trimmed.is_empty() {
                    return Err(Issue::expected("a non-blank string"));
                }
                match checks.iter().find_map(|check| check(trimmed)) {
                    Some(expected) => Err(Issue::expected(expected)),
                    None => Ok(trimmed.into()),
                }
            }
            Self::Boolean => match value {
                Value::Bool(_) => Ok(value.clone()),
                _ => Err(Issue::expected("boolean")),
            },
            Self::One => match value.as_f64() {
                Some(1.0) => Ok(1.into()),
                _ => Err(Issue::expected("1")),
            },
            Self::Literals(literals) => match value.as_str() {
                Some(text) if literals.contains(&text) => Ok(value.clone()),
                _ => {
                    let quoted: Vec<String> =
                        literals.iter().map(|text| format!("\"{text}\"")).collect();
                    Err(Issue::expected(&quoted.join(" | ")))
                }
            },
            Self::Array(item) => decode_items(item, value),
            Self::NonEmptyArray(item) => match value {
                Value::Array(items) if items.is_empty() => {
                    Err(Issue::at("Missing key", "[0]".to_string()))
                }
                _ => decode_items(item, value),
            },
            Self::Record(key, item) => {
                let mut out = Map::new();
                for (name, value) in object(value)? {
                    let segment = key_segment(name);
                    let decoded = key
                        .decode(&Value::from(name.as_str()))
                        .map_err(|issue| issue.under(&segment))?;
                    let value = item.decode(value).map_err(|issue| issue.under(&segment))?;
                    out.insert(decoded.as_str().unwrap_or(name).to_string(), value);
                }
                Ok(Value::Object(out))
            }
            Self::Struct(fields) => decode_struct(fields, object(value)?),
        }
    }
}

fn text(value: &Value) -> Result<&str, Issue> {
    value.as_str().ok_or_else(|| Issue::expected("string"))
}

fn object(value: &Value) -> Result<&Map<String, Value>, Issue> {
    value.as_object().ok_or_else(|| Issue::expected("object"))
}

fn decode_items(item: &Schema, value: &Value) -> Result<Value, Issue> {
    let items = value.as_array().ok_or_else(|| Issue::expected("array"))?;
    items
        .iter()
        .enumerate()
        .map(|(index, value)| {
            item.decode(value)
                .map_err(|issue| issue.under(&format!("[{index}]")))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

fn decode_struct(fields: &[Field], object: &Map<String, Value>) -> Result<Value, Issue> {
    let excess = object
        .keys()
        .find(|key| !fields.iter().any(|field| field.name == key.as_str()));
    if let Some(key) = excess {
        return Err(Issue::at("Expected no excess property", key_segment(key)));
    }
    let mut out = Map::new();
    for field in fields {
        match object.get(field.name) {
            Some(value) => {
                let value = field
                    .schema
                    .decode(value)
                    .map_err(|issue| issue.under(&key_segment(field.name)))?;
                out.insert(field.name.to_string(), value);
            }
            None if field.required => {
                return Err(Issue::at("Missing key", key_segment(field.name)));
            }
            None => {}
        }
    }
    Ok(Value::Object(out))
}

/// The document `raw` holds, with its keys in schema order and its strings trimmed, or the
/// message of the first thing wrong with it. A string is read as JSON text.
pub fn decode_managed_policy_document(raw: &Value) -> Result<Value, String> {
    let parsed: Value;
    let raw = match raw {
        Value::String(json) => {
            parsed = serde_json::from_str(json)
                .map_err(|_| "Expected a valid JSON string".to_string())?;
            &parsed
        }
        _ => raw,
    };
    DOCUMENT.decode(raw).map_err(|Issue { message, path }| {
        if path.is_empty() {
            message
        } else {
            format!("{message} at {path}")
        }
    })
}

#[cfg(test)]
#[path = "document_tests.rs"]
mod document_tests;
