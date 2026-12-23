#![allow(dead_code)]
//! Port of `packages/provider-grok/src/server/status.ts` lines 312–609 (part 2), with
//! `parseGrokModelsCliOutput` and `runGrokCliCommand` from the lines just before them.
//! Spawning, the ACP `initialize` call and `checkedAt` are passed in.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use ortres_types::server::ServerProvider;
use serde_json::{Map, Value, json};

use super::{
    GROK_ACP_INITIALIZE_TIMEOUT_MS, VERSION_PROBE_TIMEOUT_MS, empty_capabilities,
    grok_built_in_models, grok_models_from_settings, grok_presentation, model,
    resolve_grok_acp_base_model_id,
};
use crate::acp_session_config::session_model_state_from_initialize;
use crate::provider_core::server_model_catalog::ServerProviderModel;
use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::ResolvedMaintenance;
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    RegistryClient, enrich_provider_snapshot_with_version_advisory,
};
use crate::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use crate::provider_fx::server_status::AUTH_PROBE_TIMEOUT_MS;
use crate::provider_grok::server_acp_support::GROK_API_KEY_ENV;
use crate::provider_grok::server_probe_environment::grok_probe_environment;
use crate::provider_grok::server_skills::discover_grok_skills;
use crate::server_commands::{ServerProviderSlashCommand, ServerProviderSlashCommandInput};
use crate::server_status::{
    CommandResult, SpawnAndCollectFn, build_server_provider, is_command_missing_error,
    parse_cli_version_result, resolve_provider_probe_timeout_ms,
};

#[derive(Debug, Clone, PartialEq)]
pub struct GrokModelsCliOutput {
    pub authenticated: Option<bool>,
    pub models: Vec<ServerProviderModel>,
}

/// Exit status is always 0; only output text indicates login state.
pub fn parse_grok_models_cli_output(output: &str) -> GrokModelsCliOutput {
    let lower = output.to_ascii_lowercase();
    let authenticated = if lower.contains("you are logged in") {
        Some(true)
    } else if lower.contains("not authenticated") || lower.contains("not logged in") {
        Some(false)
    } else {
        None
    };
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for line in output.lines() {
        let Some(bullet) = line.trim_start().strip_prefix(['*', '-']) else {
            continue;
        };
        if !bullet.starts_with(char::is_whitespace) {
            continue;
        }
        let bullet = bullet.trim_start();
        let end = bullet.find(char::is_whitespace).unwrap_or(bullet.len());
        let (word, rest) = bullet.split_at(end);
        if word.is_empty() {
            continue;
        }
        let slug = resolve_grok_acp_base_model_id(word);
        if !seen.insert(slug.to_string()) {
            continue;
        }
        let mut entry = model(
            slug,
            &display_name_from_grok_model_slug(slug),
            &empty_capabilities(),
        );
        if rest.to_ascii_lowercase().contains("(default)") {
            entry.is_default = Some(true);
        }
        models.push(entry);
    }
    GrokModelsCliOutput {
        authenticated,
        models,
    }
}

