//! `rust/fixtures/golden/usage.transcriptDrivers`: Node's real Grok, Pi, Omp and Muse usage
//! formats on synthetic lines, and the Grok, Pi and Omp readers' `directories`.
use super::*;
use crate::usage_claude::tests::numbers_as_f64;
use crate::usage_pi::{PiEnvironment, PiScanState, parse_pi_line, pi_usage_directories};
use pretty_assertions::assert_eq;
use serde_json::{Map, json};

const GOLDEN: &str = include_str!("../../../fixtures/golden/usage.transcriptDrivers/node.ndjson");

fn record_json(record: &UsageRecord) -> Value {
    let mut map = Map::new();
    map.insert("provider".into(), json!(record.provider));
    map.insert("timestampMs".into(), json!(record.timestamp_ms));
    map.insert("model".into(), json!(record.model));
    if let Some(rate_model) = &record.rate_model {
        map.insert("rateModel".into(), json!(rate_model));
    }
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
    map.insert("speed".into(), json!("standard"));
    map.insert("dedupeKey".into(), json!(record.dedupe_key));
    Value::Object(map)
}

fn entries(step: &str) -> Vec<Value> {
    GOLDEN
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("golden line"))
        .filter(|entry| entry["step"] == step)
        .collect()
}

#[test]
fn lines_match_node() {
    let mut states: std::collections::HashMap<String, PiScanState> = Default::default();
    let lines = entries("line");
    assert!(lines.len() > 60);
    for entry in lines {
        let provider = entry["provider"].as_str().unwrap();
        let line = entry["line"].as_str().unwrap();
        let state = states.entry(provider.to_owned()).or_default();
        let records = match provider {
            "grok" => crate::usage_grok::parse_grok_line(line),
            "muse" => crate::usage_muse::parse_muse_line(line),
            _ => parse_pi_line(provider, line, state),
        }
        .unwrap_or_else(|| panic!("{provider}: Rust handed back {line}"));
        let actual: Vec<Value> = records.iter().map(record_json).collect();
        assert_eq!(
            numbers_as_f64(&Value::Array(actual)),
            numbers_as_f64(&entry["records"]),
            "{provider}: {line}"
        );
        if let Some(expected) = entry.get("state") {
            assert_eq!(
                json!({ "sessionId": state.session_id }),
                *expected,
                "{line}"
            );
        }
    }
}

