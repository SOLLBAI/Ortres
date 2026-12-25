#![allow(dead_code)]
//! The part of Effect's `Schema` that `ServerSettings` (`packages/contracts/src/settings.ts`)
//! uses, over JSON values. A failure is only a failure: no caller reads why.
//!
//! The decoded form is JSON too. It differs from the encoded one where the TypeScript does, with
//! one exception: a `Duration` stays its number of milliseconds.

use ortres_shared::js_text::{is_js_space, js_trim};
use serde_json::{Map, Value};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Decode,
    Encode,
}

pub enum Schema {
    Unknown,
    /// `Schema.String` with checks.
    Text(fn(&str) -> bool),
    /// `TrimmedString` with checks on the trimmed text.
    Trimmed(fn(&str) -> bool),
    Number(fn(f64) -> bool),
    Int(i64, i64),
    /// `Schema.DurationFromMillis`; Effect keeps whole nanoseconds.
    Duration,
    Boolean,
    One,
    Literals(&'static [&'static str]),
    Nullable(Box<Schema>),
    Array(Box<Schema>, fn(&[Value]) -> bool),
    Record(Box<Schema>, Box<Schema>),
    Struct(Struct),
    /// The first member that accepts the value.
    Union(Vec<Schema>),
    /// `ForwardCompatibleNullable`: a value it cannot read is null.
    ForwardCompatibleNullable(Box<Schema>),
    /// `hiddenThreadTags`: entries that are not text are dropped alone.
    KnownTexts,
    /// `ModelSelection`, which also reads the older `provider` key; holds `ModelSelectionWire`.
    ModelSelection(Struct),
    /// `ProviderOptionSelectionsFromLegacyObject`; holds the list it turns into.
    LegacyOptions(Box<Schema>),
    /// `LegacySourceControlWritingStyle`: instructions written as one text.
    LegacyWritingStyle,
    /// `ProviderInstanceEnvironmentVariable`; holds the stored form.
    EnvironmentVariable(Struct, Box<Schema>),
}

pub struct Struct {
    pub fields: Vec<Field>,
    /// `keepUnknownOverrideKeys`: keys the struct does not know are kept.
    pub open: bool,
    pub check: fn(&Map<String, Value>) -> bool,
}

pub enum Presence {
    Required,
    Optional,
    /// `Schema.withDecodingDefault`, in the encoded form.
    Default(Value),
    /// `ForwardCompatibleOptional`: a value it cannot read drops the key.
    ForwardCompatible,
    /// `OmittedWhenNull`: null when missing or unreadable, and absent when encoded.
    OmittedWhenNull,
}

pub struct Field {
    pub name: &'static str,
    pub presence: Presence,
    pub schema: Schema,
}

/// A JSON number as JavaScript holds it, so `1.0` is `1`.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// `isSecretReference`-shaped values are the only objects an environment variable's value holds.
fn is_object(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_object)
}

impl Schema {
    pub fn decode(&self, value: &Value) -> Option<Value> {
        self.walk(value, Direction::Decode)
    }

    pub fn encode(&self, value: &Value) -> Option<Value> {
        self.walk(value, Direction::Encode)
    }

    /// The declared fields, when the schema is a struct.
    pub fn fields(&self) -> &[Field] {
        match self {
            Self::Struct(shape) | Self::ModelSelection(shape) => &shape.fields,
            _ => &[],
        }
    }

