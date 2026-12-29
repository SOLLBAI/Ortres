#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use pretty_assertions::assert_eq;
use serde_json::{Map, Value, json};

use super::{
    ClaudeHookCallback, ClaudeLaunchError, ClaudeQueryOptions, build_claude_launch,
    js_property_order,
};
use crate::claude_session::ClaudeControlChannel;

const SCENARIOS: &str = include_str!("../../../fixtures/claude_launch/scenarios.json");
const NODE: &str = include_str!("../../../fixtures/claude_launch/node.ndjson");

fn scenarios() -> Vec<(String, Value)> {
    let scenarios: Vec<Value> = serde_json::from_str(SCENARIOS).expect("scenarios.json");
    scenarios
        .into_iter()
        .map(|scenario| {
            let name = scenario["name"].as_str().expect("name").to_owned();
            (name, scenario["options"].clone())
        })
        .collect()
}

fn node_answers() -> Vec<Value> {
    NODE.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("node.ndjson line"))
        .collect()
}

fn sorted_env(env: &[(String, String)]) -> Value {
    let mut entries = env.to_vec();
    entries.sort();
    Value::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key, Value::String(value)))
            .collect(),
    )
}

fn request_json(fields: &Map<String, Value>) -> String {
    let mut request = Map::new();
    request.insert("subtype".to_owned(), json!("initialize"));
    request.extend(fields.clone());
    serde_json::to_string(&request).expect("request")
}

#[test]
fn launches_like_the_sdk_for_every_scenario() {
    let scenarios = scenarios();
    let answers = node_answers();
    assert_eq!(scenarios.len(), answers.len());
    for ((name, options), node) in scenarios.into_iter().zip(answers) {
        assert_eq!(node["name"], json!(name));
        let options: ClaudeQueryOptions =
            serde_json::from_value(options).unwrap_or_else(|error| panic!("{name}: {error}"));
        let launch = build_claude_launch(&options);
        if let Some(error) = node.get("error") {
            let message = launch
                .map(|_| String::new())
                .unwrap_or_else(|e| e.to_string());
            assert_eq!(json!(message), *error, "{name}");
            continue;
        }
        let launch = launch.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(json!(launch.command), node["command"], "{name} command");
        assert_eq!(json!(launch.args), node["args"], "{name} args");
        assert_eq!(json!(launch.cwd), node["cwd"], "{name} cwd");
        assert_eq!(sorted_env(&launch.env), node["env"], "{name} env");
        assert_eq!(
            json!(request_json(&launch.initialize_fields)),
            node["requestJson"],
            "{name} initialize"
        );
    }
}

#[test]
fn the_control_channel_frames_initialize_like_the_sdk() {
    let mut channel = ClaudeControlChannel::new();
    let (request_id, line) = channel
        .initialize_request(Map::from_iter([("title".to_owned(), json!("t"))]))
        .expect("initialize");
    let prefix = format!(r#"{{"request_id":"{request_id}","type":"control_request","request":"#);
    assert!(line.starts_with(&prefix), "{line}");
    for node in node_answers() {
        if let Some(raw) = node["rawPrefix"].as_str() {
            assert!(raw.starts_with(r#"{"request_id":""#), "{raw}");
            assert!(raw.ends_with(r#"","type":"control_request","#), "{raw}");
        }
    }
}

#[test]
fn numbers_hook_callbacks_in_registration_order() {
    let options: ClaudeQueryOptions = serde_json::from_value(json!({
        "pathToClaudeCodeExecutable": "claude",
        "hooks": {
            "SubagentStart": [{ "hookCount": 1 }],
            "PreToolUse": [],
            "Stop": [{ "hookCount": 0 }, { "hookCount": 2 }]
        }
    }))
    .expect("options");
    let launch = build_claude_launch(&options).expect("launch");
    let callback = |id: &str, event: &str, matcher_index, hook_index| ClaudeHookCallback {
        id: id.to_owned(),
        event: event.to_owned(),
        matcher_index,
        hook_index,
    };
    assert_eq!(
        launch.hook_callbacks,
        vec![
            callback("hook_0", "SubagentStart", 0, 0),
            callback("hook_1", "Stop", 1, 0),
            callback("hook_2", "Stop", 1, 1),
        ]
    );
    assert_eq!(
        launch.initialize_fields["hooks"],
        json!({
            "SubagentStart": [{ "hookCallbackIds": ["hook_0"] }],
            "Stop": [{ "hookCallbackIds": [] }, { "hookCallbackIds": ["hook_1", "hook_2"] }]
        })
    );
}

#[test]
fn orders_extra_args_like_object_entries() {
    let entries = ["b", "10", "a", "2", "01", "4294967295", "4294967294"]
        .into_iter()
        .map(|name| (name.to_owned(), ()))
        .collect();
    let names: Vec<String> = js_property_order(entries)
        .into_iter()
        .map(|(name, ())| name)
        .collect();
    assert_eq!(
        names,
        ["2", "10", "4294967294", "b", "a", "01", "4294967295"]
    );
}

#[test]
fn refuses_settings_numbers_json_stringify_writes_differently() {
    for number in [1e-7, 1.5e20, 1.5e21] {
        let options: ClaudeQueryOptions = serde_json::from_value(json!({
            "pathToClaudeCodeExecutable": "claude",
            "settings": { "n": number }
        }))
        .expect("options");
        assert_eq!(
            build_claude_launch(&options),
            Err(ClaudeLaunchError::UnsupportedSettingsNumber),
            "{number}"
        );
    }
}

#[test]
fn writes_plain_decimal_settings_numbers_like_json_stringify() {
    let options: ClaudeQueryOptions = serde_json::from_value(json!({
        "pathToClaudeCodeExecutable": "claude",
        "settings": { "a": 0.000_015, "b": 123_456.789, "c": 1e15 }
    }))
    .expect("options");
    let launch = build_claude_launch(&options).expect("launch");
    assert_eq!(
        launch.args.last().map(String::as_str),
        Some(r#"{"a":0.000015,"b":123456.789,"c":1000000000000000}"#)
    );
}

#[test]
fn a_script_needs_node_on_its_path() {
    let folder = tempfile::tempdir().expect("folder");
    let launch = |program: &str, path: Option<&std::path::Path>| {
        let options: ClaudeQueryOptions =
            serde_json::from_value(json!({ "pathToClaudeCodeExecutable": program }))
                .expect("options");
        let mut launch = build_claude_launch(&options).expect("launch");
        let path = path.map(|path| ("PATH".to_owned(), path.to_string_lossy().into_owned()));
        launch.env.extend(path);
        launch.with_its_node().map(drop)
    };
    let missing = Err(ClaudeLaunchError::NodeMissing);
    assert_eq!(launch("/x/cli.js", Some(folder.path())), missing);
    assert_eq!(launch("/x/claude", Some(folder.path())), Ok(()));
    assert_eq!(launch("/x/cli.js", None), Ok(()));
}
