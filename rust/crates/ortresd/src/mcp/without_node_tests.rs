#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;
use crate::mcp::tool_listing::advertised;

async fn schema_of(name: &str) -> Value {
    let tools = advertised().await.unwrap();
    let tool = tools.iter().find(|tool| tool.listed.name == name);
    input_schema(tool.unwrap()).unwrap()
}

fn map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(fields) => fields,
        other => panic!("no arguments: {other}"),
    }
}

/// The messages are what Effect's JSON codec says of schemas like these.
#[test]
fn words_the_first_wrong_argument_as_node_does() {
    let schema = json!({
        "type": "object",
        "properties": {
            "a": {
                "type": "object",
                "properties": { "b": { "type": "integer", "minimum": 1, "maximum": 5 } },
                "required": ["b"],
            },
            "c": { "type": "string", "enum": ["x", "y"] },
            "d": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
            "e": { "type": "boolean" },
            "f": { "type": "integer", "minimum": 0 },
            "g": { "type": "number", "exclusiveMinimum": 0 },
            "h": { "type": "string", "minLength": 2 },
            "i": { "anyOf": [{ "type": "string" }, { "type": "boolean" }] },
            "j": { "type": "string", "pattern": "^#[0-9a-fA-F]{3}$" },
            "k": {
                "type": "object",
                "properties": { "canvas": { "type": "string", "pattern": "^#[0-9a-fA-F]{3}$" } },
            },
        },
    });
    for (arguments, said) in [
        (json!({ "a": {} }), "Missing key\n  at [\"a\"][\"b\"]"),
        (
            json!({ "a": { "b": "1" } }),
            "Expected number\n  at [\"a\"][\"b\"]",
        ),
        (
            json!({ "a": { "b": 1.5 } }),
            "Expected an integer\n  at [\"a\"][\"b\"]",
        ),
        (
            json!({ "a": { "b": 9 } }),
            "Expected a value between 1 and 5\n  at [\"a\"][\"b\"]",
        ),
        (json!({ "a": 3 }), "Expected object | null\n  at [\"a\"]"),
        (json!({ "c": "z" }), "Expected \"x\" | \"y\"\n  at [\"c\"]"),
        (
            json!({ "c": 3 }),
            "Expected \"x\" | \"y\" | null\n  at [\"c\"]",
        ),
        (
            json!({ "d": [] }),
            "Expected a value with a length of at least 1\n  at [\"d\"]",
        ),
        (json!({ "d": "q" }), "Expected array | null\n  at [\"d\"]"),
        (json!({ "d": [1] }), "Expected string\n  at [\"d\"][0]"),
        (json!({ "e": 1 }), "Expected boolean | null\n  at [\"e\"]"),
        (
            json!({ "f": -1 }),
            "Expected a value greater than or equal to 0\n  at [\"f\"]",
        ),
        (
            json!({ "g": 0 }),
            "Expected a value greater than 0\n  at [\"g\"]",
        ),
        (
            json!({ "h": "a" }),
            "Expected a value with a length of at least 2\n  at [\"h\"]",
        ),
        (
            json!({ "i": 3 }),
            "Expected string | boolean | null\n  at [\"i\"]",
        ),
        (
            json!({ "j": "red" }),
            "Expected a string matching the RegExp ^#[0-9a-fA-F]{3}$\n  at [\"j\"]",
        ),
        (
            json!({ "k": { "canvas": "red" } }),
            "Expected a string matching the RegExp ^#[0-9a-fA-F]{3}$\n  at [\"k\"][\"canvas\"]",
        ),
    ] {
        let wrong = invalid_argument(&schema, &map(arguments.clone()));
        assert_eq!(wrong.as_deref(), Some(said), "{arguments}");
    }
    for arguments in [
        json!({}),
        json!({ "a": null, "c": "x", "i": true }),
        json!({ "a": { "b": 5 }, "d": ["q"], "f": 0, "g": 0.5, "h": "ab" }),
        json!({ "j": "#fff", "k": { "canvas": "#101010" } }),
    ] {
        assert_eq!(invalid_argument(&schema, &map(arguments)), None);
    }
}

