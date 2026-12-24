#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The cases of `apps/server/src/provider/KiroProvider.test.ts`. Its `kiroAgentDescriptor` case is
//! in `kiro_cli`.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use pretty_assertions::assert_eq;

use super::*;
use crate::kiro_cli::kiro_default_model_id;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireScript, answer, outbound, wire_input,
};
use crate::provider_core::server_driver_snapshot_test_support::{
    CHECKED_AT, Launch, Launches, recorded, recording_spawner,
};

const SIGNED_IN: &str = "{\"accountType\":\"SocialGitHub\"}\n";
const VERSION: (&str, &str, i64) = ("--version", "kiro-cli 2.27.0\n", 0);
const WHOAMI: &str = "whoami --format json";
const LIST_MODELS: &str = "chat --list-models --format json";

/// Kiro's CLI, answering by arguments; without a script its ACP engine does not start.
fn kiro_cli(
    outputs: &[(&str, &str, i64)],
    template: Option<WireScript>,
) -> (KiroProbeServices, Launches) {
    let outputs: Vec<(String, String, i64)> = outputs
        .iter()
        .map(|(args, stdout, code)| ((*args).to_owned(), (*stdout).to_owned(), *code))
        .collect();
    let (spawn_and_collect, launches) = recording_spawner(move |launch: &Launch| {
        let args = launch.args.join(" ");
        outputs
            .iter()
            .find(|(expected, _, _)| *expected == args)
            .map_or((String::new(), 127), |(_, stdout, code)| {
                (stdout.clone(), *code)
            })
    });
    let services = KiroProbeServices {
        commands: ProbeCommands {
            spawn_and_collect,
            sleep: Arc::new(|_| std::future::pending().boxed()),
        },
        session_runtime: Arc::new(move |options| {
            assert_eq!(options.spawn.command, "kiro-cli");
            assert_eq!(options.cwd, "/server");
            assert_eq!(options.client_info.name, "t3-code-provider-probe");
            assert_eq!(options.client_info.version, "0.0.0");
            let runtime = match &template {
                Some(script) => Ok(script.runtime(wire_input()) as AcpRuntimeRef),
                None => Err(AcpError::invalid_params("kiro-cli did not start")),
            };
            std::future::ready(runtime).boxed()
        }),
        working_directory: "/server".to_owned(),
    };
    (services, launches)
}

fn enabled_settings() -> KiroSettings {
    KiroSettings {
        enabled: true,
        ..KiroSettings::default()
    }
}

async fn check(outputs: &[(&str, &str, i64)]) -> (Value, Vec<String>) {
    let (services, launches) = kiro_cli(outputs, None);
    let snapshot =
        check_kiro_provider_status(&services, &enabled_settings(), &HashMap::new(), CHECKED_AT)
            .await;
    let invoked = recorded(&launches)
        .iter()
        .map(|launch| launch.args.join(" "))
        .collect();
    (Value::Object(snapshot), invoked)
}

fn models_of(snapshot: &Value) -> Vec<Value> {
    snapshot["models"].as_array().unwrap().clone()
}

fn rows(snapshot: &Value) -> Vec<Value> {
    models_of(snapshot)
        .iter()
        .map(|model| json!([model["slug"], model["name"], model["isDefault"] == true]))
        .collect()
}

// KiroProvider.test.ts:136 "gives `kiro-cli --version` 10 s when it $label"
#[tokio::test]
async fn gives_the_version_probe_ten_seconds() {
    for (answers_after, status, version, message) in [
        (Some(6), "ready", json!("2.27.0"), Value::Null),
        (
            None,
            "error",
            Value::Null,
            json!("Failed to run `kiro-cli --version`."),
        ),
    ] {
        let (mut services, _) = kiro_cli(
            &[
                VERSION,
                (WHOAMI, "{\"accountType\":\"ApiKey\",\"email\":null}\n", 0),
            ],
            None,
        );
        let answer = Arc::clone(&services.commands.spawn_and_collect);
        services.commands.spawn_and_collect = Arc::new(move |command, args, env, cwd| {
            let version = args == ["--version"];
            let output = answer(command, args, env, cwd);
            if version && answers_after.is_none() {
                return Box::pin(std::future::pending());
            }
            output
        });
        // Ten seconds pass for the version probe unless the CLI answers first.
        services.commands.sleep = Arc::new(move |bound| {
            assert_eq!(bound, Duration::from_secs(10));
            if answers_after.is_some_and(|seconds| Duration::from_secs(seconds) < bound) {
                std::future::pending().boxed()
            } else {
                std::future::ready(()).boxed()
            }
        });
        let snapshot =
            check_kiro_provider_status(&services, &enabled_settings(), &HashMap::new(), CHECKED_AT)
                .await;
        let snapshot = Value::Object(snapshot);
        assert_eq!(snapshot["status"], status);
        assert_eq!(snapshot["version"], version);
        assert_eq!(snapshot["message"], message);
        assert_eq!(snapshot["installed"], true);
    }
}