fn display_name_from_grok_model_slug(slug: &str) -> String {
    slug.split(['-', '_'])
        .map(|part| {
            if part.eq_ignore_ascii_case("grok") {
                "Grok"
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `ACP initialize` on a fresh Grok runtime (`clientInfo` `t3-code-provider-probe` 0.0.0)
/// in the server's cwd; dropping the future closes it.
pub type InitializeGrok = Arc<
    dyn Fn(HashMap<String, String>) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, Copy)]
pub struct GrokProbeTimeouts {
    pub version_ms: u64,
    pub models_ms: u64,
    pub acp_ms: u64,
}

impl Default for GrokProbeTimeouts {
    fn default() -> Self {
        Self {
            version_ms: VERSION_PROBE_TIMEOUT_MS,
            models_ms: AUTH_PROBE_TIMEOUT_MS,
            acp_ms: GROK_ACP_INITIALIZE_TIMEOUT_MS,
        }
    }
}

/// `Effect.logWarning` with its message and attributes.
pub type GrokWarningFn = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub struct GrokStatusServices {
    /// `None` writes warnings to stderr.
    pub log_warning: Option<GrokWarningFn>,
    pub spawn_and_collect: SpawnAndCollectFn,
    pub initialize: InitializeGrok,
    pub timeouts: GrokProbeTimeouts,
}

impl GrokStatusServices {
    fn warn(&self, message: &str, attributes: &str) {
        match &self.log_warning {
            Some(log_warning) => log_warning(message, attributes),
            None => eprintln!("{message} {attributes}"),
        }
    }
}

/// The `GrokSettings` fields the status check reads.
#[derive(Debug, Clone, Default)]
pub struct GrokStatusSettings {
    pub enabled: bool,
    pub binary_path: String,
    pub custom_models: Value,
}

fn probe_timeout(default_ms: u64, environment: &HashMap<String, String>) -> Duration {
    Duration::from_millis(resolve_provider_probe_timeout_ms(
        "grok",
        default_ms,
        environment,
    ))
}

/// `None` is a timeout.
async fn run_grok_cli_command(
    services: &GrokStatusServices,
    settings: &GrokStatusSettings,
    args: &[&str],
    environment: &HashMap<String, String>,
    timeout: Duration,
) -> Option<Result<CommandResult, String>> {
    let command = if settings.binary_path.is_empty() {
        "grok"
    } else {
        &settings.binary_path
    };
    let run = (services.spawn_and_collect)(
        command.to_string(),
        args.iter().map(|arg| arg.to_string()).collect(),
        environment.clone(),
        None,
    );
    tokio::time::timeout(timeout, run).await.ok()
}

async fn probe_grok_models(
    services: &GrokStatusServices,
    settings: &GrokStatusSettings,
    environment: &HashMap<String, String>,
) -> GrokModelsCliOutput {
    let timeout = probe_timeout(services.timeouts.models_ms, environment);
    // Only a clean exit is parsed. Failed invocations print help or error text that
    // must not be read as model slugs or as a login verdict.
    let failure = match run_grok_cli_command(services, settings, &["models"], environment, timeout)
        .await
    {
        Some(Ok(output)) if output.code == 0 => {
            return parse_grok_models_cli_output(&format!("{}\n{}", output.stdout, output.stderr));
        }
        Some(Ok(output)) => format!("errorTag=ExitCode{}", output.code),
        // The spawn error is text that can name paths, so only its kind is logged.
        Some(Err(error)) => format!("commandMissing={}", is_command_missing_error(&error)),
        None => "errorTag=Timeout".to_string(),
    };
    services.warn("Grok CLI model listing failed or timed out.", &failure);
    GrokModelsCliOutput {
        authenticated: None,
        models: Vec::new(),
    }
}

fn compact_slash_command() -> ServerProviderSlashCommand {
    ServerProviderSlashCommand {
        name: "compact".to_string(),
        description: Some("Summarize the conversation and reduce context usage".to_string()),
        input: None,
    }
}

/// `decodeAvailableCommand`: `{ name, description, input?: { hint } | null }`.
fn decode_available_command(entry: &Value) -> Option<(&str, &str, Option<&str>)> {
    let name = entry.get("name")?.as_str()?;
    let description = entry.get("description")?.as_str()?;
    let hint = match entry.get("input") {
        None | Some(Value::Null) => None,
        Some(input) => Some(input.get("hint")?.as_str()?),
    };
    Some((name, description, hint))
}

pub fn grok_slash_commands_from_initialize(initialized: &Value) -> Vec<ServerProviderSlashCommand> {
    let commands = initialized["_meta"]["availableCommands"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    // Insertion-ordered, like the TS `Map`: a repeated name replaces its entry in place.
    let mut by_name = vec![compact_slash_command()];
    for (name, description, hint) in commands.iter().filter_map(decode_available_command) {
        let name = js_trim(name);
        if name.is_empty() || name.to_lowercase() == "always-approve" {
            continue;
        }
        // Grok advertises /context, but its ACP handler completes without emitting output.
        if name.to_lowercase() == "context" {
            continue;
        }
        let description = js_trim(description);
        let command = ServerProviderSlashCommand {
            name: name.to_string(),
            description: (!description.is_empty()).then(|| description.to_string()),
            input: hint
                .map(js_trim)
                .filter(|hint| !hint.is_empty())
                .map(|hint| ServerProviderSlashCommandInput {
                    hint: hint.to_string(),
                }),
        };
        match by_name.iter_mut().find(|known| known.name == name) {
            Some(known) => *known = command,
            None => by_name.push(command),
        }
    }
    by_name
}

struct GrokAcpMetadata {
    models: Vec<ServerProviderModel>,
    slash_commands: Vec<ServerProviderSlashCommand>,
}

/// This never calls `authenticate` or `session/new`, so it cannot open a browser login or
/// boot the workspace's MCP servers.
async fn discover_grok_metadata_via_acp_initialize(
    services: &GrokStatusServices,
    environment: &HashMap<String, String>,
) -> Result<GrokAcpMetadata, &'static str> {
    let initialize = (services.initialize)(environment.clone());
    let timeout = probe_timeout(services.timeouts.acp_ms, environment);
    let initialized = tokio::time::timeout(timeout, initialize)
        .await
        .map_err(|_| "errorTag=Timeout")?
        .map_err(|_| "failed=true")?;
    Ok(GrokAcpMetadata {
        models: super::build_grok_models_from_session_model_state(
            session_model_state_from_initialize(&initialized).as_ref(),
        ),
        slash_commands: grok_slash_commands_from_initialize(&initialized),
    })
}

fn to_values<T: serde::Serialize>(items: &[T]) -> Vec<Value> {
    items
        .iter()
        .filter_map(|item| serde_json::to_value(item).ok())
        .collect()
}

struct Draft<'a> {
    checked_at: &'a str,
    enabled: bool,
}

impl Draft<'_> {
    fn build(
        &self,
        models: &[ServerProviderModel],
        slash_commands: &[Value],
        skills: &[Value],
        probe: Value,
    ) -> Value {
        build_server_provider(
            &grok_presentation(),
            self.enabled,
            self.checked_at,
            &to_values(models),
            slash_commands,
            skills,
            &probe,
        )
    }
}

