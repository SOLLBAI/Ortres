//! The blocks of `ProviderInstanceRegistry.test.ts` that need only the Claude driver. The fake
//! CLI answers like `testing/ProviderInstanceRegistryLive.fixture.mjs`, behind the probe's
//! `connect` and command runner, so nothing is spawned.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::VecDeque;
use std::future::{pending, ready};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_provider::claude_model_catalog::{ClaudeModelCatalog, resolve_claude_catalog_model};
use ortres_provider::claude_session::{ClaudeExitReport, ClaudeTransport, TransportFuture};
use ortres_provider::provider_core::server_maintenance_resolver::claude_maintenance::make_claude_maintenance_resolution;
use ortres_provider::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::HostResolverServices;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::RegistryClient;
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_provider::provider_core::server_snapshot_probe::ProbeCommands;
use ortres_provider::provider_core::server_text_generation_operations::GitBranchNames;
use ortres_provider::server_status::CommandResult;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::*;
use crate::process_runner::{ChildProcessHandle, ChildProcessSpawner};
use crate::provider::claude_adapter_v2::create::create_claude_adapter_v2;
use crate::provider::claude_adapter_v2::test_harness::{
    CWD, Harness, Options, Seen, driver_env, system_frame,
};
use crate::provider::claude_code_model_routes::{SettingsKey, make_claude_code_model_routes};
use crate::provider::claude_reset_credits::{HttpFuture, HttpRequest, HttpResponse};
use crate::reset_credit_coordinator::layer_test;

struct NoRegistry;

impl RegistryClient for NoRegistry {
    fn get(
        &self,
        _url: String,
        _accept: &'static str,
    ) -> BoxFuture<'static, Result<(u16, String), String>> {
        ready(Ok((404, String::new()))).boxed()
    }
}

struct NoProcesses;

impl ChildProcessSpawner for NoProcesses {
    fn spawn(
        &self,
        _command: String,
        _args: Vec<String>,
        _cwd: Option<String>,
        _env: Option<HashMap<String, String>>,
        _extend_env: bool,
        _shell: bool,
        _force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        ready(Err(json!("no process is expected"))).boxed()
    }
}

/// The SDK query mock of the organization test.
#[derive(Default)]
struct Mock {
    probes: AtomicUsize,
    successful: AtomicUsize,
    fail: std::sync::atomic::AtomicBool,
}

struct FakeClaude {
    env: HashMap<String, String>,
    mock: Option<Arc<Mock>>,
    lines: VecDeque<String>,
}

impl FakeClaude {
    fn exists(&self, name: &str) -> Option<bool> {
        self.env.get(name).map(|path| Path::new(path).exists())
    }

    fn signed_out(&self) -> bool {
        self.exists("T3_CLAUDE_LOGIN_MARKER") == Some(false)
    }

