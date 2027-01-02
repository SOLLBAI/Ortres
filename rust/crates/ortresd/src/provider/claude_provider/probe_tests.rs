#![allow(clippy::type_complexity)]

//! One test per branch of `ClaudeProvider.ts` lines 308–958, and the `checkClaudeProviderStatus`
//! cases of `ProviderRegistry.test.ts` lines 4902–5390.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::VecDeque;
use std::future::{pending, ready};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt;
use ortres_provider::claude_launch::ClaudeLaunch;
use ortres_provider::claude_model_catalog::ClaudeModelCatalog;
use ortres_provider::claude_session::{ClaudeExitReport, ClaudeTransport, TransportFuture};
use ortres_provider::provider_core::server_instance_environment::{
    ProviderInstanceEnvironmentVariable, merge_provider_instance_environment,
};
use ortres_provider::provider_core::server_snapshot_probe::{ProbeCommands, Sleep};
use ortres_provider::server_status::{CommandResult, SpawnAndCollectFn};
use pretty_assertions::assert_eq;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;

use super::ClaudeProbeSpawnVia;
use super::claude_capabilities_probe_error::{
    ClaudeCapabilitiesProbeError, ClaudeStatusCheck, check_claude_provider_status,
    make_pending_claude_provider, probe_claude_workspace_snapshot,
};
use super::non_empty_probe_string::{
    ClaudeCapabilitiesProbe, ClaudeCapabilitiesProbeSdkError, ClaudeProbeHost,
    ClaudeProviderSettings, claude_gateway_discovery_grace_ms, dedupe_slash_commands,
    parse_claude_effort_cap_sources, parse_claude_initialization_commands,
    probe_claude_capabilities,
};
use crate::provider::claude_usage_limits::ClaudeUsageResponse;
use crate::provider::drivers::claude_home::{ClaudeSettings, ClaudeSettingsEnv};

const CHECKED_AT: &str = "2026-01-01T00:00:00.000Z";

fn never() -> Sleep {
    Arc::new(|_| pending().boxed())
}

/// Ends every deadline of exactly `elapsed` at once and never the others.
fn ends(elapsed: Duration) -> Sleep {
    Arc::new(move |duration| {
        if duration == elapsed {
            ready(()).boxed()
        } else {
            pending().boxed()
        }
    })
}

fn host(sleep: Sleep, home: &str) -> ClaudeProbeHost {
    ClaudeProbeHost {
        platform: "linux".to_owned(),
        home: home.to_owned(),
        supports_env_chdir: false,
        managed_mcp_config: false,
        sleep,
        now_iso: Arc::new(|| CHECKED_AT.to_owned()),
    }
}

fn settings(home_path: &str) -> ClaudeProviderSettings {
    ClaudeProviderSettings {
        enabled: true,
        custom_models: json!([]),
        launch_args: None,
        home: ClaudeSettings {
            binary_path: "claude".to_owned(),
            home_path: home_path.to_owned(),
        },
    }
}

fn environment(home: &str, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    std::iter::once(("HOME", home))
        .chain(extra.iter().copied())
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

fn home() -> (tempfile::TempDir, String) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().to_string_lossy().into_owned();
    (directory, path)
}

fn catalog() -> ClaudeModelCatalog {
    serde_json::from_value(crate::claude_model_options::bundled_claude_model_catalog()).unwrap()
}

/// A scripted CLI: answers each control request whose subtype has an answer.
struct Cli {
    answers: Vec<(&'static str, Result<Value, &'static str>)>,
    lines: VecDeque<String>,
    sent: Arc<Mutex<Vec<Value>>>,
    dropped: Option<oneshot::Sender<()>>,
}

impl Drop for Cli {
    fn drop(&mut self) {
        if let Some(dropped) = self.dropped.take() {
            let _ = dropped.send(());
        }
    }
}

impl ClaudeTransport for Cli {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()> {
        let frame: Value = serde_json::from_str(line).unwrap();
        let subtype = frame["request"]["subtype"].as_str().unwrap_or_default();
        if let Some((_, answer)) = self.answers.iter().find(|(name, _)| *name == subtype) {
            let id = frame["request_id"].clone();
            let response = match answer {
                Ok(response) => {
                    json!({ "subtype": "success", "request_id": id, "response": response })
                }
                Err(error) => json!({ "subtype": "error", "request_id": id, "error": error }),
            };
            self.lines
                .push_back(json!({ "type": "control_response", "response": response }).to_string());
        }
        self.sent.lock().unwrap().push(frame);
        ready(Ok(())).boxed()
    }

    fn next_line(&mut self) -> TransportFuture<'_, Option<String>> {
        match self.lines.pop_front() {
            Some(line) => ready(Ok(Some(line))).boxed(),
            None => pending().boxed(),
        }
    }

    fn exit_report(&mut self) -> TransportFuture<'_, ClaudeExitReport> {
        ready(Ok(ClaudeExitReport::from_status(None, String::new()))).boxed()
    }
}

#[derive(Default)]
struct Script {
    answers: Vec<(&'static str, Result<Value, &'static str>)>,
    sent: Arc<Mutex<Vec<Value>>>,
    launch: Arc<Mutex<Option<(ClaudeLaunch, Option<ClaudeProbeSpawnVia>)>>>,
    dropped: Option<oneshot::Sender<()>>,
}

impl Script {
    fn connect(
        self,
    ) -> impl FnOnce(ClaudeLaunch, Option<ClaudeProbeSpawnVia>) -> std::future::Ready<io::Result<Cli>>
    {
        move |launch, spawn_via| {
            *self.launch.lock().unwrap() = Some((launch, spawn_via));
            ready(Ok(Cli {
                answers: self.answers,
                lines: VecDeque::new(),
                sent: self.sent,
                dropped: self.dropped,
            }))
        }
    }
}

