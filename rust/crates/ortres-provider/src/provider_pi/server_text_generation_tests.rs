//! The cases of `textGeneration.test.ts`, with a fake Pi run by node.

#![allow(dead_code)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use crate::provider_core::server_compatibility::CompatibilityAdvisory;
use crate::provider_core::server_inference_gateway::{
    CredentialLease, InferenceGatewayAccess, ManagedInferenceServer, ManagedServerCredential,
};
use crate::provider_core::server_text_generation_operations::{
    CommitMessageGenerationResult, GitBranchNames,
};
use crate::provider_core::server_text_generation_prompts::CommitMessagePromptInput;
use crate::provider_options::{ModelSelection, OptionValue, ProviderOptionSelection};
use crate::provider_pi::server_flavor::PI_FLAVOR;
use crate::server_gateway::{make_pi_gateway_source, unmanaged_pi_gateway_source};
use crate::server_mcp_session::InferenceGatewayCredential;
use crate::server_rpc::ResolvedSpawnCommand;
use crate::server_status::CommandResult;

const FAKE_PI: &str = r#"
const fs = require("fs");
const config = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const emit = (record) => process.stdout.write(JSON.stringify(record) + "\n");
require("readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const record = JSON.parse(line);
  fs.appendFileSync(config.log, line + "\n");
  const response = { type: "response", id: record.id, command: record.type, success: true };
  const fail = (error) => emit({ ...response, success: false, error });
  if (record.type === "prompt") {
    emit(response);
    for (const event of config.turnEvents) emit(event);
    emit({ type: "agent_settled" });
  } else if (record.type === "get_last_assistant_text") {
    emit({ ...response, data: { text: config.reply } });
  } else if (record.type === "get_available_models" && config.models) {
    emit({ ...response, data: { models: config.models } });
  } else if (record.type === "set_model" && config.setModelError) {
    fail(config.setModelError);
  } else if (record.type === "set_thinking_level" && config.thinkingError) {
    fail(config.thinkingError);
  } else {
    emit(response);
  }
});
"#;

#[derive(Default)]
struct Script {
    reply: Option<&'static str>,
    set_model_error: Option<&'static str>,
    thinking_error: Option<&'static str>,
    turn_events: Vec<Value>,
    models: Option<Value>,
    version: Option<&'static str>,
}

type Launches = Arc<Mutex<Vec<(Vec<String>, HashMap<String, String>)>>>;

struct FakePi {
    deps: PiTextGenerationDeps,
    launches: Launches,
    log: PathBuf,
    _directory: tempfile::TempDir,
}

const README: &str = r#"{"subject":"Update README","body":""}"#;

fn fake_pi(script: Script) -> FakePi {
    let directory = tempfile::tempdir().expect("tempdir");
    let log = directory.path().join("received.ndjson");
    let program = directory.path().join("pi.cjs");
    let config = directory.path().join("config.json");
    std::fs::write(&program, FAKE_PI).expect("program");
    let settings = json!({
        "log": log,
        "reply": script.reply.unwrap_or(""),
        "setModelError": script.set_model_error,
        "thinkingError": script.thinking_error,
        "turnEvents": script.turn_events,
        "models": script.models,
    });
    std::fs::write(&config, settings.to_string()).expect("config");
    let launches: Launches = Arc::default();
    let launched = Arc::clone(&launches);
    let version = script.version.unwrap_or("0.84.3");
    let deps = PiTextGenerationDeps {
        log_warning: Arc::new(|_, _| {}),
        resolve_spawn: Arc::new(move |_, args, env| {
            launched.lock().expect("launches").push((args, env));
            Ok(ResolvedSpawnCommand {
                command: "node".to_string(),
                args: vec![
                    program.to_string_lossy().into_owned(),
                    config.to_string_lossy().into_owned(),
                ],
                shell: false,
            })
        }),
        spawn_and_collect: Arc::new(move |_, _, _, _| {
            Box::pin(async move {
                Ok(CommandResult {
                    stdout: version.to_string(),
                    stderr: String::new(),
                    code: 0,
                })
            })
        }),
        compatibility: Arc::new(|_, detected| {
            (detected == "0.84.2").then(|| CompatibilityAdvisory {
                status: "broken".to_string(),
                recommended_version: None,
                recommended_range: Some(">=1.0.0".to_string()),
            })
        }),
    };
    FakePi {
        deps,
        launches,
        log,
        _directory: directory,
    }
}

