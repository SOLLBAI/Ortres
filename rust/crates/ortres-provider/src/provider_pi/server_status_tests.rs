//! The cases of `status.test.ts`, with a scripted Pi.

#![allow(dead_code)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use super::*;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::provider_core::server_compatibility::CompatibilityAdvisory;
use crate::provider_pi::server_flavor::PI_FLAVOR;
use crate::server_gateway::unmanaged_pi_gateway_source;
use crate::server_rpc::ResolvedSpawnCommand;
use pretty_assertions::assert_eq;

/// What one Pi launch does with the requests it reads.
#[derive(Clone)]
enum Launch {
    /// Answers each request with the next of these `data` values.
    Answers(Vec<(&'static str, Value)>),
    /// Reads a request and exits, as Pi does when it cannot start.
    Exits,
    /// Prints a startup dialog instead of answering, as Pi 1.x does.
    Dialog,
}

fn inventory(models: Value, state: Value) -> Launch {
    Launch::Answers(vec![
        ("get_state", state),
        ("get_available_models", models),
        ("get_commands", json!({"commands": []})),
    ])
}

fn listing(models: Value) -> Launch {
    Launch::Answers(vec![("get_available_models", models)])
}

/// Writes a script that plays `launch`; `set /p` and `read` each take one request.
fn script(directory: &std::path::Path, index: usize, launch: &Launch) -> PiRpcSpawnOptions {
    let windows = cfg!(windows);
    let read = if windows { "set /p line=" } else { "read line" };
    let print = |name: &str, text: String| {
        let path = directory.join(name);
        std::fs::write(&path, format!("{text}\n")).expect("answer");
        let path = path.to_string_lossy().into_owned();
        if windows {
            format!("type \"{path}\"")
        } else {
            format!("cat '{path}'")
        }
    };
    let mut lines: Vec<String> = Vec::new();
    match launch {
        Launch::Answers(answers) => {
            for (step, (command, data)) in answers.iter().enumerate() {
                let response = json!({
                    "type": "response", "id": format!("t3-{step}"), "command": command,
                    "success": true, "data": data,
                });
                lines.push(read.to_string());
                lines.push(print(&format!("{index}-{step}.json"), response.to_string()));
            }
            lines.push(read.to_string());
        }
        Launch::Exits => lines.push(read.to_string()),
        Launch::Dialog => {
            let dialog = json!({
                "type": "extension_ui_request", "id": "ui-1", "method": "select",
                "title": "Allow project MCP server?", "options": ["Don't allow", "Allow"],
            });
            lines.push(print(&format!("{index}-dialog.json"), dialog.to_string()));
            lines.push(read.to_string());
        }
    }
    let (command, args) = if windows {
        let path = directory.join(format!("pi-{index}.cmd"));
        std::fs::write(&path, format!("@echo off\r\n{}\r\n", lines.join("\r\n"))).expect("script");
        let path = path.to_string_lossy().into_owned();
        ("cmd", vec!["/d".to_string(), "/c".to_string(), path])
    } else {
        ("sh", vec!["-c".to_string(), lines.join("; ")])
    };
    PiRpcSpawnOptions {
        command: command.to_string(),
        args,
        cwd: None,
        env: std::env::vars().collect(),
    }
}

/// One launch of Pi as discovery asks for it.
struct Asked {
    text_generation: bool,
    declines_trust: bool,
}

fn fake_pi(
    directory: &std::path::Path,
    plan: impl Fn(&Asked) -> Option<Launch> + Send + Sync + 'static,
) -> MakeDiscoveryConnectionFn {
    let directory = directory.to_path_buf();
    let launches = Arc::new(AtomicUsize::new(0));
    Arc::new(move |_, _, launch_args, _, text_generation, _, _| {
        let asked = Asked {
            text_generation,
            declines_trust: launch_args.iter().any(|arg| arg == "--no-approve"),
        };
        let index = launches.fetch_add(1, Ordering::SeqCst);
        let options = plan(&asked).map(|launch| script(&directory, index, &launch));
        Box::pin(async move {
            // No plan: a Pi that never answers.
            let Some(options) = options else {
                return std::future::pending().await;
            };
            let resolve: ResolveSpawnCommandFn = Arc::new(|command, args, _| {
                Ok(ResolvedSpawnCommand {
                    command,
                    args,
                    shell: false,
                })
            });
            make_pi_rpc_connection(&resolve, &options, host_platform()).await
        })
    })
}

fn spawn(
    version: &'static str,
    auth_check: Option<&'static str>,
    version_delay: Option<Duration>,
    ran: Arc<Mutex<Vec<String>>>,
) -> SpawnAndCollectFn {
    Arc::new(move |_, args, _, _| {
        ran.lock().expect("ran").push(args.join(" "));
        let output = if args.first().map(String::as_str) == Some("auth") {
            assert_eq!(
                args.join(" "),
                "auth check --provider openai --json --no-refresh"
            );
            CommandResult {
                stdout: auth_check.expect("an auth check is expected").to_string(),
                stderr: String::new(),
                code: 1,
            }
        } else {
            CommandResult {
                stdout: format!("pi {version}\n"),
                stderr: String::new(),
                code: 0,
            }
        };
        Box::pin(async move {
            if let Some(delay) = version_delay {
                tokio::time::sleep(delay).await;
            }
            Ok(output)
        })
    })
}

fn quiet_spawn() -> SpawnAndCollectFn {
    spawn("0.84.3", None, None, Arc::default())
}

fn input(
    spawn_and_collect: SpawnAndCollectFn,
    make_connection: MakeDiscoveryConnectionFn,
) -> CheckPiProviderStatusInput {
    CheckPiProviderStatusInput {
        log_warning: Arc::new(|_, _| {}),
        spawn_and_collect,
        make_connection,
        gateway_source: unmanaged_pi_gateway_source(),
        compatibility: Arc::new(|_, _| None),
        now_iso: Arc::new(|| "2026-01-01T00:00:00Z".to_string()),
        text_generation_timeout: PI_TEXT_GENERATION_DISCOVERY_TIMEOUT,
    }
}

fn enabled() -> PiSettings {
    PiSettings {
        enabled: true,
        ..PiSettings::default()
    }
}

async fn check(input: &CheckPiProviderStatusInput, settings: &PiSettings) -> Value {
    check_pi_provider_status(input, settings, &HashMap::new(), None, &PI_FLAVOR).await
}

/// Both launches list the same models.
async fn discovered(models: Value, state: Value, settings: &PiSettings) -> Value {
    let directory = tempfile::tempdir().expect("tempdir");
    let pi = fake_pi(directory.path(), move |asked| {
        Some(if asked.text_generation {
            listing(models.clone())
        } else {
            inventory(models.clone(), state.clone())
        })
    });
    check(&input(quiet_spawn(), pi), settings).await
}

fn slugs(snapshot: &Value) -> Vec<&str> {
    snapshot["models"]
        .as_array()
        .expect("models")
        .iter()
        .filter_map(|model| model["slug"].as_str())
        .collect()
}

fn text_generation_marks(snapshot: &Value) -> Vec<Option<bool>> {
    snapshot["models"]
        .as_array()
        .expect("models")
        .iter()
        .map(|model| model["supportsTextGeneration"].as_bool())
        .collect()
}

fn message(snapshot: &Value) -> &str {
    snapshot["message"].as_str().unwrap_or_default()
}

fn broken_pi(spawn: SpawnAndCollectFn) -> CheckPiProviderStatusInput {
    let mut checked = input(
        spawn,
        Arc::new(|_, _, _, _, _, _, _| panic!("a broken Pi is not asked for models")),
    );
    checked.compatibility = Arc::new(|_, _| {
        Some(CompatibilityAdvisory {
            status: "broken".to_string(),
            recommended_version: None,
            recommended_range: Some(">=1.0.0".to_string()),
        })
    });
    checked
}

#[tokio::test]
async fn reports_a_version_the_policy_rates_broken_as_an_error() {
    let checked = broken_pi(spawn("0.84.2", None, None, Arc::default()));
    let snapshot = check(&checked, &enabled()).await;
    assert_eq!(snapshot["status"], json!("error"));
    assert_eq!(snapshot["version"], json!("0.84.2"));
    assert!(message(&snapshot).contains("Pi 0.84.2 does not work"));
}

#[tokio::test]
async fn keeps_compatible_pi_selectable_when_optional_discovery_fails() {
    let directory = tempfile::tempdir().expect("tempdir");
    let pi = fake_pi(directory.path(), |_| Some(Launch::Exits));
    let snapshot = check(&input(quiet_spawn(), pi), &enabled()).await;
    assert_eq!(snapshot["status"], json!("ready"));
    assert_eq!(snapshot["auth"]["status"], json!("unknown"));
    assert_eq!(slugs(&snapshot), vec!["default"]);
    assert!(message(&snapshot).contains("could not refresh its models and commands"));
}

#[tokio::test(start_paused = true)]
async fn gives_the_version_command_ten_seconds() {
    for (delay, status, expected, probes) in [
        (
            6,
            "ready",
            "could not refresh its models and commands",
            true,
        ),
        (
            3_600,
            "error",
            "Pi CLI is installed but timed out while running `pi --version`.",
            false,
        ),
    ] {
        let launched = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&launched);
        let pi: MakeDiscoveryConnectionFn = Arc::new(move |_, _, _, _, _, _, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(PiRpcError::new("spawn")) })
        });
        let version = spawn(
            "0.84.3",
            None,
            Some(Duration::from_secs(delay)),
            Arc::default(),
        );
        let snapshot = check(&input(version, pi), &enabled()).await;
        assert_eq!(snapshot["status"], json!(status));
        let version = (status == "ready").then_some("0.84.3");
        assert_eq!(snapshot["version"], json!(version));
        assert!(message(&snapshot).contains(expected), "{snapshot}");
        assert_eq!(launched.load(Ordering::SeqCst) > 0, probes);
    }
}

