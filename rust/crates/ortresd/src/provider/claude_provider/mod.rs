#![allow(dead_code)]

//! Port of `apps/server/src/provider/ClaudeProvider.ts` lines 1–307 (part 1).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::process::Stdio;

use ortres_provider::claude_catalog_scope::with_ultracode_toggle;
use ortres_provider::claude_model_catalog::ServerProviderModel;
use ortres_provider::claude_process::ClaudeSpawnOptions;
use ortres_provider::custom_models::read_custom_model_entries;
use ortres_provider::provider_options::ModelCapabilities;
use ortres_provider::server_status::provider_probe_environment;
use ortres_shared::env_trampoline::env_trampoline;
use ortres_shared::js_text::is_js_space;
use serde_json::{Map, Value, json};
use tokio::process::{Child, Command};

pub fn default_claude_model_capabilities() -> ModelCapabilities {
    ModelCapabilities {
        option_descriptors: Some(Vec::new()),
    }
}

/// `providerModelsFromSettings` (`snapshotProbe.ts`) for the Claude catalog's model type.
fn provider_models_from_settings(
    built_in_models: &[ServerProviderModel],
    custom_models: &Value,
    custom_model_capabilities: &ModelCapabilities,
) -> Vec<ServerProviderModel> {
    let entries = read_custom_model_entries(custom_models);
    if entries.is_empty() {
        return built_in_models.to_vec();
    }
    let built_in_slugs: HashSet<&str> = built_in_models
        .iter()
        .map(|model| model.slug.as_str())
        .collect();
    let mut alias_to_slug: HashMap<&str, &str> = HashMap::new();
    for model in built_in_models {
        for alias in model.aliases.iter().flatten() {
            if !built_in_slugs.contains(alias.as_str()) {
                alias_to_slug.entry(alias).or_insert(&model.slug);
            }
        }
    }
    let mut name_overrides: HashMap<&str, &str> = HashMap::new();
    for entry in &entries {
        if entry.name == entry.slug {
            continue;
        }
        if built_in_slugs.contains(entry.slug.as_str()) {
            name_overrides.insert(&entry.slug, &entry.name);
        } else if let Some(successor) = alias_to_slug.get(entry.slug.as_str()) {
            name_overrides.entry(successor).or_insert(&entry.name);
        }
    }
    let mut models: Vec<ServerProviderModel> = built_in_models
        .iter()
        .map(|model| {
            let mut model = model.clone();
            if let Some(name) = name_overrides.get(model.slug.as_str()) {
                model.name = (*name).to_owned();
                model.short_name = None;
            }
            model
        })
        .collect();
    let mut seen = built_in_slugs.clone();
    for entry in &entries {
        if alias_to_slug.contains_key(entry.slug.as_str()) || !seen.insert(&entry.slug) {
            continue;
        }
        let capabilities = entry
            .capabilities
            .as_ref()
            .unwrap_or(custom_model_capabilities);
        models.push(ServerProviderModel {
            slug: entry.slug.clone(),
            name: entry.name.clone(),
            short_name: None,
            sub_provider: None,
            aliases: None,
            badge: None,
            is_custom: true,
            is_default: None,
            is_legacy: None,
            supports_text_generation: None,
            capabilities: serde_json::to_value(capabilities).ok(),
        });
    }
    models
}

/// `claudeProviderModels`; `custom_models` is the raw `customModels` setting value.
pub fn claude_provider_models(
    built_in_models: &[ServerProviderModel],
    custom_models: &Value,
) -> Vec<ServerProviderModel> {
    provider_models_from_settings(
        built_in_models,
        custom_models,
        &default_claude_model_capabilities(),
    )
    .into_iter()
    .map(|mut model| {
        if model.is_custom {
            let capabilities = model.capabilities.take().map(|value| {
                serde_json::from_value::<ModelCapabilities>(value.clone())
                    .ok()
                    .and_then(|decoded| with_ultracode_toggle(Some(&decoded)))
                    .and_then(|toggled| serde_json::to_value(toggled).ok())
                    .unwrap_or(value)
            });
            model.capabilities = capabilities;
        }
        model
    })
    .collect()
}

