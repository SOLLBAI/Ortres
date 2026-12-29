#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use pretty_assertions::assert_eq;
use serde_json::{Map, Value, json};

use super::{
    ClaudeHookCallback, ClaudeLaunchError, ClaudeQueryOptions, build_claude_launch,
    js_property_order, node_of_script, node_of_shim,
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
        launch.with_its_node(program).map(drop)
    };
    let missing = Err(ClaudeLaunchError::NodeMissing);
    assert_eq!(launch("/x/cli.js", Some(folder.path())), missing);
    assert_eq!(launch("/x/claude", Some(folder.path())), Ok(()));
    assert_eq!(launch("/x/cli.js", None), Ok(()));
}

#[test]
fn the_first_line_says_whether_a_program_runs_in_node() {
    let folder = tempfile::tempdir().expect("folder");
    let program = folder.path().join("claude");
    let node_of = |content: &[u8]| {
        std::fs::write(&program, content).expect("program");
        node_of_script(&program.to_string_lossy())
    };
    for (content, node) in [
        ("#!/usr/bin/env node\nstart()", Some("node")),
        ("#!/usr/bin/env -S node --no-warnings\r\n", Some("node")),
        ("#! /usr/bin/env -S A=1 nodejs", Some("nodejs")),
        ("#!/opt/node/bin/node\n", Some("/opt/node/bin/node")),
        ("#!/bin/sh\nexec node cli.js", None),
        ("#!/usr/bin/env bun\n", None),
        ("#!/usr/bin/env\nnode", None),
        ("#!", None),
        ("node", None),
        ("", None),
    ] {
        assert_eq!(node_of(content.as_bytes()).as_deref(), node, "{content}");
    }
    assert_eq!(node_of(b"\x7fELF\x02\x01\n#!/usr/bin/env node"), None);
    let far = format!("#!/bin/{}/node", "x".repeat(300));
    assert_eq!(node_of(far.as_bytes()), None);
    assert_eq!(node_of_script(&folder.path().to_string_lossy()), None);
}

#[cfg(unix)]
#[test]
fn a_program_that_starts_node_itself_needs_it_too() {
    use std::os::unix::fs::PermissionsExt as _;

    let folder = tempfile::tempdir().expect("folder");
    let write = |name: &str, content: &str| {
        let path = folder.path().join(name);
        std::fs::write(&path, content).expect("program");
        let executable = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&path, executable).expect("permissions");
        path.to_string_lossy().into_owned()
    };
    let launch = |program: &str| {
        let options: ClaudeQueryOptions =
            serde_json::from_value(json!({ "pathToClaudeCodeExecutable": program }))
                .expect("options");
        let mut launch = build_claude_launch(&options).expect("launch");
        let path = folder.path().to_string_lossy().into_owned();
        launch.env.push(("PATH".to_owned(), path));
        // As under a scope, whose wrapper is the command.
        launch.command = "systemd-run".to_owned();
        launch.with_its_node(program).map(drop)
    };
    let missing = Err(ClaudeLaunchError::NodeMissing);
    let node = folder.path().join("own-node").join("node");
    let own = write("own", &format!("#!{}\n", node.display()));
    assert_eq!(launch(&own), missing);
    write("claude", "#!/usr/bin/env node\n");
    assert_eq!(launch("claude"), missing);
    let native = write("native", "\u{7f}ELF");
    assert_eq!(launch(&native), Ok(()));
}

#[test]
fn a_shim_that_npm_writes_on_windows_runs_in_node() {
    let folder = tempfile::tempdir().expect("folder");
    let node_of = |name: &str, content: &str| {
        let shim = folder.path().join(name);
        std::fs::write(&shim, content).expect("shim");
        node_of_shim(&shim.to_string_lossy())
    };
    let script = "IF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n) ELSE (\r\n  SET \"_prog=node\"\r\n)\r\n";
    let native = "\"%dp0%\\node_modules\\codex\\codex.exe\" %*\r\n";
    assert_eq!(node_of("codex.cmd", script).as_deref(), Some("node"));
    assert_eq!(node_of("codex.CMD", script).as_deref(), Some("node"));
    assert_eq!(node_of("native.cmd", native), None);
    assert_eq!(node_of("codex", script), None);
    std::fs::write(folder.path().join("node.exe"), "").expect("node");
    assert_eq!(node_of("codex.cmd", script), None);
}

#[test]
fn a_shell_or_pnpm_shim_runs_in_node_unless_it_finds_another() {
    let folder = tempfile::tempdir().expect("folder");
    let node_of = |name: &str, content: &str| {
        let shim = folder.path().join(name);
        std::fs::write(&shim, content).expect("shim");
        node_of_shim(&shim.to_string_lossy())
    };
    let batch = "@SETLOCAL\r\n@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \"%~dp0\\..\\codex\\bin\\codex.js\" %*\r\n) ELSE (\r\n  @SET PATHEXT=%PATHEXT:;.JS;=;%\r\n  node  \"%~dp0\\..\\codex\\bin\\codex.js\" %*\r\n)\r\n";
    let shell = format!(
        "#!/bin/sh\n{}if [ -x \"$basedir/node\" ]; then\n  exec \"$basedir/node\"  \"$basedir/codex.js\" \"$@\"\nelse\n  exec node  \"$basedir/codex.js\" \"$@\"\nfi\n",
        "# As long as what pnpm writes before it.\n".repeat(110),
    );
    assert_eq!(node_of("codex.cmd", batch).as_deref(), Some("node"));
    assert_eq!(node_of("codex", &shell).as_deref(), Some("node"));
    // One of the user's own can set the PATH first.
    let own = "#!/bin/sh\n. \"$HOME/.nvm/nvm.sh\"\nexec node cli.js\n";
    assert_eq!(node_of("own", own), None);
    let native = "#!/bin/sh\nexec \"$basedir/../codex/codex\"   \"$@\"\n";
    assert_eq!(node_of("native", native), None);
    for beside in ["node", "node.exe"] {
        std::fs::write(folder.path().join(beside), "").expect("node");
    }
    assert_eq!(node_of("codex.cmd", batch), None);
    assert_eq!(node_of("codex", &shell), None);
}