// KiroProvider.test.ts:165 "reports a CLI whose version probe exits nonzero as failing to run"
#[tokio::test]
async fn reports_a_cli_whose_version_probe_exits_nonzero_as_failing_to_run() {
    let (snapshot, invoked) = check(&[("--version", "kiro-cli 2.27.0\n", 1)]).await;
    assert_eq!(snapshot["status"], "error");
    assert_eq!(snapshot["installed"], true);
    assert_eq!(
        snapshot["message"],
        "Kiro CLI is installed but failed to run."
    );
    // A broken CLI is not asked for its sign-in.
    assert_eq!(invoked, ["--version"]);
}

// KiroProvider.test.ts:179 "asks for kiro-cli login when Kiro is signed out"
#[tokio::test]
async fn asks_for_kiro_cli_login_when_kiro_is_signed_out() {
    let (snapshot, _) = check(&[VERSION, (WHOAMI, "{\"account\":null}\n", 1)]).await;
    assert_eq!(snapshot["status"], "error");
    assert_eq!(snapshot["version"], "2.27.0");
    assert_eq!(snapshot["auth"]["status"], "unauthenticated");
    assert!(
        snapshot["message"]
            .as_str()
            .unwrap()
            .contains("kiro-cli login")
    );
}

// KiroProvider.test.ts:192 "is ready once Kiro reports a signed-in account"
#[tokio::test]
async fn is_ready_once_kiro_reports_a_signed_in_account() {
    let (snapshot, _) = check(&[
        VERSION,
        (WHOAMI, "{\"accountType\":\"ApiKey\",\"email\":null}\n", 0),
    ])
    .await;
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot["auth"]["status"], "authenticated");
    // The version advisory is what the compatibility check and update UI read.
    assert_eq!(snapshot["versionAdvisory"]["currentVersion"], "2.27.0");
    assert_eq!(snapshot["versionAdvisory"]["canUpdate"], false);
    assert_eq!(snapshot["showInteractionModeToggle"], false);
    assert_eq!(snapshot["slashCommands"], json!([compact_slash_command()]));
}

fn kiro_model_list(default_model: &str) -> String {
    json!({
        "models": [
            { "model_name": "auto", "model_id": "auto", "description": "Models chosen by task" },
            { "model_name": "claude-sonnet-4.5", "model_id": "claude-sonnet-4.5" },
            { "model_name": "claude-haiku-4.5", "model_id": "claude-haiku-4.5" },
        ],
        "default_model": default_model,
    })
    .to_string()
}

// KiroProvider.test.ts:216 "lists the signed-in account's models with auto as the Kiro default"
#[tokio::test]
async fn lists_the_signed_in_accounts_models_with_auto_as_the_kiro_default() {
    let list = kiro_model_list("auto");
    let (snapshot, _) = check(&[VERSION, (WHOAMI, SIGNED_IN, 0), (LIST_MODELS, &list, 0)]).await;
    assert_eq!(
        rows(&snapshot),
        [
            json!(["default", "auto", true]),
            json!(["claude-sonnet-4.5", "claude-sonnet-4.5", false]),
            json!(["claude-haiku-4.5", "claude-haiku-4.5", false]),
        ]
    );
}

// KiroProvider.test.ts:234 "names Kiro default after the model Kiro's list names as its default"
#[tokio::test]
async fn names_kiro_default_after_the_model_kiros_list_names_as_its_default() {
    let list = kiro_model_list("claude-sonnet-4.5");
    let (listed, _) = check(&[VERSION, (WHOAMI, SIGNED_IN, 0), (LIST_MODELS, &list, 0)]).await;
    assert_eq!(
        rows(&listed),
        [
            json!(["auto", "auto", false]),
            json!(["default", "claude-sonnet-4.5", true]),
            json!(["claude-haiku-4.5", "claude-haiku-4.5", false]),
        ]
    );
    assert_eq!(
        kiro_default_model_id(&models_of(&listed)),
        "claude-sonnet-4.5"
    );
    // An unparsable list keeps the built-in entry, which falls back to `auto`.
    let (unlisted, _) = check(&[
        VERSION,
        (WHOAMI, SIGNED_IN, 0),
        (LIST_MODELS, "not json\n", 0),
    ])
    .await;
    assert_eq!(unlisted["models"][0]["name"], "Kiro default");
    assert_eq!(kiro_default_model_id(&models_of(&unlisted)), "auto");
}

