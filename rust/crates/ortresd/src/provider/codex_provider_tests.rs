//! The Codex cases of `apps/server/src/provider/ProviderRegistry.test.ts` (`PR`) and
//! `CodexProvider.test.ts` (`CP`); the line above a test is the one of its TypeScript case. A
//! test without one covers a branch that no TypeScript case reaches.

use std::future::{pending, ready};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use ortres_provider::codex_app_server::client::make;
use ortres_provider::codex_app_server::stdio::make_child_stdio;
use ortres_provider::codex_models::map_codex_model_capabilities;
use ortres_provider::server_status::CommandResult;
use pretty_assertions::assert_eq;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::sync::{Notify, mpsc, oneshot};

use super::*;
use crate::provider::model_manifest::BUNDLED_MODEL_MANIFEST;
use crate::provider::provider_compatibility::apply_provider_compatibility;

type Timers = (Duration, Vec<(Duration, oneshot::Sender<()>)>);

#[derive(Clone, Default, Debug)]
pub(in crate::provider) struct TestClock(Arc<Mutex<Timers>>);

impl TestClock {
    fn now_ms(&self) -> i64 {
        i64::try_from(self.0.lock().unwrap().0.as_millis()).unwrap()
    }

    pub(in crate::provider) fn sleep(&self, duration: Duration) -> BoxFuture<'static, ()> {
        let (wake, woken) = oneshot::channel();
        let mut timers = self.0.lock().unwrap();
        let deadline = timers.0 + duration;
        timers.1.push((deadline, wake));
        async move {
            let _ = woken.await;
        }
        .boxed()
    }

    /// Fires every timer due within `duration`, in order, and runs the tasks each one wakes.
    pub(in crate::provider) async fn adjust(&self, duration: Duration) {
        let target = self.0.lock().unwrap().0 + duration;
        loop {
            for _ in 0..200 {
                tokio::task::yield_now().await;
            }
            let mut timers = self.0.lock().unwrap();
            timers.1.retain(|(_, wake)| !wake.is_closed());
            let due = (0..timers.1.len())
                .filter(|index| timers.1[*index].0 <= target)
                .min_by_key(|index| timers.1[*index].0);
            let Some(due) = due else {
                timers.0 = target;
                return;
            };
            let (deadline, wake) = timers.1.remove(due);
            timers.0 = deadline;
            let _ = wake.send(());
        }
    }
}

pub(in crate::provider) type Commands =
    Arc<Mutex<Vec<(String, Vec<String>, HashMap<String, String>)>>>;

pub(in crate::provider) struct Harness {
    pub(in crate::provider) services: CodexProviderServices,
    pub(in crate::provider) clock: TestClock,
    pub(in crate::provider) commands: Commands,
}

fn no_app_server() -> OpenCodexAppServer {
    Arc::new(|_| panic!("no app-server expected"))
}

pub(in crate::provider) fn harness(
    open_app_server: OpenCodexAppServer,
    command_result: Result<CommandResult, String>,
) -> Harness {
    let clock = TestClock::default();
    let commands = Commands::default();
    let services = CodexProviderServices {
        open_app_server,
        commands: ProbeCommands {
            spawn_and_collect: {
                let commands = Arc::clone(&commands);
                Arc::new(move |command, args, environment, _| {
                    commands.lock().unwrap().push((command, args, environment));
                    Box::pin(ready(command_result.clone()))
                })
            },
            sleep: {
                let clock = clock.clone();
                Arc::new(move |duration| clock.sleep(duration))
            },
        },
        home: "/home/me".to_owned(),
        now_ms: {
            let clock = clock.clone();
            Arc::new(move || clock.now_ms())
        },
        now_iso: Arc::new(|| "2026-01-01T00:00:00.000Z".to_owned()),
    };
    Harness {
        services,
        clock,
        commands,
    }
}

pub(in crate::provider) fn output(stdout: &str, code: i64) -> Result<CommandResult, String> {
    Ok(CommandResult {
        stdout: stdout.to_owned(),
        stderr: String::new(),
        code,
    })
}

/// Answers a request frame with the `result` or `error` part of its response.
pub(in crate::provider) type Answer = Arc<dyn Fn(Value) -> BoxFuture<'static, Value> + Send + Sync>;

pub(in crate::provider) struct FakeAppServer {
    pub(in crate::provider) command: ChildCommand,
    pub(in crate::provider) crash: Arc<Notify>,
    pub(in crate::provider) closed: Arc<AtomicBool>,
}

pub(in crate::provider) type FakeAppServers = Arc<Mutex<Vec<FakeAppServer>>>;