impl FakePi {
    fn received(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("record"))
            .collect()
    }

    fn types(&self) -> Vec<String> {
        self.received()
            .iter()
            .map(|record| record["type"].as_str().expect("type").to_string())
            .collect()
    }

    async fn commit(
        &self,
        model: &str,
        thinking: Option<&str>,
    ) -> Result<CommitMessageGenerationResult, TextGenerationError> {
        self.commit_with(model, thinking, "", unmanaged_pi_gateway_source())
            .await
    }

    async fn commit_with(
        &self,
        model: &str,
        thinking: Option<&str>,
        launch_args: &str,
        gateway_source: Arc<dyn PiGatewaySourceTrait>,
    ) -> Result<CommitMessageGenerationResult, TextGenerationError> {
        let generation = make_pi_text_generation(
            PiTextGenerationInput {
                deps: self.deps.clone(),
                settings: PiSettings {
                    enabled: true,
                    launch_args: launch_args.to_string(),
                    ..PiSettings::default()
                },
                environment: std::env::vars().collect(),
                gateway_source,
                flavor: PI_FLAVOR.clone(),
            },
            Arc::new(GitBranchNames),
        );
        let selection = ModelSelection {
            instance_id: "pi".to_string(),
            model: model.to_string(),
            options: thinking.map(|level| {
                vec![ProviderOptionSelection {
                    id: "thinking".to_string(),
                    value: OptionValue::String(level.to_string()),
                }]
            }),
        };
        let cwd = std::env::current_dir().expect("cwd");
        generation
            .generate_commit_message(
                &cwd.to_string_lossy(),
                &selection,
                CommitMessagePromptInput {
                    branch: Some("main".to_string()),
                    staged_summary: "M README.md".to_string(),
                    staged_patch: "diff --git a/README.md b/README.md".to_string(),
                    include_branch: None,
                    policy: None,
                },
            )
            .await
    }
}

#[tokio::test]
async fn sets_the_requested_thinking_level_before_prompting() {
    let pi = fake_pi(Script {
        reply: Some(README),
        ..Script::default()
    });
    pi.commit("rtx/GLM-5.3-Flash", Some("low"))
        .await
        .expect("commit");
    assert_eq!(
        pi.types(),
        vec![
            "get_available_models",
            "set_model",
            "set_thinking_level",
            "prompt",
            "get_last_assistant_text",
        ]
    );
    assert_eq!(pi.received()[2]["level"], json!("low"));
}

#[tokio::test]
async fn runs_pi_offline() {
    let pi = fake_pi(Script {
        reply: Some(README),
        ..Script::default()
    });
    let result = pi.commit("default", None).await.expect("commit");
    assert_eq!(result.subject, "Update README");
    let launches = pi.launches.lock().expect("launches");
    assert_eq!(launches.len(), 1);
    assert_eq!(
        launches[0]
            .0
            .iter()
            .filter(|arg| *arg == "--offline")
            .count(),
        1
    );
}

fn borrowed_gateway(
    cache: &std::path::Path,
) -> (
    Arc<dyn PiGatewaySourceTrait>,
    Arc<AtomicUsize>,
    mpsc::UnboundedReceiver<()>,
) {
    let revoked = Arc::new(AtomicUsize::new(0));
    let (sender, revocations) = mpsc::unbounded_channel();
    let counter = Arc::clone(&revoked);
    let access = InferenceGatewayAccess {
        resolve: Arc::new(|_, _| Box::pin(async { None })),
        managed_server: Arc::new(|_, _| Box::pin(async { None })),
        background_credential: Arc::new(move |_, _| {
            let counter = Arc::clone(&counter);
            let sender = sender.clone();
            Box::pin(async move {
                let held = ManagedServerCredential {
                    server: ManagedInferenceServer {
                        server_id: "rtx".to_string(),
                        display_name: "rtx".to_string(),
                        models: Vec::new(),
                    },
                    credential: InferenceGatewayCredential {
                        server_id: "rtx".to_string(),
                        base_url: "http://127.0.0.1:43123/inference/rtx/v1".to_string(),
                        token: "gateway-secret".to_string(),
                    },
                };
                let lease = CredentialLease::new(move || {
                    Box::pin(async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        let _ = sender.send(());
                    })
                });
                Some((held, lease))
            })
        }),
        instance_credential: Arc::new(|_, _| Box::pin(async { None })),
        attribute_sessions: Arc::new(|_, _| {
            Box::pin(async { CredentialLease::new(|| Box::pin(async {})) })
        }),
    };
    let source = make_pi_gateway_source("pi", &cache.to_string_lossy(), Some(access));
    (source, revoked, revocations)
}