#[test]
fn directories_match_node() {
    let root = tempfile::tempdir().expect("temp dir");
    let root_text = root.path().to_str().unwrap().to_owned();
    let home = root.path().join("home");
    let home_text = home.to_str().unwrap().to_owned();
    let fill = |value: &Value| {
        value
            .as_str()
            .map(|text| text.replace("<root>", &root_text))
    };
    let unfill = |dir: &str| match dir.strip_prefix(&root_text) {
        Some(rest) => format!("<root>{}", rest.replace('\\', "/")),
        None => dir.to_owned(),
    };
    for entry in entries("directories") {
        let env = &entry["env"];
        let expected: Vec<String> = entry["dirs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|dir| dir["dir"].as_str().unwrap().to_owned())
            .collect();
        match entry["provider"].as_str().unwrap() {
            "grok" => {
                let grok_home = fill(&env["GROK_HOME"]);
                let dir =
                    grok_usage_directories(grok_home.as_deref(), &home_text).expect("answered");
                assert_eq!(vec![unfill(&dir)], expected, "{env}");
                assert!(
                    entry["dirs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|dir| dir["fileName"] == GROK_USAGE_FILE_NAME)
                );
            }
            provider => {
                let (user_profile, session_dir, agent_dir) = (
                    fill(&env["USERPROFILE"]),
                    fill(&env["PI_CODING_AGENT_SESSION_DIR"]),
                    fill(&env["PI_CODING_AGENT_DIR"]),
                );
                // The goldens were recorded on Windows, where Node's home is USERPROFILE;
                // on POSIX the same home comes from HOME.
                let environment = PiEnvironment {
                    home: if cfg!(windows) {
                        None
                    } else {
                        user_profile.as_deref()
                    },
                    user_profile: user_profile.as_deref(),
                    session_dir: session_dir.as_deref(),
                    agent_dir: agent_dir.as_deref(),
                };
                let segments = if provider == "pi" {
                    [".pi", "agent"]
                } else {
                    [".omp", "agent"]
                };
                let launch_args = entry["config"]["launchArgs"].as_str();
                let dirs = pi_usage_directories(launch_args, &environment, &home_text, segments);
                if launch_args.is_some_and(|args| !args.is_empty()) {
                    // Launch arguments go to Node.
                    assert_eq!(dirs, None);
                    continue;
                }
                let dirs: Vec<String> = dirs
                    .expect("answered")
                    .iter()
                    .map(|dir| unfill(dir))
                    .collect();
                assert_eq!(dirs, expected, "{provider} {env}");
            }
        }
    }
}

#[test]
fn hands_back_what_rust_cannot_hold() {
    let grok = |usage: &str, meta: &str| {
        parse_grok_line(&format!(
            r#"{{"params":{{"sessionId":"s","_meta":{meta},"update":{{"sessionUpdate":"turn_completed","usage":{usage}}}}}}}"#
        ))
    };
    assert_eq!(
        grok(r#"{"inputTokens":1}"#, r#"{"agentTimestampMs":1.5}"#),
        None
    );
    assert_eq!(
        grok(
            r#"{"inputTokens":9007199254740993}"#,
            r#"{"agentTimestampMs":1}"#
        ),
        None
    );
    assert_eq!(
        grok(
            r#"{"inputTokens":1,"modelUsage":{"7":{"inputTokens":1}}}"#,
            r#"{"agentTimestampMs":1}"#
        ),
        None
    );
    assert_eq!(
        grok(
            r#"{"inputTokens":1,"modelUsage":[{"inputTokens":1}]}"#,
            r#"{"agentTimestampMs":1}"#
        ),
        None
    );
    let mut state = PiScanState::default();
    assert_eq!(
        parse_pi_line(
            "pi",
            r#"{"type":"compaction","id":"c","timestamp":"Jan 1 2026","usage":{"input":1}}"#,
            &mut state
        ),
        None
    );
    assert_eq!(crate::usage_pi::pi_rate_model("openai/gpt/x"), "gpt/x");
    assert_eq!(crate::usage_pi::pi_rate_model("plain"), "plain");
}

/// Each provider's golden lines written as one file read as Node's stateful loop reads them:
/// the same records, the Pi session carried across lines, and a resume picking up the state.
#[test]
fn files_read_like_their_lines() {
    use crate::usage_transcript::{
        GROK_FORMAT, MUSE_FORMAT, read_pi_transcript_records, read_transcript_records,
    };
    let dir = tempfile::tempdir().expect("temp dir");
    for provider in ["grok", "muse", "pi", "omp"] {
        let lines: Vec<Value> = entries("line")
            .into_iter()
            .filter(|entry| entry["provider"] == provider)
            .collect();
        let content: String = lines
            .iter()
            .map(|entry| format!("{}\n", entry["line"].as_str().unwrap()))
            .collect();
        let expected: Vec<Value> = lines
            .iter()
            .flat_map(|entry| entry["records"].as_array().unwrap().clone())
            .collect();
        let path = dir.path().join(format!("{provider}.jsonl"));
        std::fs::write(&path, &content).unwrap();
        let path = path.to_str().unwrap();
        let records = match provider {
            "grok" => {
                read_transcript_records(path, &GROK_FORMAT, None)
                    .unwrap()
                    .unwrap()
                    .records
            }
            "muse" => {
                read_transcript_records(path, &MUSE_FORMAT, None)
                    .unwrap()
                    .unwrap()
                    .records
            }
            _ => {
                let read = read_pi_transcript_records(path, provider, None)
                    .unwrap()
                    .unwrap();
                assert_eq!(read.state.session_id, "pi-sess-3");
                // Resuming from the end with a saved session id reads nothing new.
                let resumed = read_pi_transcript_records(
                    path,
                    provider,
                    Some((&read.result.position, read.state.clone())),
                )
                .unwrap()
                .unwrap();
                assert!(resumed.result.resumed && resumed.result.records.is_empty());
                read.result.records
            }
        };
        let actual: Vec<Value> = records.iter().map(record_json).collect();
        assert_eq!(
            numbers_as_f64(&Value::Array(actual)),
            numbers_as_f64(&Value::Array(expected)),
            "{provider}"
        );
    }
}
