#![allow(dead_code)]

//! Port of `apps/server/src/orchestration-v2/runOutput.ts`.

use serde_json::{Map, Value};

/// `OutputSchema = Readonly<Record<string, Schema.Json>>`.
pub type OutputSchema = Map<String, Value>;

pub const MAX_SCHEMA_CHARS: usize = 32_000;

/// `outputInstructions`: appended to the turn's prompt.
pub fn output_instructions(schema: &OutputSchema) -> String {
    let json = serde_json::to_string(schema).unwrap_or_default();
    [
        "A program reads the result of this turn, not a person.",
        "When the work is done, call the `t3_submit_output` tool once with `json` set to JSON text matching this JSON Schema:",
        &json,
        "If you could not finish, still submit, with the fields that say so. A rejected submission names what did not fit: correct it and submit again.",
    ]
    .join("\n")
}

/// `OutputRejection`: why a submission was turned down.
#[derive(Debug)]
pub struct OutputRejection {
    pub problem: String,
    pub cause: Option<Box<dyn std::error::Error + Send + Sync>>,
}

/// `rejectionText`: the problem, then the cause message sliced to 2000 UTF-16 code units.
pub fn rejection_text(rejection: &OutputRejection) -> String {
    let Some(cause) = &rejection.cause else {
        return rejection.problem.clone();
    };
    let message = cause.to_string();
    let mut used = 0usize;
    let mut end = 0usize;
    for (index, character) in message.char_indices() {
        let width = character.len_utf16();
        if used + width > 2000 {
            break;
        }
        used += width;
        end = index + character.len_utf8();
    }
    let prefix = message.get(..end).unwrap_or("");
    format!("{}\n{prefix}", rejection.problem)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn open_schema() -> OutputSchema {
        json!({
            "type": "object",
            "properties": {"verdict": {"type": "string"}},
            "required": ["verdict"]
        })
        .as_object()
        .expect("object schema")
        .clone()
    }

    #[test]
    fn instruction_text_and_schema_constant() {
        assert_eq!(MAX_SCHEMA_CHARS, 32_000);
        assert_eq!(
            output_instructions(&open_schema()),
            concat!(
                "A program reads the result of this turn, not a person.\n",
                "When the work is done, call the `t3_submit_output` tool once with `json` set to JSON text matching this JSON Schema:\n",
                "{\"type\":\"object\",\"properties\":{\"verdict\":{\"type\":\"string\"}},\"required\":[\"verdict\"]}\n",
                "If you could not finish, still submit, with the fields that say so. A rejected submission names what did not fit: correct it and submit again."
            )
        );
    }

    #[test]
    fn rejection_text_without_cause_is_the_problem() {
        let rejection = OutputRejection {
            problem: "`json` is not valid JSON text.".to_string(),
            cause: None,
        };
        assert_eq!(rejection_text(&rejection), "`json` is not valid JSON text.");
    }

    #[test]
    fn rejection_text_includes_a_sliced_cause_message() {
        let rejection = OutputRejection {
            problem: "The result does not match the schema.".to_string(),
            cause: Some(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "verdict: expected a string",
            ))),
        };
        assert_eq!(
            rejection_text(&rejection),
            "The result does not match the schema.\nverdict: expected a string"
        );

        let long = "x".repeat(2001);
        let rejection = OutputRejection {
            problem: "The result does not match the schema.".to_string(),
            cause: Some(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                long,
            ))),
        };
        assert_eq!(
            rejection_text(&rejection),
            format!(
                "The result does not match the schema.\n{}",
                "x".repeat(2000)
            )
        );
    }
}