fn probe(
    installed: bool,
    version: Option<&str>,
    status: &str,
    auth: Value,
    message: Option<&str>,
) -> Value {
    let mut probe = Map::from_iter([
        ("installed".to_string(), Value::Bool(installed)),
        ("version".to_string(), json!(version)),
        ("status".to_string(), json!(status)),
        ("auth".to_string(), auth),
    ]);
    if let Some(message) = message {
        probe.insert("message".to_string(), json!(message));
    }
    Value::Object(probe)
}

pub async fn check_grok_provider_status(
    services: &GrokStatusServices,
    settings: &GrokStatusSettings,
    environment: &HashMap<String, String>,
    cwd: Option<&str>,
    checked_at: &str,
) -> Value {
    let fallback_models =
        grok_models_from_settings(&settings.custom_models, grok_built_in_models());
    let draft = Draft {
        checked_at,
        enabled: settings.enabled,
    };
    let unknown = || json!({ "status": "unknown" });
    let failed = |installed, version: Option<&str>, message| {
        draft.build(
            &fallback_models,
            &[],
            &[],
            probe(installed, version, "error", unknown(), Some(message)),
        )
    };

    if !settings.enabled {
        return draft.build(
            &fallback_models,
            &[],
            &[],
            probe(
                false,
                None,
                "warning",
                unknown(),
                Some("Grok is disabled in Ortres settings."),
            ),
        );
    }

    let probe_environment = grok_probe_environment(environment);
    let has_api_key = environment
        .get(GROK_API_KEY_ENV)
        .is_some_and(|key| !js_trim(key).is_empty());

    let version_timeout = probe_timeout(services.timeouts.version_ms, environment);
    let version_output = match run_grok_cli_command(
        services,
        settings,
        &["--version"],
        &probe_environment,
        version_timeout,
    )
    .await
    {
        Some(Ok(output)) => output,
        Some(Err(error)) => {
            let missing = is_command_missing_error(&error);
            services.warn(
                "Grok CLI health check failed.",
                &format!("commandMissing={missing}"),
            );
            return failed(
                !missing,
                None,
                if missing {
                    "Grok CLI (`grok`) is not installed or not on PATH."
                } else {
                    "Failed to execute Grok CLI health check."
                },
            );
        }
        None => {
            return failed(
                true,
                None,
                "Grok CLI is installed but timed out while running `grok --version`.",
            );
        }
    };
    let version = parse_cli_version_result(&version_output);
    if version_output.code != 0 {
        services.warn(
            "Grok CLI version probe exited with a non-zero status.",
            &format!(
                "exitCode={} stdoutLength={} stderrLength={}",
                version_output.code,
                version_output.stdout.encode_utf16().count(),
                version_output.stderr.encode_utf16().count()
            ),
        );
        return failed(
            true,
            version.as_deref(),
            "Grok CLI is installed but failed to run.",
        );
    }

    // `grok models` reports login state and model slugs without starting the agent.
    let mut cli_models = probe_grok_models(services, settings, &probe_environment).await;
    // An expired access token prints the logged-out line, then the CLI refreshes it in the same
    // process. Probing again after that process exited tells a refresh from a real logout.
    if cli_models.authenticated == Some(false) && !has_api_key {
        let recheck = probe_grok_models(services, settings, &probe_environment).await;
        if recheck.authenticated.is_some() {
            cli_models = recheck;
        }
    }

    let auth = if has_api_key {
        json!({ "status": "authenticated", "type": "api_key", "label": "xAI API key" })
    } else {
        match cli_models.authenticated {
            Some(true) => {
                json!({ "status": "authenticated", "type": "cached_token", "label": "Grok account" })
            }
            Some(false) => json!({ "status": "unauthenticated" }),
            None => unknown(),
        }
    };

    let skills = discover_grok_skills(
        &services.spawn_and_collect,
        &settings.binary_path,
        environment,
        cwd,
    )
    .await
    .unwrap_or_default();
    let skills = to_values(&skills);

    let acp = discover_grok_metadata_via_acp_initialize(services, &probe_environment).await;
    let acp_failed = acp.is_err();
    let (acp_models, slash_commands) = match acp {
        Ok(metadata) => (metadata.models, metadata.slash_commands),
        Err(failure) => {
            services.warn("Grok ACP initialize probe failed or timed out.", failure);
            (Vec::new(), vec![compact_slash_command()])
        }
    };

    let discovered = if acp_models.is_empty() {
        cli_models.models
    } else {
        acp_models
    };
    let nothing_discovered = discovered.is_empty();
    let models = if nothing_discovered {
        fallback_models.clone()
    } else {
        grok_models_from_settings(&settings.custom_models, discovered)
    };
    // The registry replaces cached models on a ready probe, so a fallback-only list must not be ready.
    let incomplete = if acp_failed {
        Some("Grok CLI is installed but ACP initialize failed. Model options may be incomplete.")
    } else if nothing_discovered {
        Some("Grok CLI did not list any models. Model options may be incomplete.")
    } else {
        None
    };

    if auth["status"] == "unauthenticated" {
        return draft.build(
            &models,
            &[],
            &skills,
            probe(
                true,
                version.as_deref(),
                "error",
                auth,
                Some("Grok CLI is installed but not logged in. Run `grok login`."),
            ),
        );
    }

    draft.build(
        &models,
        &to_values(&slash_commands),
        &skills,
        probe(
            true,
            version.as_deref(),
            if incomplete.is_some() {
                "warning"
            } else {
                "ready"
            },
            auth,
            incomplete,
        ),
    )
}