    fn initialize(&self) -> Result<Value, &'static str> {
        let account = if let Some(mock) = &self.mock {
            mock.probes.fetch_add(1, Ordering::SeqCst);
            if mock.fail.load(Ordering::SeqCst) {
                return Err("initialization failed");
            }
            let first = mock.successful.fetch_add(1, Ordering::SeqCst) == 0;
            let (command, email) = if first {
                ("last-good", "account-a@example.com")
            } else {
                ("recovered", "account-b@example.com")
            };
            return Ok(json!({
                "commands": [{ "name": command, "description": "", "argumentHint": "" }],
                "models": [],
                "account": { "email": email, "subscriptionType": "pro", "tokenSource": "oauth" },
            }));
        } else if self.signed_out() {
            json!({ "tokenSource": "none", "apiProvider": "firstParty" })
        } else {
            json!({ "email": "test@example.com", "subscriptionType": "pro", "tokenSource": "oauth" })
        };
        let models = if self.env.contains_key("T3_CLAUDE_REPORTS_HAIKU") {
            json!([{
                "value": "haiku",
                "resolvedModel": "us.anthropic.claude-haiku-4-5-20251001-v1:0",
                "displayName": "Haiku",
                "description": "",
            }])
        } else {
            json!([])
        };
        Ok(json!({ "commands": [], "agents": [], "models": models, "account": account }))
    }

    fn usage(&self) -> Result<Value, &'static str> {
        if self.mock.is_some() {
            return Ok(json!({
                "rate_limits_available": true,
                "rate_limits": {
                    "five_hour": { "utilization": 12, "resets_at": "2026-07-18T14:39:00Z" },
                },
            }));
        }
        if self.signed_out() {
            return Ok(json!({
                "session": {}, "rate_limits_available": false, "rate_limits": null,
            }));
        }
        let redeemed = self.exists("T3_CLAUDE_RESET_MARKER") == Some(true);
        if self.exists("T3_CLAUDE_USAGE_FAILS_UNTIL") == Some(false)
            || (self.env.contains_key("T3_CLAUDE_USAGE_FAILS_AFTER_CLAIM") && redeemed)
        {
            return Err("usage failed");
        }
        Ok(json!({
            "session": {},
            "subscription_type": "pro",
            "rate_limits_available": true,
            "rate_limits": {
                "five_hour": { "utilization": if redeemed { 0 } else { 100 }, "resets_at": null },
            },
        }))
    }

    fn settings(&self) -> Result<Value, &'static str> {
        if self.env.contains_key("T3_CLAUDE_SETTINGS_UNSUPPORTED") {
            return Err("Unsupported control request subtype: get_settings");
        }
        let sources: Value = self
            .env
            .get("T3_CLAUDE_SETTINGS_SOURCES")
            .map_or_else(|| json!([]), |text| serde_json::from_str(text).unwrap());
        // Like Claude Code, `effective` is the last-writer merge, which hides per-source caps.
        let mut effective = Map::new();
        let mut model_settings = Map::new();
        for source in sources.as_array().unwrap() {
            let settings = source["settings"].as_object().unwrap();
            effective.extend(settings.clone());
            if let Some(models) = settings.get("modelSettings").and_then(Value::as_object) {
                model_settings.extend(models.clone());
            }
        }
        effective.insert("modelSettings".to_owned(), Value::Object(model_settings));
        Ok(json!({ "effective": effective, "sources": sources }))
    }
}

impl ClaudeTransport for FakeClaude {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()> {
        let frame: Value = serde_json::from_str(line).unwrap();
        let answer = match frame["request"]["subtype"].as_str() {
            Some("initialize") => Some(self.initialize()),
            Some("get_usage") => Some(self.usage()),
            Some("get_settings") => Some(self.settings()),
            _ => None,
        };
        if let Some(answer) = answer {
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

/// The reset-credit endpoints.
struct ResetHttp {
    marker: String,
    result: &'static str,
}

impl ClaudeHttpClient for ResetHttp {
    fn execute(&self, request: HttpRequest) -> HttpFuture {
        let body = if request.url.ends_with("/api/oauth/usage") {
            json!({
                "cedar_ember": {
                    "eligible": true,
                    "next_grant_id": "grant_a",
                    "grants": [{ "id": "grant_a", "resets_left": 1, "usable_now": true }],
                },
            })
        } else if request.url.ends_with("/reset_rate_limits") {
            std::fs::write(&self.marker, "redeemed").unwrap();
            json!({ "result": self.result })
        } else {
            json!({ "version": "0.0.0" })
        };
        let response = HttpResponse {
            status: 200,
            body: body.to_string().into_bytes(),
        };
        Box::pin(ready(Ok(response)))
    }
}

struct Fixture {
    temp: TempDir,
    mock: Option<Arc<Mock>>,
    result: &'static str,
    /// What the CLI of the adapter's sessions got.
    seen: Arc<Mutex<Seen>>,
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("claude-home")).unwrap();
        std::fs::create_dir(temp.path().join("state")).unwrap();
        Self {
            temp,
            mock: None,
            result: "reset",
            seen: Arc::default(),
        }
    }

    fn home(&self, name: &str) -> String {
        text(&self.temp.path().join("claude-home").join(name))
    }

    fn state_dir(&self) -> String {
        text(&self.temp.path().join("state"))
    }