#[tokio::test]
async fn reports_an_unauthenticated_inventory_when_pi_returns_no_models() {
    let snapshot = discovered(json!({"models": []}), json!({}), &enabled()).await;
    assert_eq!(snapshot["status"], json!("warning"));
    assert_eq!(snapshot["auth"]["status"], json!("unauthenticated"));
    assert_eq!(slugs(&snapshot), vec!["default"]);
}

#[tokio::test]
async fn diagnoses_the_readiness_of_the_active_model() {
    let models = json!({"models": [
        {"provider": "anthropic", "id": "claude-sonnet-4"},
        {"provider": "router", "id": "auto"},
    ]});
    let missing =
        r#"{"status":"not_ready","provider":"openai","reason":"credentials_not_configured"}"#;
    let unfound = r#"{"status":"not_ready","provider":"openai","reason":"provider_not_found"}"#;
    let pinned = json!({"provider": "openai", "id": "gpt-5"});
    let unavailable = "Pi default (openai/gpt-5) uses openai, which has no available models in Pi.";
    for (launch_args, active, auth_check, expected) in [
        (
            "",
            pinned.clone(),
            Some(missing),
            Some("Pi default (openai/gpt-5) has no credentials configured for openai."),
        ),
        (
            "--provider openai --model gpt-5 --api-key fake-key",
            pinned.clone(),
            None,
            Some(unavailable),
        ),
        ("", pinned, Some(unfound), Some(unavailable)),
        (
            "",
            json!({"provider": "anthropic", "id": "claude-next"}),
            None,
            None,
        ),
        ("", json!({"provider": "router", "id": "auto"}), None, None),
    ] {
        let directory = tempfile::tempdir().expect("tempdir");
        let (listed, state) = (models.clone(), json!({"model": active}));
        let pi = fake_pi(directory.path(), move |asked| {
            Some(if asked.text_generation {
                listing(listed.clone())
            } else {
                inventory(listed.clone(), state.clone())
            })
        });
        let settings = PiSettings {
            launch_args: launch_args.to_string(),
            ..enabled()
        };
        let version = spawn("1.4.0", auth_check, None, Arc::default());
        let snapshot = check(&input(version, pi), &settings).await;
        assert_eq!(snapshot["status"], json!("ready"), "{snapshot}");
        assert_eq!(snapshot["auth"]["status"], json!("authenticated"));
        match expected {
            Some(expected) => assert!(message(&snapshot).contains(expected), "{snapshot}"),
            None => assert_eq!(snapshot.get("message"), None),
        }
    }
}