/// `enrichGrokSnapshot`. The Rust advisory enrichment cannot fail, so there is no error branch.
pub async fn enrich_grok_snapshot(
    latest_versions: &ProviderLatestVersions,
    client: &Arc<dyn RegistryClient>,
    now_iso: impl Fn() -> String,
    snapshot: ServerProvider,
    maintenance_capabilities: &ResolvedMaintenance,
    enable_provider_update_checks: Option<bool>,
    publish_snapshot: impl AsyncFnOnce(ServerProvider),
) {
    let enriched = enrich_provider_snapshot_with_version_advisory(
        latest_versions,
        client,
        now_iso,
        snapshot,
        Some(maintenance_capabilities),
        enable_provider_update_checks,
    )
    .await;
    publish_snapshot(enriched).await;
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Clone, Copy)]
    enum Reply {
        Out(i64, &'static str),
        Fail(&'static str),
        Hang,
    }

    struct Fake {
        version: Reply,
        models: Vec<Reply>,
        acp: Option<Value>,
    }

    impl Default for Fake {
        fn default() -> Self {
            Self {
                version: Reply::Out(0, "grok 1.0.52"),
                models: vec![Reply::Out(0, "You are logged in\n * grok-4.6 (default)")],
                acp: Some(json!({})),
            }
        }
    }

    fn services(fake: Fake) -> GrokStatusServices {
        let version = fake.version;
        let models = Mutex::new(fake.models.into_iter());
        let last = Mutex::new(Reply::Hang);
        let acp = fake.acp;
        GrokStatusServices {
            log_warning: None,
            spawn_and_collect: Arc::new(move |_, args, _, _| {
                let reply = match args.first().map(String::as_str) {
                    Some("--version") => version,
                    Some("models") => {
                        let mut last = last.lock().expect("last");
                        if let Some(next) = models.lock().expect("models").next() {
                            *last = next;
                        }
                        *last
                    }
                    _ => Reply::Fail("no skills"),
                };
                Box::pin(async move {
                    match reply {
                        Reply::Out(code, stdout) => Ok(CommandResult {
                            stdout: stdout.to_string(),
                            stderr: String::new(),
                            code,
                        }),
                        Reply::Fail(error) => Err(error.to_string()),
                        Reply::Hang => std::future::pending().await,
                    }
                })
            }),
            initialize: Arc::new(move |_| {
                let acp = acp.clone();
                Box::pin(async move { acp.ok_or_else(|| "acp failed".to_string()) })
            }),
            timeouts: GrokProbeTimeouts {
                version_ms: 50,
                models_ms: 50,
                acp_ms: 50,
            },
        }
    }

    async fn check(fake: Fake, environment: &[(&str, &str)]) -> Value {
        let settings = GrokStatusSettings {
            enabled: true,
            ..GrokStatusSettings::default()
        };
        let environment = environment
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        check_grok_provider_status(&services(fake), &settings, &environment, None, "now").await
    }

    #[test]
    fn parses_login_state_and_bulleted_models() {
        let parsed = parse_grok_models_cli_output(
            "You are logged in\r\n * grok-4.6 (Default)\n - grok_code\n - grok-4.6\n-nope\n",
        );
        assert_eq!(parsed.authenticated, Some(true));
        let names: Vec<_> = parsed.models.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["Grok 4.6", "Grok code"]);
        assert_eq!(parsed.models[0].is_default, Some(true));
        assert_eq!(parsed.models[1].is_default, None);
        assert_eq!(
            parse_grok_models_cli_output("Not logged in").authenticated,
            Some(false)
        );
        assert_eq!(parse_grok_models_cli_output("").authenticated, None);
    }

    #[test]
    fn slash_commands_skip_hidden_names_and_keep_compact_first() {
        let commands = grok_slash_commands_from_initialize(&json!({ "_meta": {
            "availableCommands": [
                { "name": " plan ", "description": " Plan ", "input": { "hint": " what " } },
                { "name": "always-approve", "description": "" },
                { "name": "Context", "description": "" },
                { "name": "broken" },
                { "name": "compact", "description": "", "input": null },
            ]
        } }));
        assert_eq!(
            to_values(&commands),
            [
                json!({ "name": "compact" }),
                json!({ "name": "plan", "description": "Plan", "input": { "hint": "what" } }),
            ]
        );
        assert_eq!(
            grok_slash_commands_from_initialize(&json!({})),
            [compact_slash_command()]
        );
    }

    #[tokio::test]
    async fn disabled_instances_are_not_probed() {
        let settings = GrokStatusSettings::default();
        let status = check_grok_provider_status(
            &services(Fake::default()),
            &settings,
            &HashMap::new(),
            None,
            "now",
        )
        .await;
        assert_eq!(status["message"], "Grok is disabled in Ortres settings.");
        assert_eq!(status["installed"], false);
    }

    #[tokio::test]
    async fn reports_version_probe_failures() {
        for (version, installed, message) in [
            (
                Reply::Fail("NotFound"),
                false,
                "Grok CLI (`grok`) is not installed or not on PATH.",
            ),
            (
                Reply::Fail("boom"),
                true,
                "Failed to execute Grok CLI health check.",
            ),
            (
                Reply::Hang,
                true,
                "Grok CLI is installed but timed out while running `grok --version`.",
            ),
            (
                Reply::Out(1, ""),
                true,
                "Grok CLI is installed but failed to run.",
            ),
        ] {
            let fake = Fake {
                version,
                ..Fake::default()
            };
            let status = check(fake, &[]).await;
            assert_eq!(status["message"], message);
            assert_eq!(status["installed"], installed);
            assert_eq!(status["status"], "error");
        }
    }

    #[tokio::test]
    async fn a_working_cli_is_ready() {
        let status = check(Fake::default(), &[]).await;
        assert_eq!(status["status"], "ready");
        assert_eq!(status["version"], "1.0.52");
        assert_eq!(status["auth"]["type"], "cached_token");
        assert_eq!(status["models"][0]["slug"], "grok-4.6");
        let status = check(Fake::default(), &[("XAI_API_KEY", "test-key")]).await;
        assert_eq!(status["auth"]["type"], "api_key");
    }

    #[tokio::test]
    async fn rechecks_a_logged_out_answer_once() {
        let fake = Fake {
            models: vec![
                Reply::Out(0, "Not logged in"),
                Reply::Out(0, "You are logged in\n * grok-4.6"),
            ],
            ..Fake::default()
        };
        assert_eq!(check(fake, &[]).await["auth"]["status"], "authenticated");
        let fake = Fake {
            models: vec![Reply::Out(0, "Not logged in")],
            ..Fake::default()
        };
        let status = check(fake, &[]).await;
        assert_eq!(
            status["message"],
            "Grok CLI is installed but not logged in. Run `grok login`."
        );
        assert_eq!(status["status"], "error");
    }

    #[tokio::test]
    async fn incomplete_model_lists_are_warnings() {
        let fake = Fake {
            acp: None,
            ..Fake::default()
        };
        let status = check(fake, &[]).await;
        assert_eq!(status["status"], "warning");
        assert_eq!(
            status["message"],
            "Grok CLI is installed but ACP initialize failed. Model options may be incomplete."
        );
        let fake = Fake {
            models: vec![Reply::Out(1, "* not-a-model")],
            ..Fake::default()
        };
        let status = check(fake, &[]).await;
        assert_eq!(
            status["message"],
            "Grok CLI did not list any models. Model options may be incomplete."
        );
        assert_eq!(status["auth"]["status"], "unknown");
        assert_eq!(status["models"][0]["slug"], "grok-build");
    }

    async fn warnings(fake: Fake) -> Vec<String> {
        let logged = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&logged);
        let mut services = services(fake);
        services.log_warning = Some(Arc::new(move |message, attributes| {
            sink.lock()
                .expect("sink")
                .push(format!("{message} {attributes}"));
        }));
        let settings = GrokStatusSettings {
            enabled: true,
            ..GrokStatusSettings::default()
        };
        check_grok_provider_status(&services, &settings, &HashMap::new(), None, "now").await;
        std::mem::take(&mut *logged.lock().expect("logged"))
    }

    #[tokio::test]
    async fn logs_probe_failures_without_their_output() {
        assert!(warnings(Fake::default()).await.is_empty());
        for (version, expected) in [
            (
                Reply::Fail("boom /secret/path"),
                "Grok CLI health check failed. commandMissing=false",
            ),
            (
                Reply::Out(3, "secret"),
                "Grok CLI version probe exited with a non-zero status. exitCode=3 \
                 stdoutLength=6 stderrLength=0",
            ),
        ] {
            let fake = Fake {
                version,
                ..Fake::default()
            };
            assert_eq!(warnings(fake).await, [expected]);
        }
        for (models, attributes) in [
            (Reply::Out(2, "secret"), "errorTag=ExitCode2"),
            (Reply::Fail("boom"), "commandMissing=false"),
            (Reply::Hang, "errorTag=Timeout"),
        ] {
            let fake = Fake {
                models: vec![models],
                ..Fake::default()
            };
            assert_eq!(
                warnings(fake).await,
                [format!(
                    "Grok CLI model listing failed or timed out. {attributes}"
                )]
            );
        }
        let fake = Fake {
            acp: None,
            ..Fake::default()
        };
        assert_eq!(
            warnings(fake).await,
            ["Grok ACP initialize probe failed or timed out. failed=true"]
        );
    }
}
