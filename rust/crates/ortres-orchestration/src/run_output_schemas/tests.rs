#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::JsonOutputSchemas;
use crate::orchestrator::OutputSchemas;
use crate::run_output::rejection_text;

fn answer(schema: &Value, json: &str) -> Value {
    match JsonOutputSchemas.check_output(schema, json) {
        Ok(value) => {
            assert_eq!(value, serde_json::from_str::<Value>(json).unwrap());
            json!("accepted")
        }
        Err(rejection) => json!(rejection_text(&rejection)),
    }
}

/// Where the answer is another one than Node's: the case, the submission, and the answer here.
const DIFFERENCES: &[(&str, Option<&str>, &str)] = &[
    // `serde_json` reads no number beyond a double, and no lone surrogate.
    ("integer", Some("1e400"), NOT_JSON),
    ("number", Some("1e400"), NOT_JSON),
    // Effect repeats the properties of the object in each alternative.
    (
        "required alternatives",
        Some(r#"{"a":1}"#),
        "The result does not match the schema.\nExpected string\n  at [\"a\"]",
    ),
    // Node overflows its stack when it checks a value.
    ("circular alias", None, "unusable"),
    // The library still knows this keyword of older drafts, which Node ignores.
    (
        "dependencies",
        Some(r#"{"a":1}"#),
        "The result does not match the schema.\n\"b\" is a required property",
    ),
    // Effect does not expand overlapping alternatives.
    ("two unions", None, "usable"),
    // Node ignores a keyword whose value is not valid JSON Schema.
    ("wrong type name", None, "unusable"),
    ("bad minLength", None, "unusable"),
    ("negative minLength", None, "unusable"),
    ("fractional minLength", None, "unusable"),
    ("bad properties", None, "unusable"),
    ("bad required", None, "unusable"),
    ("bad property schema", None, "unusable"),
    ("empty anyOf", None, "unusable"),
    ("non-ascii", Some(r#"{"é":"\ud800"}"#), NOT_JSON),
    ("choices beside anyOf", None, "usable"),
    // Effect merges the parts of `allOf` into one object, and only says that it is impossible.
    (
        "allOf with closed",
        Some(r#"{"b":"x"}"#),
        "The result does not match the schema.\nExpected no excess property\n  at [\"b\"]",
    ),
    (
        "allOf with closed",
        Some(r#"{"a":"x"}"#),
        "The result does not match the schema.\nMissing key\n  at [\"b\"]",
    ),
    (
        "allOf with optional closed",
        Some(r#"{"b":"x"}"#),
        "The result does not match the schema.\nExpected no excess property\n  at [\"b\"]",
    ),
    ("alias through anyOf", None, "unusable"),
];
const NOT_JSON: &str = "`json` is not valid JSON text.";

#[test]
fn schemas_and_submissions_are_answered_as_node_answers_them() {
    let cases = include_str!("../../../../fixtures/run_output_schemas/node.json");
    let cases: Vec<Value> = serde_json::from_str(cases).unwrap();
    let mut differences = Vec::new();
    for case in &cases {
        let name = case["name"].as_str().unwrap();
        let schema = &case["schema"];
        let usable = JsonOutputSchemas.compile(schema);
        if json!(usable) != case["usable"] {
            let answer = if usable { "usable" } else { "unusable" };
            differences.push((name, None, answer.to_owned()));
            continue;
        }
        for result in case["results"].as_array().into_iter().flatten() {
            let json = result["json"].as_str().unwrap();
            let answer = answer(schema, json);
            let node = if result["accepted"] == true {
                &json!("accepted")
            } else {
                &result["text"]
            };
            if answer != *node {
                differences.push((name, Some(json), answer.as_str().unwrap().to_owned()));
            }
        }
    }
    let known: Vec<_> = (DIFFERENCES.iter())
        .map(|(name, json, answer)| (*name, *json, (*answer).to_owned()))
        .collect();
    assert_eq!(differences, known);
}

/// `a closed schema turns down a key it does not name, and an open one keeps it`.
#[test]
fn a_closed_schema_turns_down_a_key_it_does_not_name_and_an_open_one_keeps_it() {
    let mut schema = json!({
        "type": "object",
        "properties": {"verdict": {"type": "string"}},
        "required": ["verdict"],
    });
    let extra = r#"{"verdict":"merge","note":"kept"}"#;
    let kept = JsonOutputSchemas.check_output(&schema, extra).unwrap();
    assert_eq!(kept, json!({"verdict": "merge", "note": "kept"}));
    schema["additionalProperties"] = json!(false);
    assert!(JsonOutputSchemas.check_output(&schema, extra).is_err());
    let exact = r#"{"verdict":"merge"}"#;
    assert!(JsonOutputSchemas.check_output(&schema, exact).is_ok());
}

/// Behind the check of `usable`, the library itself has no way to fetch a schema.
#[test]
fn the_library_cannot_fetch_a_schema() {
    let file = std::env::temp_dir().join(format!("ortres-schema-{}.json", std::process::id()));
    std::fs::write(&file, r#"{"type":"string"}"#).unwrap();
    let path = file.to_str().unwrap().replace('\\', "/");
    for reference in [
        format!("file:///{}", path.trim_start_matches('/')),
        "https://example.com/schema.json".to_owned(),
        "schema.json".to_owned(),
    ] {
        assert!(super::validator(&json!({"$ref": reference})).is_none());
    }
    std::fs::remove_file(file).unwrap();
}