#[tokio::test]
async fn trims_the_task_and_issue_texts_their_schema_trims() {
    let schema = schema_of("t3_task_create").await;
    let arguments = map(json!({
        "projectId": " p ",
        "title": " Spaced ",
        "description": " keep ",
        "teamId": " t ",
        "assignedAgent": " a ",
        "expectedOutput": " e ",
        "timezone": " z ",
        "dependencies": [" d "],
        "criteria": [{ "label": " c ", "satisfied": false }],
    }));
    let decoded = as_decoded(&schema, &arguments).unwrap();
    assert_eq!(decoded["projectId"], "p");
    assert_eq!(decoded["title"], "Spaced");
    assert_eq!(decoded["description"], " keep ");
    assert_eq!(decoded["teamId"], "t");
    assert_eq!(decoded["assignedAgent"], "a");
    assert_eq!(decoded["expectedOutput"], "e");
    assert_eq!(decoded["timezone"], "z");
    assert_eq!(decoded["dependencies"][0], "d");
    assert_eq!(decoded["criteria"][0]["label"], "c");

    let schema = schema_of("create_issue").await;
    let arguments = map(json!({
        "projectId": " p ",
        "scope": " s ",
        "title": " T ",
        "body": " keep ",
        "labels": [" l "],
        "assignees": [" a "],
    }));
    let decoded = as_decoded(&schema, &arguments).unwrap();
    assert_eq!(decoded["projectId"], "p");
    assert_eq!(decoded["scope"], "s");
    assert_eq!(decoded["title"], "T");
    assert_eq!(decoded["body"], " keep ");
    assert_eq!(decoded["labels"][0], "l");
    assert_eq!(decoded["assignees"][0], "a");
}

#[tokio::test]
async fn names_a_short_search_and_a_wrong_theme_canvas_as_node_does() {
    let short = map(json!({ "query": "x" }));
    assert_eq!(
        invalid_argument(&schema_of("t3_thread_search").await, &short).as_deref(),
        Some("Expected a value with a length of at least 2\n  at [\"query\"]")
    );
    let bad = map(json!({ "limit": -1 }));
    assert_eq!(
        invalid_argument(&schema_of("t3_worktree_list").await, &bad).as_deref(),
        Some("Expected a value greater than or equal to 1\n  at [\"limit\"]")
    );
    let canvas = map(json!({
        "themeId": "mine",
        "theme": { "name": "Mine", "appearance": "dark", "canvas": "red" },
    }));
    assert_eq!(
        invalid_argument(&schema_of("t3_theme_set").await, &canvas).as_deref(),
        Some(
            "Expected a string matching the RegExp ^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$\n  at [\"theme\"][\"canvas\"]"
        )
    );
}

#[tokio::test]
async fn asks_for_what_a_kind_requires() {
    let schema = schema_of("schedule_task").await;
    let mut arguments = json!({ "schedule": { "type": "interval" } });
    let required = schema["required"].as_array();
    for name in required.into_iter().flatten().filter_map(Value::as_str) {
        if name != "schedule" {
            arguments[name] = json!("x");
        }
    }
    assert_eq!(
        invalid_argument(&schema, &map(arguments)).as_deref(),
        Some("Missing key\n  at [\"schedule\"][\"everyMs\"]")
    );
}

#[tokio::test]
async fn decodes_arguments_as_the_codec_does() {
    let schema = schema_of("html_render").await;
    let sent = map(json!({ "title": "T", "height": 3, "html": null }));
    let decoded = as_decoded(&schema, &sent).unwrap();
    assert_eq!(Value::Object(decoded), json!({ "title": "T", "height": 3 }));
    // A required argument is not left out, and what changes nothing is not tried again.
    let sent = map(json!({ "title": "T", "height": null }));
    assert_eq!(as_decoded(&schema, &sent), None);

    let schema = schema_of("t3_queue").await;
    let sent = map(json!({ "threadId": " t ", "beforeRunId": null }));
    let decoded = as_decoded(&schema, &sent).unwrap();
    assert_eq!(
        Value::Object(decoded),
        json!({ "threadId": "t", "beforeRunId": null })
    );
}

