use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

#[test]
fn acp_decode_table_loads_every_decoder() {
    let names = acp_decoders().unwrap();
    for name in [
        "session_update",
        "elicitation_complete",
        "elicitation_request",
        "notice_update",
        "message_mcp_notification",
        "tool_call_content_v1",
        "error_v2",
        "error_v1",
        "response:initialize",
        "response:session/new",
        "response:session/prompt",
        "request:session/request_permission",
        "request:fs/read_text_file",
        "request:terminal/create",
    ] {
        assert!(names.contains(&name), "{name}");
    }
    assert_eq!(
        decode_acp("nope", &json!({})),
        Err(AcpDecodeError::UnknownDecoder("nope".to_owned()))
    );
}

#[test]
fn acp_decode_struct_drops_unknown_keys_and_follows_schema_order() {
    let decoded = decode_client_request(
        "fs/read_text_file",
        &json!({ "limit": 5, "extra": true, "path": "/a", "sessionId": "s" }),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_string(&decoded).unwrap(),
        r#"{"sessionId":"s","path":"/a","limit":5}"#
    );
    assert_eq!(
        decode_client_request("fs/read_text_file", &json!({ "sessionId": "s" })),
        Err(AcpDecodeError::Mismatch(
            "request:fs/read_text_file".to_owned()
        ))
    );
    // `Int` rejects fractions.
    assert!(
        decode_client_request(
            "fs/read_text_file",
            &json!({ "sessionId": "s", "path": "/a", "line": 1.5 })
        )
        .is_err()
    );
}

#[test]
fn acp_decode_session_update_prefers_the_claude_idle_union_member() {
    let decoded = decode_session_update(&json!({
        "sessionId": "s",
        "update": {
            "sessionUpdate": "state_update",
            "state": "idle",
            "stopReason": "end_turn",
            "error": { "code": 1, "message": "m" },
            "ignored": 1
        }
    }))
    .unwrap();
    assert_eq!(
        decoded,
        json!({
            "sessionId": "s",
            "update": {
                "sessionUpdate": "state_update",
                "state": "idle",
                "stopReason": "end_turn",
                "error": { "code": 1, "message": "m" }
            }
        })
    );
}

#[test]
fn acp_decode_json_values_follow_js_key_order() {
    let decoded = decode_session_update(
        &serde_json::from_str(
            r#"{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"},"_meta":{"b":1,"10":2,"2":3.0}}}"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_string(&decoded["update"]["_meta"]).unwrap(),
        r#"{"2":3,"10":2,"b":1}"#
    );
}

#[test]
fn acp_decode_antigravity_initialize_fixture() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../packages/effect-acp/test/fixtures/antigravity-initialize.json"
    ))
    .unwrap();
    let decoded = decode_agent_response("initialize", &fixture).unwrap();
    assert_eq!(decoded["protocolVersion"], json!(2));
}

/// Read through `Debug` in the failure message.
#[allow(dead_code)]
#[derive(Debug)]
struct Mismatch {
    root: String,
    input: String,
    expected: Option<Value>,
    actual: Option<Value>,
}

fn check_cases(cases: &[Value]) {
    let mismatches: Vec<Mismatch> = cases
        .iter()
        .filter_map(|case| {
            let root = case["root"].as_str().unwrap();
            let input = case["input"].as_str().unwrap();
            let expected = case["ok"]
                .as_bool()
                .unwrap()
                .then(|| case["output"].clone());
            let actual = decode_acp(root, &serde_json::from_str(input).unwrap()).ok();
            // Key order counts, so compare the JSON text.
            let same = expected
                .as_ref()
                .map(|value| serde_json::to_string(value).unwrap())
                == actual
                    .as_ref()
                    .map(|value| serde_json::to_string(value).unwrap());
            (!same).then(|| Mismatch {
                root: root.to_owned(),
                input: input.to_owned(),
                expected,
                actual,
            })
        })
        .collect();
    eprintln!(
        "acp_decode parity: {} cases, {} mismatches",
        cases.len(),
        mismatches.len()
    );
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// Cases written by `packages/effect-acp/scripts/rust-acp-decode-parity.ts` with the real
/// Effect Schema decoders.
#[test]
fn acp_decode_matches_effect_schema_cases() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../../../fixtures/acp_decode/cases.json")).unwrap();
    assert!(cases.len() > 300);
    check_cases(&cases);
}

/// A larger run: `ORTRES_ACP_DECODE_CASES=<cases.json> cargo test -p ortres-provider
/// acp_decode_matches_a_parity_file -- --ignored`.
#[test]
#[ignore = "needs a cases file from scripts/rust-acp-decode-parity.ts"]
fn acp_decode_matches_a_parity_file() {
    let path = std::env::var("ORTRES_ACP_DECODE_CASES").unwrap();
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    check_cases(&cases);
}