    fn env(&self) -> ClaudeDriverEnv {
        let ticks = Arc::new(AtomicUsize::new(0));
        let now_iso: Arc<dyn Fn() -> String + Send + Sync> = Arc::new(move || {
            let tick = ticks.fetch_add(1, Ordering::SeqCst);
            format!("2026-07-18T12:{:02}:{:02}.000Z", tick / 60 % 60, tick % 60)
        });
        let commands = ProbeCommands {
            spawn_and_collect: Arc::new(
                |_, args: Vec<String>, env: HashMap<String, String>, cwd| {
                    let refused = env
                        .get("T3_CLAUDE_REQUIRED_CWD")
                        .is_some_and(|required| cwd.as_ref() != Some(required));
                    let version = args.iter().any(|arg| arg == "--version");
                    Box::pin(ready(Ok(CommandResult {
                        stdout: if version && !refused {
                            "claude 2.1.219\n".to_owned()
                        } else {
                            String::new()
                        },
                        stderr: String::new(),
                        code: i64::from(!version || refused),
                    })))
                },
            ),
            sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
        };
        let client: Arc<dyn RegistryClient> = Arc::new(NoRegistry);
        let maintenance_client = Arc::clone(&client);
        let mock = self.mock.clone();
        let state_dir = self.state_dir();
        ClaudeDriverEnv {
            snapshot: DriverSnapshotServices {
                get_settings: Arc::new(|| Ok(json!({}))),
                subscribe_settings: Arc::new(|| Ok(futures::stream::pending().boxed())),
                should_run_background_work: Arc::new(|_| false),
                await_server_ready: None,
                log_error: Arc::new(|error| panic!("{error}")),
                commands,
                http_client: client,
                latest_versions: Arc::new(ProviderLatestVersions::new()),
                maintenance: HostResolverServices::live(),
                kernel_release: "6.0.0".to_owned(),
                now_iso: Arc::clone(&now_iso),
            },
            probe_host: Arc::new(ClaudeProbeHost {
                platform: "linux".to_owned(),
                home: text(self.temp.path()),
                supports_env_chdir: false,
                managed_mcp_config: false,
                sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
                now_iso,
            }),
            host_environment: Vec::new(),
            state_dir: state_dir.clone(),
            current_model_catalog: Arc::new(|| None),
            refresh_model_catalog: Arc::new(|| {}),
            resolve_settings: Arc::new(|_| {
                ready(Ok(ResolvedSettings {
                    effective: json!({}),
                    sources: Vec::new(),
                }))
                .boxed()
            }),
            connect_probe: Arc::new(move |launch: ClaudeLaunch, _| {
                let env: HashMap<String, String> = launch.env.iter().cloned().collect();
                let cwd = launch.cwd.clone().map(|cwd| text(Path::new(&cwd)));
                let refused = env
                    .get("T3_CLAUDE_REQUIRED_CWD")
                    .is_some_and(|required| cwd.as_ref() != Some(required));
                let child = if refused {
                    Err(io::Error::other(
                        "claude: refusing to run outside the state dir",
                    ))
                } else {
                    Ok(BoxedClaudeTransport(Box::new(FakeClaude {
                        env,
                        mock: mock.clone(),
                        lines: VecDeque::new(),
                    })))
                };
                ready(child).boxed()
            }),
            maintenance: Arc::new(move |binary_path, environment| {
                make_claude_maintenance_resolution(
                    Arc::new(HostResolverServices),
                    Arc::clone(&maintenance_client),
                    Some(binary_path),
                    Some(environment),
                )
            }),
            reset_credits: Arc::new(layer_test()),
            reset_credits_http: Arc::new(ResetHttp {
                marker: self.home("redeemed"),
                result: self.result,
            }),
            text_generation: CliTextGenerationServices {
                spawner: Arc::new(NoProcesses),
                attachments_dir: String::new(),
                branch_names: Arc::new(GitBranchNames),
            },
            create_claude_adapter_v2: create_claude_adapter_v2(driver_env(
                &self.seen,
                Options::default(),
                text(&self.temp.path().join("attachments")),
                text(self.temp.path()),
            )),
        }
    }

