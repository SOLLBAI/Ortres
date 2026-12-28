//! The schema half of `apps/server/src/orchestration-v2/runOutput.ts`: which JSON Schemas a run may
//! declare, and whether a submitted result fits one.
//!
//! Node imports the schema into an Effect schema, which takes less than JSON Schema does. `usable`
//! refuses what that import refuses, `jsonschema` decides whether a value fits, and `explain` says
//! what does not in Effect's words, because the agent reads them to correct its submission.

use jsonschema::{Draft, Validator};
use serde_json::{Map, Value};

use crate::orchestrator::OutputSchemas;
use crate::run_output::OutputRejection;

mod document;
mod explain;
mod shape;
#[cfg(test)]
mod tests;
mod usable;

use document::Document;

/// `compile` and `checkOutput`.
pub struct JsonOutputSchemas;

fn validator(schema: &Value) -> Option<Validator> {
    let mut schema = schema.clone();
    // Node reads every schema as Draft 2020-12, whatever dialect it names.
    schema.as_object_mut()?.shift_remove("$schema");
    jsonschema::options()
        .with_draft(Draft::Draft202012)
        .should_validate_formats(false)
        .offline()
        .build(&schema)
        .ok()
}

/// Whether `value` fits a schema of one keyword.
fn holds(keyword: &str, argument: &Value, value: &Value) -> bool {
    let schema = Value::Object(Map::from_iter([(keyword.to_owned(), argument.clone())]));
    validator(&schema).is_some_and(|validator| validator.is_valid(value))
}

fn compiled(schema: &Value) -> Option<(Document<'_>, Validator)> {
    let document = Document::new(schema)?;
    if !usable::usable(&document) {
        return None;
    }
    Some((document, validator(schema)?))
}

fn rejected(problem: &str, cause: Option<String>) -> OutputRejection {
    OutputRejection {
        problem: problem.to_owned(),
        cause: cause.map(Into::into),
    }
}

impl OutputSchemas for JsonOutputSchemas {
    fn compile(&self, schema: &Value) -> bool {
        compiled(schema).is_some()
    }

    fn check_output(&self, schema: &Value, json: &str) -> Result<Value, OutputRejection> {
        let value: Value = serde_json::from_str(json)
            .map_err(|_| rejected("`json` is not valid JSON text.", None))?;
        let (document, validator) = compiled(schema)
            .ok_or_else(|| rejected("The output schema is not a usable JSON Schema.", None))?;
        let mut problems = explain::explain(&document, &value);
        if problems.is_empty() {
            problems.extend(validator.iter_errors(&value).map(|error| error.to_string()));
        }
        if problems.is_empty() {
            return Ok(value);
        }
        let cause = problems.join("\n");
        Err(rejected(
            "The result does not match the schema.",
            Some(cause),
        ))
    }
}
