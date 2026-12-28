use serde_json::{Map, Value};

use super::document::Document;
use super::explain::fits_type;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Null,
    String,
    Number,
    Integer,
    Boolean,
    Object,
    Array,
}

impl Kind {
    /// The types of a schema that names none but has keywords of one.
    const EVERY: [Self; 6] = [
        Self::Null,
        Self::String,
        Self::Number,
        Self::Boolean,
        Self::Object,
        Self::Array,
    ];

    fn parse(name: &Value) -> Option<Self> {
        Some(match name.as_str()? {
            "null" => Self::Null,
            "string" => Self::String,
            "number" => Self::Number,
            "integer" => Self::Integer,
            "boolean" => Self::Boolean,
            "object" => Self::Object,
            "array" => Self::Array,
            _ => return None,
        })
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::String => "string",
            Self::Number | Self::Integer => "number",
            Self::Boolean => "boolean",
            Self::Object => "object",
            Self::Array => "array",
        }
    }

    /// Whether a value is of this type, before any check: `1.5` is of `integer`'s type.
    pub(super) fn is_type_of(self, value: &Value) -> bool {
        match self {
            Self::Null => value.is_null(),
            Self::String => value.is_string(),
            Self::Number | Self::Integer => value.is_number(),
            Self::Boolean => value.is_boolean(),
            Self::Object => value.is_object(),
            Self::Array => value.is_array(),
        }
    }
}

const TYPE_KEYWORDS: [&str; 20] = [
    "minLength",
    "maxLength",
    "pattern",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "properties",
    "required",
    "additionalProperties",
    "patternProperties",
    "propertyNames",
    "minProperties",
    "maxProperties",
    "items",
    "prefixItems",
    "minItems",
    "maxItems",
    "uniqueItems",
];

/// The types a schema's own keywords apply to, or `None` when they constrain nothing.
pub(super) fn kinds(schema: &Map<String, Value>) -> Option<Vec<Kind>> {
    let named = schema.get("type");
    if let Some(Value::Array(names)) = named
        && let Some(kinds) = names.iter().map(Kind::parse).collect()
    {
        return Some(kinds);
    }
    if let Some(kind) = named.and_then(Kind::parse) {
        return Some(vec![kind]);
    }
    (TYPE_KEYWORDS.iter().any(|key| schema.contains_key(*key))).then(|| Kind::EVERY.to_vec())
}

/// `{ not: {} }` and `false` take no value.
pub(super) fn is_never(schema: &Value) -> bool {
    let not = schema.get("not").and_then(Value::as_object);
    schema == &Value::Bool(false) || not.is_some_and(Map::is_empty)
}

pub(super) fn array<'a>(schema: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    schema
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub(super) fn properties(schema: &Map<String, Value>) -> Option<&Map<String, Value>> {
    schema.get("properties").and_then(Value::as_object)
}

pub(super) fn required(schema: &Map<String, Value>) -> impl Iterator<Item = &str> {
    array(schema, "required").iter().filter_map(Value::as_str)
}

pub(super) fn is_closed(schema: &Map<String, Value>) -> bool {
    schema.get("additionalProperties").is_some_and(is_never)
}

/// Whether a required property can have no value, so the object can have none either.
fn requires_the_impossible(schema: &Map<String, Value>) -> bool {
    required(schema).any(
        |name| match properties(schema).and_then(|own| own.get(name)) {
            Some(property) => is_never(property),
            None => is_closed(schema),
        },
    )
}

/// One level of a schema, with its references followed.
pub(super) enum Shape<'a> {
    Any,
    Never,
    Literal(&'a Value),
    Typed(Kind, &'a Map<String, Value>),
    Named(String, Box<Self>),
    Union { members: Vec<Self>, one_of: bool },
    All(Vec<Self>),
}

impl<'a> Shape<'a> {
    fn union(mut members: Vec<Self>) -> Self {
        match members.len() {
            0 => Self::Never,
            1 => members.remove(0),
            _ => Self::Union {
                members,
                one_of: false,
            },
        }
    }

    fn own_keywords(schema: &'a Map<String, Value>) -> Self {
        let kinds = kinds(schema);
        let constant = schema.get("const");
        let options = schema.get("enum").and_then(Value::as_array);
        if constant.is_none() && options.is_none() {
            let Some(kinds) = kinds else {
                return Self::Any;
            };
            let typed = |kind| {
                if kind == Kind::Object && requires_the_impossible(schema) {
                    Self::Never
                } else {
                    Self::Typed(kind, schema)
                }
            };
            return Self::union(kinds.into_iter().map(typed).collect());
        }
        let options = options.map(|options| options.iter().collect::<Vec<_>>());
        let literals = match (constant, options) {
            (Some(constant), Some(options)) if !options.contains(&constant) => vec![],
            (Some(constant), _) => vec![constant],
            (None, options) => options.unwrap_or_default(),
        };
        let fits = |literal: &&Value| {
            (kinds.as_ref())
                .is_none_or(|kinds| kinds.iter().any(|kind| fits_type(*kind, schema, literal)))
        };
        Self::union(
            literals
                .into_iter()
                .filter(fits)
                .map(Self::Literal)
                .collect(),
        )
    }

    pub(super) fn new(document: &Document<'a>, schema: &'a Value) -> Self {
        if is_never(schema) {
            return Self::Never;
        }
        let Value::Object(schema) = schema else {
            return Self::Any;
        };
        let own = Self::own_keywords(schema);
        let mut parts = Vec::new();
        let reference = schema.get("$ref").and_then(Value::as_str);
        if let Some(definition) = reference.and_then(|name| document.definition(name)) {
            let target = Self::new(document, definition.schema);
            parts.push(match (&own, target) {
                (Self::Any, Self::Named(_, target)) => Self::Named(definition.key, target),
                (Self::Any, target) => Self::Named(definition.key, Box::new(target)),
                (_, target) => target,
            });
        }
        parts.push(own);
        let member = |member| Self::new(document, member);
        parts.extend(array(schema, "allOf").iter().map(member));
        for key in ["anyOf", "oneOf"] {
            if schema.get(key).is_some_and(Value::is_array) {
                parts.push(Self::Union {
                    members: array(schema, key).iter().map(member).collect(),
                    one_of: key == "oneOf",
                });
            }
        }
        parts.retain(|part| !matches!(part, Self::Any));
        match parts.len() {
            0 => Self::Any,
            1 => parts.remove(0),
            _ => Self::All(parts),
        }
    }

    /// The schema without the name of its definition.
    pub(super) fn body(&self) -> &Self {
        match self {
            Self::Named(_, body) => body,
            other => other,
        }
    }
}