    async fn create(&self, environment: &[(&str, &str)]) -> ClaudeDriverInstance {
        let input = ProviderDriverCreateInput {
            instance_id: "claude_test".to_owned(),
            display_name: None,
            accent_color: None,
            environment: environment
                .iter()
                .map(|(name, value)| json!({ "name": name, "value": value, "sensitive": false }))
                .collect(),
            enabled: true,
            config: ClaudeDriverSettings {
                enabled: true,
                binary_path: text(&self.temp.path().join("claude")),
                home_path: text(&self.temp.path().join("claude-home")),
                ..ClaudeDriverSettings::default()
            },
            inference_server_id: None,
        };
        create_claude_provider_instance(input, self.env())
            .await
            .unwrap_or_else(|error| panic!("{}", error.detail))
    }
}

async fn refresh(claude: &ClaudeDriverInstance) -> Value {
    json!(claude.snapshot.refresh().await)
}

async fn invalidate(claude: &ClaudeDriverInstance) {
    (claude.instance.invalidate_caches.as_ref().unwrap())().await;
}

fn effort_labels(model: &Value) -> Vec<(String, String)> {
    model["capabilities"]["optionDescriptors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|descriptor| descriptor["id"] == "effort" && descriptor["type"] == "select")
        .flat_map(|descriptor| descriptor["options"].as_array().unwrap())
        .map(|option| {
            let field = |key: &str| option[key].as_str().unwrap().to_owned();
            (field("id"), field("label"))
        })
        .collect()
}

fn command_names(snapshot: &Value) -> Vec<String> {
    snapshot["slashCommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn runs_claude_instance_probes_in_the_server_state_dir_not_the_server_cwd() {
    let fixture = Fixture::new();
    // Packaged desktop starts in $HOME, where some claude wrappers refuse to run.
    let claude = fixture
        .create(&[("T3_CLAUDE_REQUIRED_CWD", &fixture.state_dir())])
        .await;

    let snapshot = refresh(&claude).await;
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot["version"], "2.1.219");
    assert_eq!(snapshot["auth"]["status"], "authenticated");
}

#[tokio::test]
async fn snapshot_offers_auto_only_when_claude_settings_allow_it() {
    let allowed = Fixture::new();
    let claude = allowed.create(&[]).await;
    let snapshot = refresh(&claude).await;
    assert_eq!(snapshot.get("supportedRuntimeModes"), None);

    let disabled = Fixture::new();
    std::fs::write(
        disabled.home("settings.json"),
        r#"{ "disableAutoMode": "disable" }"#,
    )
    .unwrap();
    let claude = disabled.create(&[]).await;
    let snapshot = refresh(&claude).await;
    assert_eq!(
        snapshot["supportedRuntimeModes"],
        json!(["approval-required", "auto-accept-edits", "full-access"])
    );
}

// apps/server/src/provider/ProviderInstanceRegistry.test.ts:430, its Claude half. The CLI is
// in-process, so the folder named under the home never has to exist.
#[tokio::test]
async fn runs_the_claude_readiness_probe_from_configured_tilde_paths() {
    let fixture = Fixture::new();
    let home = ortres_shared::host_process::home_directory();
    let folder = Path::new(&home).join(".ortres-tilde-probe-test");
    let mut env = fixture.env();
    Arc::get_mut(&mut env.probe_host).unwrap().home = home.clone();

    let ran = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let spawned = Arc::clone(&ran);
    let spawn = Arc::clone(&env.snapshot.commands.spawn_and_collect);
    env.snapshot.commands.spawn_and_collect = Arc::new(
        move |command: String, args: Vec<String>, environment: HashMap<String, String>, cwd| {
            spawned.lock().unwrap().push(command.clone());
            spawn(command, args, environment, cwd)
        },
    );
    let launched = Arc::new(std::sync::Mutex::new(Vec::new()));
    let probes = Arc::clone(&launched);
    let connect = Arc::clone(&env.connect_probe);
    env.connect_probe = Arc::new(move |launch: ClaudeLaunch, cancel| {
        let environment: HashMap<String, String> = launch.env.iter().cloned().collect();
        probes.lock().unwrap().push((
            launch.command.clone(),
            environment.get("CLAUDE_CONFIG_DIR").cloned(),
        ));
        connect(launch, cancel)
    });

    let input = ProviderDriverCreateInput {
        instance_id: "claude_tilde".to_owned(),
        display_name: None,
        accent_color: None,
        environment: Vec::new(),
        enabled: true,
        config: ClaudeDriverSettings {
            enabled: true,
            binary_path: "~/.ortres-tilde-probe-test/bin/claude".to_owned(),
            home_path: "~/.ortres-tilde-probe-test/home".to_owned(),
            ..ClaudeDriverSettings::default()
        },
        inference_server_id: None,
    };
    let claude = create_claude_provider_instance(input, env)
        .await
        .unwrap_or_else(|error| panic!("{}", error.detail));
    let snapshot = refresh(&claude).await;
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot["installed"], true);
    assert_eq!(snapshot["version"], "2.1.219");

    let binary = folder.join("bin").join("claude");
    let config_dir = folder.join("home");
    let ran = ran.lock().unwrap();
    assert!(!ran.is_empty());
    for command in ran.iter() {
        assert_eq!(Path::new(command), binary);
    }
    let launched = launched.lock().unwrap();
    assert!(!launched.is_empty());
    for (command, directory) in launched.iter() {
        assert_eq!(Path::new(command), binary);
        assert_eq!(
            directory.as_deref().map(Path::new),
            Some(config_dir.as_path())
        );
    }
}

#[tokio::test]
async fn applies_the_lowest_max_effort_level_across_claudes_settings_sources() {
    let fixture = Fixture::new();
    // The merged `effective` settings read as exempting Opus 5; the flag tier's top-level cap
    // still applies to it.
    let sources = json!([
        {
            "source": "userSettings",
            "settings": { "modelSettings": { "claude-opus-5": { "maxEffortLevel": "max" } } },
        },
        { "source": "flagSettings", "settings": { "maxEffortLevel": "high" } },
    ])
    .to_string();
    let claude = fixture
        .create(&[("T3_CLAUDE_SETTINGS_SOURCES", &sources)])
        .await;

    let snapshot = refresh(&claude).await;
    let model = snapshot["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["slug"] == "claude-opus-5")
        .unwrap();
    let max = effort_labels(model)
        .into_iter()
        .find(|(id, _)| id == "max")
        .map(|(_, label)| label);
    assert_eq!(max.as_deref(), Some("Max (capped to High)"));
}

#[tokio::test]
async fn keeps_usage_and_uncapped_efforts_when_the_cli_rejects_get_settings() {
    let fixture = Fixture::new();
    let claude = fixture
        .create(&[("T3_CLAUDE_SETTINGS_UNSUPPORTED", "1")])
        .await;

    let snapshot = refresh(&claude).await;
    let labels: Vec<String> = snapshot["models"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(effort_labels)
        .map(|(_, label)| label)
        .collect();
    assert!(labels.iter().any(|label| label == "Max"));
    assert!(!labels.iter().any(|label| label.contains("capped")));
    assert_eq!(snapshot["auth"]["status"], "authenticated");
    assert_eq!(snapshot["auth"]["email"], "test@example.com");
    assert_eq!(
        snapshot["usageLimits"]["windows"][0]["usedPercent"].as_f64(),
        Some(100.0)
    );
}

#[tokio::test]
async fn scopes_claudes_one_probe_fallback_to_the_logged_in_organization() {
    let mut fixture = Fixture::new();
    let mock = Arc::new(Mock::default());
    fixture.mock = Some(Arc::clone(&mock));
    let account = fixture.home(".claude.json");
    let sign_in = |organization: &str| {
        let config = json!({ "oauthAccount": { "organizationUuid": organization } });
        std::fs::write(&account, config.to_string()).unwrap();
    };
    sign_in("org-a");
    let claude = fixture.create(&[]).await;
    let probes = || mock.probes.load(Ordering::SeqCst);
    let workspace = |organization: &str| json!(provider_workspace_id_digest(organization));

    let first = refresh(&claude).await;
    assert_eq!(first["status"], "ready");
    assert_eq!(first["auth"]["email"], "account-a@example.com");
    assert_eq!(first["auth"]["workspaceId"], workspace("org-a"));
    assert!(command_names(&first).contains(&"last-good".to_owned()));
    assert_eq!(first["usageLimits"]["unavailable"], Value::Null);
    assert_eq!(probes(), 1);

    sign_in("org-b");
    invalidate(&claude).await;
    mock.fail.store(true, Ordering::SeqCst);
    let changed = refresh(&claude).await;
    assert_eq!(changed["status"], "warning");
    assert_eq!(changed["auth"]["status"], "unknown");
    assert_eq!(
        changed["message"],
        "Claude Agent CLI failed while checking account status."
    );
    assert!(changed["checkedAt"] != first["checkedAt"]);
    assert_eq!(changed["usageLimits"], Value::Null);
    assert!(!command_names(&changed).contains(&"last-good".to_owned()));
    let failed_probes = probes();
    assert!(failed_probes > 1);

    mock.fail.store(false, Ordering::SeqCst);
    let recovered = refresh(&claude).await;
    assert_eq!(recovered["status"], "ready");
    assert_eq!(recovered["auth"]["email"], "account-b@example.com");
    assert_eq!(recovered["auth"]["workspaceId"], workspace("org-b"));
    assert!(command_names(&recovered).contains(&"recovered".to_owned()));
    assert_eq!(recovered["usageLimits"]["unavailable"], Value::Null);
    let recovered_probes = probes();
    assert!(recovered_probes > failed_probes);

    // A usage refresh drops the cached probe and keeps the last good account. `invalidate_caches`
    // forgets that account too.
    mock.fail.store(true, Ordering::SeqCst);
    claude
        .snapshot
        .refresh_usage()
        .await
        .expect("the usage can be refreshed")
        .expect("the settings are read");
    let same_account = snapshot_json(&claude.snapshot).await;
    assert_eq!(same_account["status"], "ready");
    assert_eq!(same_account["auth"]["email"], "account-b@example.com");
    assert_eq!(same_account["auth"]["workspaceId"], workspace("org-b"));
    assert!(command_names(&same_account).contains(&"recovered".to_owned()));
    assert_eq!(
        same_account["usageLimits"]["checkedAt"],
        recovered["usageLimits"]["checkedAt"]
    );
    assert_eq!(
        same_account["usageLimits"]["windows"],
        recovered["usageLimits"]["windows"]
    );
    let same_account_probes = probes();
    assert!(same_account_probes > recovered_probes);

    let repeated = refresh(&claude).await;
    assert_eq!(repeated["status"], "warning");
    assert_eq!(repeated["auth"]["status"], "unknown");
    assert_eq!(
        repeated["message"],
        "Claude Agent CLI failed while checking account status."
    );
    assert!(!command_names(&repeated).contains(&"recovered".to_owned()));
    assert!(probes() > same_account_probes);
}

/// `redeemClaudeReset`: the outcome and the snapshot after it.
async fn redeem(
    result: &'static str,
    usage_fails_after_claim: bool,
) -> (Result<String, ProviderDriverError>, Value) {
    let mut fixture = Fixture::new();
    fixture.result = result;
    let marker = fixture.home("redeemed");
    std::fs::write(
        fixture.home(".credentials.json"),
        r#"{"claudeAiOauth":{"accessToken":"fake-token"}}"#,
    )
    .unwrap();
    std::fs::write(
        fixture.home(".claude.json"),
        r#"{"oauthAccount":{"organizationUuid":"fake-org"}}"#,
    )
    .unwrap();
    let mut environment = vec![("T3_CLAUDE_RESET_MARKER", marker.as_str())];
    if usage_fails_after_claim {
        environment.push(("T3_CLAUDE_USAGE_FAILS_AFTER_CLAIM", "1"));
    }
    let claude = fixture.create(&environment).await;
    let before = refresh(&claude).await;
    assert_eq!(
        before["usageLimits"]["windows"][0]["usedPercent"].as_f64(),
        Some(100.0)
    );
    assert_eq!(
        before["usageLimits"]["resetCredits"]["nextCreditId"],
        "grant_a"
    );
    let consume = claude.instance.consume_reset_credit.as_ref().unwrap();
    let outcome = consume(None).await;
    (outcome, snapshot_json(&claude.snapshot).await)
}

#[tokio::test]
async fn refreshes_claude_usage_after_redeeming_a_reset() {
    let (outcome, after) = redeem("reset", false).await;

    assert_eq!(outcome.unwrap(), "reset");
    assert_eq!(
        after["usageLimits"]["windows"][0]["usedPercent"].as_f64(),
        Some(0.0)
    );
}

#[tokio::test]
async fn reports_claudes_answer_when_a_claim_changed_nothing_and_the_reprobe_fails() {
    let (outcome, _) = redeem("already_used", true).await;

    assert_eq!(outcome.unwrap(), "alreadyRedeemed");
}

/// `makeClaudeCacheFixture`: a first refresh, the recovery, and a second refresh.
async fn across_recovery(marker_variable: &str) -> (Value, Value) {
    let fixture = Fixture::new();
    let recovered = fixture.home("recovered");
    let claude = fixture.create(&[(marker_variable, &recovered)]).await;
    let before = refresh(&claude).await;
    std::fs::write(&recovered, "").unwrap();
    (before, refresh(&claude).await)
}

fn assert_five_hour_usage(after: &Value) {
    assert_eq!(after["auth"]["status"], "authenticated");
    assert_eq!(after["usageLimits"]["unavailable"], Value::Null);
    let windows: Vec<&str> = after["usageLimits"]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|window| window["id"].as_str().unwrap())
        .collect();
    assert_eq!(windows, ["five_hour"]);
}

#[tokio::test]
async fn shows_claude_usage_on_the_first_refresh_after_signing_back_in() {
    let (before, after) = across_recovery("T3_CLAUDE_LOGIN_MARKER").await;

    assert_eq!(before["auth"]["status"], "unauthenticated");
    assert_eq!(before["usageLimits"], Value::Null);
    assert_five_hour_usage(&after);
}

#[tokio::test]
async fn retries_claude_usage_on_the_first_refresh_after_a_failed_usage_read() {
    let (before, after) = across_recovery("T3_CLAUDE_USAGE_FAILS_UNTIL").await;

    assert_eq!(before["auth"]["status"], "authenticated");
    assert_eq!(
        before["usageLimits"]["unavailable"]["reason"],
        "probeFailed"
    );
    assert_five_hour_usage(&after);
}

#[tokio::test]
async fn routes_a_turns_catalog_without_a_cwd_and_leaves_launch_settings_alone() {
    let fixture = Fixture::new();
    let mut env = fixture.env();
    let given = Arc::new(std::sync::Mutex::new(None));
    let capture = Arc::clone(&given);
    let create = Arc::clone(&env.create_claude_adapter_v2);
    env.create_claude_adapter_v2 = Arc::new(move |input, options: ClaudeAdapterV2Options| {
        *capture.lock().unwrap() = Some(Arc::clone(&options.route_model_catalog));
        create(input, options)
    });
    let input = ProviderDriverCreateInput {
        instance_id: "claude_routes".to_owned(),
        display_name: None,
        accent_color: None,
        environment: vec![json!({
            "name": "T3_CLAUDE_REPORTS_HAIKU", "value": "1", "sensitive": false,
        })],
        enabled: true,
        config: ClaudeDriverSettings {
            enabled: true,
            binary_path: text(&fixture.temp.path().join("claude")),
            home_path: text(&fixture.temp.path().join("claude-home")),
            ..ClaudeDriverSettings::default()
        },
        inference_server_id: None,
    };
    let claude = create_claude_provider_instance(input, env)
        .await
        .unwrap_or_else(|error| panic!("{}", error.detail));
    refresh(&claude).await;
    let route = given.lock().unwrap().take().unwrap();
    let base = resolve_claude_model_catalog(None);
    let api_model = |catalog: &ClaudeModelCatalog| {
        resolve_claude_catalog_model(catalog, Some("claude-haiku-4-5"))
            .and_then(|entry| entry.api_model.clone())
    };

    let routed = route(base.clone(), None, None).await.unwrap();
    assert_eq!(api_model(&routed).as_deref(), Some("haiku"));
    let launch = json!({ "env": { "ANTHROPIC_MODEL": "x" } });
    let kept = route(base.clone(), None, Some(launch)).await.unwrap();
    assert_eq!(api_model(&kept), api_model(&base));
}

#[tokio::test]
async fn releases_waiting_turns_when_the_probe_is_dropped_midway() {
    let fixture = Fixture::new();
    let key: SettingsKey = Arc::new(|_| ready(None).boxed());
    let routes = Arc::new(make_claude_code_model_routes(key, fixture.state_dir()));
    let env = fixture.env();
    let capabilities = Capabilities {
        host: Arc::clone(&env.probe_host),
        connect: Arc::new(|_, _| pending().boxed()),
        settings: ClaudeDriverSettings {
            enabled: true,
            binary_path: text(&fixture.temp.path().join("claude")),
            home_path: text(&fixture.temp.path().join("claude-home")),
            ..ClaudeDriverSettings::default()
        }
        .provider(),
        environment: Vec::new(),
        state_dir: fixture.state_dir(),
        account_config_path: fixture.temp.path().join("claude.json"),
        routes: Arc::clone(&routes),
        last_good: Mutex::default(),
        cached: Mutex::default(),
    };
    let base = Arc::new(resolve_claude_model_catalog(None));
    let mut waiting = Box::pin(routes.route(Arc::clone(&base), None, None));
    let mut probe = Box::pin(capabilities.probe());

    assert!(futures::poll!(&mut probe).is_pending());
    assert!(futures::poll!(&mut waiting).is_pending());
    drop(probe);
    assert!(waiting.now_or_never().is_some());
}

#[tokio::test(start_paused = true)]
async fn runs_a_turn_on_the_adapter_of_the_instance() {
    let fixture = Fixture::new();
    let mut claude = fixture.create(&[]).await;
    refresh(&claude).await;
    let adapter = Arc::clone(&claude.instance.orchestration_adapter);
    assert_eq!(
        (adapter.instance_id(), adapter.driver()),
        ("claude_test", DRIVER_KIND)
    );
    let (attachments, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let harness = Harness::over(Arc::clone(&fixture.seen), adapter, attachments, home).await;
    let turn = harness.turn("driver", 1, "Continue.");
    harness.start(turn).await.unwrap();
    let options = harness.options();
    assert_eq!(
        options["pathToClaudeCodeExecutable"],
        text(&fixture.temp.path().join("claude"))
    );
    assert_eq!(
        options["env"]["CLAUDE_CONFIG_DIR"],
        text(&fixture.temp.path().join("claude-home"))
    );

    // The hooks reach the driver's snapshot and the registry's rescans.
    let init = system_frame("init", "init", json!({ "cwd": CWD }));
    let limits = json!({
        "type": "rate_limit_event",
        "rate_limit_info": {
            "status": "allowed_warning",
            "rateLimitType": "five_hour",
            "utilization": 0.5,
            "resetsAt": harness.now() / 1000 + 7_200,
        },
        "uuid": "limits",
        "session_id": "native",
    });
    harness.offer_all([init, limits]).await;
    let mut rescans = claude.instance.workspace_rescans.take().unwrap();
    assert_eq!(rescans.next().now_or_never(), Some(Some(CWD.to_owned())));
    let snapshot = snapshot_json(&claude.snapshot).await;
    let windows = snapshot["usageLimits"]["windows"].as_array().unwrap();
    let five_hour = windows.iter().find(|window| window["id"] == "five_hour");
    assert_eq!(five_hour.unwrap()["usedPercent"].as_f64(), Some(50.0));
    assert_eq!(harness.finish("done").await, "completed");
}

#[tokio::test]
async fn gives_the_driver_the_claude_usage_reader() {
    let fixture = Fixture::new();
    let driver = claude_driver(fixture.env());
    let reader = driver
        .usage
        .as_ref()
        .and_then(|reader| reader.downcast_ref::<ClaudeUsageReader>())
        .unwrap();
    assert_eq!((reader.kind, reader.provider), ("transcripts", "claude"));
    let home = fixture.home("claude-home");
    assert_eq!(
        (reader.directories)(Some(&home), None, &fixture.home("user")),
        claude_usage_directories(Some(&home), None, &fixture.home("user")),
    );
    assert_eq!((reader.directories)(None, None, &home), Some(Vec::new()));
}