/// The type of `CLAUDE_PRESENTATION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudePresentation {
    pub display_name: &'static str,
    pub show_interaction_mode_toggle: bool,
    pub reports_context_window: bool,
}

pub const CLAUDE_PRESENTATION: ClaudePresentation = ClaudePresentation {
    display_name: "Claude",
    show_interaction_mode_toggle: true,
    reports_context_window: true,
};

fn is_separator(character: char) -> bool {
    is_js_space(character) || character == '_' || character == '-'
}

fn to_title_case_words(value: &str) -> String {
    let parts: Vec<String> = value
        .split(is_separator)
        .filter_map(|part| {
            let mut characters = part.chars();
            let first = characters.next()?;
            Some(format!(
                "{}{}",
                first.to_uppercase(),
                characters.as_str().to_lowercase()
            ))
        })
        .collect();
    parts.join(" ")
}

/// `value?.toLowerCase().replace(/[\s_-]+/g, "")`, `None` when that is empty.
fn normalized(value: Option<&str>) -> Option<String> {
    let normalized: String = value?
        .to_lowercase()
        .chars()
        .filter(|character| !is_separator(*character))
        .collect();
    (!normalized.is_empty()).then_some(normalized)
}

pub fn claude_subscription_label(subscription_type: Option<&str>) -> Option<String> {
    let label = match normalized(subscription_type)?.as_str() {
        "claudemaxsubscription" | "claudemax5xsubscription" => "Max",
        "claudemax20xsubscription" => "Ultra",
        "claudeenterprisesubscription" => "Enterprise",
        "claudeteamsubscription" => "Team",
        "claudeprosubscription" => "Pro",
        "claudefreesubscription" => "Free",
        "max" | "maxplan" | "max5" => "Max",
        "max20" => "Ultra",
        "enterprise" => "Enterprise",
        "team" => "Team",
        "pro" => "Pro",
        "free" => "Free",
        _ => return subscription_type.map(to_title_case_words),
    };
    Some(label.to_owned())
}

pub fn normalize_claude_auth_method(auth_method: Option<&str>) -> Option<&'static str> {
    matches!(
        normalized(auth_method)?.as_str(),
        "apikey" | "anthropicapikey" | "anthropicauthtoken"
    )
    .then_some("apiKey")
}

pub fn format_claude_subscription_auth_label(subscription_type: &str) -> String {
    let subscription_label = claude_subscription_label(Some(subscription_type))
        .unwrap_or_else(|| to_title_case_words(subscription_type));
    let normalized = normalized(Some(&subscription_label)).unwrap_or_default();
    match (
        normalized.starts_with("claude"),
        normalized.ends_with("subscription"),
    ) {
        (true, true) => subscription_label,
        (true, false) => format!("{subscription_label} Subscription"),
        (false, true) => format!("Claude {subscription_label}"),
        (false, false) => format!("Claude {subscription_label} Subscription"),
    }
}

fn has_api_key(api_key_source: Option<&str>) -> bool {
    api_key_source.is_some_and(|source| !source.is_empty() && source != "none")
}

/// The `{ type, label }` of an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeAuthMetadata {
    pub auth_type: String,
    pub label: String,
}

impl ClaudeAuthMetadata {
    fn new(auth_type: &str, label: impl Into<String>) -> Self {
        Self {
            auth_type: auth_type.to_owned(),
            label: label.into(),
        }
    }
}

pub fn claude_auth_metadata(
    subscription_type: Option<&str>,
    auth_method: Option<&str>,
    api_key_source: Option<&str>,
) -> Option<ClaudeAuthMetadata> {
    if normalize_claude_auth_method(auth_method) == Some("apiKey") || has_api_key(api_key_source) {
        return Some(ClaudeAuthMetadata::new("apiKey", "Claude API Key"));
    }
    let subscription_type = subscription_type.filter(|value| !value.is_empty())?;
    Some(ClaudeAuthMetadata::new(
        subscription_type,
        format_claude_subscription_auth_label(subscription_type),
    ))
}

