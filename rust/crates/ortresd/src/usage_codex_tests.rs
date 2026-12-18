use super::*;
use crate::usage_claude::tests::numbers_as_f64;
use pretty_assertions::assert_eq;
use serde_json::json;

const GOLDEN: &str = include_str!("../../../fixtures/golden/usage.codexTranscript/node.ndjson");
const SCENARIO: &str = include_str!("../../../fixtures/golden/usage.codexTranscript/scenario.json");

/// A record as Node's `JSON.stringify` writes it.
fn record_json(record: &UsageRecord) -> Value {
    let mut map = Map::new();
    map.insert("provider".into(), json!(record.provider));
    map.insert("timestampMs".into(), json!(record.timestamp_ms));
    map.insert("model".into(), json!(record.model));
    map.insert("sessionId".into(), json!(record.session_id));
    map.insert(
        "totals".into(),
        json!({
            "uncachedInputTokens": record.totals.uncached_input_tokens,
            "cachedInputTokens": record.totals.cached_input_tokens,
            "cacheCreationTokens": record.totals.cache_creation_tokens,
            "outputTokens": record.totals.output_tokens,
            "reasoningTokens": record.totals.reasoning_tokens,
        }),
    );
    map.insert("reportedCostUsd".into(), json!(record.reported_cost_usd));
    map.insert(
        "speed".into(),
        json!(match record.speed {
            UsageSpeed::Standard => "standard",
            UsageSpeed::Fast => "fast",
            UsageSpeed::Ultrafast => "ultrafast",
        }),
    );
    if let Some(turn_id) = &record.unresolved_service_tier_turn_id {
        map.insert("unresolvedServiceTierTurnId".into(), json!(turn_id));
    }
    map.insert("dedupeKey".into(), json!(record.dedupe_key));
    Value::Object(map)
}

fn records_json(records: &[UsageRecord]) -> Value {
    numbers_as_f64(&Value::Array(records.iter().map(record_json).collect()))
}

fn golden(step: &str) -> Vec<Value> {
    GOLDEN
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("golden line"))
        .filter(|entry| entry["step"] == step)
        .collect()
}

/// `rust/fixtures/golden/usage.codexTranscript`: each scenario's lines through one scan state,
/// as Node's real `parseCodexLine` read them.
#[test]
fn codex_lines_match_node() {
    let scenario: Value = serde_json::from_str(SCENARIO).expect("scenario");
    let entries = golden("lines");
    assert_eq!(
        entries.len(),
        scenario["scenarios"].as_object().unwrap().len()
    );
    for entry in entries {
        let name = entry["name"].as_str().unwrap();
        let lines = scenario["scenarios"][name].as_array().unwrap();
        let mut state = CodexScanState::default();
        let mut records = Vec::new();
        for line in lines {
            let parsed = parse_codex_line(line.as_str().unwrap(), &mut state)
                .unwrap_or_else(|| panic!("{name}: Rust handed back {line}"));
            records.push(records_json(&parsed));
        }
        assert_eq!(
            Value::Array(records),
            numbers_as_f64(&entry["records"]),
            "{name}"
        );
        assert_eq!(
            numbers_as_f64(&json!(state.malformed_timestamps())),
            numbers_as_f64(&entry["malformedRecords"]),
            "{name}"
        );
    }
}

/// The same rollouts as files through `readTranscriptRecords(…, codexUsageFormat)`, with and
/// without a final newline (an unterminated tail parses against a copy of the state).
#[test]
fn codex_files_match_node() {
    let scenario: Value = serde_json::from_str(SCENARIO).expect("scenario");
    let dir = tempfile::tempdir().expect("temp dir");
    let entries = golden("read");
    assert_eq!(entries.len(), scenario["files"].as_object().unwrap().len());
    for entry in entries {
        let name = entry["path"].as_str().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, scenario["files"][name].as_str().unwrap()).expect("write");
        let read =
            crate::usage_transcript::read_codex_transcript_records(path.to_str().unwrap(), None)
                .unwrap_or_else(|| panic!("{name}: Rust handed back"))
                .expect("readable");
        let actual = json!({
            "records": records_json(&read.result.records),
            "tailRecords": records_json(&read.result.tail_records),
            "malformedRecords": numbers_as_f64(&json!(read.malformed_records)),
            "resumeOffset": read.result.position.resume_offset,
            "guardLength": read.result.position.guard_length,
            "guardHash": read.result.position.guard_hash,
        });
        assert_eq!(
            numbers_as_f64(&actual),
            numbers_as_f64(&entry["result"]),
            "{name}"
        );
    }
}