#[tokio::test]
async fn marks_models_that_need_extensions_as_unusable_for_text_generation() {
    let directory = tempfile::tempdir().expect("tempdir");
    let pi = fake_pi(directory.path(), |asked| {
        let first = json!({"provider": "anthropic", "id": "claude-sonnet-4"});
        Some(if asked.text_generation {
            listing(json!({"models": [first]}))
        } else {
            let demo = json!({"provider": "demo", "id": "demo-model"});
            inventory(json!({"models": [first, demo]}), json!({}))
        })
    });
    let snapshot = check(&input(quiet_spawn(), pi), &enabled()).await;
    assert_eq!(
        slugs(&snapshot),
        vec!["default", "anthropic/claude-sonnet-4", "demo/demo-model"]
    );
    assert_eq!(
        text_generation_marks(&snapshot),
        vec![None, None, Some(false)]
    );
    assert_eq!(snapshot.get("supportsTextGeneration"), None);
}

#[tokio::test]
async fn pi_without_extensions_that_lists_nothing_cannot_generate_text() {
    for extension_free in [Launch::Exits, listing(json!({"models": []}))] {
        let directory = tempfile::tempdir().expect("tempdir");
        let pi = fake_pi(directory.path(), move |asked| {
            Some(if asked.text_generation {
                extension_free.clone()
            } else {
                let models = json!({"models": [{"provider": "demo", "id": "extension-model"}]});
                inventory(models, json!({}))
            })
        });
        let settings = PiSettings {
            launch_args: "--provider demo --model extension-model".to_string(),
            custom_models: vec![CustomModelSetting::Slug("local/custom-alias".to_string())],
            ..enabled()
        };
        let snapshot = check(&input(quiet_spawn(), pi), &settings).await;
        assert_eq!(snapshot["status"], json!("ready"));
        assert_eq!(snapshot["auth"]["status"], json!("authenticated"));
        // Pi default and custom models still run in chat, so the picker keeps them.
        assert_eq!(
            slugs(&snapshot),
            vec!["default", "demo/extension-model", "local/custom-alias"]
        );
        assert_eq!(snapshot["supportsTextGeneration"], json!(false));
    }
}