pub fn api_provider_auth_metadata(api_provider: Option<&str>) -> Option<ClaudeAuthMetadata> {
    (api_provider == Some("bedrock")).then(|| ClaudeAuthMetadata::new("bedrock", "Amazon Bedrock"))
}

/// The fields of `ClaudeCapabilitiesProbe` that `claudeAuthStatus` reads.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeAuthStatusInput<'a> {
    pub email: Option<&'a str>,
    pub subscription_type: Option<&'a str>,
    pub token_source: Option<&'a str>,
    pub api_key_source: Option<&'a str>,
    pub api_provider: Option<&'a str>,
}

/// Probe completion only proves Claude started. Only tokenSource: "none" disproves auth.
pub fn claude_auth_status(capabilities: ClaudeAuthStatusInput<'_>) -> &'static str {
    if capabilities
        .api_provider
        .is_some_and(|provider| provider != "firstParty")
    {
        return "authenticated";
    }
    if capabilities.token_source != Some("none") {
        return "authenticated";
    }
    // API keys can authenticate with tokenSource: none; also check key and account fields.
    let has_account = |field: Option<&str>| field.is_some_and(|value| !value.is_empty());
    if has_api_key(capabilities.api_key_source)
        || has_account(capabilities.email)
        || has_account(capabilities.subscription_type)
    {
        "authenticated"
    } else {
        "unauthenticated"
    }
}

// Bedrock initialization includes backend startup and awsAuthRefresh, taking longer than
// first-party auth.
pub const CAPABILITIES_PROBE_TIMEOUT_MS: u64 = 25_000;
// Native CLI startup on Windows can exceed the shared probe deadline.
pub const CLAUDE_VERSION_CHECK_TIMEOUT_MS: u64 = 20_000;

pub const CLAUDE_CAPABILITIES_PROBE_SETTING_SOURCES: [&str; 3] = ["user", "project", "local"];

fn probe_command(command: &str, args: &[String], env: &[(String, String)]) -> Command {
    let mut spawned = Command::new(command);
    spawned
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        // The probe ignores stderr.
        .stderr(Stdio::null())
        // Dropping the child is the SDK's abort signal.
        .kill_on_drop(true);
    spawned
}

/// The SDK's own spawn stats the executable and hands libuv the workspace as cwd, so a mount
/// that stops answering freezes the server. `env` enters the cwd and finds the CLI in the child.
/// A shell would not do: dash drops the exported Bash functions a launcher may call.
pub fn spawn_claude_probe_through_env(options: &ClaudeSpawnOptions) -> io::Result<Child> {
    let cwd = options.cwd.as_ref().and_then(|cwd| cwd.to_str());
    match env_trampoline(&options.command, &options.args, cwd) {
        Some((command, args)) => probe_command(&command, &args, &options.env).spawn(),
        None => {
            let mut command = probe_command(&options.command, &options.args, &options.env);
            if let Some(cwd) = &options.cwd {
                command.current_dir(cwd);
            }
            command.spawn()
        }
    }
}

/// Windows runs CreateProcess on the calling thread, so the probe launches from a launcher thread.
async fn spawn_claude_probe_off_thread(options: ClaudeSpawnOptions) -> io::Result<Child> {
    tokio::task::spawn_blocking(move || {
        let mut command = probe_command(&options.command, &options.args, &options.env);
        if let Some(cwd) = &options.cwd {
            command.current_dir(cwd);
        }
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command.spawn()
    })
    .await
    .map_err(io::Error::other)?
}

/// `spawnVia`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeProbeSpawnVia {
    Env,
    LauncherThread,
}

impl ClaudeProbeSpawnVia {
    /// The `spawnClaudeCodeProcess` hook this way of spawning stands for.
    pub async fn spawn(self, options: ClaudeSpawnOptions) -> io::Result<Child> {
        match self {
            Self::Env => spawn_claude_probe_through_env(&options),
            Self::LauncherThread => spawn_claude_probe_off_thread(options).await,
        }
    }
}