#[test]
fn missing_and_compressed_files() {
    let dir = tempfile::tempdir().expect("temp dir");
    let missing = dir.path().join("missing.jsonl");
    assert_eq!(
        crate::usage_transcript::read_codex_transcript_records(missing.to_str().unwrap(), None),
        Some(None)
    );
    let compressed = dir.path().join("rollout.jsonl.zst");
    std::fs::write(&compressed, b"").expect("write");
    assert_eq!(
        crate::usage_transcript::read_codex_transcript_records(compressed.to_str().unwrap(), None),
        None
    );
}

/// What Rust cannot tell Node's reading of goes back to Node.
#[test]
fn hands_back_unsafe_numbers_and_unread_json() {
    let mut state = CodexScanState {
        model: "gpt-5-fake".into(),
        ..CodexScanState::default()
    };
    let big = r#"{"timestamp":"2026-01-01T00:00:00.000Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":9007199254740992,"output_tokens":1}}}}"#;
    assert_eq!(parse_codex_line(big, &mut state), None);
    let sum = r#"{"timestamp":"2026-01-01T00:00:00.000Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":9007199254740991,"output_tokens":1}}}}"#;
    assert_eq!(parse_codex_line(sum, &mut state), None);
    let surrogate = r#"{"timestamp":"2026-01-01T00:00:00.000Z","type":"session_meta","payload":{"id":"\ud800"}}"#;
    assert_eq!(parse_codex_line(surrogate, &mut state), None);
    assert_eq!(parse_codex_line("{broken", &mut state), Some(Vec::new()));
}

#[test]
fn directories_follow_resolve_codex_home_layout() {
    let home = if cfg!(windows) {
        r"C:\home\fake"
    } else {
        "/home/fake"
    };
    let abs = |unix: &str| {
        if cfg!(windows) {
            format!("C:{}", unix.replace('/', "\\"))
        } else {
            unix.to_owned()
        }
    };
    let config = |setup_mode: &str, home_path: &str| CodexDirectoryConfig {
        setup_mode: setup_mode.into(),
        home_path: home_path.into(),
    };
    assert_eq!(codex_usage_directories(None, None, home), Some(vec![]));
    assert_eq!(
        codex_usage_directories(Some(&config("", "")), None, home),
        Some(vec![abs("/home/fake/.codex/sessions")])
    );
    assert_eq!(
        codex_usage_directories(Some(&config("", " \t")), Some("  "), home),
        Some(vec![abs("/home/fake/.codex/sessions")])
    );
    // An unmanaged instance with no home of its own takes the trimmed CODEX_HOME.
    let env_home = format!(" {} ", abs("/srv/codex"));
    assert_eq!(
        codex_usage_directories(Some(&config("", "")), Some(&env_home), home),
        Some(vec![abs("/srv/codex/sessions")])
    );
    // A managed one, or one with its own home, does not.
    assert_eq!(
        codex_usage_directories(Some(&config("managed", "")), Some(&env_home), home),
        Some(vec![abs("/home/fake/.codex/sessions")])
    );
    assert_eq!(
        codex_usage_directories(Some(&config("", "~/alt")), Some(&env_home), home),
        Some(vec![abs("/home/fake/alt/sessions")])
    );
    assert_eq!(
        codex_usage_directories(Some(&config("", &abs("/x/../codex/"))), None, home),
        Some(vec![abs("/codex/sessions")])
    );
    // A relative home resolves against the process cwd: Node's.
    assert_eq!(
        codex_usage_directories(Some(&config("", "relative")), None, home),
        None
    );
}

const RESUME_GOLDEN: &str = include_str!("../../../fixtures/golden/usage.codexResume/node.ndjson");