#[tokio::test]
async fn keeps_discovery_when_the_extension_free_listing_times_out() {
    let directory = tempfile::tempdir().expect("tempdir");
    let pi = fake_pi(directory.path(), |asked| {
        let models = json!({"models": [{"provider": "demo", "id": "demo-model"}]});
        (!asked.text_generation).then(|| inventory(models, json!({})))
    });
    let mut checked = input(quiet_spawn(), pi);
    // The listing never answers, so any limit ends it the same way.
    checked.text_generation_timeout = Duration::from_millis(20);
    assert_eq!(PI_TEXT_GENERATION_DISCOVERY_TIMEOUT, Duration::from_secs(5));
    let snapshot = check(&checked, &enabled()).await;
    assert_eq!(snapshot["status"], json!("ready"));
    assert_eq!(slugs(&snapshot), vec!["default", "demo/demo-model"]);
    assert_eq!(snapshot["auth"]["status"], json!("authenticated"));
    assert_eq!(text_generation_marks(&snapshot), vec![None, None]);
    assert_eq!(snapshot.get("supportsTextGeneration"), None);
    assert!(
        snapshot["slashCommands"]
            .as_array()
            .expect("commands")
            .iter()
            .any(|command| command["name"] == json!("compact"))
    );
}

#[tokio::test]
async fn advertises_service_tiers_beside_thinking_levels() {
    let models = json!({"models": [
        {
            "provider": "columbia-codex", "id": "gpt-6.1-sol", "reasoning": true,
            "serviceTiers": [
                {"id": "priority", "name": "Fast", "description": "2x speed, increased usage"},
                {"id": "ultrafast", "name": "Ultrafast"},
            ],
        },
        {"provider": "anthropic", "id": "claude-sonnet-4", "reasoning": true},
    ]});
    let snapshot = discovered(models, json!({}), &enabled()).await;
    let descriptors = |index: usize| {
        snapshot["models"][index]["capabilities"]["optionDescriptors"]
            .as_array()
            .expect("descriptors")
            .clone()
    };
    let ids = |index: usize| {
        descriptors(index)
            .iter()
            .filter_map(|descriptor| descriptor["id"].as_str().map(str::to_string))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(1), vec!["thinking", "serviceTier"]);
    assert_eq!(
        descriptors(1)[1],
        json!({
            "id": "serviceTier",
            "label": "Service Tier",
            "type": "select",
            "options": [
                {"id": "default", "label": "Standard", "isDefault": true},
                {"id": "priority", "label": "Fast", "description": "2x speed, increased usage"},
                {"id": "ultrafast", "label": "Ultrafast"},
            ],
            "currentValue": "default",
        })
    );
    assert_eq!(ids(2), vec!["thinking"]);
}