#[tokio::test]
async fn borrows_a_background_credential_and_loads_only_its_extension() {
    let cache = tempfile::tempdir().expect("tempdir");
    let (source, revoked, mut revocations) = borrowed_gateway(cache.path());
    let pi = fake_pi(Script {
        reply: Some(README),
        ..Script::default()
    });
    pi.commit_with("t3-rtx/GLM", None, "-e /user/extension.ts", source)
        .await
        .expect("commit");
    revocations.recv().await.expect("revoked");
    assert_eq!(revoked.load(Ordering::SeqCst), 1);
    let launches = pi.launches.lock().expect("launches");
    let (args, env) = &launches[0];
    let tail = &args[args.len() - 4..];
    assert_eq!(tail[..3], ["--no-extensions", "--no-tools", "--extension"]);
    assert!(tail[3].ends_with(".ts"), "{}", tail[3]);
    assert!(!args.iter().any(|arg| arg == "/user/extension.ts"));
    assert_eq!(
        env.get("T3_GATEWAY_TOKEN").map(String::as_str),
        Some("gateway-secret")
    );
}

#[tokio::test]
async fn names_the_model_and_the_disabled_extensions_when_pi_cannot_load_it() {
    let pi = fake_pi(Script {
        set_model_error: Some("Model not found: demo/demo-model"),
        ..Script::default()
    });
    let error = pi
        .commit("demo/demo-model", None)
        .await
        .expect_err("rejected");
    for part in [
        "Pi rejected model 'demo/demo-model'",
        "Model not found: demo/demo-model",
        "--no-extensions",
    ] {
        assert!(error.detail.contains(part), "{}", error.detail);
    }
    assert!(!pi.types().contains(&"prompt".to_string()));
}

#[tokio::test]
async fn selects_the_provider_pi_reported_when_it_contains_a_slash() {
    let provider = "llama-server=http://127.0.0.1:8080";
    let pi = fake_pi(Script {
        reply: Some(README),
        models: Some(json!([{"provider": provider, "id": "qwen3"}])),
        ..Script::default()
    });
    pi.commit(&format!("{provider}/qwen3"), None)
        .await
        .expect("commit");
    let selected = pi.received()[1].clone();
    assert_eq!(selected["provider"], json!(provider));
    assert_eq!(selected["modelId"], json!("qwen3"));
}

fn failed_turn(message: &str) -> Value {
    json!({
        "type": "message_end",
        "message": {"role": "assistant", "stopReason": "error", "errorMessage": message},
    })
}

fn good_turn() -> Value {
    json!({"type": "message_end", "message": {"role": "assistant", "stopReason": "stop"}})
}

const RAW_401: &str =
    r#"401: {"error":{"message":"Incorrect API key provided: sk-test-SECRET123"}}"#;

async fn generate_after(
    turn_events: Vec<Value>,
    reply: Option<&'static str>,
) -> Result<CommitMessageGenerationResult, TextGenerationError> {
    fake_pi(Script {
        reply,
        turn_events,
        ..Script::default()
    })
    .commit("default", None)
    .await
}

#[tokio::test]
async fn reports_the_turn_error_when_the_reply_is_empty() {
    let events = vec![failed_turn(RAW_401)];
    let error = generate_after(events, None).await.expect_err("empty");
    assert_eq!(
        error.detail,
        "Pi could not generate text: the model provider returned HTTP 401."
    );
}