fn position_json(
    position: &crate::usage_transcript::TranscriptParsePosition,
    state: &Value,
) -> Value {
    json!({
        "resumeOffset": position.resume_offset,
        "guardLength": position.guard_length,
        "guardHash": position.guard_hash,
        "state": state,
    })
}

/// `rust/fixtures/golden/usage.codexResume`: a rollout read cold up to a cut, then read whole
/// resuming from the saved position (state included), as Node's real `readTranscriptRecords`
/// did; plus a rewritten prefix and saved states that are null, rejected or carry an extra key.
#[test]
fn codex_resume_matches_node() {
    use crate::usage_transcript::{CodexParsePosition, read_codex_transcript_records};
    let scenario: Value = serde_json::from_str(SCENARIO).expect("scenario");
    let dir = tempfile::tempdir().expect("temp dir");
    let mut checked = 0;
    for line in RESUME_GOLDEN.lines() {
        let entry: Value = serde_json::from_str(line).expect("golden line");
        let name = entry["path"].as_str().or(entry["name"].as_str()).unwrap();
        let cut = usize::try_from(entry["cut"].as_u64().unwrap()).unwrap();
        let variant = entry["variant"].as_str().unwrap();
        let bytes = scenario["files"][name].as_str().unwrap().as_bytes();
        let path = dir.path().join(name);
        let path_text = path.to_str().unwrap();
        std::fs::write(&path, &bytes[..cut]).expect("write");
        let first = read_codex_transcript_records(path_text, None)
            .unwrap_or_else(|| panic!("{name}@{cut}: handed back"))
            .expect("readable");
        if variant == "grown" {
            assert_eq!(
                numbers_as_f64(&position_json(&first.result.position, &first.state)),
                numbers_as_f64(&entry["first"]),
                "{name}@{cut}: first read"
            );
        }
        let mut resume = CodexParsePosition {
            position: first.result.position,
            state: first.state.clone(),
        };
        let mut full = bytes.to_vec();
        match variant {
            "grown" => {}
            "rewritten" => full[0] = b'x',
            "null-state" => resume.state = Value::Null,
            "bad-state" => resume.state["speed"] = json!("warp"),
            "extra-key" => resume.state["extra"] = json!(1),
            other => panic!("unknown variant {other}"),
        }
        std::fs::write(&path, &full).expect("write");
        let read = read_codex_transcript_records(path_text, Some(&resume))
            .unwrap_or_else(|| panic!("{name}@{cut} {variant}: handed back"))
            .expect("readable");
        let actual = json!({
            "records": records_json(&read.result.records),
            "tailRecords": records_json(&read.result.tail_records),
            "malformedRecords": json!(read.malformed_records),
            "position": position_json(&read.result.position, &read.state),
            "resumed": read.result.resumed,
        });
        assert_eq!(
            numbers_as_f64(&actual),
            numbers_as_f64(&entry["result"]),
            "{name}@{cut} {variant}"
        );
        checked += 1;
    }
    assert_eq!(checked, RESUME_GOLDEN.lines().count());
    assert!(checked > 100);
}

#[test]
fn codex_state_decode_hands_back_what_rust_cannot_hold() {
    let state = CodexScanState::default().encode();
    assert_eq!(
        CodexScanState::decode(&state),
        Some(Some(CodexScanState::default()))
    );
    let mut fraction = state.clone();
    fraction["forkCopyAnchorMs"] = json!(1.5);
    assert_eq!(CodexScanState::decode(&fraction), None);
    let mut unsafe_count = state.clone();
    unsafe_count["malformedRecords"] = json!(9_007_199_254_740_993_u64);
    assert_eq!(CodexScanState::decode(&unsafe_count), None);
    let mut negative = state.clone();
    negative["malformedRecords"] = json!(-1);
    assert_eq!(CodexScanState::decode(&negative), Some(None));
    let mut missing = state;
    missing.as_object_mut().unwrap().remove("turnId");
    assert_eq!(CodexScanState::decode(&missing), Some(None));
    assert_eq!(CodexScanState::decode(&json!([])), Some(None));
}