/// The input of `buildClaudeCapabilitiesProbeQueryOptions`.
#[derive(Debug, Clone)]
pub struct ClaudeCapabilitiesProbeInput {
    pub executable_path: String,
    pub environment: HashMap<String, String>,
    pub cwd: Option<String>,
    pub managed_mcp_config: bool,
    pub spawn_via: Option<ClaudeProbeSpawnVia>,
}

/// The SDK `query()` options of the capabilities probe. Its `abortController` is dropping the
/// spawned child, and its `stderr` callback ignores everything, as the spawn hooks do.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeCapabilitiesProbeQueryOptions {
    pub spawn_claude_code_process: Option<ClaudeProbeSpawnVia>,
    pub persist_session: bool,
    pub path_to_claude_code_executable: String,
    pub setting_sources: Vec<&'static str>,
    pub settings: Value,
    pub allowed_tools: Vec<String>,
    pub mcp_servers: Map<String, Value>,
    pub strict_mcp_config: Option<bool>,
    pub env: HashMap<String, String>,
    pub cwd: Option<PathBuf>,
}

pub fn build_claude_capabilities_probe_query_options(
    input: ClaudeCapabilitiesProbeInput,
) -> ClaudeCapabilitiesProbeQueryOptions {
    let mut env = provider_probe_environment(&input.environment);
    // Disable claude.ai MCP separately; it is discovered outside filesystem config.
    env.insert("ENABLE_CLAUDEAI_MCP_SERVERS".to_owned(), "false".to_owned());
    // Skipping this avoids a Windows tasklist | findstr process tree on every refresh.
    env.remove("FORCE_CODE_TERMINAL");
    env.insert("CLAUDE_CODE_AUTO_CONNECT_IDE".to_owned(), "0".to_owned());
    env.insert(
        "CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL".to_owned(),
        "1".to_owned(),
    );
    ClaudeCapabilitiesProbeQueryOptions {
        spawn_claude_code_process: input.spawn_via,
        persist_session: false,
        path_to_claude_code_executable: input.executable_path,
        setting_sources: CLAUDE_CAPABILITIES_PROBE_SETTING_SOURCES.to_vec(),
        // Keep settings for slash-command discovery, but disable hooks so health checks do not
        // run SessionStart repeatedly.
        settings: json!({ "disableAllHooks": true }),
        allowed_tools: Vec::new(),
        // Exclude filesystem MCP servers; omit strict mode when managed-mcp.json already
        // excludes them and forbids the flag.
        mcp_servers: Map::new(),
        strict_mcp_config: (!input.managed_mcp_config).then_some(true),
        env,
        cwd: input.cwd.filter(|cwd| !cwd.is_empty()).map(PathBuf::from),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use tokio::io::AsyncReadExt;

    use super::*;

    fn model(slug: &str, aliases: &[&str]) -> ServerProviderModel {
        ServerProviderModel {
            slug: slug.to_owned(),
            name: slug.to_owned(),
            short_name: Some("short".to_owned()),
            sub_provider: None,
            aliases: Some(aliases.iter().map(|alias| (*alias).to_owned()).collect()),
            badge: None,
            is_custom: false,
            is_default: None,
            is_legacy: None,
            supports_text_generation: None,
            capabilities: None,
        }
    }

    #[test]
    fn built_in_models_pass_through_without_custom_entries() {
        let built_in = [model("a", &[])];
        assert_eq!(
            claude_provider_models(&built_in, &json!([])),
            built_in.to_vec()
        );
    }

    #[test]
    fn custom_entries_rename_built_ins_and_add_new_models() {
        let built_in = [model("a", &["old-a"]), model("b", &[])];
        let models = claude_provider_models(
            &built_in,
            &json!([
                { "slug": "old-a", "name": "Renamed" },
                { "slug": "b", "name": "B" },
                "own",
                "own",
            ]),
        );
        let summary: Vec<(&str, &str, bool, bool)> = models
            .iter()
            .map(|model| {
                (
                    model.slug.as_str(),
                    model.name.as_str(),
                    model.is_custom,
                    model.short_name.is_some(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("a", "Renamed", false, false),
                ("b", "B", false, false),
                ("own", "own", true, false),
            ]
        );
        assert_eq!(
            models[2].capabilities,
            serde_json::to_value(default_claude_model_capabilities()).ok()
        );
    }

    #[test]
    fn a_custom_model_with_ultracode_gets_the_toggle() {
        let capabilities = json!({
            "optionDescriptors": [{
                "id": "effort",
                "label": "Effort",
                "type": "select",
                "options": [{ "id": "ultracode", "label": "Ultracode" }],
            }],
        });
        let models = claude_provider_models(
            &[],
            &json!([{ "slug": "own", "name": "Own", "capabilities": capabilities }]),
        );
        let capabilities = models[0].capabilities.as_ref().unwrap();
        assert_eq!(
            capabilities["optionDescriptors"][0]["options"][0]["id"],
            "xhigh"
        );
    }

    #[test]
    fn subscription_types_map_to_their_labels() {
        for (value, label) in [
            ("claude_max_subscription", "Max"),
            ("claude max 5x subscription", "Max"),
            ("claude-max-20x-subscription", "Ultra"),
            ("claudeEnterpriseSubscription", "Enterprise"),
            ("claude_team_subscription", "Team"),
            ("claude_pro_subscription", "Pro"),
            ("claude_free_subscription", "Free"),
            ("max", "Max"),
            ("max_plan", "Max"),
            ("max5", "Max"),
            ("MAX_20", "Ultra"),
            ("enterprise", "Enterprise"),
            ("team", "Team"),
            ("pro", "Pro"),
            ("free", "Free"),
            ("some_NEW-plan", "Some New Plan"),
        ] {
            assert_eq!(
                claude_subscription_label(Some(value)).as_deref(),
                Some(label)
            );
        }
        assert_eq!(claude_subscription_label(Some("_ -")), None);
        assert_eq!(claude_subscription_label(None), None);
    }

    #[test]
    fn subscription_labels_name_claude_and_subscription_once() {
        for (value, label) in [
            ("max", "Claude Max Subscription"),
            ("claude_x_subscription", "Claude X Subscription"),
            ("claude_x", "Claude X Subscription"),
            ("x_subscription", "Claude X Subscription"),
        ] {
            assert_eq!(format_claude_subscription_auth_label(value), label);
        }
    }

    #[test]
    fn auth_metadata_prefers_the_api_key() {
        let api_key = Some(ClaudeAuthMetadata::new("apiKey", "Claude API Key"));
        for method in ["api_key", "anthropicApiKey", "ANTHROPIC_AUTH_TOKEN"] {
            assert_eq!(
                claude_auth_metadata(Some("pro"), Some(method), None),
                api_key
            );
        }
        assert_eq!(claude_auth_metadata(None, None, Some("env")), api_key);
        assert_eq!(
            claude_auth_metadata(Some("pro"), Some("oauth"), Some("none")),
            Some(ClaudeAuthMetadata::new("pro", "Claude Pro Subscription"))
        );
        assert_eq!(claude_auth_metadata(Some(""), None, None), None);
        assert_eq!(
            api_provider_auth_metadata(Some("bedrock")),
            Some(ClaudeAuthMetadata::new("bedrock", "Amazon Bedrock"))
        );
        assert_eq!(api_provider_auth_metadata(Some("firstParty")), None);
    }

    #[test]
    fn only_a_token_source_of_none_disproves_auth() {
        let none = ClaudeAuthStatusInput {
            token_source: Some("none"),
            api_provider: Some("firstParty"),
            ..ClaudeAuthStatusInput::default()
        };
        assert_eq!(claude_auth_status(none), "unauthenticated");
        for authenticated in [
            ClaudeAuthStatusInput {
                api_provider: Some("bedrock"),
                ..none
            },
            ClaudeAuthStatusInput {
                token_source: None,
                ..none
            },
            ClaudeAuthStatusInput {
                api_key_source: Some("env"),
                ..none
            },
            ClaudeAuthStatusInput {
                email: Some("a@example.com"),
                ..none
            },
            ClaudeAuthStatusInput {
                subscription_type: Some("pro"),
                ..none
            },
        ] {
            assert_eq!(claude_auth_status(authenticated), "authenticated");
        }
    }

    fn input(managed_mcp_config: bool) -> ClaudeCapabilitiesProbeInput {
        ClaudeCapabilitiesProbeInput {
            executable_path: "/bin/claude".to_owned(),
            environment: HashMap::from([
                ("FORCE_CODE_TERMINAL".to_owned(), "true".to_owned()),
                ("PATH".to_owned(), "/bin".to_owned()),
            ]),
            cwd: Some("/work".to_owned()),
            managed_mcp_config,
            spawn_via: Some(ClaudeProbeSpawnVia::Env),
        }
    }

    #[test]
    fn probe_options_disable_hooks_and_mcp_servers() {
        let options = build_claude_capabilities_probe_query_options(input(false));
        assert!(!options.persist_session);
        assert_eq!(options.path_to_claude_code_executable, "/bin/claude");
        assert_eq!(options.setting_sources, ["user", "project", "local"]);
        assert_eq!(options.settings, json!({ "disableAllHooks": true }));
        assert_eq!(options.strict_mcp_config, Some(true));
        assert_eq!(options.cwd, Some(PathBuf::from("/work")));
        assert_eq!(
            options.spawn_claude_code_process,
            Some(ClaudeProbeSpawnVia::Env)
        );
        let expected = [
            ("PATH", "/bin"),
            ("MISE_OFFLINE", "1"),
            ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
            ("CLAUDE_CODE_AUTO_CONNECT_IDE", "0"),
            ("CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL", "1"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        assert_eq!(options.env, HashMap::from(expected));
        let managed = build_claude_capabilities_probe_query_options(input(true));
        assert_eq!(managed.strict_mcp_config, None);
    }

    #[tokio::test]
    async fn the_launcher_thread_spawns_with_the_given_environment_and_cwd() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("marker"), "found").unwrap();
        #[cfg(windows)]
        let (command, args, env) = (
            std::env::var("ComSpec").unwrap(),
            ["/d", "/c", "echo %PROBE%& type marker"],
            vec![
                ("PROBE".to_owned(), "set".to_owned()),
                (
                    "SystemRoot".to_owned(),
                    std::env::var("SystemRoot").unwrap(),
                ),
            ],
        );
        #[cfg(not(windows))]
        let (command, args, env) = (
            "/bin/sh".to_owned(),
            ["-c", "echo \"$PROBE\"; cat marker"],
            vec![("PROBE".to_owned(), "set".to_owned())],
        );
        let options = ClaudeSpawnOptions {
            command,
            args: args.map(str::to_owned).to_vec(),
            cwd: Some(folder.path().to_owned()),
            env,
            agent_scope: false,
        };
        let mut child = ClaudeProbeSpawnVia::LauncherThread
            .spawn(options)
            .await
            .unwrap();
        let mut output = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut output)
            .await
            .unwrap();
        assert!(child.wait().await.unwrap().success());
        assert_eq!(
            output.split_whitespace().collect::<Vec<_>>(),
            ["set", "found"]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_env_trampoline_enters_the_cwd_in_the_child() {
        if !ortres_shared::env_trampoline::supports_env_chdir() {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("marker"), "found").unwrap();
        let mut child = spawn_claude_probe_through_env(&ClaudeSpawnOptions {
            command: "/bin/cat".to_owned(),
            args: vec!["marker".to_owned()],
            cwd: Some(folder.path().to_owned()),
            env: Vec::new(),
            agent_scope: false,
        })
        .unwrap();
        let mut output = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut output)
            .await
            .unwrap();
        assert_eq!(output, "found");
    }
}