#[test]
fn answers_the_requests_about_what_this_server_does_not_have() {
    let ask = |method: &str, params: Value| {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        request_answer(body.to_string().as_bytes())
    };
    assert_eq!(
        ask("logging/setLevel", json!({ "level": "debug" })),
        Ok("{}")
    );
    for (method, params, code, message) in [
        (
            "logging/setLevel",
            json!({ "level": "loud" }),
            INVALID_PARAMS,
            "Invalid method parameters",
        ),
        (
            "resources/read",
            json!({ "uri": "a://b" }),
            RESOURCE_NOT_FOUND,
            "Resource 'a://b' not found",
        ),
        (
            "resources/subscribe",
            json!({ "uri": "a://b" }),
            METHOD_NOT_FOUND,
            "Resource subscriptions are not supported",
        ),
        (
            "prompts/get",
            json!({ "name": "none" }),
            INVALID_PARAMS,
            "Prompt 'none' not found",
        ),
        (
            "skills/list",
            json!({}),
            METHOD_NOT_FOUND,
            "Method not found: skills/list",
        ),
    ] {
        assert_eq!(ask(method, params), Err((code, message.to_owned())));
    }
    assert_eq!(ask("ping", json!({})), Ok("{}"));
    let refusal = body_refusal(None, b"[]");
    assert_eq!(refusal.status, StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_str(&refusal.body).unwrap();
    assert_eq!(body["error"]["code"], INVALID_REQUEST);
    let refusal = body_refusal(None, br#"{"jsonrpc":"2.0","id":"a","method":"initialize"}"#);
    assert_eq!(refusal.status, StatusCode::OK);
    assert_eq!(
        refusal.body,
        "{\"jsonrpc\":\"2.0\",\"id\":\"a\",\"error\":{\"code\":-32602,\"message\":\"Invalid method parameters\"}}\n"
    );
}

#[test]
fn initialize_with_an_id_answers_invalid_parameters_with_a_newline() {
    let refusal = body_refusal(
        None,
        br#"{"jsonrpc":"2.0","id":"open","method":"initialize","params":{}}"#,
    );
    assert_eq!(refusal.status, StatusCode::OK);
    assert_eq!(
        refusal.body,
        "{\"jsonrpc\":\"2.0\",\"id\":\"open\",\"error\":{\"code\":-32602,\"message\":\"Invalid method parameters\"}}\n"
    );
    assert!(!refusal.protocol_version);
}

#[test]
fn initialize_without_an_id_is_accepted_with_no_body() {
    let refusal = body_refusal(
        None,
        br#"{"jsonrpc":"2.0","method":"initialize","params":{}}"#,
    );
    assert_eq!(refusal.status, StatusCode::ACCEPTED);
    assert_eq!(refusal.body, "");
    assert!(!refusal.protocol_version);
}

#[test]
fn a_valid_request_with_a_fractional_id_is_answered() {
    let refusal = body_refusal(
        Some(PROTOCOL_VERSION),
        br#"{"jsonrpc":"2.0","id":1.50,"method":"ping"}"#,
    );
    assert_eq!(refusal.status, StatusCode::OK);
    assert_eq!(
        refusal.body,
        "{\"jsonrpc\":\"2.0\",\"id\":1.5,\"result\":{}}\n"
    );
    assert!(refusal.protocol_version);
}

#[test]
fn a_notification_gets_no_answer() {
    for body in [
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1.5}}"#,
    ] {
        let refusal = body_refusal(Some(PROTOCOL_VERSION), body.as_bytes());
        assert_eq!(refusal.status, StatusCode::ACCEPTED, "{body}");
        assert_eq!(refusal.body, "", "{body}");
        assert!(refusal.protocol_version, "{body}");
    }
}

#[test]
fn a_request_it_cannot_answer_here_is_not_told_that_its_parameters_are_wrong() {
    let body = br#"{"jsonrpc":"2.0","id":1.5,"method":"tools/list"}"#;
    let refusal = body_refusal(Some(PROTOCOL_VERSION), body);
    assert_eq!(refusal.status, StatusCode::BAD_REQUEST);
    assert!(
        refusal.body.contains("cannot read this MCP request"),
        "{}",
        refusal.body
    );
}

#[test]
fn a_stateless_version_header_without_metadata_is_refused() {
    let refusal = body_refusal(
        Some("2026-07-28"),
        br#"{"jsonrpc":"2.0","id":25,"method":"tools/list"}"#,
    );
    assert_eq!(refusal.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        refusal.body,
        "{\"jsonrpc\":\"2.0\",\"id\":25,\"error\":{\"code\":-32602,\"message\":\"Required request metadata is missing\"}}"
    );
    assert!(!refusal.protocol_version);
}

#[test]
fn an_unsupported_version_header_is_refused_before_the_body_is_parsed() {
    let refusal = body_refusal(Some("2020-01-01"), b"{");
    assert_eq!(refusal.status, StatusCode::BAD_REQUEST);
    assert_eq!(
        refusal.body,
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32022,\"message\":\"Unsupported protocol version '2020-01-01'\",\"data\":{\"supported\":[\"2025-06-18\",\"2026-07-28\"],\"requested\":\"2020-01-01\"}}}"
    );
    assert!(!refusal.protocol_version);
}