fn init_response() -> Value {
    json!({
        "account": {
            "email": "a@example.com",
            "subscriptionType": "max",
            "tokenSource": "oauth",
            "apiProvider": "firstParty",
        },
        "commands": [{ "name": " review ", "description": "Review", "argumentHint": "" }],
        "models": [{ "value": "opus", "displayName": "Opus" }],
    })
}

fn full_script() -> Script {
    Script {
        answers: vec![
            ("initialize", Ok(init_response())),
            (
                "get_usage",
                Ok(json!({ "rate_limits_available": true, "rate_limits": { "a": 1 } })),
            ),
            (
                "get_settings",
                Ok(json!({ "effective": { "maxEffortLevel": "high" } })),
            ),
        ],
        ..Script::default()
    }
}

fn subtypes(sent: &Mutex<Vec<Value>>) -> Vec<String> {
    sent.lock()
        .unwrap()
        .iter()
        .filter_map(|frame| frame["request"]["subtype"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn probe_reads_the_account_commands_usage_and_caps_without_a_prompt() {
    let (_directory, home) = home();
    let script = full_script();
    let sent = Arc::clone(&script.sent);
    let launch = Arc::clone(&script.launch);
    let probe = probe_claude_capabilities(
        &host(never(), &home),
        &settings(&home),
        &environment(&home, &[]),
        Some(&home),
        true,
        script.connect(),
    )
    .await
    .unwrap();

    assert_eq!(probe.email.as_deref(), Some("a@example.com"));
    assert_eq!(probe.subscription_type.as_deref(), Some("max"));
    assert_eq!(probe.api_key_source, None);
    assert_eq!(
        probe.slash_commands,
        vec![json!({ "name": "review", "description": "Review" })]
    );
    assert_eq!(probe.models.unwrap()[0].value, "opus");
    assert_eq!(probe.usage.unwrap().rate_limits_available, Some(true));
    assert_eq!(probe.usage_checked_at.as_deref(), Some(CHECKED_AT));
    assert_eq!(
        probe.effort_cap_sources.unwrap()[0].max_effort_level,
        Some("high".to_owned())
    );
    assert_eq!(subtypes(&sent), ["initialize", "get_usage", "get_settings"]);
    assert!(
        sent.lock()
            .unwrap()
            .iter()
            .all(|frame| frame["type"] != "user")
    );
    assert_eq!(sent.lock().unwrap()[1]["request"]["skip_behaviors"], true);
    let (launch, spawn_via) = launch.lock().unwrap().take().unwrap();
    assert_eq!(spawn_via, None);
    assert_eq!(launch.cwd.as_deref(), Some(home.as_str()));
    for flag in ["--no-session-persistence", "--strict-mcp-config"] {
        assert!(launch.args.iter().any(|arg| arg == flag), "{flag}");
    }
    assert!(
        launch
            .args
            .windows(2)
            .any(|pair| pair == ["--setting-sources", "user,project,local"])
    );
}

#[tokio::test]
async fn workspace_probe_sends_only_initialize() {
    let (_directory, home) = home();
    let script = full_script();
    let sent = Arc::clone(&script.sent);
    let probe = probe_claude_capabilities(
        &host(never(), &home),
        &settings(&home),
        &environment(&home, &[]),
        None,
        false,
        script.connect(),
    )
    .await
    .unwrap();
    assert!(probe.usage.is_none() && probe.effort_cap_sources.is_none());
    assert_eq!(subtypes(&sent), ["initialize"]);
}

#[tokio::test]
async fn a_rejected_or_silent_optional_request_keeps_the_initialization() {
    let (_directory, home) = home();
    let script = Script {
        answers: vec![
            ("initialize", Ok(json!({}))),
            ("get_settings", Err("unknown request")),
        ],
        ..Script::default()
    };
    let probe = probe_claude_capabilities(
        &host(ends(Duration::from_secs(4)), &home),
        &settings(&home),
        &environment(&home, &[]),
        None,
        true,
        script.connect(),
    )
    .await
    .unwrap();
    assert!(probe.usage.is_none() && probe.usage_checked_at.is_none());
    assert!(probe.effort_cap_sources.is_none() && probe.models.is_none());
}

#[tokio::test]
async fn a_silent_cli_times_out() {
    let (_directory, home) = home();
    let (dropped, killed) = oneshot::channel();
    let script = Script {
        dropped: Some(dropped),
        ..Script::default()
    };
    let error = probe_claude_capabilities(
        &host(ends(Duration::from_secs(25)), &home),
        &settings(&home),
        &environment(&home, &[]),
        None,
        true,
        script.connect(),
    )
    .await
    .unwrap_err();
    assert_eq!(error, ClaudeCapabilitiesProbeError::Timeout);
    killed.await.unwrap();
}

#[tokio::test]
async fn a_failed_initialize_names_its_operation() {
    let (_directory, home) = home();
    let script = Script {
        answers: vec![("initialize", Err("nope"))],
        ..Script::default()
    };
    let error = probe_claude_capabilities(
        &host(never(), &home),
        &settings(&home),
        &environment(&home, &[]),
        None,
        true,
        script.connect(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.tag(), "ClaudeCapabilitiesProbeSdkError");
    assert_eq!(
        error.to_string(),
        "Claude capability probe initialize failed."
    );
}

#[tokio::test]
async fn gateway_discovery_keeps_the_cli_for_its_grace() {
    let (_directory, home) = home();
    let (dropped, mut killed) = oneshot::channel();
    let (elapse, grace) = oneshot::channel::<()>();
    let grace = Mutex::new(Some(grace));
    let sleep: Sleep = Arc::new(move |duration| {
        match grace
            .lock()
            .unwrap()
            .take_if(|_| duration == Duration::from_millis(3_000))
        {
            Some(grace) => async move {
                let _ = grace.await;
            }
            .boxed(),
            None => pending().boxed(),
        }
    });
    let script = Script {
        dropped: Some(dropped),
        ..full_script()
    };
    probe_claude_capabilities(
        &host(sleep, &home),
        &settings(&home),
        &environment(
            &home,
            &[
                ("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY", "1"),
                ("ANTHROPIC_BASE_URL", "https://gateway.example"),
            ],
        ),
        None,
        true,
        script.connect(),
    )
    .await
    .unwrap();
    assert!(killed.try_recv().is_err());
    elapse.send(()).unwrap();
    killed.await.unwrap();
}

#[test]
fn gateway_grace_needs_discovery_and_a_base_url() {
    let grace = |pairs: &[(&str, &str)]| {
        claude_gateway_discovery_grace_ms(
            &environment("/home", pairs),
            &ClaudeSettingsEnv::default(),
        )
    };
    let on = ("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY", "true");
    let url = ("ANTHROPIC_BASE_URL", "https://gateway.example");
    assert_eq!(grace(&[url]), 0.0);
    assert_eq!(
        grace(&[("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY", "False"), url]),
        0.0
    );
    assert_eq!(grace(&[on]), 0.0);
    assert_eq!(grace(&[on, url]), 3_000.0);
    assert_eq!(
        grace(&[
            on,
            url,
            ("CLAUDE_CODE_GATEWAY_MODEL_DISCOVERY_TIMEOUT_MS", "5000")
        ]),
        5_000.0
    );
    assert_eq!(
        claude_gateway_discovery_grace_ms(
            &environment("/home", &[url]),
            &ClaudeSettingsEnv {
                claude_code_enable_gateway_model_discovery: Some(json!(true)),
                claude_code_gateway_model_discovery_timeout_ms: Some(json!(10)),
                ..ClaudeSettingsEnv::default()
            }
        ),
        10.0
    );
}

#[test]
fn effort_caps_come_from_each_source_or_the_merged_settings() {
    let sources = parse_claude_effort_cap_sources(Some(&json!({
        "effective": { "maxEffortLevel": "max" },
        "sources": [
            { "settings": { "maxEffortLevel": "nonsense" } },
            { "settings": { "modelSettings": { "m": { "maxEffortLevel": "low" }, "n": {} } } },
            "ignored",
        ],
    })))
    .unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].max_effort_level, None);
    assert_eq!(
        sources[0].model_max_effort_levels,
        Some(vec![("m".to_owned(), "low".to_owned())])
    );
    assert_eq!(
        parse_claude_effort_cap_sources(Some(&json!({ "sources": [] }))),
        None
    );
    assert_eq!(parse_claude_effort_cap_sources(None), None);
}

#[test]
fn slash_commands_merge_by_lowercase_name() {
    assert_eq!(
        dedupe_slash_commands(vec![
            json!({ "name": "Init" }),
            json!({ "name": " " }),
            json!({ "name": "other" }),
            json!({ "name": "init", "description": "Set up", "input": { "hint": "dir" } }),
            json!({ "name": "INIT", "description": "Later", "input": { "hint": "later" } }),
        ]),
        vec![
            json!({ "name": "Init", "description": "Set up", "input": { "hint": "dir" } }),
            json!({ "name": "other" }),
        ]
    );
    assert_eq!(
        parse_claude_initialization_commands(Some(&json!([
            { "name": "a", "argumentHint": " <path> " },
            { "name": "" },
        ]))),
        vec![json!({ "name": "a", "input": { "hint": "<path>" } })]
    );
}

fn commands(result: Result<(i64, &'static str), &'static str>) -> ProbeCommands {
    let spawn_and_collect: SpawnAndCollectFn = Arc::new(move |_, args, environment, _| {
        assert_eq!(args, ["--version"]);
        assert_eq!(
            environment.get("MISE_OFFLINE").map(String::as_str),
            Some("1")
        );
        ready(
            result
                .map(|(code, stdout)| CommandResult {
                    stdout: stdout.to_owned(),
                    stderr: String::new(),
                    code,
                })
                .map_err(str::to_owned),
        )
        .boxed()
    });
    ProbeCommands {
        spawn_and_collect,
        sleep: never(),
    }
}

fn installed() -> ProbeCommands {
    commands(Ok((0, "2.1.999 (Claude Code)")))
}

async fn check(
    commands: &ProbeCommands,
    settings: &ClaudeProviderSettings,
    environment: &[(String, String)],
    home: &str,
    capabilities: Result<Option<ClaudeCapabilitiesProbe>, ClaudeCapabilitiesProbeError>,
) -> Map<String, Value> {
    check_claude_provider_status(
        &host(never(), home),
        commands,
        ClaudeStatusCheck {
            settings,
            resolve_capabilities: Some(ready(capabilities).boxed()),
            environment,
            cwd: Some(home),
            model_catalog: &catalog(),
            scoped_limit_names: None,
            resolve_reset_credits: Some(Box::new(|version| {
                ready(Some(json!({ "availableCount": 1, "version": version }))).boxed()
            })),
            auto_disabled: false,
        },
    )
    .await
}

fn account() -> ClaudeCapabilitiesProbe {
    ClaudeCapabilitiesProbe {
        email: Some("a@example.com".to_owned()),
        subscription_type: Some("max".to_owned()),
        token_source: Some("oauth".to_owned()),
        ..ClaudeCapabilitiesProbe::default()
    }
}

#[tokio::test]
async fn disabled_and_pending_providers_say_so() {
    let (_directory, home) = home();
    let mut disabled = settings(&home);
    disabled.enabled = false;
    let draft = check(&installed(), &disabled, &[], &home, Ok(None)).await;
    assert_eq!(draft["status"], "disabled");
    assert_eq!(draft["message"], "Claude is disabled in Ortres settings.");
    assert_eq!(draft["installed"], false);

    let draft = make_pending_claude_provider(&disabled, &catalog(), CHECKED_AT);
    assert_eq!(draft["message"], "Claude is disabled in Ortres settings.");
    let draft = make_pending_claude_provider(&settings(&home), &catalog(), CHECKED_AT);
    assert_eq!(
        draft["message"],
        "Claude provider status has not been checked in this session yet."
    );
    assert_eq!(draft["status"], "warning");
    assert_eq!(draft["checkedAt"], CHECKED_AT);
    assert!(!draft["models"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn the_version_probe_explains_each_failure() {
    let (_directory, home) = home();
    let cases = [
        (
            commands(Err("NotFound: claude")),
            false,
            "Claude Agent CLI (`claude`) was not found on PATH.",
        ),
        (
            commands(Err("permission denied")),
            true,
            "Failed to execute Claude Agent CLI health check.",
        ),
        (
            commands(Ok((2, ""))),
            true,
            "Claude Agent CLI is installed but failed to run.",
        ),
        (
            ProbeCommands {
                spawn_and_collect: Arc::new(|_, _, _, _| pending().boxed()),
                sleep: ends(Duration::from_secs(20)),
            },
            true,
            "Claude Agent CLI is installed but failed to run. Timed out while running command.",
        ),
    ];
    for (commands, installed, message) in cases {
        let draft = check(&commands, &settings(&home), &[], &home, Ok(None)).await;
        assert_eq!(draft["status"], "error", "{message}");
        assert_eq!(draft["installed"], installed, "{message}");
        assert_eq!(draft["message"], message);
    }
}

#[tokio::test]
async fn a_probe_without_an_account_warns() {
    let (_directory, home) = home();
    let cases = [
        (
            Err(ClaudeCapabilitiesProbeError::Timeout),
            "Timed out after 25s while checking Claude account status.",
        ),
        (
            Err(ClaudeCapabilitiesProbeError::Sdk(
                ClaudeCapabilitiesProbeSdkError {
                    operation: "initialize",
                    cause: "nope".to_owned(),
                },
            )),
            "Claude Agent CLI failed while checking account status.",
        ),
        (
            Ok(None),
            "Could not verify Claude authentication status from initialization result.",
        ),
    ];
    for (capabilities, message) in cases {
        let draft = check(&installed(), &settings(&home), &[], &home, capabilities).await;
        assert_eq!(draft["status"], "warning", "{message}");
        assert_eq!(draft["message"], message);
        assert_eq!(draft["slashCommands"][0]["name"], "compact");
    }
}

#[tokio::test]
async fn token_source_none_is_signed_out() {
    let (_directory, home) = home();
    let signed_out = || {
        Ok(Some(ClaudeCapabilitiesProbe {
            token_source: Some("none".to_owned()),
            ..ClaudeCapabilitiesProbe::default()
        }))
    };
    let draft = check(
        &installed(),
        &settings(""),
        &environment(&home, &[]),
        &home,
        signed_out(),
    )
    .await;
    assert_eq!(draft["status"], "error");
    assert_eq!(draft["auth"], json!({ "status": "unauthenticated" }));
    assert_eq!(
        draft["message"],
        "Claude Code is not authenticated. Run `claude auth login` and try again."
    );

    let draft = check(&installed(), &settings(&home), &[], &home, signed_out()).await;
    let message = draft["message"].as_str().unwrap();
    assert!(message.contains("CLAUDE_CONFIG_DIR set to"), "{message}");
}

#[tokio::test]
async fn an_account_is_ready_with_its_usage() {
    let (_directory, home) = home();
    let capabilities = ClaudeCapabilitiesProbe {
        usage: Some(ClaudeUsageResponse {
            rate_limits_available: Some(true),
            rate_limits: Some(json!({ "five_hour": { "utilization": 12.0 } })),
        }),
        usage_checked_at: Some("2026-01-02T00:00:00.000Z".to_owned()),
        ..account()
    };
    let draft = check(
        &installed(),
        &settings(&home),
        &[],
        &home,
        Ok(Some(capabilities)),
    )
    .await;
    assert_eq!(draft["status"], "ready");
    assert_eq!(draft["version"], "2.1.999");
    assert_eq!(draft["auth"]["status"], "authenticated");
    assert_eq!(draft["auth"]["email"], "a@example.com");
    assert_eq!(draft["auth"]["type"], "max");
    assert_eq!(
        draft["usageLimits"]["checkedAt"],
        "2026-01-02T00:00:00.000Z"
    );
    assert_eq!(draft["usageLimits"]["windows"][0]["usedPercent"], 12.0);
    assert_eq!(draft["usageLimits"]["resetCredits"]["version"], "2.1.999");
}

#[tokio::test]
async fn failed_usage_is_unavailable_and_asks_for_no_credits() {
    let (_directory, home) = home();
    let draft = check(
        &installed(),
        &settings(&home),
        &[],
        &home,
        Ok(Some(account())),
    )
    .await;
    assert_eq!(draft["status"], "ready");
    assert_eq!(
        draft["usageLimits"]["unavailable"],
        json!({ "reason": "probeFailed" })
    );
    assert!(draft["usageLimits"].get("resetCredits").is_none());
}

#[tokio::test]
async fn bedrock_and_custom_endpoints_name_their_auth() {
    let (_directory, home) = home();
    let bedrock = ClaudeCapabilitiesProbe {
        api_provider: Some("bedrock".to_owned()),
        ..ClaudeCapabilitiesProbe::default()
    };
    let draft = check(
        &installed(),
        &settings(&home),
        &[],
        &home,
        Ok(Some(bedrock)),
    )
    .await;
    assert_eq!(draft["auth"]["label"], "Amazon Bedrock");

    let proxied = ClaudeCapabilitiesProbe {
        token_source: Some("none".to_owned()),
        ..ClaudeCapabilitiesProbe::default()
    };
    let draft = check(
        &installed(),
        &settings(&home),
        &environment(
            &home,
            &[("ANTHROPIC_BASE_URL", " https://proxy.example:8443/v1 ")],
        ),
        &home,
        Ok(Some(proxied)),
    )
    .await;
    assert_eq!(draft["status"], "ready");
    assert_eq!(draft["auth"]["type"], "customEndpoint");
    assert_eq!(draft["auth"]["endpoint"], "https://proxy.example:8443");
}

#[tokio::test]
async fn workspace_snapshot_keeps_the_machine_fields() {
    let (_directory, home) = home();
    let machine = json!({ "status": "ready", "slashCommands": [] });
    let machine = machine.as_object().unwrap();
    let host = host(never(), &home);
    let mut disabled = settings(&home);
    disabled.enabled = false;
    let snapshot = probe_claude_workspace_snapshot(
        &host,
        &disabled,
        machine,
        &home,
        &[],
        false,
        full_script().connect(),
    )
    .await;
    assert_eq!(&snapshot, machine);

    let snapshot = probe_claude_workspace_snapshot(
        &host,
        &settings(&home),
        machine,
        &home,
        &[],
        false,
        full_script().connect(),
    )
    .await;
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot["slashCommands"][1]["name"], "review");
    assert_eq!(snapshot["slashCommandsPending"], false);

    let script = Script {
        answers: vec![("initialize", Err("nope"))],
        ..Script::default()
    };
    let snapshot = probe_claude_workspace_snapshot(
        &host,
        &settings(&home),
        machine,
        &home,
        &[],
        false,
        script.connect(),
    )
    .await;
    assert_eq!(snapshot["slashCommandsPending"], true);

    let gone = format!("{home}/deleted-worktree");
    let script = full_script();
    let sent = Arc::clone(&script.sent);
    let snapshot = probe_claude_workspace_snapshot(
        &host,
        &settings(&home),
        machine,
        &gone,
        &[],
        false,
        script.connect(),
    )
    .await;
    assert_eq!(snapshot["slashCommandsPending"], false);
    assert_eq!(snapshot["slashCommands"].as_array().unwrap().len(), 1);
    assert!(sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn workspace_snapshot_leaves_auto_out_when_the_project_settings_disable_it() {
    let (_directory, home) = home();
    let machine = json!({
        "status": "ready",
        "supportedRuntimeModes": ["approval-required", "auto-accept-edits", "auto", "full-access"],
    });
    let machine = machine.as_object().unwrap();
    let host = host(never(), &home);
    let snapshot = probe_claude_workspace_snapshot(
        &host,
        &settings(&home),
        machine,
        &home,
        &[],
        true,
        full_script().connect(),
    )
    .await;
    assert_eq!(
        snapshot["supportedRuntimeModes"],
        json!(["approval-required", "auto-accept-edits", "full-access"])
    );
    let snapshot = probe_claude_workspace_snapshot(
        &host,
        &settings(&home),
        machine,
        &home,
        &[],
        false,
        full_script().connect(),
    )
    .await;
    assert_eq!(
        snapshot["supportedRuntimeModes"],
        machine["supportedRuntimeModes"]
    );
}

async fn status_with_auto_disabled(
    settings: &ClaudeProviderSettings,
    home: &str,
    auto_disabled: bool,
) -> Map<String, Value> {
    check_claude_provider_status(
        &host(never(), home),
        &installed(),
        ClaudeStatusCheck {
            settings,
            resolve_capabilities: Some(ready(Ok(Some(ClaudeCapabilitiesProbe::default()))).boxed()),
            environment: &[],
            cwd: Some(home),
            model_catalog: &catalog(),
            scoped_limit_names: None,
            resolve_reset_credits: None,
            auto_disabled,
        },
    )
    .await
}

#[tokio::test]
async fn supported_runtime_modes_leave_auto_out_only_when_claude_settings_disable_it() {
    let (_directory, home) = home();
    let allowed = status_with_auto_disabled(&settings(&home), &home, false).await;
    assert_eq!(allowed.get("supportedRuntimeModes"), None);
    let disabled = status_with_auto_disabled(&settings(&home), &home, true).await;
    assert_eq!(
        disabled["supportedRuntimeModes"],
        json!(["approval-required", "auto-accept-edits", "full-access"])
    );
}

const NOT_SIGNED_IN: &str =
    "Claude Code is not authenticated. Run `claude auth login` and try again.";

/// The `checkClaudeProviderStatus` of the TypeScript cases: a CLI of version 1.0.0.
async fn status_of(
    settings: &ClaudeProviderSettings,
    capabilities: ClaudeCapabilitiesProbe,
    environment: &[(String, String)],
    home: &str,
    cwd: &str,
    model_catalog: &ClaudeModelCatalog,
) -> Map<String, Value> {
    check_claude_provider_status(
        &host(never(), home),
        &commands(Ok((0, "1.0.0\n"))),
        ClaudeStatusCheck {
            settings,
            resolve_capabilities: Some(ready(Ok(Some(capabilities))).boxed()),
            environment,
            cwd: Some(cwd),
            model_catalog,
            scoped_limit_names: None,
            resolve_reset_credits: None,
            auto_disabled: false,
        },
    )
    .await
}

fn signed_out() -> ClaudeCapabilitiesProbe {
    ClaudeCapabilitiesProbe {
        token_source: Some("none".to_owned()),
        api_key_source: Some("none".to_owned()),
        api_provider: Some("firstParty".to_owned()),
        ..ClaudeCapabilitiesProbe::default()
    }
}

/// `status_of` with the default settings in an empty home.
async fn default_status(
    capabilities: ClaudeCapabilitiesProbe,
    environment: &[(&str, &str)],
) -> Map<String, Value> {
    let (_directory, home) = home();
    status_of(
        &settings(""),
        capabilities,
        &self::environment(&home, environment),
        &home,
        &home,
        &catalog(),
    )
    .await
}

fn model_of<'a>(status: &'a Map<String, Value>, slug: &str) -> &'a Value {
    status["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["slug"] == slug)
        .unwrap()
}

// ProviderRegistry.test.ts:4902 adds models Claude Code reports that the catalog does not know
#[tokio::test]
async fn adds_reported_models_the_catalog_does_not_know() {
    let (_directory, home) = home();
    let mut settings = settings("");
    settings.custom_models = json!([{ "slug": "gateway/kimi-3[1m]", "name": "Kimi (mine)" }]);
    let reported = json!([
        { "value": "default", "displayName": "Default", "description": "" },
        { "value": "sonnet", "displayName": "Sonnet", "description": "" },
        { "value": "claude-haiku-4-5[1m]", "displayName": "Haiku", "description": "" },
        {
            "value": "best",
            "resolvedModel": "claude-opus-5[1m]",
            "displayName": "Best",
            "description": "",
        },
        { "value": "gateway/kimi-3[1m]", "displayName": "Kimi 3", "description": "" },
        { "value": "gateway/glm-5[1m]", "displayName": "GLM 5", "description": "" },
        { "value": "gateway/glm-5", "displayName": "GLM 5 again", "description": "" },
        {
            "value": "gateway/claude-relay",
            "displayName": "Claude Relay",
            "description": "",
            "supportsEffort": true,
            "supportedEffortLevels": ["low", "high"],
        },
    ]);
    let capabilities = ClaudeCapabilitiesProbe {
        models: Some(serde_json::from_value(reported).unwrap()),
        ..ClaudeCapabilitiesProbe::default()
    };
    let model_catalog = catalog();
    let status = status_of(
        &settings,
        capabilities,
        &environment(&home, &[]),
        &home,
        &home,
        &model_catalog,
    )
    .await;
    let known: std::collections::HashSet<&str> = model_catalog
        .models
        .iter()
        .map(|entry| entry.model.slug.as_str())
        .collect();
    let added: Vec<&Value> = status["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|model| !known.contains(model["slug"].as_str().unwrap()))
        .collect();
    let described: Vec<Value> = added
        .iter()
        .map(|model| json!([model["slug"], model["name"], model["isCustom"]]))
        .collect();
    assert_eq!(
        described,
        [
            json!(["gateway/glm-5[1m]", "GLM 5", false]),
            json!(["gateway/claude-relay", "Claude Relay", false]),
            json!(["gateway/kimi-3[1m]", "Kimi (mine)", true]),
        ]
    );
    assert_eq!(added[0]["capabilities"]["optionDescriptors"], json!([]));
    assert_eq!(
        added[1]["capabilities"]["optionDescriptors"],
        json!([{
            "id": "effort",
            "label": "Reasoning",
            "type": "select",
            "options": [
                { "id": "default", "label": "Default", "isDefault": true },
                { "id": "low", "label": "Low" },
                { "id": "high", "label": "High" },
            ],
        }])
    );
}

/// Runs the program with exactly the given environment.
#[cfg(unix)]
fn runs_programs() -> SpawnAndCollectFn {
    Arc::new(|program, args, environment, cwd| {
        async move {
            let mut command = tokio::process::Command::new(program);
            command.args(args).env_clear().envs(environment);
            command.stdin(std::process::Stdio::null());
            if let Some(cwd) = cwd {
                command.current_dir(cwd);
            }
            let output = command
                .output()
                .await
                .map_err(|error| format!("{:?}: {error}", error.kind()))?;
            let code = output.status.code().ok_or("ended by a signal")?;
            Ok(CommandResult {
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                code: i64::from(code),
            })
        }
        .boxed()
    })
}

// ProviderRegistry.test.ts:4968 does not let a lazy mise shim install Claude during a status
// check (#33415). The TypeScript case also returns at once on Windows.
#[cfg(unix)]
#[tokio::test]
async fn a_status_check_does_not_let_a_lazy_mise_shim_install_claude() {
    let (_directory, home) = home();
    let install_marker = std::path::Path::new(&home).join("installed");
    let binary_path = std::path::Path::new(&home).join("claude");
    // A `lazy = true` mise shim downloads and installs the tool unless MISE_OFFLINE is set.
    let script = [
        "#!/bin/sh".to_owned(),
        "case \"$MISE_OFFLINE\" in".to_owned(),
        "  1|true) cat >&2 <<'EOF'".to_owned(),
        "mise WARN  Failed to resolve tool version list for claude: [/home/u/.config/mise/config.toml] claude@latest: no versions found for claude".to_owned(),
        "mise ERROR Failed to install aqua:anthropics/claude-code@latest: no versions found for claude".to_owned(),
        "mise ERROR Version: 2026.11.5 linux-x64 (2026-11-09)".to_owned(),
        "mise ERROR Run with --verbose or MISE_VERBOSE=1 for more information".to_owned(),
        "EOF".to_owned(),
        "  exit 1 ;;".to_owned(),
        "esac".to_owned(),
        format!("touch \"{}\"", install_marker.display()),
        "echo \"2.1.0 (Claude Code)\"".to_owned(),
    ]
    .join("\n");
    crate::test_program::write_program(&binary_path, script);
    let mut settings = settings("");
    settings.home.binary_path = binary_path.to_string_lossy().into_owned();
    let variables: Vec<(String, String)> = std::env::vars()
        .filter(|(name, _)| name != "MISE_OFFLINE" && name != "HOME")
        .chain(std::iter::once(("HOME".to_owned(), home.clone())))
        .collect();
    let commands = ProbeCommands {
        spawn_and_collect: runs_programs(),
        sleep: never(),
    };
    let status = check_claude_provider_status(
        &host(never(), &home),
        &commands,
        ClaudeStatusCheck {
            settings: &settings,
            resolve_capabilities: Some(ready(Ok(Some(ClaudeCapabilitiesProbe::default()))).boxed()),
            environment: &variables,
            cwd: Some(&home),
            model_catalog: &catalog(),
            scoped_limit_names: None,
            resolve_reset_credits: None,
            auto_disabled: false,
        },
    )
    .await;
    assert!(
        !install_marker.exists(),
        "the Claude --version status probe let mise install Claude"
    );
    assert_eq!(
        status["version"],
        Value::Null,
        "mise's own version is not Claude's"
    );
}

// ProviderRegistry.test.ts:5011 reports a logged-out CLI as unauthenticated
#[tokio::test]
async fn reports_a_logged_out_cli_as_unauthenticated() {
    let status = default_status(signed_out(), &[("ANTHROPIC_BASE_URL", "")]).await;
    assert_eq!(status["status"], "error");
    assert_eq!(status["auth"]["status"], "unauthenticated");
}

// ProviderRegistry.test.ts:5035 tells a logged-out instance on $name where to sign in
#[tokio::test]
async fn tells_a_logged_out_instance_where_to_sign_in() {
    for (home_path, inherited, config_dir) in [
        ("/srv/claude-personal", None, Some("/srv/claude-personal")),
        ("", Some("/srv/claude-work"), Some("/srv/claude-work")),
        ("", None, None),
    ] {
        let (_directory, home) = home();
        let mut extra = vec![("ANTHROPIC_BASE_URL", "")];
        if let Some(inherited) = inherited {
            extra.push(("CLAUDE_CONFIG_DIR", inherited));
        }
        let status = status_of(
            &settings(home_path),
            signed_out(),
            &environment(&home, &extra),
            &home,
            &home,
            &catalog(),
        )
        .await;
        assert_eq!(status["auth"]["status"], "unauthenticated");
        let message = status["message"].as_str().unwrap();
        match config_dir {
            None => assert_eq!(message, NOT_SIGNED_IN),
            Some(config_dir) => {
                // A home path is resolved to a native path; an inherited value is kept literal.
                let expected = if home_path.is_empty() {
                    config_dir.to_owned()
                } else {
                    std::path::absolute(config_dir)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                };
                let quoted = serde_json::to_string(&expected).unwrap();
                assert!(
                    message.contains(&format!("CLAUDE_CONFIG_DIR set to {quoted}")),
                    "a bare `claude auth login` signs in ~/.claude, not this instance's config \
                     dir: {message}"
                );
            }
        }
    }
}

// ProviderRegistry.test.ts:5093 tells a logged-out CLI which models need a Claude Code update
#[tokio::test]
async fn tells_a_logged_out_cli_which_models_need_an_update() {
    let (_directory, home) = home();
    let model_catalog: ClaudeModelCatalog = serde_json::from_value(json!({
        "models": [{
            "model": {
                "slug": "claude-next",
                "name": "Next",
                "isCustom": false,
                "capabilities": null,
            },
            "runtime": {},
            "compatibility": { "minVersion": "1.1.0" },
        }],
    }))
    .unwrap();
    let status = status_of(
        &settings(""),
        signed_out(),
        &environment(&home, &[("ANTHROPIC_BASE_URL", "")]),
        &home,
        &home,
        &model_catalog,
    )
    .await;
    assert_eq!(status["auth"]["status"], "unauthenticated");
    assert_eq!(
        status["updateRequiredModels"],
        json!([{ "slug": "claude-next", "name": "Next", "minVersion": "1.1.0" }])
    );
}

/// `mergeProviderInstanceEnvironment` with one instance variable over `ANTHROPIC_BASE_URL`.
fn instance_environment(
    home: &str,
    instance: Option<&str>,
    inherited: &str,
) -> Vec<(String, String)> {
    let overrides: Vec<ProviderInstanceEnvironmentVariable> = instance
        .map(|value| ProviderInstanceEnvironmentVariable {
            name: "ANTHROPIC_BASE_URL".to_owned(),
            value: Some(value.to_owned()),
            sensitive: false,
        })
        .into_iter()
        .collect();
    let base = [("HOME", home), ("ANTHROPIC_BASE_URL", inherited)]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into();
    merge_provider_instance_environment(Some(&overrides), &base, home, "linux")
        .into_iter()
        .collect()
}

// ProviderRegistry.test.ts:5129 keeps Claude ready with an empty first-party account: $source
#[tokio::test]
async fn stays_ready_with_an_empty_first_party_account_on_a_custom_endpoint() {
    for (base_url, instance) in [
        ("https://proxy.example/api", None),
        ("https://api.anthropic.com", Some("http://localhost:8080")),
    ] {
        let (_directory, home) = home();
        let status = status_of(
            &settings(""),
            signed_out(),
            &instance_environment(&home, instance, base_url),
            &home,
            &home,
            &catalog(),
        )
        .await;
        assert_eq!(status["status"], "ready");
        assert_eq!(status["auth"]["status"], "authenticated");
        assert_eq!(status["auth"]["type"], "customEndpoint");
        assert_eq!(status["auth"]["label"], "Custom API endpoint");
    }
}

// ProviderRegistry.test.ts:5167 uses the settings endpoint before the process endpoint
#[tokio::test]
async fn uses_the_settings_endpoint_before_the_process_endpoint() {
    for (file, base_url, auth_type, label) in [
        (
            json!({ "env": { "ANTHROPIC_BASE_URL": "https://hub.example.ts.net:8317" } }),
            "https://api.anthropic.com",
            "customEndpoint",
            "Custom API endpoint",
        ),
        (
            json!({ "env": { "ANTHROPIC_BASE_URL": "https://api.anthropic.com" } }),
            "https://proxy.example",
            "apiKey",
            "Claude API Key",
        ),
        (
            json!({}),
            "https://proxy.example",
            "customEndpoint",
            "Custom API endpoint",
        ),
    ] {
        let (_directory, home) = home();
        let (_config_directory, config_dir) = self::home();
        std::fs::write(
            std::path::Path::new(&config_dir).join("settings.json"),
            file.to_string(),
        )
        .unwrap();
        let (_state_directory, state_dir) = self::home();
        let state_claude = std::path::Path::new(&state_dir).join(".claude");
        std::fs::create_dir(&state_claude).unwrap();
        std::fs::write(
            state_claude.join("settings.json"),
            json!({ "env": { "ANTHROPIC_BASE_URL": "https://state-dir.example" } }).to_string(),
        )
        .unwrap();
        let capabilities = ClaudeCapabilitiesProbe {
            token_source: Some("ANTHROPIC_AUTH_TOKEN".to_owned()),
            ..signed_out()
        };
        let status = status_of(
            &settings(&config_dir),
            capabilities,
            &environment(&home, &[("ANTHROPIC_BASE_URL", base_url)]),
            &home,
            &state_dir,
            &catalog(),
        )
        .await;
        assert_eq!(status["status"], "ready");
        assert_eq!(status["auth"]["type"], auth_type);
        assert_eq!(status["auth"]["label"], label);
    }
}

// ProviderRegistry.test.ts:5229 keeps Claude logged out when the instance endpoint is %s
#[tokio::test]
async fn stays_logged_out_for_an_endpoint_that_is_not_custom() {
    for base_url in [
        "https://api.anthropic.com",
        "https://api.anthropic.com:443",
        "https://api.anthropic.com:8443",
        "openrouter.ai/api",
        "localhost:8080",
        "ftp://proxy.example",
    ] {
        let (_directory, home) = home();
        let status = status_of(
            &settings(""),
            signed_out(),
            &instance_environment(&home, Some(base_url), "https://proxy.example/api"),
            &home,
            &home,
            &catalog(),
        )
        .await;
        assert_eq!(status["status"], "error", "{base_url}");
        assert_eq!(status["auth"]["status"], "unauthenticated", "{base_url}");
        assert_eq!(status["auth"].get("type"), None, "{base_url}");
    }
}

// ProviderRegistry.test.ts:5265 keeps an API key install authenticated when it reports no token
// source
#[tokio::test]
async fn an_api_key_install_without_a_token_source_is_authenticated() {
    let capabilities = ClaudeCapabilitiesProbe {
        api_key_source: Some("ANTHROPIC_API_KEY".to_owned()),
        ..signed_out()
    };
    let status = default_status(capabilities, &[]).await;
    assert_eq!(status["status"], "ready");
    assert_eq!(status["auth"]["status"], "authenticated");
    assert_eq!(status["auth"]["label"], "Claude API Key");
}

// ProviderRegistry.test.ts:5289 keeps a CLI that says nothing about its account authenticated
#[tokio::test]
async fn a_cli_that_says_nothing_about_its_account_is_authenticated() {
    let status = default_status(ClaudeCapabilitiesProbe::default(), &[]).await;
    assert_eq!(status["status"], "ready");
    assert_eq!(status["auth"]["status"], "authenticated");
}

// ProviderRegistry.test.ts:5308 advertises Ultracode as a toggle on custom models
#[tokio::test]
async fn advertises_ultracode_as_a_toggle_on_custom_models() {
    let (_directory, home) = home();
    let mut settings = settings("");
    settings.custom_models = json!([{
        "slug": "claude-custom-tuned",
        "capabilities": { "optionDescriptors": [{
            "id": "effort",
            "label": "Reasoning",
            "type": "select",
            "options": [
                { "id": "high", "label": "High", "isDefault": true },
                { "id": "ultracode", "label": "Ultracode" },
            ],
        }] },
    }]);
    let status = status_of(
        &settings,
        ClaudeCapabilitiesProbe::default(),
        &environment(&home, &[]),
        &home,
        &home,
        &catalog(),
    )
    .await;
    let described: Vec<String> =
        model_of(&status, "claude-custom-tuned")["capabilities"]["optionDescriptors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|descriptor| {
                let id = descriptor["id"].as_str().unwrap();
                if descriptor["type"] == "select" {
                    let options: Vec<&str> = descriptor["options"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|option| option["id"].as_str().unwrap())
                        .collect();
                    format!("{id}:{}", options.join("|"))
                } else {
                    format!("{id}:{}", descriptor["type"].as_str().unwrap())
                }
            })
            .collect();
    assert_eq!(described, ["effort:high|xhigh", "ultracode:boolean"]);
}