pub(in crate::provider) fn fake_app_servers(
    answer: Answer,
) -> (OpenCodexAppServer, FakeAppServers) {
    let servers = FakeAppServers::default();
    let open: OpenCodexAppServer = {
        let servers = Arc::clone(&servers);
        Arc::new(move |command| {
            let (stdout, mut answers) = tokio::io::duplex(64 * 1024);
            let (stdin, requests) = tokio::io::duplex(64 * 1024);
            let options = CodexAppServerClientOptions::new(Arc::new(|_, _| {}));
            let stdio = make_child_stdio(Some(stdout), Some(stdin), ready(()));
            let client = make(stdio, options, None);
            let (crash, closed) = (Arc::new(Notify::new()), Arc::new(AtomicBool::new(false)));
            let (send, mut responses) = mpsc::unbounded_channel::<String>();
            let (crashed, answer) = (Arc::clone(&crash), Arc::clone(&answer));
            tokio::spawn(async move {
                let read = async {
                    let mut lines = BufReader::new(requests).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let frame: Value = serde_json::from_str(&line).unwrap();
                        let id = frame["id"].clone();
                        if id.is_null() {
                            continue;
                        }
                        let (response, send) = (answer(frame), send.clone());
                        tokio::spawn(async move {
                            let mut response = response.await;
                            response["id"] = id;
                            let _ = send.send(format!("{response}\n"));
                        });
                    }
                };
                let write = async {
                    while let Some(response) = responses.recv().await {
                        if answers.write_all(response.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                };
                tokio::select! {
                    () = read => {}
                    () = write => {}
                    () = crashed.notified() => {}
                }
            });
            servers.lock().unwrap().push(FakeAppServer {
                command,
                crash,
                closed: Arc::clone(&closed),
            });
            Ok(CodexAppServerSession::with_release(client, move || {
                closed.store(true, Ordering::SeqCst);
            }))
        })
    };
    (open, servers)
}

/// Answers each method with the result listed for it, and any other with an error.
pub(in crate::provider) fn answers(results: Value) -> Answer {
    Arc::new(move |frame| {
        let method = frame["method"].as_str().unwrap();
        let response = match results.get(method) {
            Some(result) => json!({ "result": result }),
            None => json!({ "error": { "code": -32601, "message": "unknown method" } }),
        };
        ready(response).boxed()
    })
}

pub(in crate::provider) fn initialize_result(codex_home: &str) -> Value {
    json!({
        "userAgent": "codex_cli_rs/0.167.0 (Linux)",
        "codexHome": codex_home,
        "platformFamily": "unix",
        "platformOs": "linux",
    })
}

pub(in crate::provider) fn settings(value: Value) -> CodexSettings {
    let mut settings: CodexSettings = serde_json::from_value(value).unwrap();
    settings.enabled = true;
    settings
}

fn codex_model(slug: &str, cyber: Option<&[&str]>) -> ProviderModel {
    let mut model = json!({
        "model": slug,
        "displayName": slug,
        "isDefault": false,
        "defaultReasoningEffort": "medium",
        "supportedReasoningEfforts": [],
        "additionalSpeedTiers": [],
    });
    if let Some(cyber) = cyber {
        model["availableAccessPrograms"] = json!({ "cyber": cyber });
    }
    let capabilities = map_codex_model_capabilities(&serde_json::from_value(model).unwrap());
    ProviderModel {
        slug: slug.to_owned(),
        name: slug.to_owned(),
        is_custom: false,
        is_default: None,
        capabilities: Some(capabilities),
    }
}

/// `makeCodexProbeSnapshot`.
fn probe_snapshot() -> CodexAppServerProviderSnapshot {
    CodexAppServerProviderSnapshot {
        version: Some("1.0.0".to_owned()),
        account: json!({
            "account": { "type": "chatgpt", "email": "test@example.com", "planType": "pro" },
            "requiresOpenaiAuth": false,
        }),
        models: Some(vec![codex_model("gpt-live-codex", None)]),
        ..CodexAppServerProviderSnapshot::default()
    }
}

fn probe_with(result: Result<CodexAppServerProviderSnapshot, CodexAppServerError>) -> CodexProbe {
    Arc::new(move |_| ready(result.clone()).boxed())
}

async fn check(settings: &CodexSettings, snapshot: CodexAppServerProviderSnapshot) -> Value {
    let harness = harness(no_app_server(), output("", 0));
    let status = check_codex_provider_status(
        &harness.services,
        settings,
        Some(&probe_with(Ok(snapshot))),
        &HashMap::new(),
        None,
    )
    .await;
    Value::Object(status)
}

fn process_exited() -> CodexAppServerError {
    CodexAppServerError::ProcessExited {
        code: Some(1),
        signal: None,
        pid: None,
        stderr: None,
    }
}

const PROBE_FAILED: &str = "Codex app-server provider probe failed: ";

fn message(status: &Value) -> &str {
    status["message"].as_str().unwrap_or_default()
}

// PR:597
#[tokio::test]
async fn uses_the_app_server_account_and_model_list_for_provider_status() {
    let skill = json!({
        "name": "github:gh-fix-ci",
        "path": "/Users/test/.codex/skills/gh-fix-ci/SKILL.md",
        "enabled": true,
        "displayName": "CI Debug",
        "shortDescription": "Debug failing GitHub Actions checks",
    });
    let snapshot = CodexAppServerProviderSnapshot {
        skills: vec![skill.clone()],
        ..probe_snapshot()
    };
    let status = check(&settings(json!({})), snapshot).await;
    assert_eq!(status["status"], "ready");
    assert_eq!(status["installed"], true);
    assert_eq!(status["version"], "1.0.0");
    assert_eq!(
        status["auth"],
        json!({
            "status": "authenticated",
            "type": "chatgpt",
            "label": "ChatGPT Pro 200 Subscription",
            "email": "test@example.com",
        })
    );
    assert_eq!(
        status["setup"],
        json!({ "canAuthenticate": false, "canInstall": false })
    );
    assert_eq!(status["models"].as_array().unwrap().len(), 1);
    assert_eq!(status["models"][0]["slug"], "gpt-live-codex");
    assert_eq!(status["skills"], json!([skill]));
    assert_eq!(
        status["slashCommands"].as_array().unwrap()[1..],
        [
            json!({
                "name": "goal",
                "description": "Set a goal Codex keeps working toward until it is done",
                "input": { "hint": "Objective, or pause, resume, clear" },
            }),
            json!({
                "name": "feedback",
                "description": "Send this thread and Codex logs to OpenAI",
                "input": { "hint": "Describe the issue (optional)" },
            }),
        ]
    );
    assert_eq!(
        status["usageLimits"]["unavailable"]["reason"],
        "unsupported"
    );
}

async fn check_slow_probe(environment: HashMap<String, String>) -> Value {
    let Harness {
        services, clock, ..
    } = harness(no_app_server(), output("", 0));
    let probe: CodexProbe = {
        let clock = clock.clone();
        Arc::new(move |_| {
            let slow = clock.sleep(Duration::from_secs(22));
            async move {
                slow.await;
                Ok(probe_snapshot())
            }
            .boxed()
        })
    };
    let check = tokio::spawn(async move {
        let settings = settings(json!({}));
        check_codex_provider_status(&services, &settings, Some(&probe), &environment, None).await
    });
    clock.adjust(Duration::from_secs(22)).await;
    Value::Object(check.await.unwrap())
}

// PR:654
#[tokio::test]
async fn allows_a_slow_successful_codex_probe_with_a_configured_budget() {
    let budget = ("ORTRES_CODEX_PROBE_TIMEOUT_MS", "60000");
    let environment = HashMap::from([(budget.0.to_owned(), budget.1.to_owned())]);
    let status = check_slow_probe(environment).await;
    assert_eq!(status["status"], "ready");
    assert_eq!(status["auth"]["status"], "authenticated");
}

#[tokio::test]
async fn reports_a_probe_that_exceeds_the_default_budget() {
    let status = check_slow_probe(HashMap::new()).await;
    assert_eq!(status["status"], "error");
    assert_eq!(status["installed"], true);
    assert_eq!(
        message(&status),
        "Timed out while checking Codex app-server provider status."
    );
}

fn read_usage(plan_type: Value, account_id: Option<&str>) -> CodexAppServerProviderSnapshot {
    CodexAppServerProviderSnapshot {
        rate_limits: Some(CodexRateLimitsProbe::Read {
            snapshot: json!({ "planType": plan_type }),
            rate_limits_by_limit_id: Value::Null,
            reset_credits: Value::Null,
            account_id: account_id.map(str::to_owned),
        }),
        ..probe_snapshot()
    }
}

// PR:668
#[tokio::test]
async fn labels_the_plan_the_usage_read_reports_over_the_cached_login_plan() {
    for (plan_type, label) in [
        (json!("free"), "ChatGPT Free Subscription"),
        (Value::Null, "ChatGPT Pro 200 Subscription"),
        (json!("unknown"), "ChatGPT Pro 200 Subscription"),
    ] {
        let status = check(&settings(json!({})), read_usage(plan_type, None)).await;
        assert_eq!(status["auth"]["label"], label);
    }
}

// PR:690
#[tokio::test]
async fn keeps_the_chat_gpt_account_id_out_of_the_snapshot_clients_receive() {
    let account_id = "8f2c1d4e-0b6a-4c3e-9f1a-2d7b5e8c0a91";
    let snapshot = read_usage(json!("pro"), Some(account_id));
    let status = check(&settings(json!({})), snapshot).await;
    assert_eq!(
        status["auth"]["workspaceId"],
        provider_workspace_id_digest(account_id)
    );
    assert!(!status.to_string().contains(account_id));
}

fn signed_out(requires_openai_auth: bool) -> CodexAppServerProviderSnapshot {
    CodexAppServerProviderSnapshot {
        account: json!({ "account": null, "requiresOpenaiAuth": requires_openai_auth }),
        ..probe_snapshot()
    }
}

// PR:706
#[tokio::test]
async fn returns_unauthenticated_when_app_server_requires_open_ai_auth() {
    let status = check(&settings(json!({})), signed_out(true)).await;
    let hint = "Codex CLI is not authenticated. Run `codex login` and try again.";
    assert_eq!(status["status"], "error");
    assert_eq!(status["auth"], json!({ "status": "unauthenticated" }));
    assert_eq!(message(&status), hint);
    assert_eq!(
        status["usageLimits"]["unavailable"],
        json!({ "reason": "probeFailed", "message": hint })
    );
}

// PR:732
#[tokio::test]
async fn names_the_instances_codex_home_in_the_sign_in_hint_for_a_custom_home() {
    let settings = settings(json!({ "binaryPath": "codex", "homePath": "/srv/codex-work-home" }));
    let status = check(&settings, signed_out(true)).await;
    assert_eq!(status["auth"]["status"], "unauthenticated");
    assert_eq!(
        message(&status),
        "Codex CLI is not authenticated. Run `codex login` with CODEX_HOME set to \"/srv/codex-work-home\" and try again."
    );
}

// PR:751
#[tokio::test]
async fn returns_ready_with_unknown_auth_when_app_server_does_not_require_open_ai_auth() {
    let status = check(&settings(json!({})), signed_out(false)).await;
    assert_eq!(status["status"], "ready");
    assert_eq!(status["auth"], json!({ "status": "unknown" }));
}

// PR:769
#[tokio::test]
async fn offers_cyber_access_only_on_catalog_models_that_advertise_it() {
    async fn default_programs(snapshot: CodexAppServerProviderSnapshot) -> Value {
        let snapshot = CodexAppServerProviderSnapshot {
            models: Some(vec![
                codex_model("both", Some(&["standard", "daybreakBlue"])),
                codex_model("daybreak-only", Some(&["daybreakBlue"])),
                codex_model("plain", None),
            ]),
            ..snapshot
        };
        let settings = settings(json!({ "customModels": ["my-model"] }));
        let status = check(&settings, snapshot).await;
        let programs = array(&status["models"]).iter().map(|model| {
            let program = array(&model["capabilities"]["optionDescriptors"])
                .iter()
                .find(|option| is_select(option, "cyberAccessProgram"))
                .map(|descriptor| match &descriptor["currentValue"] {
                    Value::Null => json!("no default"),
                    value => value.clone(),
                });
            let slug = model["slug"].as_str().unwrap().to_owned();
            (slug, program.unwrap_or_default())
        });
        Value::Object(programs.collect())
    }
    let programs = |both: Value, daybreak_only: Value| {
        json!({
            "both": both, "daybreak-only": daybreak_only, "plain": null, "my-model": null,
        })
    };

    let daybreak = |enabled| CodexAppServerProviderSnapshot {
        daybreak_enabled: enabled,
        ..probe_snapshot()
    };
    assert_eq!(
        default_programs(daybreak(Some(false))).await,
        programs(json!("standard"), json!("daybreakBlue"))
    );
    assert_eq!(
        default_programs(daybreak(Some(true))).await,
        programs(json!("daybreakBlue"), json!("daybreakBlue"))
    );
    // An unread config keeps the choice but cannot know Codex's default.
    assert_eq!(
        default_programs(daybreak(None)).await,
        programs(json!("no default"), json!("no default"))
    );
    let api_key = CodexAppServerProviderSnapshot {
        account: json!({ "account": { "type": "apiKey" }, "requiresOpenaiAuth": false }),
        cyber_access_programs_unavailable: true,
        ..probe_snapshot()
    };
    assert_eq!(
        default_programs(api_key).await,
        programs(Value::Null, Value::Null)
    );
}

/// An app-server that ends before it answers, as a CLI without that subcommand does.
fn obsolete_app_server() -> OpenCodexAppServer {
    Arc::new(|_| {
        let stdio = make_child_stdio(Some(tokio::io::empty()), Some(tokio::io::sink()), ready(()));
        let options = CodexAppServerClientOptions::new(Arc::new(|_, _| {}));
        let client = make(stdio, options, Some(ready(process_exited()).boxed()));
        Ok(CodexAppServerSession::new(client))
    })
}

fn compatibility_status(status: &Value) -> Value {
    let manifest = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
    let mut provider = status.clone();
    provider["instanceId"] = json!("codex");
    provider["driver"] = json!("codex");
    let mut classified =
        apply_provider_compatibility(provider, manifest.compatibility.as_deref(), None);
    classified["compatibilityAdvisory"]["status"].take()
}

// PR:847
#[tokio::test]
async fn reads_the_version_of_a_codex_cli_too_old_to_run_app_server() {
    let harness = harness(obsolete_app_server(), output("0.1.4161006\n", 0));
    let settings = settings(json!({ "binaryPath": "/fake/codex", "homePath": "/codex-home" }));
    let environment = HashMap::from([("FAKE_CODEX_ENV".to_owned(), "kept".to_owned())]);
    let status =
        check_codex_provider_status(&harness.services, &settings, None, &environment, None).await;
    let status = Value::Object(status);
    assert_eq!(status["status"], "error");
    assert_eq!(status["installed"], true);
    assert_eq!(status["version"], "0.1.4161006");
    assert!(message(&status).starts_with(PROBE_FAILED));
    assert_eq!(compatibility_status(&status), "broken");

    // The fallback runs with the provider's environment and CODEX_HOME.
    let commands = harness.commands.lock().unwrap();
    let [(command, args, environment)] = commands.as_slice() else {
        panic!("one command expected");
    };
    assert_eq!(
        (command.as_str(), args.as_slice()),
        ("/fake/codex", &["--version".to_owned()][..])
    );
    assert_eq!(environment["FAKE_CODEX_ENV"], "kept");
    assert_eq!(environment["CODEX_HOME"], "/codex-home");
}

async fn check_obsolete(version_output: Result<CommandResult, String>) -> Value {
    let harness = harness(obsolete_app_server(), version_output);
    let settings = settings(json!({}));
    let environment = HashMap::new();
    let status =
        check_codex_provider_status(&harness.services, &settings, None, &environment, None).await;
    Value::Object(status)
}

// PR:883
#[tokio::test]
async fn keeps_a_prerelease_version_unclassified_instead_of_reading_it_as_stable() {
    let status = check_obsolete(output("codex-cli 0.159.0-alpha.1\n", 0)).await;
    assert_eq!(status["version"], "0.159.0-alpha.1");
    assert_eq!(compatibility_status(&status), "unknown");
}

// PR:905
#[tokio::test]
async fn keeps_the_probe_failure_without_a_version_when_version_also_fails() {
    for failed in [output("codex 0.1.0\n", 3), Err("spawn EACCES".to_owned())] {
        let status = check_obsolete(failed).await;
        assert_eq!(status["status"], "error");
        assert_eq!(status["installed"], true);
        assert_eq!(status["version"], Value::Null);
        assert!(message(&status).starts_with(PROBE_FAILED));
    }
}

// PR:924
#[tokio::test]
async fn bounds_a_hanging_codex_version_fallback_and_releases_its_process_scope() {
    struct Released(Arc<AtomicBool>);
    impl Drop for Released {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let Harness {
        mut services,
        clock,
        ..
    } = harness(no_app_server(), output("", 0));
    let (started, released) = (Arc::new(Notify::new()), Arc::new(AtomicBool::new(false)));
    services.commands.spawn_and_collect = {
        let (started, released) = (Arc::clone(&started), Arc::clone(&released));
        Arc::new(move |_, _, _, _| {
            started.notify_one();
            let released = Released(Arc::clone(&released));
            Box::pin(async move {
                let _released = released;
                pending().await
            })
        })
    };
    let check = tokio::spawn(async move {
        let probe = probe_with(Err(process_exited()));
        let settings = settings(json!({}));
        check_codex_provider_status(&services, &settings, Some(&probe), &HashMap::new(), None).await
    });
    started.notified().await;
    clock.adjust(Duration::from_secs(4)).await;
    let status = Value::Object(check.await.unwrap());
    assert_eq!(status["version"], Value::Null);
    assert_eq!(status["status"], "error");
    assert_eq!(status["installed"], true);
    assert!(message(&status).starts_with(PROBE_FAILED));
    assert!(released.load(Ordering::SeqCst));
}

fn chatgpt_answers(codex_home: &str) -> Value {
    json!({
        "initialize": initialize_result(codex_home),
        "account/read": {
            "account": { "type": "chatgpt", "email": "test@example.com", "planType": "pro" },
            "requiresOpenaiAuth": true,
        },
        "config/read": { "config": {}, "origins": {} },
        "skills/list": { "data": [] },
        "model/list": { "data": [], "nextCursor": null },
    })
}

// PR:954
#[tokio::test]
async fn shows_codex_usage_that_answers_after_three_seconds_inside_the_probe_budget() {
    let usage_requested = Arc::new(Notify::new());
    let clock = Arc::new(OnceCell::<TestClock>::new());
    let answer: Answer = {
        let others = answers(chatgpt_answers("/nonexistent-codex-home"));
        let (usage_requested, clock) = (Arc::clone(&usage_requested), Arc::clone(&clock));
        Arc::new(move |frame| {
            if frame["method"] != "account/rateLimits/read" {
                return others(frame);
            }
            usage_requested.notify_one();
            let slow = clock.get().unwrap().sleep(Duration::from_secs(4));
            async move {
                slow.await;
                json!({ "result": {
                    "rateLimits": {
                        "limitId": "codex",
                        "planType": "pro",
                        "primary": {
                            "usedPercent": 42,
                            "windowDurationMins": 300,
                            "resetsAt": 2_000_000_000,
                        },
                    },
                    "rateLimitsByLimitId": null,
                    "rateLimitResetCredits": null,
                    "accountId": null,
                } })
            }
            .boxed()
        })
    };
    let harness = harness(fake_app_servers(answer).0, output("", 0));
    clock.set(harness.clock.clone()).unwrap();
    let services = harness.services;
    let check = tokio::spawn(async move {
        let settings = settings(json!({}));
        check_codex_provider_status(&services, &settings, None, &HashMap::new(), None).await
    });
    usage_requested.notified().await;
    harness.clock.adjust(Duration::from_secs(25)).await;
    let status = Value::Object(check.await.unwrap());
    assert_eq!(status["auth"]["status"], "authenticated");
    assert_eq!(status["version"], "0.167.0");
    assert_eq!(status["usageLimits"].get("unavailable"), None);
    assert_eq!(
        status["usageLimits"]["windows"][0]["usedPercent"].as_f64(),
        Some(42.0)
    );
}

// PR:1034
#[tokio::test]
async fn does_not_run_version_when_the_codex_executable_cannot_start() {
    for (binary_path, hint) in [
        (
            "/fake/codex",
            " Make sure the configured executable exists and can be run.",
        ),
        (
            "codex",
            " Installing ChatGPT or Codex desktop may not add codex to PATH.",
        ),
    ] {
        let harness = harness(
            Arc::new(|_| Err(io::Error::other("spawn ENOENT"))),
            output("0.1.4161006", 0),
        );
        let settings = settings(json!({ "binaryPath": binary_path }));
        let status =
            check_codex_provider_status(&harness.services, &settings, None, &HashMap::new(), None)
                .await;
        let status = Value::Object(status);
        assert_eq!(status["installed"], false);
        assert_eq!(status["version"], Value::Null);
        assert_eq!(
            message(&status),
            format!(
                "Could not start Codex CLI (`{binary_path}`). Check Settings → Providers → Codex → Binary path on the server.{hint}"
            )
        );
        assert!(harness.commands.lock().unwrap().is_empty());
    }
}

fn skills_answer(requests: &Arc<Mutex<Vec<Value>>>) -> Answer {
    let requests = Arc::clone(requests);
    Arc::new(move |mut frame| {
        if frame["method"] == "initialize" {
            return ready(json!({ "result": initialize_result("/codex-home") })).boxed();
        }
        let params = frame["params"].take();
        let data: Vec<Value> = array(&params["cwds"])
            .iter()
            .map(|cwd| {
                let cwd = cwd.as_str().unwrap();
                json!({
                    "cwd": cwd,
                    "errors": [],
                    "skills": [{
                        "name": format!("skill-in-{cwd}"),
                        "path": format!("{cwd}/SKILL.md"),
                        "enabled": true,
                        "description": "",
                        "scope": "repo",
                    }],
                })
            })
            .collect();
        requests.lock().unwrap().push(params);
        ready(json!({ "result": { "data": data } })).boxed()
    })
}

async fn read_skills(probe: &CodexSkillsProbe, cwd: &str, home_path: &str) -> Vec<Value> {
    let launch = CodexAppServerLaunch {
        binary_path: "codex".to_owned(),
        home_path: home_path.to_owned(),
        ..CodexAppServerLaunch::default()
    };
    let skills = probe.probe(&launch, cwd).await.unwrap();
    skills.iter().map(|skill| skill["name"].clone()).collect()
}

// CP:104
#[tokio::test]
async fn reuses_one_codex_skills_helper_per_launch_until_it_idles_out() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (open, helpers) = fake_app_servers(skills_answer(&requests));
    let Harness {
        services, clock, ..
    } = harness(open, output("", 0));
    let probe = make_codex_skills_probe(services);
    let count = || helpers.lock().unwrap().len();
    let closed = |index: usize| helpers.lock().unwrap()[index].closed.load(Ordering::SeqCst);

    assert_eq!(
        read_skills(&probe, "/alpha", "/home-a").await,
        ["skill-in-/alpha"]
    );
    assert_eq!(
        read_skills(&probe, "/beta", "/home-a").await,
        ["skill-in-/beta"]
    );
    assert_eq!(count(), 1);
    assert_eq!(
        *requests.lock().unwrap(),
        [
            json!({ "cwds": ["/alpha"], "forceReload": true }),
            json!({ "cwds": ["/beta"], "forceReload": true }),
        ]
    );

    // Another home is another launch identity; the previous helper retires at once.
    assert_eq!(
        read_skills(&probe, "/alpha", "/home-b").await,
        ["skill-in-/alpha"]
    );
    assert_eq!(count(), 2);
    assert!(closed(0));
    let codex_home = ("CODEX_HOME".to_owned(), "/home-b".to_owned());
    let environment = helpers.lock().unwrap()[1].command.env.clone().unwrap();
    assert!(environment.into_iter().any(|entry| entry == codex_home));

    // A helper that exits is replaced within the same read.
    helpers.lock().unwrap()[1].crash.notify_one();
    assert_eq!(
        read_skills(&probe, "/beta", "/home-b").await,
        ["skill-in-/beta"]
    );
    assert_eq!(count(), 3);

    clock.adjust(Duration::from_secs(29)).await;
    assert!(!closed(2));
    clock.adjust(Duration::from_secs(1)).await;
    assert!(closed(2));
    assert_eq!(
        read_skills(&probe, "/alpha", "/home-b").await,
        ["skill-in-/alpha"]
    );
    assert_eq!(count(), 4);

    drop(probe);
    assert!(closed(3));
}

#[tokio::test]
async fn a_new_read_restarts_the_idle_time_of_a_skills_helper() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (open, helpers) = fake_app_servers(skills_answer(&requests));
    let Harness {
        services, clock, ..
    } = harness(open, output("", 0));
    let probe = make_codex_skills_probe(services);
    let closed = || helpers.lock().unwrap()[0].closed.load(Ordering::SeqCst);

    read_skills(&probe, "/alpha", "/home-a").await;
    clock.adjust(Duration::from_secs(20)).await;
    read_skills(&probe, "/alpha", "/home-a").await;
    clock.adjust(Duration::from_secs(20)).await;
    assert!(!closed());
    clock.adjust(Duration::from_secs(10)).await;
    assert!(closed());
    assert_eq!(helpers.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_skills_read_tries_a_failing_launch_twice() {
    let opened = Arc::new(AtomicUsize::new(0));
    let open: OpenCodexAppServer = {
        let opened = Arc::clone(&opened);
        Arc::new(move |_| {
            opened.fetch_add(1, Ordering::SeqCst);
            Err(io::Error::other("spawn ENOENT"))
        })
    };
    let probe = make_codex_skills_probe(harness(open, output("", 0)).services);
    let error = probe
        .probe(&CodexAppServerLaunch::default(), "/alpha")
        .await
        .unwrap_err();
    assert!(matches!(error, CodexAppServerError::Spawn { .. }));
    assert_eq!(opened.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn reads_the_skills_of_one_folder_with_its_own_process() {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let (open, servers) = fake_app_servers(skills_answer(&requests));
    let services = harness(open, output("", 0)).services;
    let launch = CodexAppServerLaunch::default();
    let skills = probe_codex_skills_for_cwd(&services, &launch, "/alpha")
        .await
        .unwrap();
    assert_eq!(
        skills,
        [json!({
            "name": "skill-in-/alpha",
            "path": "/alpha/SKILL.md",
            "enabled": true,
            "scope": "repo",
        })]
    );
    assert_eq!(*requests.lock().unwrap(), [json!({ "cwds": ["/alpha"] })]);
    let servers = servers.lock().unwrap();
    assert_eq!(servers[0].command.cwd.as_deref(), Some("/alpha"));
    assert!(servers[0].closed.load(Ordering::SeqCst));
}

// CP:311
#[test]
fn reports_native_quota_only_for_an_open_ai_login_on_a_native_route() {
    let chatgpt = json!({ "type": "chatgpt", "email": "a@example.com", "planType": "pro" });
    let hub = json!({
        "model_provider": "hub",
        "model_providers": { "hub": { "base_url": "https://hub.example.com/v1" } },
    });
    let api_key = json!({ "type": "apiKey" });
    for (name, account, requires_openai_auth, config, expected) in [
        ("default route", &chatgpt, true, json!({}), true),
        (
            "openai base url",
            &chatgpt,
            true,
            json!({ "openai_base_url": "https://chatgpt.com/x" }),
            true,
        ),
        (
            "openai proxy url",
            &chatgpt,
            true,
            json!({ "openai_base_url": "https://proxy.example.com" }),
            false,
        ),
        ("custom provider", &chatgpt, true, hub.clone(), false),
        (
            "unknown provider id",
            &chatgpt,
            true,
            json!({ "model_provider": "missing" }),
            false,
        ),
        ("unreadable config", &chatgpt, true, Value::Null, false),
        ("login not required", &chatgpt, false, json!({}), false),
        ("api key", &api_key, true, json!({}), false),
    ] {
        let account = json!({ "account": account, "requiresOpenaiAuth": requires_openai_auth });
        assert_eq!(
            codex_routes_spend_native_quota(&account, &config),
            expected,
            "{name}"
        );
    }
    // The custom endpoint is what a usage-limit hub is matched against.
    for (config, endpoint) in [
        (hub, Some("https://hub.example.com")),
        (
            json!({ "openai_base_url": "http://127.0.0.1:8317/v1" }),
            Some("http://127.0.0.1:8317"),
        ),
        (json!({ "openai_base_url": "https://chatgpt.com/x" }), None),
        (json!({}), None),
        (json!({ "openai_base_url": "file:///tmp/x" }), None),
        (
            json!({ "model_providers": { "hub": { "base_url": 1 } } }),
            None,
        ),
    ] {
        assert_eq!(codex_custom_endpoint(&config).as_deref(), endpoint);
    }
}

#[test]
fn decodes_the_settings_with_their_defaults() {
    let decode = |value| serde_json::from_value::<CodexSettings>(value);
    assert_eq!(decode(json!({})).unwrap(), CodexSettings::default());
    let settings = decode(json!({
        "setupMode": "managed",
        "enabled": true,
        "binaryPath": "  ",
        "homePath": " ~/.codex-work ",
        "customModels": ["one"],
    }))
    .unwrap();
    assert_eq!(
        settings,
        CodexSettings {
            setup_mode: Some(CodexSetupMode::Managed),
            enabled: true,
            home_path: "~/.codex-work".to_owned(),
            custom_models: vec![json!("one")],
            ..CodexSettings::default()
        }
    );
    for refused in [json!("other"), Value::Null] {
        assert!(decode(json!({ "setupMode": refused })).is_err());
    }
}

#[tokio::test]
async fn a_disabled_instance_is_not_probed() {
    let harness = harness(no_app_server(), output("", 0));
    let settings: CodexSettings =
        serde_json::from_value(json!({ "customModels": ["my-model"] })).unwrap();
    let status =
        check_codex_provider_status(&harness.services, &settings, None, &HashMap::new(), None)
            .await;
    let status = Value::Object(status);
    assert_eq!(status["status"], "disabled");
    assert_eq!(status["installed"], false);
    assert_eq!(message(&status), "Codex is disabled in Ortres settings.");
    assert_eq!(status["models"][0]["slug"], "my-model");

    let enabled = make_pending_codex_provider(&self::settings(json!({})), "");
    assert_eq!(enabled["status"], "warning");
    assert_eq!(
        enabled["message"],
        "Codex provider status has not been checked in this session yet."
    );
}

#[tokio::test]
async fn warns_when_the_model_catalog_did_not_arrive() {
    let snapshot = CodexAppServerProviderSnapshot {
        models: None,
        ..probe_snapshot()
    };
    let status = check(&settings(json!({})), snapshot).await;
    assert_eq!(status["status"], "warning");
    assert_eq!(status["models"], json!([]));
    assert_eq!(
        message(&status),
        "Codex did not return its model catalog in time."
    );
}

#[tokio::test]
async fn a_managed_login_replaces_the_account_and_has_no_usage() {
    let harness = harness(no_app_server(), output("", 0));
    let skipped = Arc::new(AtomicBool::new(false));
    let probe: CodexProbe = {
        let skipped = Arc::clone(&skipped);
        Arc::new(move |input| {
            skipped.store(input.skip_native_usage, Ordering::SeqCst);
            let snapshot = CodexAppServerProviderSnapshot {
                endpoint: Some("https://hub.example.com".to_owned()),
                ..signed_out(true)
            };
            ready(Ok(snapshot)).boxed()
        })
    };
    let status = check_codex_provider_status(
        &harness.services,
        &settings(json!({})),
        Some(&probe),
        &HashMap::new(),
        Some(json!({ "status": "authenticated", "email": "managed@example.com" })),
    )
    .await;
    assert_eq!(status["status"], "ready");
    assert_eq!(
        status["auth"],
        json!({
            "status": "authenticated",
            "email": "managed@example.com",
            "endpoint": "https://hub.example.com",
        })
    );
    assert_eq!(status.get("usageLimits"), None);
    assert!(skipped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn reports_why_native_usage_is_missing() {
    let native = |rate_limits| CodexAppServerProviderSnapshot {
        native_usage: true,
        rate_limits,
        ..probe_snapshot()
    };
    let settings = settings(json!({}));
    let status = check(&settings, native(None)).await;
    assert_eq!(
        status["usageLimits"]["unavailable"],
        json!({ "reason": "probeFailed" })
    );
    let failure = CodexRateLimitsProbe::Failure("No usage.".to_owned());
    let status = check(&settings, native(Some(failure))).await;
    assert_eq!(
        status["usageLimits"]["unavailable"],
        json!({ "reason": "probeFailed", "message": "No usage." })
    );
}

#[test]
fn reads_allowed_sandbox_modes_as_supported_runtime_modes() {
    let supported = |value: Value| codex_supported_runtime_modes(Some(&value));
    assert_eq!(
        supported(json!({ "requirements": {
            "allowedSandboxModes": ["read-only", "workspace-write"],
        } })),
        Some(vec!["approval-required", "auto-accept-edits", "auto"])
    );
    assert_eq!(
        supported(json!({ "requirements": {
            "allowedSandboxModes": ["workspace-write"],
        } })),
        Some(vec!["auto-accept-edits", "auto"])
    );
    assert_eq!(
        supported(json!({ "requirements": {
            "allowedSandboxModes": ["read-only", "workspace-write", "danger-full-access"],
        } })),
        Some(vec![
            "approval-required",
            "auto-accept-edits",
            "auto",
            "full-access"
        ])
    );
    for unconstrained in [
        json!({ "requirements": { "allowedSandboxModes": ["read-only"] } }),
        json!({ "requirements": { "allowedSandboxModes": ["workspace-write"] } }),
        json!({ "requirements": { "allowedSandboxModes": ["danger-full-access"] } }),
    ] {
        assert!(supported(unconstrained).is_some());
    }
    for unread in [
        json!({}),
        json!({ "requirements": null }),
        json!({ "requirements": {} }),
        json!({ "requirements": { "allowedSandboxModes": [] } }),
        json!({ "requirements": { "allowedSandboxModes": ["other"] } }),
    ] {
        assert_eq!(supported(unread), None);
    }
    assert_eq!(codex_supported_runtime_modes(None), None);
}

#[tokio::test]
async fn a_restricted_codex_provider_reports_supported_runtime_modes() {
    let snapshot = CodexAppServerProviderSnapshot {
        supported_runtime_modes: Some(vec!["approval-required", "auto-accept-edits", "auto"]),
        ..probe_snapshot()
    };
    let status = check(&settings(json!({})), snapshot).await;
    assert_eq!(
        status["supportedRuntimeModes"],
        json!(["approval-required", "auto-accept-edits", "auto"])
    );
}

#[test]
fn a_configured_fast_tier_is_not_the_default() {
    let models = || {
        vec![
            json!({ "slug": "a", "isCustom": false, "capabilities": { "optionDescriptors": [{
            "id": "serviceTier",
            "type": "select",
            "currentValue": "default",
            "options": [{ "id": "default", "isDefault": true }, { "id": "priority" }],
        }] } }),
        ]
    };
    for configured in [Some("fast"), Some("priority"), Some("ultrafast")] {
        assert_eq!(
            apply_configured_codex_service_tier(models(), configured),
            models(),
            "{configured:?}"
        );
    }
    for unknown in [Some("flex"), Some(""), None] {
        assert_eq!(
            apply_configured_codex_service_tier(models(), unknown),
            models()
        );
    }
}

#[test]
fn reads_the_version_of_the_cli_and_of_a_user_agent() {
    for (stdout, version) in [
        ("codex-cli 0.159.0\n", Some("0.159.0")),
        ("codex-cli v0.160.0-alpha.1", Some("0.160.0-alpha.1")),
        ("0.1.4161006", Some("0.1.4161006")),
        ("codex 0.1", None),
        ("codex 1.2.3.4", None),
    ] {
        assert_eq!(codex_cli_version(stdout).as_deref(), version);
    }
    assert_eq!(
        user_agent_version("codex_cli_rs/0.167.0 (Linux)").as_deref(),
        Some("0.167.0")
    );
    assert_eq!(user_agent_version("a/ b/2").as_deref(), Some("2"));
    assert_eq!(user_agent_version("codex"), None);
}

#[test]
fn lists_the_skills_of_the_folder_or_of_every_entry() {
    let response = json!({ "data": [
        { "cwd": "/a", "skills": [{
            "name": "one",
            "path": "/a/one",
            "enabled": true,
            "description": "One",
            "scope": "user",
            "interface": { "displayName": "First", "shortDescription": "short" },
        }] },
        { "cwd": "/b", "skills": [{ "name": "two", "path": "/b/two", "enabled": false }] },
    ] });
    let one = json!({
        "name": "one",
        "path": "/a/one",
        "enabled": true,
        "description": "One",
        "scope": "user",
        "displayName": "First",
        "shortDescription": "short",
    });
    let two = json!({ "name": "two", "path": "/b/two", "enabled": false });
    assert_eq!(
        parse_codex_skills_list_response(&response, "/a"),
        std::slice::from_ref(&one)
    );
    assert_eq!(
        parse_codex_skills_list_response(&response, "/c"),
        [one, two]
    );
}

fn probe_input() -> CodexProbeInput {
    CodexProbeInput {
        probe_timeout_ms: CODEX_AUTH_PROBE_TIMEOUT_MS,
        cwd: "/repo".to_owned(),
        ..CodexProbeInput::default()
    }
}

#[tokio::test]
async fn a_signed_out_app_server_is_asked_nothing_more() {
    let mut results = chatgpt_answers("/codex-home");
    results["account/read"] = json!({ "account": null, "requiresOpenaiAuth": true });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let answer: Answer = {
        let (asked, answers) = (Arc::clone(&asked), answers(results));
        Arc::new(move |frame| {
            asked.lock().unwrap().push(frame["method"].clone());
            answers(frame)
        })
    };
    let services = harness(fake_app_servers(answer).0, output("", 0)).services;
    let snapshot = probe_codex_app_server_provider(&services, &probe_input())
        .await
        .unwrap();
    assert_eq!(snapshot.models, Some(Vec::new()));
    assert_eq!(snapshot.version.as_deref(), Some("0.167.0"));
    assert_eq!(*asked.lock().unwrap(), ["initialize", "account/read"]);
}

#[tokio::test]
async fn reads_managed_requirements_for_supported_runtime_modes() {
    let mut results = chatgpt_answers("/codex-home");
    // A ChatGPT account waits for a newer model catalog, on a clock that stands still here.
    results["account/read"] = json!({
        "account": { "type": "apiKey" }, "requiresOpenaiAuth": true,
    });
    results["configRequirements/read"] = json!({ "requirements": {
        "allowedSandboxModes": ["read-only", "workspace-write"],
    } });
    let services = harness(fake_app_servers(answers(results)).0, output("", 0)).services;
    let snapshot = probe_codex_app_server_provider(&services, &probe_input())
        .await
        .unwrap();
    assert_eq!(
        snapshot.supported_runtime_modes,
        Some(vec!["approval-required", "auto-accept-edits", "auto"])
    );
}

#[tokio::test]
async fn an_api_key_account_reads_every_model_page_and_its_config() {
    let model = |slug: &str| {
        json!({
            "model": slug,
            "displayName": slug,
            "isDefault": false,
            "defaultReasoningEffort": "medium",
            "supportedReasoningEfforts": [],
        })
    };
    let pages = [
        json!({ "data": [model("first")], "nextCursor": "next" }),
        json!({ "data": [model("second")] }),
    ];
    let mut results = chatgpt_answers("/codex-home");
    results["account/read"] = json!({
        "account": { "type": "apiKey" }, "requiresOpenaiAuth": true,
    });
    results["config/read"] = json!({ "config": {
        "service_tier": "fast",
        "openai_base_url": "https://proxy.example.com/v1",
        "daybreak": true,
        "features": { "api_key_cyber_access_programs": false },
    } });
    let answer: Answer = {
        let answers = answers(results);
        Arc::new(move |frame| {
            if frame["method"] != "model/list" {
                return answers(frame);
            }
            let page = usize::from(frame["params"]["cursor"] == "next");
            ready(json!({ "result": pages[page] })).boxed()
        })
    };
    let services = harness(fake_app_servers(answer).0, output("", 0)).services;
    let snapshot = probe_codex_app_server_provider(&services, &probe_input())
        .await
        .unwrap();
    let slugs: Vec<String> = snapshot
        .models
        .unwrap()
        .into_iter()
        .map(|model| model.slug)
        .collect();
    assert_eq!(slugs, ["first", "second"]);
    assert_eq!(snapshot.service_tier.as_deref(), Some("fast"));
    assert_eq!(
        snapshot.endpoint.as_deref(),
        Some("https://proxy.example.com")
    );
    assert_eq!(snapshot.daybreak_enabled, Some(true));
    assert!(snapshot.cyber_access_programs_unavailable);
    assert!(!snapshot.native_usage);
    assert_eq!(snapshot.rate_limits, None);
}

#[tokio::test]
async fn an_unread_config_leaves_the_defaults_unknown() {
    let mut results = chatgpt_answers("/codex-home");
    results["account/read"]["account"] = json!({ "type": "apiKey" });
    results.as_object_mut().unwrap().shift_remove("config/read");
    let services = harness(fake_app_servers(answers(results)).0, output("", 0)).services;
    let snapshot = probe_codex_app_server_provider(&services, &probe_input())
        .await
        .unwrap();
    assert_eq!(snapshot.daybreak_enabled, None);
    assert!(snapshot.cyber_access_programs_unavailable);
    assert_eq!(snapshot.endpoint, None);
    assert!(!snapshot.native_usage);
}

#[tokio::test]
async fn a_failed_usage_read_keeps_the_account_and_a_fresh_catalog_is_listed_again() {
    let codex_home = tempfile::tempdir().unwrap();
    std::fs::write(
        codex_home.path().join("models_cache.json"),
        json!({ "fetched_at": "1970-01-01T00:00:00Z" }).to_string(),
    )
    .unwrap();
    let lists = Arc::new(AtomicUsize::new(0));
    let answer: Answer = {
        let answers = answers(chatgpt_answers(&codex_home.path().to_string_lossy()));
        let lists = Arc::clone(&lists);
        Arc::new(move |frame| {
            if frame["method"] == "model/list" {
                lists.fetch_add(1, Ordering::SeqCst);
            }
            answers(frame)
        })
    };
    let services = harness(fake_app_servers(answer).0, output("", 0)).services;
    let snapshot = probe_codex_app_server_provider(&services, &probe_input())
        .await
        .unwrap();
    assert_eq!(lists.load(Ordering::SeqCst), 2);
    assert_eq!(snapshot.models, Some(Vec::new()));
    assert!(snapshot.native_usage);
    assert!(matches!(
        snapshot.rate_limits,
        Some(CodexRateLimitsProbe::Failure(_))
    ));
}

#[tokio::test]
async fn startup_work_ends_before_codex_is_stopped() {
    let (open, servers) = fake_app_servers(answers(json!({})));
    let Harness {
        mut services,
        clock,
        ..
    } = harness(open, output("", 0));
    let busy = Arc::new(AtomicBool::new(true));
    services.commands.spawn_and_collect = {
        let busy = Arc::clone(&busy);
        Arc::new(move |command, args, _, _| {
            assert_eq!(
                (command.as_str(), args.join(" ").as_str()),
                ("pgrep", "-g 42")
            );
            let listed = if busy.load(Ordering::SeqCst) {
                "42\n43\n"
            } else {
                "42\n"
            };
            Box::pin(ready(output(listed, 0)))
        })
    };
    let stop = |busy_seconds: u64| {
        let command = ChildCommand {
            command: "codex".to_owned(),
            ..ChildCommand::default()
        };
        let session = (services.open_app_server)(command).unwrap();
        let stopping = tokio::spawn(stop_codex_after_startup_work(
            services.clone(),
            HashMap::new(),
            42,
            session,
        ));
        (stopping, Duration::from_secs(busy_seconds))
    };
    let closed = |index: usize| servers.lock().unwrap()[index].closed.load(Ordering::SeqCst);

    let (stopping, busy_for) = stop(5);
    clock.adjust(busy_for).await;
    assert!(!closed(0));
    busy.store(false, Ordering::SeqCst);
    clock.adjust(CODEX_STARTUP_WORK_POLL).await;
    stopping.await.unwrap();
    assert!(closed(0));

    // Work that never ends holds the process only for the grace time.
    busy.store(true, Ordering::SeqCst);
    let (stopping, busy_for) = stop(59);
    clock.adjust(busy_for).await;
    assert!(!closed(1));
    clock.adjust(Duration::from_secs(1)).await;
    stopping.await.unwrap();
    assert!(closed(1));
}