    fn walk(&self, value: &Value, to: Direction) -> Option<Value> {
        match self {
            Self::Unknown => Some(value.clone()),
            Self::Text(check) => value.as_str().filter(|text| check(text)).map(Value::from),
            Self::Trimmed(check) => value
                .as_str()
                .map(js_trim)
                .filter(|text| check(text))
                .map(Value::from),
            Self::Number(check) => value.as_f64().filter(|value| check(*value)).map(number),
            Self::Int(minimum, maximum) => {
                let value = value.as_f64()?;
                let whole = value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER;
                (whole && (*minimum..=*maximum).contains(&(value as i64))).then(|| number(value))
            }
            Self::Duration => {
                let value = value.as_f64()?;
                let whole = value.fract() == 0.0;
                Some(number(if whole {
                    value
                } else {
                    (value * 1e6).round() / 1e6
                }))
            }
            Self::Boolean => value.is_boolean().then(|| value.clone()),
            Self::One => (value.as_f64() == Some(1.0)).then(|| Value::from(1)),
            Self::Literals(literals) => value
                .as_str()
                .filter(|text| literals.contains(text))
                .map(Value::from),
            Self::Nullable(schema) => match value {
                Value::Null => Some(Value::Null),
                _ => schema.walk(value, to),
            },
            Self::Array(item, check) => {
                let items: Vec<Value> = value
                    .as_array()?
                    .iter()
                    .map(|value| item.walk(value, to))
                    .collect::<Option<_>>()?;
                check(&items).then_some(Value::Array(items))
            }
            Self::Record(key, item) => {
                let mut out = Map::new();
                for (name, value) in value.as_object()? {
                    let name = key.walk(&Value::from(name.as_str()), to)?;
                    out.insert(name.as_str()?.to_string(), item.walk(value, to)?);
                }
                Some(Value::Object(out))
            }
            Self::Struct(shape) => shape.walk(value, to),
            Self::Union(members) => members.iter().find_map(|member| member.walk(value, to)),
            Self::ForwardCompatibleNullable(schema) => match (to, value) {
                (_, Value::Null) => Some(Value::Null),
                (Direction::Decode, _) => Some(schema.decode(value).unwrap_or(Value::Null)),
                (Direction::Encode, _) => schema.encode(value),
            },
            Self::KnownTexts => {
                let items = value.as_array()?;
                let texts: Vec<Value> = items
                    .iter()
                    .filter(|item| item.is_string())
                    .cloned()
                    .collect();
                let dropped = texts.len() != items.len();
                (to == Direction::Decode || !dropped).then_some(Value::Array(texts))
            }
            Self::ModelSelection(wire) => match to {
                Direction::Encode => wire.walk(value, to),
                Direction::Decode => {
                    let mut raw = value.as_object()?.clone();
                    if !raw.contains_key("instanceId")
                        && let Some(provider) =
                            raw.get("provider").filter(|value| value.is_string())
                    {
                        raw.insert("instanceId".to_string(), provider.clone());
                    }
                    if raw.get("options").is_some_and(Value::is_null) {
                        raw.shift_remove("options");
                    }
                    wire.walk(&Value::Object(raw), to)
                }
            },
            Self::LegacyOptions(selections) => match to {
                Direction::Encode => None,
                Direction::Decode => {
                    let listed = value
                        .as_object()?
                        .iter()
                        .filter_map(|(id, value)| {
                            let id = js_trim(id);
                            let value = match value {
                                Value::String(text) => Value::from(js_trim(text)),
                                Value::Bool(_) => value.clone(),
                                _ => return None,
                            };
                            let blank = id.is_empty() || value.as_str() == Some("");
                            (!blank).then(|| serde_json::json!({ "id": id, "value": value }))
                        })
                        .collect();
                    selections.decode(&Value::Array(listed))
                }
            },
            Self::LegacyWritingStyle => match to {
                Direction::Encode => None,
                Direction::Decode => {
                    let instructions = js_trim(value.as_str()?);
                    let mode = if instructions.is_empty() {
                        "repo_conventions"
                    } else {
                        "custom"
                    };
                    Some(serde_json::json!({
                        "mode": mode,
                        "customInstructions": instructions,
                        "followChangeRequestTemplates": true,
                    }))
                }
            },
            Self::EnvironmentVariable(stored, reference) => match to {
                Direction::Decode => {
                    let mut variable = match stored.walk(value, to)? {
                        Value::Object(variable) => variable,
                        _ => return None,
                    };
                    if let Some(secret) = variable.shift_remove("secret") {
                        variable.insert("value".to_string(), secret);
                        variable.insert("sensitive".to_string(), Value::Bool(true));
                    }
                    Some(Value::Object(variable))
                }
                Direction::Encode => {
                    let mut variable = value.as_object()?.clone();
                    variable.shift_remove("secret");
                    if is_object(variable.get("value")) {
                        let secret = reference.encode(variable.get("value")?)?;
                        variable.insert("value".to_string(), Value::from(""));
                        variable.insert("secret".to_string(), secret);
                    }
                    stored.walk(&Value::Object(variable), to)
                }
            },
        }
    }
}

impl Struct {
    fn walk(&self, value: &Value, to: Direction) -> Option<Value> {
        let object = value.as_object()?;
        let mut out = Map::new();
        for field in &self.fields {
            let value = object.get(field.name);
            let next = match (&field.presence, to, value) {
                (Presence::ForwardCompatible, Direction::Decode, Some(value)) => {
                    field.schema.decode(value)
                }
                (Presence::OmittedWhenNull, Direction::Decode, _) => Some(
                    value
                        .and_then(|value| field.schema.decode(value))
                        .unwrap_or(Value::Null),
                ),
                (Presence::OmittedWhenNull, Direction::Encode, Some(Value::Null)) => None,
                (_, _, Some(value)) => Some(field.schema.walk(value, to)?),
                (Presence::Default(default), Direction::Decode, None) => {
                    Some(field.schema.decode(default)?)
                }
                (Presence::Optional | Presence::ForwardCompatible, _, None) => None,
                (_, _, None) => return None,
            };
            if let Some(next) = next {
                out.insert(field.name.to_string(), next);
            }
        }
        if self.open {
            for (key, value) in object {
                if !self.fields.iter().any(|field| field.name == key) {
                    out.insert(key.clone(), value.clone());
                }
            }
        }
        (self.check)(&out).then_some(Value::Object(out))
    }
}

pub fn longer_than(text: &str, maximum: usize) -> bool {
    text.encode_utf16().count() > maximum
}

/// `/^[first][a-zA-Z0-9_-]*$/` of at most `maximum` characters.
pub fn is_slug(text: &str, maximum: usize, first: fn(char) -> bool) -> bool {
    !longer_than(text, maximum)
        && text.starts_with(first)
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

pub fn has_space(text: &str) -> bool {
    text.contains(is_js_space)
}
