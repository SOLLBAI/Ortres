#![allow(dead_code)]

//! The wire schemas of `packages/provider-muse/src/server/protocol.ts` that the adapter decodes.
//! As in Effect Schema, a missing optional field is fine but `null` is not, and fields the schema
//! does not name are dropped.

use serde_json::{Map, Number, Value};

use crate::provider_muse::server_usage_limits::LATEST_DATE_MS;

#[derive(Debug, Clone, Copy)]
pub enum MuseSchema {
    String,
    NonEmptyString,
    Boolean,
    Number(NumberChecks),
    Literals(&'static [&'static str]),
    NullOr(&'static MuseSchema),
    Array(&'static MuseSchema),
    Struct(&'static [Field]),
}

#[derive(Debug, Clone, Copy)]
pub struct NumberChecks {
    int: bool,
    greater_than: f64,
    at_least: f64,
    at_most: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct Field {
    name: &'static str,
    optional: bool,
    schema: MuseSchema,
}

const fn required(name: &'static str, schema: MuseSchema) -> Field {
    Field {
        name,
        optional: false,
        schema,
    }
}

const fn optional(name: &'static str, schema: MuseSchema) -> Field {
    Field {
        name,
        optional: true,
        schema,
    }
}

const ANY_NUMBER: NumberChecks = NumberChecks {
    int: false,
    greater_than: f64::NEG_INFINITY,
    at_least: f64::NEG_INFINITY,
    at_most: f64::INFINITY,
};

const FINITE: MuseSchema = MuseSchema::Number(ANY_NUMBER);
const FINITE_FROM_ZERO: MuseSchema = MuseSchema::Number(NumberChecks {
    at_least: 0.0,
    ..ANY_NUMBER
});
const FINITE_ABOVE_ZERO: MuseSchema = MuseSchema::Number(NumberChecks {
    greater_than: 0.0,
    ..ANY_NUMBER
});
const INT: MuseSchema = MuseSchema::Number(NumberChecks {
    int: true,
    ..ANY_NUMBER
});
const INT_FROM_ZERO: MuseSchema = MuseSchema::Number(NumberChecks {
    int: true,
    at_least: 0.0,
    ..ANY_NUMBER
});
const INT_ABOVE_ZERO: MuseSchema = MuseSchema::Number(NumberChecks {
    int: true,
    greater_than: 0.0,
    ..ANY_NUMBER
});
/// `DateMillis`.
const DATE_MILLIS: MuseSchema = MuseSchema::Number(NumberChecks {
    greater_than: 0.0,
    at_most: LATEST_DATE_MS,
    ..ANY_NUMBER
});
const NULLABLE_STRING: MuseSchema = MuseSchema::NullOr(&MuseSchema::String);

const MUSE_USAGE: MuseSchema = MuseSchema::Struct(&[
    required("inputTokens", INT_FROM_ZERO),
    required("outputTokens", INT_FROM_ZERO),
    required("cachedTokens", INT_FROM_ZERO),
    required("reasoningTokens", INT_FROM_ZERO),
    optional("cacheReadTokens", INT_FROM_ZERO),
    optional("cacheWriteTokens", INT_FROM_ZERO),
]);

pub const MUSE_ITEM: MuseSchema = MuseSchema::Struct(&[
    optional("entryId", MuseSchema::String),
    optional(
        "children",
        MuseSchema::Array(&MuseSchema::Struct(&[
            required("childId", MuseSchema::NonEmptyString),
            required("attempt", INT),
            required("status", MuseSchema::String),
            optional("label", MuseSchema::String),
            optional("terminal", MuseSchema::String),
            optional("durationMs", FINITE),
            optional("failureKind", MuseSchema::String),
            optional("failureReason", MuseSchema::String),
        ])),
    ),
    optional("finalSummary", MuseSchema::String),
    required("itemId", MuseSchema::NonEmptyString),
    required("kind", MuseSchema::NonEmptyString),
    required("revision", INT_ABOVE_ZERO),
    required("status", MuseSchema::NonEmptyString),
    optional("turnId", NULLABLE_STRING),
    optional("text", MuseSchema::String),
    optional("summary", MuseSchema::Array(&MuseSchema::String)),
    optional("tool", MuseSchema::String),
    optional("args", MuseSchema::String),
    optional("visibleOutput", MuseSchema::String),
    optional("truncated", MuseSchema::Boolean),
    optional("failureReason", MuseSchema::String),
    optional("fallbackText", MuseSchema::String),
    optional("commandText", MuseSchema::String),
    optional("exitCode", INT),
    optional("durationMs", FINITE),
    optional("subagentId", MuseSchema::String),
    optional("childSessionId", MuseSchema::String),
    optional("objective", MuseSchema::String),
    optional("role", MuseSchema::String),
    optional("controlStatus", MuseSchema::String),
    optional(
        "result",
        MuseSchema::Struct(&[
            required("summary", MuseSchema::String),
            optional("text", MuseSchema::String),
        ]),
    ),
    optional("usage", MUSE_USAGE),
    optional("outcome", MuseSchema::String),
    optional("trigger", MuseSchema::String),
    optional("reason", MuseSchema::String),
]);

pub const MUSE_SESSION_RESULT: MuseSchema = MuseSchema::Struct(&[
    required(
        "session",
        MuseSchema::Struct(&[
            required("sessionId", MuseSchema::NonEmptyString),
            optional("modelId", NULLABLE_STRING),
            optional("activeTurnId", NULLABLE_STRING),
        ]),
    ),
    optional(
        "history",
        MuseSchema::Struct(&[
            required("items", MuseSchema::NullOr(&MuseSchema::Array(&MUSE_ITEM))),
            optional("noneReason", MuseSchema::String),
            optional(
                "snapshot",
                MuseSchema::NullOr(&MuseSchema::Struct(&[
                    optional("schemaVersion", INT),
                    required(
                        "state",
                        MuseSchema::Struct(&[required("items", MuseSchema::Array(&MUSE_ITEM))]),
                    ),
                ])),
            ),
        ]),
    ),
]);

pub const MUSE_TURN_START_RESULT: MuseSchema =
    MuseSchema::Struct(&[required("turnId", MuseSchema::NonEmptyString)]);

pub const MUSE_APPROVAL: MuseSchema = MuseSchema::Struct(&[
    required("approvalId", MuseSchema::NonEmptyString),
    optional("protectedWrite", MuseSchema::Boolean),
    optional("judgeEscalated", MuseSchema::Boolean),
    required("sessionId", MuseSchema::NonEmptyString),
    optional("turnId", MuseSchema::String),
    optional("itemId", MuseSchema::String),
    optional("toolName", MuseSchema::String),
    optional("rawArgs", MuseSchema::String),
    optional(
        "subagentOrigin",
        MuseSchema::Struct(&[required("subagentId", MuseSchema::NonEmptyString)]),
    ),
    required(
        "currentRequirementId",
        MuseSchema::Struct(&[
            required("approvalId", MuseSchema::NonEmptyString),
            required("sourceIndex", INT),
        ]),
    ),
    required(
        "availableChoices",
        MuseSchema::Array(&MuseSchema::Struct(&[
            required("choiceId", MuseSchema::NonEmptyString),
            required("label", MuseSchema::String),
            required("decision", MuseSchema::NonEmptyString),
            required("scope", MuseSchema::String),
        ])),
    ),
    required(
        "subject",
        MuseSchema::Struct(&[
            required("kind", MuseSchema::String),
            optional("access", MuseSchema::String),
            optional("command", MuseSchema::String),
            optional("path", MuseSchema::String),
            optional("host", MuseSchema::String),
            optional("target", MuseSchema::String),
        ]),
    ),
]);

pub const MUSE_USER_INPUT: MuseSchema = MuseSchema::Struct(&[
    required("userInputId", MuseSchema::NonEmptyString),
    required("sessionId", MuseSchema::NonEmptyString),
    required("turnId", MuseSchema::NonEmptyString),
    required(
        "questions",
        MuseSchema::Array(&MuseSchema::Struct(&[
            required("id", MuseSchema::NonEmptyString),
            required("header", MuseSchema::String),
            required("question", MuseSchema::String),
            required(
                "options",
                MuseSchema::Array(&MuseSchema::Struct(&[
                    required("label", MuseSchema::String),
                    optional("description", MuseSchema::String),
                ])),
            ),
            required(
                "selection",
                MuseSchema::Struct(&[
                    required("mode", MuseSchema::Literals(&["single", "multiple"])),
                    optional("minSelections", INT),
                    optional("maxSelections", INT),
                ]),
            ),
        ])),
    ),
]);

pub const MUSE_TOKEN_USAGE_EVENT: MuseSchema = MuseSchema::Struct(&[
    required("turnId", MuseSchema::NonEmptyString),
    required("promptTokens", INT_FROM_ZERO),
    required("usage", MUSE_USAGE),
]);

pub const MUSE_CONTEXT_USAGE: MuseSchema = MuseSchema::Struct(&[
    required("usedTokens", INT_FROM_ZERO),
    optional("windowTokens", INT_ABOVE_ZERO),
]);

pub const MUSE_TODO_LIST: MuseSchema = MuseSchema::Struct(&[required(
    "items",
    MuseSchema::Array(&MuseSchema::Struct(&[
        required("text", MuseSchema::String),
        required("status", MuseSchema::String),
    ])),
)]);

pub const MUSE_TURN_COMPLETED: MuseSchema = MuseSchema::Struct(&[
    required("turnId", MuseSchema::NonEmptyString),
    required("terminal", MuseSchema::NonEmptyString),
    optional("reason", MuseSchema::String),
    optional(
        "error",
        MuseSchema::Struct(&[
            required("message", MuseSchema::String),
            optional(
                "quota",
                MuseSchema::Struct(&[required("resetsAtMs", FINITE)]),
            ),
        ]),
    ),
    optional("usage", MUSE_USAGE),
]);

pub const MUSE_SUBSCRIPTION_USAGE: MuseSchema = MuseSchema::Struct(&[
    required("observedAtMs", DATE_MILLIS),
    required("tier", MuseSchema::String),
    required(
        "window",
        MuseSchema::Struct(&[
            required("usedPercent", FINITE_FROM_ZERO),
            required("windowDurationMins", FINITE_ABOVE_ZERO),
            required("resetsAtMs", DATE_MILLIS),
        ]),
    ),
    required(
        "weekly",
        MuseSchema::Struct(&[
            required("usedPercent", FINITE_FROM_ZERO),
            required("resetsAtMs", DATE_MILLIS),
        ]),
    ),
]);

pub const MUSE_RETRY_SCHEDULED: MuseSchema = MuseSchema::Struct(&[
    required("turnId", MuseSchema::NonEmptyString),
    required("attempt", INT_ABOVE_ZERO),
    required("nextAttempt", INT_ABOVE_ZERO),
    required("maxAttempts", INT_ABOVE_ZERO),
    optional("reason", MuseSchema::NonEmptyString),
    optional("errorKind", MuseSchema::String),
    optional("httpStatus", INT),
    required("retryDelayMs", FINITE_FROM_ZERO),
    required(
        "sourceRange",
        MuseSchema::Struct(&[required(
            "first",
            MuseSchema::Struct(&[required("id", MuseSchema::NonEmptyString)]),
        )]),
    ),
]);

pub const MUSE_COMPACT_RESULT: MuseSchema = MuseSchema::Struct(&[
    required("status", MuseSchema::String),
    optional("reason", MuseSchema::String),
]);

pub const MUSE_ITEM_EVENT: MuseSchema = MuseSchema::Struct(&[required("item", MUSE_ITEM)]);

pub const MUSE_DELTA: MuseSchema = MuseSchema::Struct(&[
    required("itemId", MuseSchema::NonEmptyString),
    required("delta", MuseSchema::String),
    optional("field", MuseSchema::String),
]);

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

fn decode_number(checks: &NumberChecks, number: &Number) -> Option<Value> {
    let value = number.as_f64()?;
    if value <= checks.greater_than || value < checks.at_least || value > checks.at_most {
        return None;
    }
    if !checks.int {
        return Some(Value::Number(number.clone()));
    }
    // JSON `3.0` is the integer 3 to JavaScript.
    (value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER).then(|| Value::from(value as i64))
}

/// The decoded value, or `None` when it does not match.
pub fn decode_muse(schema: &MuseSchema, value: &Value) -> Option<Value> {
    match schema {
        MuseSchema::String => value.is_string().then(|| value.clone()),
        MuseSchema::NonEmptyString => value
            .as_str()
            .is_some_and(|text| !text.is_empty())
            .then(|| value.clone()),
        MuseSchema::Boolean => value.is_boolean().then(|| value.clone()),
        MuseSchema::Number(checks) => match value {
            Value::Number(number) => decode_number(checks, number),
            _ => None,
        },
        MuseSchema::Literals(literals) => value
            .as_str()
            .is_some_and(|text| literals.contains(&text))
            .then(|| value.clone()),
        MuseSchema::NullOr(schema) => {
            if value.is_null() {
                Some(Value::Null)
            } else {
                decode_muse(schema, value)
            }
        }
        MuseSchema::Array(schema) => value
            .as_array()?
            .iter()
            .map(|entry| decode_muse(schema, entry))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        MuseSchema::Struct(fields) => {
            let record = value.as_object()?;
            let mut decoded = Map::new();
            for field in *fields {
                match record.get(field.name) {
                    Some(value) => {
                        decoded.insert(field.name.to_owned(), decode_muse(&field.schema, value)?);
                    }
                    None if field.optional => {}
                    None => return None,
                }
            }
            Some(Value::Object(decoded))
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn drops_unknown_fields_and_rejects_null_optionals() {
        let item = json!({
            "itemId": "a", "kind": "agentMessage", "revision": 1.0, "status": "completed",
            "turnId": null, "extra": true,
        });
        assert_eq!(
            decode_muse(&MUSE_ITEM, &item),
            Some(json!({
                "itemId": "a", "kind": "agentMessage", "revision": 1, "status": "completed",
                "turnId": null,
            }))
        );
        let mut null_text = item.clone();
        null_text["text"] = Value::Null;
        assert_eq!(decode_muse(&MUSE_ITEM, &null_text), None);
        let mut zero = item;
        zero["revision"] = json!(0);
        assert_eq!(decode_muse(&MUSE_ITEM, &zero), None);
    }
}