// KiroProvider.test.ts:269 "lists Kiro default even when Kiro's model list leaves its default out"
#[tokio::test]
async fn lists_kiro_default_even_when_kiros_model_list_leaves_its_default_out() {
    let list = json!({ "models": [{ "model_id": "claude-sonnet-4.5" }] }).to_string();
    let (snapshot, _) = check(&[VERSION, (WHOAMI, SIGNED_IN, 0), (LIST_MODELS, &list, 0)]).await;
    assert_eq!(
        rows(&snapshot),
        [
            json!(["default", "Kiro default", true]),
            json!(["claude-sonnet-4.5", "claude-sonnet-4.5", false]),
        ]
    );
    assert_eq!(kiro_default_model_id(&models_of(&snapshot)), "auto");
}

// KiroProvider.test.ts:306 "offers each model only the reasoning levels Kiro takes for it"
#[tokio::test]
async fn offers_each_model_only_the_reasoning_levels_kiro_takes_for_it() {
    let models: Vec<Value> = [
        "auto",
        "claude-fable-5.1",
        "claude-opus-5.5",
        "claude-opus-4.6",
        "kimi-k3",
        "claude-sonnet-4.5",
    ]
    .iter()
    .map(|id| json!({ "model_name": id, "model_id": id }))
    .collect();
    let list = json!({ "models": models, "default_model": "auto" }).to_string();
    let (snapshot, _) = check(&[VERSION, (WHOAMI, SIGNED_IN, 0), (LIST_MODELS, &list, 0)]).await;
    let reasoning: Vec<Value> = models_of(&snapshot)
        .iter()
        .map(|model| {
            let descriptors = model["capabilities"]["optionDescriptors"]
                .as_array()
                .unwrap();
            let Some(select) = descriptors
                .iter()
                .find(|descriptor| descriptor["id"] == "reasoningEffort")
            else {
                return json!([model["slug"], descriptors.len()]);
            };
            let ids = |only_default: bool| -> Vec<Value> {
                select["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|choice| !only_default || choice["isDefault"] == true)
                    .map(|choice| choice["id"].clone())
                    .collect()
            };
            json!([
                model["slug"],
                select["label"],
                ids(false),
                ids(true),
                select["currentValue"]
            ])
        })
        .collect();
    let all = ["low", "medium", "high", "xhigh", "max"];
    assert_eq!(
        reasoning,
        [
            // Kiro default and models without effort get no Reasoning select.
            json!(["default", 0]),
            json!(["claude-fable-5.1", "Reasoning", all, ["high"], "high"]),
            json!(["claude-opus-5.5", "Reasoning", all, ["medium"], "medium"]),
            // Opus 4.6 has no xhigh, and Kiro runs it at high by default.
            json!([
                "claude-opus-4.6",
                "Reasoning",
                ["low", "medium", "high", "max"],
                ["high"],
                "high"
            ]),
            // Kimi K3 skips medium and runs at max by default.
            json!([
                "kimi-k3",
                "Reasoning",
                ["low", "high", "max"],
                ["max"],
                "max"
            ]),
            json!(["claude-sonnet-4.5", 0]),
        ]
    );
}

// KiroProvider.test.ts:364 "gives every model, custom ones too, the agent picker Kiro's template
// lists"
#[tokio::test]
async fn gives_every_model_the_agent_picker_kiros_template_lists() {
    // Anything but these two requests fails, so a probe that opened a session would fail.
    let script = WireScript::new(vec![
        outbound("initialize", json!("<any>")),
        answer(
            "initialize",
            json!({ "protocolVersion": 1, "agentCapabilities": {}, "authMethods": [] }),
        ),
        outbound("_kiro/config/template", json!({})),
        answer(
            "_kiro/config/template",
            json!({
                "configOptions": [{
                    "type": "select",
                    "id": "mode",
                    "name": "Mode",
                    "currentValue": "vibe",
                    "options": [
                        { "value": "vibe", "name": "Default" },
                        { "value": "reviewer", "name": "reviewer" },
                    ],
                }],
            }),
        ),
    ]);
    let list = kiro_model_list("auto");
    let (services, _) = kiro_cli(
        &[VERSION, (WHOAMI, SIGNED_IN, 0), (LIST_MODELS, &list, 0)],
        Some(script.clone()),
    );
    let settings = KiroSettings {
        custom_models: vec![json!("my-model")],
        ..enabled_settings()
    };
    let snapshot =
        check_kiro_provider_status(&services, &settings, &HashMap::new(), CHECKED_AT).await;
    let agents: Vec<Value> = models_of(&Value::Object(snapshot))
        .iter()
        .map(|model| {
            let ids: Vec<Value> = model["capabilities"]["optionDescriptors"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|descriptor| descriptor["id"] == "mode")
                .flat_map(|descriptor| descriptor["options"].as_array().unwrap())
                .map(|choice| choice["id"].clone())
                .collect();
            json!([model["slug"], ids])
        })
        .collect();
    let offered = ["vibe", "reviewer"];
    assert_eq!(
        agents,
        [
            json!(["default", offered]),
            json!(["claude-sonnet-4.5", offered]),
            json!(["claude-haiku-4.5", offered]),
            json!(["my-model", offered]),
        ]
    );
    script.assert_complete().await;
}

// KiroProvider.test.ts:473 "never lists models while signed out, where listing would start a
// browser login"
#[tokio::test]
async fn never_lists_models_while_signed_out() {
    let list = kiro_model_list("auto");
    let (snapshot, invoked) = check(&[
        VERSION,
        (WHOAMI, "{\"account\":null}\n", 1),
        (LIST_MODELS, &list, 0),
    ])
    .await;
    assert_eq!(invoked, ["--version", WHOAMI]);
    let slugs: Vec<Value> = models_of(&snapshot)
        .iter()
        .map(|model| model["slug"].clone())
        .collect();
    assert_eq!(slugs, ["default"]);
}

#[tokio::test]
async fn asks_to_check_a_sign_in_that_whoami_could_not_confirm() {
    let (snapshot, invoked) = check(&[VERSION, (WHOAMI, "error: service error", 2)]).await;
    assert_eq!(snapshot["status"], "warning");
    assert_eq!(snapshot["auth"], json!({ "status": "unknown" }));
    assert_eq!(
        snapshot["message"],
        "Could not confirm the Kiro sign-in. Run `kiro-cli whoami` to check."
    );
    assert_eq!(invoked, ["--version", WHOAMI]);
}

#[tokio::test]
async fn reports_a_missing_cli_as_not_installed() {
    let (mut services, _) = kiro_cli(&[], None);
    services.commands.spawn_and_collect = Arc::new(|_, _, _, _| {
        Box::pin(std::future::ready(Err(
            "NotFound: ChildProcess.spawn (kiro-cli)".to_owned(),
        )))
    });
    let snapshot =
        check_kiro_provider_status(&services, &enabled_settings(), &HashMap::new(), CHECKED_AT)
            .await;
    assert_eq!(snapshot["installed"], false);
    assert_eq!(snapshot["status"], "error");
    assert_eq!(
        snapshot["message"],
        "Kiro CLI (`kiro-cli`) is not installed or not on PATH."
    );
}

#[tokio::test]
async fn never_launches_a_disabled_kiro() {
    let (services, launches) = kiro_cli(&[], None);
    let settings = KiroSettings {
        enabled: false,
        ..KiroSettings::default()
    };
    let checked =
        check_kiro_provider_status(&services, &settings, &HashMap::new(), CHECKED_AT).await;
    let initial = build_initial_kiro_provider_snapshot(&settings, CHECKED_AT);
    for snapshot in [checked, initial] {
        assert_eq!(snapshot["status"], "disabled");
        assert_eq!(snapshot["installed"], false);
        assert_eq!(snapshot["message"], "Kiro is disabled in Ortres settings.");
    }
    assert_eq!(recorded(&launches), []);

    let checking = build_initial_kiro_provider_snapshot(&enabled_settings(), CHECKED_AT);
    assert_eq!(checking["status"], "warning");
    assert_eq!(checking["installed"], true);
    assert_eq!(checking["message"], "Checking Kiro CLI availability...");
}