#[tokio::test]
async fn keeps_the_turn_error_past_later_events() {
    let events = vec![failed_turn(RAW_401), json!({"type": "turn_end"})];
    let error = generate_after(events, None).await.expect_err("empty");
    assert_eq!(
        error.detail,
        "Pi could not generate text: the model provider returned HTTP 401."
    );
}

#[tokio::test]
async fn keeps_the_raw_error_text_out_of_the_error() {
    let events = vec![failed_turn("Invalid API key sk-test-SECRET123")];
    let error = generate_after(events, None).await.expect_err("empty");
    assert_eq!(
        error.detail,
        "Pi could not generate text: the model provider reported an error."
    );
    assert!(!format!("{error:?}").contains("SECRET123"));
}

#[tokio::test]
async fn keeps_the_reply_when_pi_answers_after_a_failed_attempt() {
    let events = vec![failed_turn(RAW_401), good_turn()];
    let result = generate_after(events, Some(README)).await.expect("commit");
    assert_eq!(result.subject, "Update README");
}

#[tokio::test]
async fn drops_an_earlier_error_once_a_later_attempt_succeeds() {
    let events = vec![failed_turn(RAW_401), good_turn()];
    let error = generate_after(events, None).await.expect_err("empty");
    assert_eq!(error.detail, "Pi returned empty output.");
}

#[tokio::test]
async fn applies_the_thinking_level_a_pi_version_can_take() {
    for (model, thinking, expected, version) in [
        ("demo/demo-model", Some("off"), Some("off"), "0.84.3"),
        ("demo/demo-model", Some("max"), Some("max"), "1.4.0"),
        ("demo/demo-model", Some("invalid"), None, "0.84.3"),
        ("demo/demo-model", None, None, "0.84.3"),
        ("default", Some("off"), Some("off"), "0.84.3"),
    ] {
        let pi = fake_pi(Script {
            reply: Some(README),
            version: Some(version),
            ..Script::default()
        });
        let result = pi.commit(model, thinking).await.expect("commit");
        assert_eq!(result.subject, "Update README");
        let mut types = Vec::new();
        if model != "default" {
            types.extend(["get_available_models", "set_model"]);
        }
        if expected.is_some() {
            types.push("set_thinking_level");
        }
        types.extend(["prompt", "get_last_assistant_text"]);
        assert_eq!(pi.types(), types);
        let level = pi
            .received()
            .iter()
            .find_map(|record| record["level"].as_str().map(str::to_string));
        assert_eq!(level.as_deref(), expected);
    }
}

#[tokio::test]
async fn refuses_a_broken_pi_before_starting_it() {
    let pi = fake_pi(Script {
        version: Some("0.84.2"),
        ..Script::default()
    });
    let error = pi
        .commit("demo/demo-model", Some("low"))
        .await
        .expect_err("broken");
    assert!(
        error.detail.contains("Pi 0.84.2 does not work"),
        "{}",
        error.detail
    );
    assert!(pi.launches.lock().expect("launches").is_empty());
}

#[tokio::test]
async fn generates_at_the_default_level_when_pi_rejects_the_saved_one() {
    let pi = fake_pi(Script {
        reply: Some(README),
        version: Some("1.4.0"),
        thinking_error: Some("Thinking level \"max\" is not supported by demo/demo-model"),
        ..Script::default()
    });
    let result = pi
        .commit("demo/demo-model", Some("max"))
        .await
        .expect("commit");
    assert_eq!(result.subject, "Update README");
    assert_eq!(
        pi.types(),
        vec![
            "get_available_models",
            "set_model",
            "set_thinking_level",
            "prompt",
            "get_last_assistant_text",
        ]
    );
}

#[test]
fn turn_error_detail_keeps_only_a_leading_http_status() {
    assert_eq!(
        pi_turn_error_detail(Some("503 Service Unavailable")),
        "Pi could not generate text: the model provider returned HTTP 503."
    );
    for message in [None, Some("2000 bottles"), Some("key 401")] {
        assert_eq!(
            pi_turn_error_detail(message),
            "Pi could not generate text: the model provider reported an error."
        );
    }
}
