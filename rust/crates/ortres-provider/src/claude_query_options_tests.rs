#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use crate::claude_launch::ClaudeQueryOptions;
use pretty_assertions::assert_eq;
use std::path::PathBuf;

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/claude_query_options")
}

#[test]
fn builds_the_options_node_builds_for_every_scenario() {
    let scenarios: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(fixture_dir().join("scenarios.json")).unwrap(),
    )
    .unwrap();
    let golden = std::fs::read_to_string(fixture_dir().join("node.ndjson")).unwrap();
    let lines: Vec<Value> = golden
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(scenarios.len(), lines.len());
    for (scenario, expected) in scenarios.iter().zip(&lines) {
        let name = scenario["name"].as_str().unwrap();
        assert_eq!(expected["name"], name);
        let input: ClaudeQueryOptionsInput =
            serde_json::from_value(scenario["input"].clone()).unwrap();
        let compiled: CompiledClaudeSelection =
            serde_json::from_value(expected["compiled"].clone()).unwrap();
        let options = make_claude_query_options(&input, &compiled).expect(name);
        // Key order included.
        assert_eq!(
            serde_json::to_string_pretty(&options).unwrap(),
            serde_json::to_string_pretty(&expected["options"]).unwrap(),
            "{name}"
        );
        // The launch half reads the same object.
        serde_json::from_value::<ClaudeQueryOptions>(options).expect(name);
    }
}

fn input(launch_args: &str) -> ClaudeQueryOptionsInput {
    ClaudeQueryOptionsInput {
        native_thread_id: "thread".into(),
        settings: Some(ClaudeInstanceSettings {
            launch_args: launch_args.into(),
            ..ClaudeInstanceSettings::default()
        }),
        ..ClaudeQueryOptionsInput::default()
    }
}

fn compiled() -> CompiledClaudeSelection {
    CompiledClaudeSelection {
        api_model_id: "model".into(),
        ..CompiledClaudeSelection::default()
    }
}

#[test]
fn reads_repeated_directory_flags_like_the_claude_cli() {
    let args = Some("--add-dir a b --chrome c --add-dir=d -- --add-dir e");
    assert_eq!(claude_launch_arg_directories(args), ["a", "b", "d"]);
    let plugins = Some(
        "--plugin-dir p1 --plugin-dir=p2 --append-system-prompt --plugin-dir --plugin-dir p3 -- --plugin-dir p4",
    );
    // `--append-system-prompt` takes the next token even though it starts with `--`.
    assert_eq!(
        claude_launch_arg_plugin_directories(plugins),
        ["p1", "p2", "p3"]
    );
    assert!(claude_launch_arg_directories(None).is_empty());
}

#[test]
fn pins_a_custom_model_named_like_an_alias() {
    let selection = CompiledClaudeSelection {
        api_model_id: "opus".into(),
        pinned_alias: Some("opus".into()),
        ..compiled()
    };
    let options = make_claude_query_options(&input(""), &selection).unwrap();
    assert_eq!(
        options["settings"],
        json!({ "env": { "ANTHROPIC_DEFAULT_OPUS_MODEL": "opus" }, "showThinkingSummaries": true })
    );
}

#[test]
fn hands_back_what_javascript_would_store_differently() {
    assert!(make_claude_query_options(&input("--__proto__ x"), &compiled()).is_none());
    let mut window = input("");
    window.settings.as_mut().unwrap().auto_compact_window = "1e5".into();
    assert!(make_claude_query_options(&window, &compiled()).is_none());
    let mut env = input("");
    env.tool_search_override = Some("true".into());
    env.sdk_settings = Some(json!({ "env": "text" }));
    assert!(make_claude_query_options(&env, &compiled()).is_none());
    // Array-index flags are ordered first, as in a JavaScript object.
    let options = make_claude_query_options(&input("--b 1 --10 x --2 y"), &compiled()).unwrap();
    assert_eq!(
        options["extraArgs"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["2", "10", "b", "thinking-display"]
    );
}

/// `claudeRuntimeQueryPolicyForRuntimePolicy`, against Node over a grid of runtime policies and
/// bypass availabilities (`rust/fixtures/claude_query_options/runtime_query_policy.mts`).
#[test]
fn runtime_query_policies_match_node() {
    let golden =
        std::fs::read_to_string(fixture_dir().join("runtime_query_policy.ndjson")).unwrap();
    let mut cases = 0;
    for line in golden.lines().filter(|line| !line.trim().is_empty()) {
        let case: Value = serde_json::from_str(line).unwrap();
        let availability = case
            .get("availability")
            .map(|availability| ClaudeBypassAvailability {
                bypass_disabled: availability["bypassDisabled"] == true,
                auto_disabled: availability["autoDisabled"] == true,
            })
            .unwrap_or_default();
        let policy =
            claude_runtime_query_policy_for_runtime_policy(&case["runtimePolicy"], availability)
                .unwrap();
        assert_eq!(policy.to_json(), case["output"], "{line}");
        cases += 1;
    }
    assert_eq!(cases, 768);
}

#[test]
fn an_unknown_runtime_mode_has_no_policy() {
    assert_eq!(
        claude_runtime_query_policy_for_runtime_policy(
            &json!({ "interactionMode": "default", "runtimeMode": "other" }),
            ClaudeBypassAvailability::default(),
        ),
        None
    );
}