#[tokio::test]
async fn keeps_project_trust_unless_a_startup_dialog_blocks_discovery() {
    for (launch_args, dialog, expected) in [
        ("", true, vec!["default", "anthropic/claude-opus"]),
        ("--approve", true, vec!["default"]),
        (
            "",
            false,
            vec!["default", "anthropic/claude-opus", "project/local-model"],
        ),
    ] {
        let directory = tempfile::tempdir().expect("tempdir");
        let pi = fake_pi(directory.path(), move |asked| {
            let trusted = json!({"provider": "anthropic", "id": "claude-opus"});
            let local = json!({"provider": "project", "id": "local-model"});
            let all = json!({"models": [trusted, local]});
            Some(if asked.text_generation {
                listing(all)
            } else if asked.declines_trust {
                inventory(json!({"models": [trusted]}), json!({}))
            } else if dialog {
                Launch::Dialog
            } else {
                inventory(all, json!({}))
            })
        });
        let settings = PiSettings {
            launch_args: launch_args.to_string(),
            ..enabled()
        };
        let snapshot = check(&input(quiet_spawn(), pi), &settings).await;
        assert_eq!(slugs(&snapshot), expected, "{launch_args} {dialog}");
    }
}

#[tokio::test]
async fn a_malformed_inventory_leaves_authentication_unknown() {
    for models in [
        json!({}),
        json!({"models": [{"provider": "anthropic"}]}),
        json!({"models": [
            {"provider": "anthropic", "id": "claude-sonnet-4"},
            {"provider": "openrouter"},
        ]}),
    ] {
        let snapshot = discovered(models, json!({}), &enabled()).await;
        assert_eq!(snapshot["status"], json!("ready"));
        assert_eq!(snapshot["auth"]["status"], json!("unknown"));
    }
}

#[test]
fn custom_models_are_trimmed_filtered_and_keep_their_capabilities() {
    let entry = |slug: &str, capabilities: Option<Value>| {
        CustomModelSetting::Entry(crate::provider_pi::settings::CustomModelEntry {
            slug: slug.to_string(),
            name: None,
            capabilities,
        })
    };
    let thinking = json!({"optionDescriptors": [
        {"id": "thinking", "label": "Thinking", "type": "boolean"},
    ]});
    let models = pi_models_from_settings(
        &[
            CustomModelSetting::Slug("  local/one ".to_string()),
            CustomModelSetting::Slug("local/one".to_string()),
            CustomModelSetting::Slug("   ".to_string()),
            entry(" local/two ", Some(thinking.clone())),
        ],
        &[],
        &PI_FLAVOR,
    );
    let listed: Vec<&str> = models
        .iter()
        .filter_map(|model| model["slug"].as_str())
        .collect();
    assert_eq!(listed, vec!["default", "local/one", "local/two"]);
    assert_eq!(models[2]["capabilities"], thinking);
}

#[tokio::test]
async fn reads_the_commands_of_a_workspace_from_a_real_launch() {
    let directory = tempfile::tempdir().expect("tempdir");
    let pi = fake_pi(directory.path(), |_| {
        Some(Launch::Answers(vec![(
            "get_commands",
            json!({"commands": []}),
        )]))
    });
    let commands = discover_pi_commands_for_cwd(&pi, &enabled(), &HashMap::new(), ".", &PI_FLAVOR)
        .await
        .expect("commands");
    assert_eq!(commands["skills"], json!([]));
    assert!(
        !commands["slashCommands"]
            .as_array()
            .expect("commands")
            .is_empty()
    );
}

#[tokio::test]
async fn launches_the_text_generation_probe_without_extensions() {
    let launches: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let launched = Arc::clone(&launches);
    let pi = make_discovery_connection(Arc::new(move |_, args, _| {
        launched.lock().expect("launches").push(args);
        Err("not started".to_string())
    }));
    for text_generation in [false, true] {
        let connection = pi(
            enabled(),
            HashMap::new(),
            vec!["--no-approve".to_string()],
            None,
            text_generation,
            None,
            PI_FLAVOR.clone(),
        )
        .await;
        assert!(connection.is_err());
    }
    let launches = launches.lock().expect("launches");
    let without_extensions: Vec<bool> = launches
        .iter()
        .map(|args| args.iter().any(|arg| arg == "--no-extensions"))
        .collect();
    assert_eq!(without_extensions, vec![false, true]);
    assert!(
        launches
            .iter()
            .all(|args| args.iter().any(|arg| arg == "--no-approve"))
    );
}
