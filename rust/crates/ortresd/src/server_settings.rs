//! `server.getSettings` (apps/server/src/ws.ts).
//!
//! Node answers with `redactServerSettingsForClient(getMaterializedSettings, settingsClient)`
//! (apps/server/src/serverSettings.ts). This port answers only when it can follow that pipeline
//! exactly for the connection's `SettingsClient` ([`SettingsClient::from_query`], ws.ts
//! `readSettingsClient`); anything else goes back to Node:
//!
//! - an administrator's policy (`managed.withDefaults`, `applyLocks`, `applyLimits`,
//!   `isDriverAllowed`). Node reads it once at startup, from the Windows `Policies` registry key,
//!   a macOS configuration profile or a system file (and refuses to start on a bad one), so this
//!   port does not read it: the sidecar's listen line says whether one applies;
//! - a file that is missing, unreadable, not UTF-8, starts with a BOM, or that
//!   `decodeSettingsFile` rejects (Node then answers with fallback defaults and logs);
//! - a key that a secret-bearing struct (or `ServerSettings` itself) does not list: it may be a
//!   field a newer Node added, possibly a secret, which this port would drop (see
//!   [`only_known_keys`]);
//! - the legacy `providers`, `bitbucket` and `github` blocks, which `loadSettingsFromDisk`
//!   migrates and writes back;
//! - `projectSettingsFolded` not `true`, where Node may fold `projection_projects` rows and
//!   write the file;
//! - a provider instance `config` key the driver's settings schema does not list
//!   (`DRIVER_PLAIN_CONFIG_FIELDS`, `DRIVER_SECRET_CONFIG_FIELDS`), or a plain one serde would
//!   print differently;
//! - a provider `environment` that is not exactly the stored shape, or whose stored secret Node
//!   could not read (anything but a readable file or no file fails Node's materialize);
//! - a text generation selection `resolveTextGenerationProvider` would replace.
//!
//! Provider instance `environment` variables are answered: `materializeSettingsSecrets` then
//! `redactServerSettingsForClient` leave each one in a form that never depends on the secret
//! (see [`environment_variable`]), and `mapSettingsSecretValues` does not touch them, so the
//! answer is the same for every `SettingsClient`.
//!
//! `cloudSpeechCredentials` field secrets are answered (see [`field_secret`]): `""`, the
//! `SECRET_REDACTED` marker of a stored secret (Node only reveals whether the stored file decodes
//! to a non-empty text), and a `SecretReference`, which a client without `secretReferences` gets
//! as `SECRET_REDACTED`. An inline value goes to Node, which moves it to the store and rewrites
//! the file on load.
//!
//! `usageLimitSources` are answered (see [`usage_limit_sources`]): each `managementKey` is a field
//! secret like the speech credentials, and a client without `httpUsageLimitSources` only gets the
//! `cliproxy` sources.
//!
//! The device host lists are answered (see [`ssh_device_hosts`], [`eas_device_hosts`] and
//! [`simlock_device_hosts`]): the SSH hosts hold no secret, and each Expo `accessToken` and
//! Simlock `agentToken` is a field secret named after its host's id.
//!
//! `sourceControlHosts` are answered for the host kinds Node lists secret fields for (see
//! [`source_control_hosts`]): a secret field holds a text, a reference, or one of either per
//! server host, and each text is a field secret.
//!
//! `secretProviders` are answered with `withoutUnknownSecretProviderConfigs` (see
//! [`secret_providers`]): a kind Node has not loaded never sends its `config`.
//!
//! `inferenceServers` and `textGenerators` are answered (see [`inference_servers`] and
//! [`text_generators`]): each `apiKey` is a field secret named after its entry's id. A
//! provider instance's `inferenceServerId` is answered too, and both fields take part in the
//! text generation selection check (`isModelSelectionProviderEnabled`, `isLocalProviderInstance`).
//!
//! Provider `config` secret fields (`providerSecretFields`: antigravity `apiKey`, opencode
//! `serverPassword`) are answered like source control secret fields (see [`host_field_secret`]),
//! named `provider-config-<instance>-<driver>-<field>`.
//!
//! `projectSettingsOverrides` is answered (see [`project_settings_overrides`]): known keys in
//! `ProjectSettingsOverrides` order, then unknown keys as written.
//!
//! The file is read on every request, so a hand edit or a `server.updateSettings` that Node
//! wrote is seen at once; Node's cache follows the same file through its watcher.

use crate::node_calls::NodeCalls;
use crate::settings_models::decode_model_fields;
use crate::settings_nested::decode_nested_fields;
use crate::settings_plain::{decode_plain_fields, provider_instance_id, trimmed_non_empty};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::{CauseReason, Failure};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const GET_SETTINGS: &str = "server.getSettings";

/// `ServerSettings` field order (packages/contracts/src/settings.ts); the wire object follows it.
const FIELD_ORDER: [&str; 96] = [
    "favorites",
    "providerModelPreferences",
    "modelUsage",
    "worktreeCleanup",
    "storageCleanup",
    "worktreesDirectory",
    "fastWorktreeCheckout",
    "previousWorktreesDirectories",
    "responseStreamingMode",
    "enableProviderUpdateChecks",
    "enableAgentHistoryImport",
    "continueThreadsAfterServerUpdate",
    "keepAwakeWhileAgentsWork",
    "requireConnectDeviceApproval",
    "remoteTransportPolicy",
    "e2eeMode",
    "enableAgentBrowserAccess",
    "enablePreviewTunnel",
    "cloudSpeechCredentials",
    "speechModelId",
    "speechAcceleration",
    "speechModelUnloadTimeout",
    "speechProjectCustomWords",
    "speechPostProcessingModelSelection",
    "projectAgentBrowserAccessOverrides",
    "defaultAutoPull",
    "defaultProjectScripts",
    "projectScriptOverrides",
    "projectAutoPullOverrides",
    "defaultModelSelection",
    "fallbackModelSelection",
    "defaultRuntimeMode",
    "projectSettingsOverrides",
    "projectSettingsFolded",
    "enableAgentDeviceAccess",
    "enableDeviceSupport",
    "deviceOnboardingCompleted",
    "deviceHosts",
    "easDeviceHosts",
    "simlockDeviceHosts",
    "simlockDeviceHostsEnabled",
    "sidebarAutoSettleAfterDays",
    "compactIdleThreads",
    "idleCompaction",
    "snoozeLimitedThreads",
    "autoResumeLimitedThreads",
    "snoozePresets",
    "hiddenThreadTags",
    "hideTaggedThreads",
    "guestSharingEnabled",
    "linkedEnvironmentsEnabled",
    "workflowsEnabled",
    "workflowSkippedRunsKept",
    "promptSuggestionsEnabled",
    "sidebarAutoSettleKeepPullRequests",
    "sidebarAutoSettleOnMerge",
    "backgroundActivity",
    "automaticGitFetchInterval",
    "providerHealthRefreshInterval",
    "backgroundActivityProfile",
    "defaultTheme",
    "defaultThemeSetAt",
    "defaultAppearance",
    "defaultAppearanceSetAt",
    "environmentIcon",
    "defaultThreadEnvMode",
    "newWorktreesStartFromOrigin",
    "worktreeSubmodules",
    "addProjectBaseDirectory",
    "ghqCloneLayout",
    "textGenerationModelSelection",
    "textGenerationModelSelectionExplicit",
    "textGenerationFallback",
    "threadTitleInstructions",
    "branchNamingMode",
    "branchNamePrefix",
    "branchNameInstructions",
    "removeAgentCreditsOnMerge",
    "sourceControlWritingStyle",
    "sourceControlWriterModelSelection",
    "reviewGuidesEnabled",
    "reviewGuideModelSelection",
    "reviewGuideInstructions",
    "pullRequestMergeMethod",
    "providerInstances",
    "sourceControlHosts",
    "sourceControlAuthorizedRepositories",
    "offeredSourceControlProviders",
    "usageLimitSources",
    "inferenceServers",
    "textGenerators",
    "secretProviders",
    "usageHistoryRetentionDays",
    "usagePriceOverrides",
    "usageModelAliases",
    "usageModelFilter",
];

/// Fields the wire object leaves out when they have no value.
const OPTIONAL_FIELDS: [&str; 3] = ["idleCompaction", "defaultThreadEnvMode", "usageModelFilter"];

/// `ProjectSettingsOverrides` field order (packages/contracts/src/settings.ts). Each entry of
/// `projectSettingsOverrides` is encoded with these keys first, then its unknown keys as written
/// (`keepUnknownOverrideKeys`). `PersistedServerSettings` only swaps `responseStreamingMode` for
/// its persisted form, in place.
const PROJECT_OVERRIDE_FIELDS: [&str; 28] = [
    "worktreeCleanup",
    "defaultModelSelection",
    "defaultRuntimeMode",
    "defaultThreadEnvMode",
    "newWorktreesStartFromOrigin",
    "worktreeSubmodules",
    "defaultAutoPull",
    "defaultProjectScripts",
    "enableAgentBrowserAccess",
    "enableAgentDeviceAccess",
    "textGenerationModelSelection",
    "threadTitleInstructions",
    "sourceControlWriterModelSelection",
    "reviewGuideModelSelection",
    "reviewGuideInstructions",
    "sourceControlWritingStyle",
    "removeAgentCreditsOnMerge",
    "branchNamingMode",
    "branchNamePrefix",
    "branchNameInstructions",
    "pullRequestMergeMethod",
    "sidebarAutoSettleOnMerge",
    "sidebarAutoSettleAfterDays",
    "sidebarAutoSettleKeepPullRequests",
    "continueThreadsAfterServerUpdate",
    "responseStreamingMode",
    "speechProjectCustomWords",
    "providerInstances",
];

/// `SOURCE_CONTROL_HOST_SECRET_FIELDS` (apps/server/src/sourceControl/sourceControlHostSecrets.ts)
/// and the plain fields beside them (`Object.keys(definition.settings.fields)`), per host kind
/// that has a settings schema. A kind outside this table, or a field outside its kind's lists,
/// goes to Node: Node passes such a value through verbatim, and a field added later may be a
/// secret this build cannot see. Recorded from Node in
/// rust/fixtures/golden/server.getSettings/host-secret-fields.json.
const SOURCE_CONTROL_HOST_FIELDS: [(&str, &[&str], &[&str]); 4] = [
    ("github", &["hosts"], &["tokens", "signIns"]),
    ("gitcafe", &[], &["token"]),
    ("tanstack-source", &["hosts"], &["tokens", "signIns"]),
    ("bitbucket", &["email"], &["accessToken", "apiToken"]),
];

/// `secretProviderConfigGuards` (serverSettings.ts): the kinds whose `config` Node sends, with
/// the config keys this port lets through (`OnePasswordSecretProviderConfig`). Any other kind's
/// config is dropped, as `withoutUnknownSecretProviderConfigs` does.
const SECRET_PROVIDER_CONFIG_FIELDS: [(&str, &[&str]); 1] = [("one_password", &["account"])];

/// `LegacyProviderSettingsJson` in serverSettings.ts: Node migrates these and rewrites the file.
const LEGACY_FIELDS: [&str; 3] = ["providers", "bitbucket", "github"];

/// The plain (non-secret) fields of each driver settings schema that `providerSecretFields` in
/// settingsSecrets.ts knows, from `Object.keys(schema.fields)` minus `secretSettingsFields`.
/// A config key outside its driver's list, or a driver outside this table, goes to Node: a
/// field added later may be a secret this build cannot see. Recorded from Node in
/// rust/fixtures/golden/server.getSettings/driver-config-fields.json.
const DRIVER_PLAIN_CONFIG_FIELDS: [(&str, &[&str]); 10] = [
    (
        "codex",
        &[
            "setupMode",
            "enabled",
            "binaryPath",
            "homePath",
            "shadowHomePath",
            "launchArgs",
            "customModels",
        ],
    ),
    (
        "claudeAgent",
        &[
            "enabled",
            "binaryPath",
            "homePath",
            "customModels",
            "launchArgs",
            "autoCompactWindow",
            "idleCompaction",
        ],
    ),
    (
        "antigravity",
        &[
            "enabled",
            "authMethod",
            "gcpProject",
            "gcpLocation",
            "binaryPath",
            "customModels",
        ],
    ),
    (
        "cursor",
        &["enabled", "binaryPath", "apiEndpoint", "customModels"],
    ),
    ("grok", &["enabled", "binaryPath", "customModels"]),
    ("kiro", &["enabled", "binaryPath", "customModels"]),
    ("muse", &["enabled", "binaryPath", "customModels"]),
    (
        "opencode",
        &["enabled", "binaryPath", "serverUrl", "customModels"],
    ),
    (
        "pi",
        &[
            "enabled",
            "binaryPath",
            "launchArgs",
            "toolProfile",
            "customModels",
        ],
    ),
    (
        "acpRegistry",
        &[
            "source",
            "enabled",
            "agentId",
            "commandPath",
            "commandArgs",
            "authMethodId",
            "thinking",
            "distribution",
            "customModels",
        ],
    ),
];

/// `providerSecretFields` in settingsSecrets.ts: each driver's `secretSettingsFields`, for the
/// drivers in [`DRIVER_PLAIN_CONFIG_FIELDS`] that have any. Each is a field secret stored as
/// `provider-config-<b64url(instanceId)>-<b64url(driver)>-<b64url(field)>` (see
/// [`host_field_secret`]). Recorded from Node in driver-config-fields.json.
const DRIVER_SECRET_CONFIG_FIELDS: [(&str, &[&str]); 2] = [
    ("antigravity", &["apiKey"]),
    ("opencode", &["serverPassword"]),
];

/// The keys of each secret-bearing struct (packages/contracts/src/{settings,device,
/// providerInstance}.ts). Any other key goes to Node (see [`only_known_keys`]).
const PROVIDER_INSTANCE_FIELDS: [&str; 8] = [
    "driver",
    "displayName",
    "accentColor",
    "inference",
    "inferenceServerId",
    "environment",
    "enabled",
    "config",
];
const USAGE_LIMIT_SOURCE_FIELDS: [&str; 5] = ["kind", "label", "url", "managementKey", "enabled"];
const INFERENCE_SERVER_FIELDS: [&str; 8] = [
    "displayName",
    "baseUrl",
    "apiKey",
    "enabled",
    "maxConcurrency",
    "fallbackServerId",
    "watchdog",
    "thinkingLevels",
];
const TEXT_GENERATOR_FIELDS: [&str; 5] = ["kind", "label", "baseUrl", "apiKey", "enabled"];
const SSH_DEVICE_HOST_FIELDS: [&str; 6] = ["kind", "id", "label", "target", "identityFile", "port"];
const EAS_DEVICE_HOST_FIELDS: [&str; 8] = [
    "kind",
    "id",
    "label",
    "appId",
    "accessToken",
    "maxSessionMinutes",
    "idleMinutes",
    "maxConcurrentSessions",
];
const SIMLOCK_DEVICE_HOST_FIELDS: [&str; 7] = [
    "kind",
    "id",
    "label",
    "gatewayUrl",
    "agentToken",
    "maxLeases",
    "maxLeaseMinutes",
];

/// `InferenceThinkingLevel` (packages/contracts/src/settings.ts).
const INFERENCE_THINKING_LEVELS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// `TEXT_GENERATION_FALLBACK_DRIVERS` in packages/shared/src/serverSettings.ts. Every one is in
/// `DEFAULT_DISABLED_PROVIDER_DRIVERS` (packages/contracts/src/settings.ts), so an unconfigured
/// default instance of these drivers is off.
const TEXT_GENERATION_FALLBACK_DRIVERS: [&str; 8] = [
    "pi",
    "opencode",
    "codex",
    "claudeAgent",
    "cursor",
    "grok",
    "muse",
    "antigravity",
];

/// `SECRET_REDACTED` (apps/server/src/settingsSecrets.ts): six U+2022 BULLET characters.
pub const SECRET_REDACTED: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

/// `CLIENT_CAPABILITIES_QUERY_PARAM` (packages/contracts/src/environment.ts).
const CLIENT_CAPABILITIES_QUERY_PARAM: &str = "clientCapabilities";

/// `SettingsClient` (serverSettings.ts): what the connected client can decode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SettingsClient {
    /// `SETTINGS_SECRET_REFERENCES_CAPABILITY`: secret fields may hold a `SecretReference`.
    pub secret_references: bool,
    /// `HTTP_USAGE_LIMIT_SOURCES_CAPABILITY`: usage limit sources of every kind.
    pub http_usage_limit_sources: bool,
}

/// Asks the owner of the settings in this process, which there is only without Node
/// (`without_node/settings/clients.rs`).
pub fn ask_owner(
    node: &NodeCalls,
    tag: &str,
    input: &Value,
    client: SettingsClient,
) -> Option<BoxFuture<'static, Result<Value, Failure>>> {
    let asked = json!({
        "input": input,
        "secretReferences": client.secret_references,
        "httpUsageLimitSources": client.http_usage_limit_sources,
    });
    let answer = node.ask_here(tag, &asked)?.map(|answer| {
        answer.map_err(|reasons| match reasons.into_iter().next() {
            Some(CauseReason::Fail(error)) => Failure::Fail(error),
            Some(CauseReason::Die(defect)) => Failure::Die(defect),
            _ => Failure::Die(json!("The settings did not answer")),
        })
    });
    Some(answer.boxed())
}

/// `application/x-www-form-urlencoded` decoding of one name or value, as `URLSearchParams`
/// does: `+` is a space, `%XX` a byte, anything else as is; then UTF-8 with replacement.
fn form_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let hex = |offset: usize| {
            bytes
                .get(index + offset)
                .and_then(|digit| char::from(*digit).to_digit(16))
        };
        match (byte, hex(1), hex(2)) {
            (b'+', _, _) => {
                out.push(b' ');
                index += 1;
            }
            (b'%', Some(high), Some(low)) => {
                out.push(u8::try_from(high * 16 + low).unwrap_or(0));
                index += 3;
            }
            _ => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl SettingsClient {
    /// `readSettingsClient(url)` in ws.ts: `url.searchParams.get("clientCapabilities")`, split
    /// on `,`, each capability matched exactly.
    pub fn from_query(query: &str) -> Self {
        let capabilities = query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .find_map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                (form_decode(name) == CLIENT_CAPABILITIES_QUERY_PARAM).then(|| form_decode(value))
            });
        let has = |capability: &str| {
            capabilities
                .as_deref()
                .is_some_and(|list| list.split(',').any(|item| item == capability))
        };
        Self {
            secret_references: has("settingsSecretReferences"),
            http_usage_limit_sources: has("httpUsageLimitSources"),
        }
    }
}

/// Fails with a `ServerSettingsError`.
type ReadOwned = Box<dyn Fn(SettingsClient) -> Result<Value, Value> + Send + Sync>;

/// The settings in force at a path, asked of their owner.
pub type OwnerRead = fn(&Path) -> Option<Value>;

fn owned_settings(path: &Path) -> Option<Value> {
    let (owned, read) = OWNED.get()?;
    (owned == path).then(|| read(SettingsClient::default()).ok())?
}

/// Under a managed policy the settings file does not hold what the policy sets, so a reader of
/// it asks this instead. `None` without a policy.
pub fn under_policy() -> Option<OwnerRead> {
    crate::policy::managed_policy::in_force().map(|_| owned_settings as OwnerRead)
}

/// The settings file that this process owns, which it does only without Node, and how to read it.
static OWNED: OnceLock<(PathBuf, ReadOwned)> = OnceLock::new();

/// From now on [`get_settings`] of `path` asks `read`, which knows more than the file does: the
/// defaults of a missing one, and what stands in for a broken one.
pub fn own(path: PathBuf, read: ReadOwned) {
    let _ = OWNED.set((path, read));
}

/// Why the settings that this process owns cannot be read now: a `ServerSettingsError`.
pub fn unread() -> Option<Value> {
    let (_, read) = OWNED.get()?;
    read(SettingsClient::default()).err()
}

/// Node's `server.getSettings` answer for the settings file at `path`, or `None` for Node to
/// answer. `managed_policy` says an administrator's policy applies.
pub fn get_settings(path: &Path, managed_policy: bool, client: SettingsClient) -> Option<Value> {
    if managed_policy {
        return None;
    }
    if let Some((owned, read)) = OWNED.get()
        && owned == path
    {
        return read(client).ok();
    }
    // A missing file reads as the defaults, which are not folded: Node may fold and write.
    let raw = std::fs::read(path).ok()?;
    // `ServerConfig.secretsDir` is `<stateDir>/secrets`, beside `settings.json`.
    let secrets_dir = path.parent()?.join("secrets");
    answer_from_file(&String::from_utf8(raw).ok()?, &secrets_dir, client)
}

/// The answer for this settings file text and `client`. `secrets_dir` is `ServerSecretStore`'s
/// folder, only checked for files Node would read.
pub fn answer_from_file(text: &str, secrets_dir: &Path, client: SettingsClient) -> Option<Value> {
    // Node reads the BOM as text and its JSON parser rejects it; leave the outcome to Node.
    if text.starts_with('\u{feff}') {
        return None;
    }
    let parsed = crate::lenient_json::parse_lenient_json(text)?;
    let file = parsed.as_object()?;
    if file.contains_key("__proto__") || LEGACY_FIELDS.iter().any(|field| file.contains_key(*field))
    {
        return None;
    }
    // `ServerSettings` itself holds secrets: a top-level key it does not list may be a secret
    // field a newer Node added, which this port would drop. Node answers.
    if !file.keys().all(|key| FIELD_ORDER.contains(&key.as_str())) {
        return None;
    }
    // `foldLegacyProjectSettings` returns early only once folded.
    if file.get("projectSettingsFolded") != Some(&Value::Bool(true)) {
        return None;
    }

    let mut fields: Map<String, Value> = Map::new();
    for (name, value) in decode_plain_fields(file)?
        .into_iter()
        .chain(decode_nested_fields(file)?)
        .chain(decode_model_fields(file)?)
    {
        fields.insert(name.to_owned(), value);
    }
    let instances = match file.get("providerInstances") {
        None => Map::new(),
        Some(value) => provider_instances(value, secrets_dir, client)?,
    };
    fields.insert(
        "providerInstances".to_owned(),
        Value::Object(fold_enabled_flags(instances)),
    );
    for (name, value) in secret_bearing_defaults() {
        fields.insert(name.to_owned(), value);
    }
    if let Some(overrides) = file.get("projectSettingsOverrides") {
        fields.insert(
            "projectSettingsOverrides".to_owned(),
            project_settings_overrides(overrides)?,
        );
    }
    if let Some(credentials) = file.get("cloudSpeechCredentials") {
        fields.insert(
            "cloudSpeechCredentials".to_owned(),
            cloud_speech_credentials(credentials, secrets_dir, client)?,
        );
    }
    if let Some(sources) = file.get("usageLimitSources") {
        fields.insert(
            "usageLimitSources".to_owned(),
            usage_limit_sources(sources, secrets_dir, client)?,
        );
    }
    if let Some(hosts) = file.get("deviceHosts") {
        fields.insert("deviceHosts".to_owned(), ssh_device_hosts(hosts)?);
    }
    if let Some(hosts) = file.get("easDeviceHosts") {
        fields.insert(
            "easDeviceHosts".to_owned(),
            eas_device_hosts(hosts, secrets_dir, client)?,
        );
    }
    if let Some(hosts) = file.get("simlockDeviceHosts") {
        fields.insert(
            "simlockDeviceHosts".to_owned(),
            simlock_device_hosts(hosts, secrets_dir, client)?,
        );
    }
    if let Some(hosts) = file.get("sourceControlHosts") {
        fields.insert(
            "sourceControlHosts".to_owned(),
            source_control_hosts(hosts, secrets_dir, client)?,
        );
    }
    if let Some(providers) = file.get("secretProviders") {
        fields.insert("secretProviders".to_owned(), secret_providers(providers)?);
    }
    if let Some(servers) = file.get("inferenceServers") {
        fields.insert(
            "inferenceServers".to_owned(),
            inference_servers(servers, secrets_dir, client)?,
        );
    }
    if let Some(generators) = file.get("textGenerators") {
        fields.insert(
            "textGenerators".to_owned(),
            text_generators(generators, secrets_dir, client)?,
        );
    }

    // `withStoredTextGenerationIntent`.
    if file.contains_key("textGenerationModelSelection")
        && !file.contains_key("textGenerationModelSelectionExplicit")
    {
        fields.insert(
            "textGenerationModelSelectionExplicit".to_owned(),
            Value::Bool(true),
        );
    }
    // `withIdleCompaction(settings, globalIdleCompaction(settings))`.
    let mode = match (
        fields.get("idleCompaction"),
        fields.get("compactIdleThreads"),
    ) {
        (Some(Value::String(mode)), _) | (None, Some(Value::String(mode))) => mode.clone(),
        (None, Some(Value::Bool(true))) => "beforeCacheExpires".to_owned(),
        (None, Some(Value::Bool(false))) => "onReturn".to_owned(),
        _ => return None,
    };
    fields.insert(
        "compactIdleThreads".to_owned(),
        Value::Bool(mode == "beforeCacheExpires"),
    );
    fields.insert("idleCompaction".to_owned(), Value::String(mode));

    if !keeps_text_generation_selection(&fields)? {
        return None;
    }

    let mut answer = Map::new();
    for name in FIELD_ORDER {
        match fields.remove(name) {
            Some(value) => {
                answer.insert(name.to_owned(), value);
            }
            None if OPTIONAL_FIELDS.contains(&name) => {}
            None => return None,
        }
    }
    // Every decoded field has a place in the contract order.
    fields.is_empty().then_some(Value::Object(answer))
}

/// The decoding defaults of the secret-bearing fields and `projectSettingsOverrides`.
fn secret_bearing_defaults() -> Vec<(&'static str, Value)> {
    let empty = || Value::Object(Map::new());
    let mut speech = Map::new();
    for provider in ["openai", "xai", "openrouter"] {
        speech.insert(provider.to_owned(), Value::String(String::new()));
    }
    vec![
        ("cloudSpeechCredentials", Value::Object(speech)),
        ("deviceHosts", Value::Array(Vec::new())),
        ("easDeviceHosts", Value::Array(Vec::new())),
        ("simlockDeviceHosts", Value::Array(Vec::new())),
        ("sourceControlHosts", empty()),
        ("usageLimitSources", empty()),
        ("inferenceServers", empty()),
        ("textGenerators", empty()),
        ("secretProviders", empty()),
        ("projectSettingsOverrides", empty()),
    ]
}

fn plain_config_fields(driver: &str) -> Option<&'static [&'static str]> {
    DRIVER_PLAIN_CONFIG_FIELDS
        .iter()
        .find(|(name, _)| *name == driver)
        .map(|(_, fields)| *fields)
}

/// `Schema.Record(ProviderInstanceId, ProviderInstanceConfig)` as Node sends it to `client`.
/// Keys that decode to another string go to Node.
fn provider_instances(
    value: &Value,
    secrets_dir: &Path,
    client: SettingsClient,
) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for (key, entry) in value.as_object()? {
        if provider_instance_id(&Value::String(key.clone()))? != *key {
            return None;
        }
        out.insert(
            key.clone(),
            provider_instance(key, entry, secrets_dir, client)?,
        );
    }
    Some(out)
}

/// One `ProviderInstanceConfig`, encoded in its field order; an unknown key goes to Node. `config`
/// is `Schema.Unknown`: its keys are kept in place, a plain field as written and a secret field
/// of the driver (`DRIVER_SECRET_CONFIG_FIELDS`) through [`host_field_secret`].
fn provider_instance(
    instance_id: &str,
    value: &Value,
    secrets_dir: &Path,
    client: SettingsClient,
) -> Option<Value> {
    let entry = value.as_object()?;
    if !only_known_keys(entry, &PROVIDER_INSTANCE_FIELDS) {
        return None;
    }
    let driver = entry.get("driver")?;
    let driver_text = driver.as_str()?;
    // `ProviderDriverKind` is the same slug schema as `ProviderInstanceId`.
    if provider_instance_id(driver)? != driver_text {
        return None;
    }
    let mut out = Map::new();
    out.insert("driver".to_owned(), driver.clone());
    for key in ["displayName", "accentColor"] {
        if let Some(text) = entry.get(key) {
            out.insert(key.to_owned(), Value::String(trimmed_non_empty(text)?));
        }
    }
    if let Some(inference) = entry.get("inference") {
        if !matches!(inference.as_str(), Some("local" | "cloud")) {
            return None;
        }
        out.insert("inference".to_owned(), inference.clone());
    }
    // `InferenceServerId` is the `ProviderInstanceId` pattern; it is sent trimmed.
    if let Some(server_id) = entry.get("inferenceServerId") {
        out.insert(
            "inferenceServerId".to_owned(),
            Value::String(provider_instance_id(server_id)?),
        );
    }
    if let Some(environment) = entry.get("environment") {
        let variables = environment
            .as_array()?
            .iter()
            .map(|variable| environment_variable(instance_id, variable, secrets_dir))
            .collect::<Option<Vec<Value>>>()?;
        out.insert("environment".to_owned(), Value::Array(variables));
    }
    if let Some(enabled) = entry.get("enabled") {
        out.insert("enabled".to_owned(), Value::Bool(enabled.as_bool()?));
    }
    if let Some(config) = entry.get("config") {
        let plain = plain_config_fields(driver_text)?;
        let secret = DRIVER_SECRET_CONFIG_FIELDS
            .iter()
            .find(|(name, _)| *name == driver_text)
            .map_or(&[][..], |(_, fields)| *fields);
        let mut encoded = Map::new();
        for (key, field) in config.as_object()? {
            let answer = if secret.contains(&key.as_str()) {
                let base = format!(
                    "provider-config-{}-{}-{}",
                    crate::auth_utils::base64_url_encode(instance_id),
                    crate::auth_utils::base64_url_encode(driver_text),
                    crate::auth_utils::base64_url_encode(key)
                );
                host_field_secret(&base, field, secrets_dir, client)?
            } else if plain.contains(&key.as_str()) {
                round_trips_verbatim(field).then(|| field.clone())?
            } else {
                return None;
            };
            encoded.insert(key.clone(), answer);
        }
        out.insert("config".to_owned(), Value::Object(encoded));
    }
    Some(Value::Object(out))
}

/// `ProviderInstanceEnvironmentVariableName`: `TrimmedNonEmptyString`, at most 128 characters
/// matching `/^[a-zA-Z_][a-zA-Z0-9_]*$/`.
fn environment_variable_name(value: &Value) -> Option<String> {
    let name = trimmed_non_empty(value)?;
    let mut chars = name.chars();
    let first = chars.next()?;
    (name.len() <= 128
        && (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some(name)
}

/// `SecretReference`, encoded as `{ provider, reference }`; an unknown key goes to Node.
fn secret_reference(value: &Value) -> Option<Value> {
    let entry = value.as_object()?;
    if !only_known_keys(entry, &["provider", "reference"]) {
        return None;
    }
    let provider = trimmed_non_empty(entry.get("provider")?)?;
    let mut chars = provider.chars();
    let first = chars.next()?;
    if provider.len() > 64
        || !first.is_ascii_alphanumeric()
        || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    let reference = trimmed_non_empty(entry.get("reference")?)?;
    // `isMaxLength(1024)` counts UTF-16 code units.
    if reference.encode_utf16().count() > 1024 || reference.contains(['\r', '\n']) {
        return None;
    }
    let mut out = Map::new();
    out.insert("provider".to_owned(), Value::String(provider));
    out.insert("reference".to_owned(), Value::String(reference));
    Some(Value::Object(out))
}

/// What `ServerSecretStore.get(name)` gives, as far as an answer can depend on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoredSecret {
    /// No file (`NotFound`): `Option.none()`.
    Missing,
    /// A file that `TextDecoder` decodes to `""`: no bytes, or only a UTF-8 BOM.
    Empty,
    /// A file that decodes to a non-empty text.
    Present,
}

/// `ServerSecretStore.get(name)`, or `None` when Node's read would fail (anything but a missing
/// file). Only the length and the first three bytes are kept; the rest is read into a scratch
/// buffer and dropped, so no secret reaches the answer.
fn stored_secret(secrets_dir: &Path, name: &str) -> Option<StoredSecret> {
    use std::io::Read;
    let path = secrets_dir.join(format!("{name}.bin"));
    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some(StoredSecret::Missing);
        }
        Err(_) => return None,
    };
    let mut sink = [0u8; 4096];
    let mut head = [0u8; 3];
    let mut length = 0usize;
    loop {
        match file.read(&mut sink) {
            Ok(0) => break,
            Ok(read) => {
                for (offset, byte) in sink[..read].iter().enumerate() {
                    if let Some(slot) = head.get_mut(length + offset) {
                        *slot = *byte;
                    }
                }
                length += read;
            }
            Err(_) => return None,
        }
    }
    sink.fill(0);
    let only_bom = length == 3 && head == [0xef, 0xbb, 0xbf];
    head.fill(0);
    Some(if length == 0 || only_bom {
        StoredSecret::Empty
    } else {
        StoredSecret::Present
    })
}

/// One field secret (`SettingsSecretValue`) as Node sends it to `client`, after the decode,
/// `moveInlineSettingsSecrets`, `materializeSettingsSecrets` and `redactServerSettingsForClient`:
///
/// - `""` stays `""`;
/// - `SECRET_REDACTED` makes Node read `secret_name`: a text that decodes non-empty answers
///   `SECRET_REDACTED`, a missing or empty one `""`, a failed read fails Node's RPC (hand back);
/// - a `SecretReference` is the reference for a `secretReferences` client and
///   `SECRET_REDACTED` for any other;
/// - any other text is an inline secret Node moves to the store and writes back, or a value its
///   `TrimmedString` would trim: Node's.
fn field_secret(
    stored: &Value,
    secret_name: &str,
    secrets_dir: &Path,
    client: SettingsClient,
) -> Option<Value> {
    let redacted = || Value::String(SECRET_REDACTED.to_owned());
    match stored {
        Value::String(text) if text.is_empty() => Some(Value::String(String::new())),
        Value::String(text) if text == SECRET_REDACTED => {
            Some(match stored_secret(secrets_dir, secret_name)? {
                StoredSecret::Present => redacted(),
                StoredSecret::Missing | StoredSecret::Empty => Value::String(String::new()),
            })
        }
        Value::String(_) => None,
        reference => {
            let reference = secret_reference(reference)?;
            Some(if client.secret_references {
                reference
            } else {
                redacted()
            })
        }
    }
}

/// `CloudSpeechCredentials`: each provider's `SettingsSecretValue` (default `""`), stored as
/// `voice-cloud-<provider>`. A key the struct does not list goes to Node.
fn cloud_speech_credentials(
    value: &Value,
    secrets_dir: &Path,
    client: SettingsClient,
) -> Option<Value> {
    const PROVIDERS: [&str; 3] = ["openai", "xai", "openrouter"];
    let entry = value.as_object()?;
    if entry.keys().any(|key| !PROVIDERS.contains(&key.as_str())) {
        return None;
    }
    let mut out = Map::new();
    for provider in PROVIDERS {
        let answer = match entry.get(provider) {
            None => Value::String(String::new()),
            Some(stored) => field_secret(
                stored,
                &format!("voice-cloud-{provider}"),
                secrets_dir,
                client,
            )?,
        };
        out.insert(provider.to_owned(), answer);
    }
    Some(Value::Object(out))
}

/// `Schema.Record(UsageLimitSourceId, UsageLimitSourceConfig)` as Node sends it to `client`:
///
/// - each source encoded as `{ kind, label?, url, managementKey, enabled }` (an unknown key goes
///   to Node; `label` and `url` trimmed; `managementKey` defaults to `""`, `enabled` to `true`);
/// - `managementKey` is a field secret (see [`field_secret`]) stored as
///   `usage-limit-source-<base64url(id)>`. Node materializes every source before it filters, so a
///   failed read of a source the client will not see still fails the RPC (hand back);
/// - `redactServerSettingsForClient` keeps only `kind: "cliproxy"` sources for a client without
///   `httpUsageLimitSources`.
///
/// An id that JavaScript orders before the others (an array index) or `__proto__`, a value that
/// is not an object, and any field Node's decode rejects go to Node.
fn usage_limit_sources(value: &Value, secrets_dir: &Path, client: SettingsClient) -> Option<Value> {
    let mut out = Map::new();
    for (id, source) in value.as_object()? {
        if id == "__proto__" || (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())) {
            return None;
        }
        let source = source.as_object()?;
        if !only_known_keys(source, &USAGE_LIMIT_SOURCE_FIELDS) {
            return None;
        }
        let kind = source.get("kind")?.as_str()?;
        if kind != "cliproxy" && kind != "http" {
            return None;
        }
        let mut encoded = Map::new();
        encoded.insert("kind".to_owned(), Value::String(kind.to_owned()));
        if let Some(label) = source.get("label") {
            encoded.insert("label".to_owned(), Value::String(trimmed_non_empty(label)?));
        }
        encoded.insert(
            "url".to_owned(),
            Value::String(trimmed_non_empty(source.get("url")?)?),
        );
        let management_key = match source.get("managementKey") {
            None => Value::String(String::new()),
            Some(stored) => field_secret(
                stored,
                &format!(
                    "usage-limit-source-{}",
                    crate::auth_utils::base64_url_encode(id)
                ),
                secrets_dir,
                client,
            )?,
        };
        encoded.insert("managementKey".to_owned(), management_key);
        let enabled = match source.get("enabled") {
            None => true,
            Some(enabled) => enabled.as_bool()?,
        };
        encoded.insert("enabled".to_owned(), Value::Bool(enabled));
        if client.http_usage_limit_sources || kind == "cliproxy" {
            out.insert(id.clone(), Value::Object(encoded));
        }
    }
    Some(Value::Object(out))
}

/// `PositiveInt` (`Schema.Int` at least 1). Only integers JavaScript holds exactly are answered;
/// a number serde does not read as an integer (`2.0`, `1e3`) goes to Node.
fn positive_int(value: &Value) -> Option<Value> {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    let number = value.as_u64()?;
    (1..=MAX_SAFE_INTEGER)
        .contains(&number)
        .then(|| Value::from(number))
}

/// Whether `entry` holds only keys its struct lists. A secret-bearing struct with any other key
/// goes to Node: the key may be a field a newer Node added (possibly a secret), which this port
/// would drop and so answer differently from Node, or answer without the redaction Node applies.
fn only_known_keys(entry: &Map<String, Value>, known: &[&str]) -> bool {
    entry.keys().all(|key| known.contains(&key.as_str()))
}

/// `enabled` with its decoding default `true`.
fn enabled_or_true(entry: &Map<String, Value>) -> Option<bool> {
    match entry.get("enabled") {
        None => Some(true),
        Some(enabled) => enabled.as_bool(),
    }
}

/// `Schema.Record(InferenceServerId, InferenceServerConfig)` as Node sends it to `client`:
/// each server encoded as `{ displayName?, baseUrl, apiKey, enabled, maxConcurrency?,
/// fallbackServerId?, watchdog?, thinkingLevels? }` (an unknown key goes to Node, texts trimmed,
/// `apiKey` defaults to `""` and `enabled` to `true`). `apiKey` is a field secret (see
/// [`field_secret`]) stored as `inference-server-<b64url(id)>-<b64url("apiKey")>`. An id that
/// decodes to another string and anything the decode rejects go to Node.
fn inference_servers(value: &Value, secrets_dir: &Path, client: SettingsClient) -> Option<Value> {
    let mut out = Map::new();
    for (id, server) in value.as_object()? {
        // `InferenceServerId` is the `ProviderInstanceId` pattern; it rejects any key JavaScript
        // reorders (an array index or `__proto__`).
        if provider_instance_id(&Value::String(id.clone()))? != *id {
            return None;
        }
        let server = server.as_object()?;
        if !only_known_keys(server, &INFERENCE_SERVER_FIELDS) {
            return None;
        }
        let mut encoded = Map::new();
        if let Some(name) = server.get("displayName") {
            encoded.insert(
                "displayName".to_owned(),
                Value::String(trimmed_non_empty(name)?),
            );
        }
        encoded.insert(
            "baseUrl".to_owned(),
            Value::String(trimmed_non_empty(server.get("baseUrl")?)?),
        );
        let api_key = match server.get("apiKey") {
            None => Value::String(String::new()),
            Some(stored) => field_secret(
                stored,
                &format!(
                    "inference-server-{}-{}",
                    crate::auth_utils::base64_url_encode(id),
                    crate::auth_utils::base64_url_encode("apiKey")
                ),
                secrets_dir,
                client,
            )?,
        };
        encoded.insert("apiKey".to_owned(), api_key);
        encoded.insert("enabled".to_owned(), Value::Bool(enabled_or_true(server)?));
        if let Some(limit) = server.get("maxConcurrency") {
            encoded.insert("maxConcurrency".to_owned(), positive_int(limit)?);
        }
        if let Some(fallback) = server.get("fallbackServerId") {
            encoded.insert(
                "fallbackServerId".to_owned(),
                Value::String(provider_instance_id(fallback)?),
            );
        }
        if let Some(watchdog) = server.get("watchdog") {
            let watchdog = watchdog.as_object()?;
            if !only_known_keys(watchdog, &["enabled"]) {
                return None;
            }
            let mut flags = Map::new();
            if let Some(enabled) = watchdog.get("enabled") {
                flags.insert("enabled".to_owned(), Value::Bool(enabled.as_bool()?));
            }
            encoded.insert("watchdog".to_owned(), Value::Object(flags));
        }
        if let Some(levels) = server.get("thinkingLevels") {
            let levels = levels
                .as_array()?
                .iter()
                .map(|level| {
                    level
                        .as_str()
                        .filter(|level| INFERENCE_THINKING_LEVELS.contains(level))
                        .map(|level| Value::String(level.to_owned()))
                })
                .collect::<Option<Vec<Value>>>()?;
            encoded.insert("thinkingLevels".to_owned(), Value::Array(levels));
        }
        out.insert(id.clone(), Value::Object(encoded));
    }
    Some(Value::Object(out))
}

/// Whether `TextGeneratorBaseUrl`'s filter (`new URL(value)` with an `http:` or `https:`
/// protocol and no username, password, search or hash) surely accepts the trimmed `url`. Only a
/// narrow form this port can parse like the WHATWG URL parser is accepted: a lowercase
/// `http://` or `https://`, a host of ASCII letter, digit and hyphen labels (or a dotted IPv4
/// address in its plain form), an optional port up to 65535, and a path of plain characters.
/// Anything else (`false` here) goes to Node, which may still accept it.
fn surely_plain_http_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => rest.split_at(index),
        None => (rest, ""),
    };
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if let Some(port) = port
        && (port.is_empty()
            || port.len() > 5
            || port.starts_with('0')
            || !port.bytes().all(|byte| byte.is_ascii_digit())
            || port.parse::<u32>().map_or(true, |number| number > 65535))
    {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let plain_label = |label: &&str| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
            && !label.to_ascii_lowercase().starts_with("xn--")
    };
    let Some(last) = labels.last() else {
        return false;
    };
    // A last label that is a number makes the parser read the host as IPv4.
    let numeric = last.bytes().all(|byte| byte.is_ascii_digit())
        || last.to_ascii_lowercase().starts_with("0x");
    let host_ok = if numeric {
        labels.len() == 4
            && labels.iter().all(|label| {
                !label.is_empty()
                    && label.len() <= 3
                    && label.bytes().all(|byte| byte.is_ascii_digit())
                    && (label.len() == 1 || !label.starts_with('0'))
                    && label.parse::<u32>().is_ok_and(|number| number <= 255)
            })
    } else {
        labels.iter().all(plain_label)
    };
    host_ok
        && path.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~')
        })
}

/// `Schema.Record(ProviderInstanceId, TextGeneratorConfig)` as Node sends it to `client`: each
/// generator encoded as `{ kind, label?, baseUrl, apiKey, enabled }` (an unknown key goes to Node, texts
/// trimmed, `apiKey` defaults to `""` and `enabled` to `true`). `apiKey` is a field secret (see
/// [`field_secret`]) stored as `text-generator-<b64url(id)>-<b64url("apiKey")>`. A `baseUrl`
/// outside [`surely_plain_http_url`], an id that decodes to another string and anything the
/// decode rejects go to Node.
fn text_generators(value: &Value, secrets_dir: &Path, client: SettingsClient) -> Option<Value> {
    let mut out = Map::new();
    for (id, generator) in value.as_object()? {
        if provider_instance_id(&Value::String(id.clone()))? != *id {
            return None;
        }
        let generator = generator.as_object()?;
        if !only_known_keys(generator, &TEXT_GENERATOR_FIELDS) {
            return None;
        }
        let kind = generator.get("kind")?.as_str()?;
        if kind != "openaiCompatible" && kind != "anthropic" {
            return None;
        }
        let mut encoded = Map::new();
        encoded.insert("kind".to_owned(), Value::String(kind.to_owned()));
        if let Some(label) = generator.get("label") {
            encoded.insert("label".to_owned(), Value::String(trimmed_non_empty(label)?));
        }
        let base_url = trimmed_non_empty(generator.get("baseUrl")?)?;
        // `isMaxLength(2048)`; the URL is ASCII once accepted, so bytes are UTF-16 units.
        if base_url.len() > 2048 || !surely_plain_http_url(&base_url) {
            return None;
        }
        encoded.insert("baseUrl".to_owned(), Value::String(base_url));
        let api_key = match generator.get("apiKey") {
            None => Value::String(String::new()),
            Some(stored) => field_secret(
                stored,
                &format!(
                    "text-generator-{}-{}",
                    crate::auth_utils::base64_url_encode(id),
                    crate::auth_utils::base64_url_encode("apiKey")
                ),
                secrets_dir,
                client,
            )?,
        };
        encoded.insert("apiKey".to_owned(), api_key);
        encoded.insert(
            "enabled".to_owned(),
            Value::Bool(enabled_or_true(generator)?),
        );
        out.insert(id.clone(), Value::Object(encoded));
    }
    Some(Value::Object(out))
}

/// Whether `key` is one JavaScript orders before the other keys of an object (an array index;
/// any all-digit key is treated as one) or `__proto__`. Objects holding one go to Node.
pub(crate) fn js_reorders_key(key: &str) -> bool {
    key == "__proto__" || (!key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Whether `value` (kept as `Schema.Unknown`) prints the same from `JSON.stringify` as from
/// serde: no key JavaScript reorders and only integers it holds exactly.
fn round_trips_verbatim(value: &Value) -> bool {
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => true,
        Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_i64().map(i64::unsigned_abs))
            .is_some_and(|magnitude| magnitude <= MAX_SAFE_INTEGER),
        Value::Array(items) => items.iter().all(round_trips_verbatim),
        Value::Object(entries) => entries
            .iter()
            .all(|(key, entry)| !js_reorders_key(key) && round_trips_verbatim(entry)),
    }
}

/// `Schema.Int.check(isBetween({ minimum, maximum }))` with an optional decoding default. A
/// number serde does not read as an integer (`2.0`, `1e3`) goes to Node.
fn int_between(value: Option<&Value>, minimum: u64, maximum: u64, default: u64) -> Option<Value> {
    let number = match value {
        None => default,
        Some(value) => value.as_u64()?,
    };
    (minimum..=maximum)
        .contains(&number)
        .then(|| Value::from(number))
}

/// The ASCII characters JavaScript's `\s` matches.
fn is_js_ascii_space(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' ')
}

/// `ConfiguredDeviceHostId` (packages/contracts/src/device.ts): `TrimmedNonEmptyString`, at most
/// 128 characters matching `/^[a-zA-Z0-9][a-zA-Z0-9_-]*$/`, and not `local`.
fn device_host_id(value: &Value) -> Option<String> {
    let id = trimmed_non_empty(value)?;
    let mut bytes = id.bytes();
    let first = bytes.next()?;
    (id.len() <= 128
        && first.is_ascii_alphanumeric()
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        && id != "local")
        .then_some(id)
}

/// `uniqueHostIds`: the decoded ids of one list are distinct.
fn unique_host_ids(hosts: &[Value]) -> bool {
    let mut seen = std::collections::HashSet::new();
    hosts
        .iter()
        .all(|host| seen.insert(host.get("id").and_then(Value::as_str).unwrap_or_default()))
}

/// `SshDeviceHostConfigs`, encoded as `{ kind, id, label, target, identityFile?, port? }`. These
/// hold no secret. `kind` defaults to `ssh`; an unknown key goes to Node. A `target` that is not
/// ASCII goes to Node (JavaScript's `\s` is wider than ASCII).
fn ssh_device_hosts(value: &Value) -> Option<Value> {
    let hosts = value
        .as_array()?
        .iter()
        .map(|host| {
            let host = host.as_object()?;
            if !only_known_keys(host, &SSH_DEVICE_HOST_FIELDS)
                || host.get("kind").is_some_and(|kind| kind != "ssh")
            {
                return None;
            }
            let mut out = Map::new();
            out.insert("kind".to_owned(), Value::String("ssh".to_owned()));
            out.insert(
                "id".to_owned(),
                Value::String(device_host_id(host.get("id")?)?),
            );
            out.insert(
                "label".to_owned(),
                Value::String(trimmed_non_empty(host.get("label")?)?),
            );
            // `/^[^\s-][^\s]*$/`.
            let target = trimmed_non_empty(host.get("target")?)?;
            if !target.is_ascii()
                || target.starts_with('-')
                || target.bytes().any(is_js_ascii_space)
            {
                return None;
            }
            out.insert("target".to_owned(), Value::String(target));
            if let Some(identity_file) = host.get("identityFile") {
                out.insert(
                    "identityFile".to_owned(),
                    Value::String(trimmed_non_empty(identity_file)?),
                );
            }
            if let Some(port) = host.get("port") {
                out.insert("port".to_owned(), int_between(Some(port), 1, 65535, 0)?);
            }
            Some(Value::Object(out))
        })
        .collect::<Option<Vec<Value>>>()?;
    unique_host_ids(&hosts).then_some(Value::Array(hosts))
}

/// A device host's `SettingsSecretValue` field (default `""`), stored as
/// `<prefix>-<base64url(id)>-<base64url(field)>` (`mapSecretFieldGroups`), as Node sends it to
/// `client` (see [`field_secret`]).
fn device_host_secret(
    host: &Map<String, Value>,
    id: &str,
    prefix: &str,
    field: &str,
    secrets_dir: &Path,
    client: SettingsClient,
) -> Option<Value> {
    match host.get(field) {
        None => Some(Value::String(String::new())),
        Some(stored) => field_secret(
            stored,
            &format!(
                "{prefix}-{}-{}",
                crate::auth_utils::base64_url_encode(id),
                crate::auth_utils::base64_url_encode(field)
            ),
            secrets_dir,
            client,
        ),
    }
}

/// `EasDeviceHostConfigs`, encoded as `{ kind, id, label, appId?, accessToken,
/// maxSessionMinutes, idleMinutes, maxConcurrentSessions }`. `accessToken` is a field secret
/// stored as `device-host-<id>-accessToken`; Node reads every host's before it answers, so a
/// failed read anywhere goes to Node.
fn eas_device_hosts(value: &Value, secrets_dir: &Path, client: SettingsClient) -> Option<Value> {
    let hosts = value
        .as_array()?
        .iter()
        .map(|host| {
            let host = host.as_object()?;
            if !only_known_keys(host, &EAS_DEVICE_HOST_FIELDS) || host.get("kind")? != "eas" {
                return None;
            }
            let id = device_host_id(host.get("id")?)?;
            let mut out = Map::new();
            out.insert("kind".to_owned(), Value::String("eas".to_owned()));
            out.insert("id".to_owned(), Value::String(id.clone()));
            out.insert(
                "label".to_owned(),
                Value::String(trimmed_non_empty(host.get("label")?)?),
            );
            if let Some(app_id) = host.get("appId") {
                out.insert(
                    "appId".to_owned(),
                    Value::String(trimmed_non_empty(app_id)?),
                );
            }
            out.insert(
                "accessToken".to_owned(),
                device_host_secret(host, &id, "device-host", "accessToken", secrets_dir, client)?,
            );
            let session = int_between(host.get("maxSessionMinutes"), 1, 115, 30)?;
            let idle = int_between(host.get("idleMinutes"), 1, 60, 10)?;
            // Expo requires the idle limit to be smaller than the session limit.
            if idle.as_u64()? >= session.as_u64()? {
                return None;
            }
            out.insert("maxSessionMinutes".to_owned(), session);
            out.insert("idleMinutes".to_owned(), idle);
            out.insert(
                "maxConcurrentSessions".to_owned(),
                int_between(host.get("maxConcurrentSessions"), 1, 20, 2)?,
            );
            Some(Value::Object(out))
        })
        .collect::<Option<Vec<Value>>>()?;
    unique_host_ids(&hosts).then_some(Value::Array(hosts))
}

/// `SimlockDeviceHostConfigs`, encoded as `{ kind, id, label, gatewayUrl, agentToken, maxLeases,
/// maxLeaseMinutes }`. `agentToken` is a field secret stored as
/// `simlock-device-host-<id>-agentToken` (its own prefix: an Expo and a Simlock host may share an
/// id). A `gatewayUrl` that is not ASCII goes to Node.
fn simlock_device_hosts(
    value: &Value,
    secrets_dir: &Path,
    client: SettingsClient,
) -> Option<Value> {
    let hosts = value
        .as_array()?
        .iter()
        .map(|host| {
            let host = host.as_object()?;
            if !only_known_keys(host, &SIMLOCK_DEVICE_HOST_FIELDS) || host.get("kind")? != "simlock"
            {
                return None;
            }
            let id = device_host_id(host.get("id")?)?;
            let mut out = Map::new();
            out.insert("kind".to_owned(), Value::String("simlock".to_owned()));
            out.insert("id".to_owned(), Value::String(id.clone()));
            out.insert(
                "label".to_owned(),
                Value::String(trimmed_non_empty(host.get("label")?)?),
            );
            // `/^https?:\/\/[^\s/]+\/?$/`.
            let gateway_url = trimmed_non_empty(host.get("gatewayUrl")?)?;
            let authority = gateway_url
                .strip_prefix("https://")
                .or_else(|| gateway_url.strip_prefix("http://"))?;
            let authority = authority.strip_suffix('/').unwrap_or(authority);
            if !gateway_url.is_ascii()
                || authority.is_empty()
                || authority
                    .bytes()
                    .any(|byte| byte == b'/' || is_js_ascii_space(byte))
            {
                return None;
            }
            out.insert("gatewayUrl".to_owned(), Value::String(gateway_url));
            out.insert(
                "agentToken".to_owned(),
                device_host_secret(
                    host,
                    &id,
                    "simlock-device-host",
                    "agentToken",
                    secrets_dir,
                    client,
                )?,
            );
            out.insert(
                "maxLeases".to_owned(),
                int_between(host.get("maxLeases"), 1, 20, 2)?,
            );
            out.insert(
                "maxLeaseMinutes".to_owned(),
                int_between(host.get("maxLeaseMinutes"), 5, 240, 60)?,
            );
            Some(Value::Object(out))
        })
        .collect::<Option<Vec<Value>>>()?;
    unique_host_ids(&hosts).then_some(Value::Array(hosts))
}

/// A value `isSecretReference` accepts and that Node therefore sends as written: exactly
/// `provider` and `reference`, both already in their decoded form. An object holding either key
/// in any other shape goes to Node, which may read it as a reference or as a per-host map.
fn verbatim_reference(entry: &Map<String, Value>) -> Option<bool> {
    if !entry.contains_key("provider") && !entry.contains_key("reference") {
        return Some(false);
    }
    let decoded = secret_reference(&Value::Object(entry.clone()))?;
    (entry.len() == 2
        && entry.get("provider") == decoded.get("provider")
        && entry.get("reference") == decoded.get("reference"))
    .then_some(true)
}

/// One source control secret field (`SourceControlHostSettings` is `Record(String, Unknown)`, so
/// nothing is decoded) as Node sends it to `client`:
///
/// - a text or a reference is answered like any field secret (see [`field_secret`]), stored as
///   `source-control-<base64url(kind)>-<base64url(field)>`; a reference is sent as written;
/// - an object of server hosts (`readSecretFieldValues` / `writeSecretFieldValues`) has each key
///   trimmed and lowercased, its references first and its texts after, each text a field secret
///   stored with `-<base64url(host)>` appended.
///
/// A host key that is not ASCII, empty, reordered by JavaScript or that collides once
/// normalized, an entry that is neither a text nor a reference, and any other value go to Node.
fn source_control_secret(
    kind: &str,
    field: &str,
    value: &Value,
    secrets_dir: &Path,
    client: SettingsClient,
) -> Option<Value> {
    let base = format!(
        "source-control-{}-{}",
        crate::auth_utils::base64_url_encode(kind),
        crate::auth_utils::base64_url_encode(field)
    );
    host_field_secret(&base, value, secrets_dir, client)
}

/// One secret field that `mapSettingsSecrets` walks through `readSecretFieldValues` /
/// `writeSecretFieldValues`, as Node sends it to `client`. `base` is the secret name of the
/// field; a server host's slot appends `-<base64url(host)>`. See [`source_control_secret`].
fn host_field_secret(
    base: &str,
    value: &Value,
    secrets_dir: &Path,
    client: SettingsClient,
) -> Option<Value> {
    let name = |server_host: Option<&str>| match server_host {
        None => base.to_owned(),
        Some(host) => format!("{base}-{}", crate::auth_utils::base64_url_encode(host)),
    };
    let reference = |entry: &Value| {
        if client.secret_references {
            entry.clone()
        } else {
            Value::String(SECRET_REDACTED.to_owned())
        }
    };
    match value {
        Value::String(_) => field_secret(value, &name(None), secrets_dir, client),
        Value::Object(entries) if verbatim_reference(entries)? => Some(reference(value)),
        Value::Object(entries) => {
            let mut seen = std::collections::HashSet::new();
            let mut references = Map::new();
            let mut texts = Map::new();
            for (server_host, entry) in entries {
                let server_host = crate::settings_plain::js_trim(server_host);
                if !server_host.is_ascii() {
                    return None;
                }
                let server_host = server_host.to_ascii_lowercase();
                if server_host.is_empty()
                    || js_reorders_key(&server_host)
                    || !seen.insert(server_host.clone())
                {
                    return None;
                }
                match entry {
                    Value::String(_) => {
                        let answer =
                            field_secret(entry, &name(Some(&server_host)), secrets_dir, client)?;
                        texts.insert(server_host, answer);
                    }
                    Value::Object(object) if verbatim_reference(object)? => {
                        references.insert(server_host, reference(entry));
                    }
                    _ => return None,
                }
            }
            references.extend(texts);
            Some(Value::Object(references))
        }
        _ => None,
    }
}

/// `sourceControlHosts` as Node sends it to `client`: each known kind's plain fields as written,
/// its secret fields through [`source_control_secret`]. A kind or a field outside
/// [`SOURCE_CONTROL_HOST_FIELDS`], a key JavaScript reorders, a kind that is not an object and a
/// plain value serde would print differently go to Node.
fn source_control_hosts(
    value: &Value,
    secrets_dir: &Path,
    client: SettingsClient,
) -> Option<Value> {
    let mut out = Map::new();
    for (kind, fields) in value.as_object()? {
        let (_, plain, secret) = SOURCE_CONTROL_HOST_FIELDS
            .iter()
            .find(|(name, _, _)| name == kind)?;
        let mut encoded = Map::new();
        for (field, entry) in fields.as_object()? {
            let answer = if plain.contains(&field.as_str()) {
                round_trips_verbatim(entry).then(|| entry.clone())?
            } else if secret.contains(&field.as_str()) {
                source_control_secret(kind, field, entry, secrets_dir, client)?
            } else {
                return None;
            };
            encoded.insert(field.clone(), answer);
        }
        out.insert(kind.clone(), Value::Object(encoded));
    }
    Some(Value::Object(out))
}

/// `Schema.Record(SecretProviderId, SecretProviderConfig)` after
/// `withoutUnknownSecretProviderConfigs`, encoded as `{ kind, label, config? }` (an unknown key
/// goes to Node; `kind` and `label` trimmed). A kind Node has not loaded loses its `config`, which
/// may hold credentials this build cannot recognize; a known kind's config is sent as written
/// (`Schema.Unknown`) when it holds only the keys in [`SECRET_PROVIDER_CONFIG_FIELDS`]. Ids that
/// decode to another string or that JavaScript reorders, and anything Node's decode rejects, go
/// to Node.
fn secret_providers(value: &Value) -> Option<Value> {
    // `SecretProviderSlug`: `TrimmedNonEmptyString`, at most 64 characters matching
    // `/^[a-zA-Z0-9][a-zA-Z0-9_-]*$/`.
    let slug = |value: &Value| {
        let text = trimmed_non_empty(value)?;
        let mut bytes = text.bytes();
        let first = bytes.next()?;
        (text.len() <= 64
            && first.is_ascii_alphanumeric()
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'))
        .then_some(text)
    };
    let mut out = Map::new();
    for (id, entry) in value.as_object()? {
        if js_reorders_key(id) || slug(&Value::String(id.clone()))? != *id {
            return None;
        }
        let entry = entry.as_object()?;
        if !only_known_keys(entry, &["kind", "label", "config"]) {
            return None;
        }
        let kind = slug(entry.get("kind")?)?;
        let label = trimmed_non_empty(entry.get("label")?)?;
        let mut encoded = Map::new();
        encoded.insert("kind".to_owned(), Value::String(kind.clone()));
        encoded.insert("label".to_owned(), Value::String(label));
        if let Some(config) = entry.get("config")
            && let Some((_, keys)) = SECRET_PROVIDER_CONFIG_FIELDS
                .iter()
                .find(|(name, _)| *name == kind)
        {
            if !config
                .as_object()?
                .keys()
                .all(|key| keys.contains(&key.as_str()))
                || !round_trips_verbatim(config)
            {
                return None;
            }
            encoded.insert("config".to_owned(), config.clone());
        }
        out.insert(id.clone(), Value::Object(encoded));
    }
    Some(Value::Object(out))
}

/// One environment variable as Node sends it, after `ProviderInstanceEnvironmentVariable`'s
/// decode, `materializeSettingsSecrets`, `redactServerSettingsForClient` and the encode:
///
/// - a `secret` reference: `{ name, value: "", sensitive: true, secret }` (Node forces
///   `sensitive` and drops `valueRedacted`; references are not secrets);
/// - sensitive: `{ name, value: "", sensitive: true }`, plus `valueRedacted: true` when the
///   stored flag was set or an inline value was not empty. A stored flag makes Node read
///   `provider-env-<id>-<name>`; the value read is blanked again, so only whether the read
///   succeeds matters;
/// - not sensitive: `{ name, value, sensitive: false }`, any `valueRedacted` dropped.
///
/// Inline sensitive values are not moved to the store on load (`moveInlineSettingsSecrets`
/// moves `field` secrets only), so none of these makes Node write the file.
fn environment_variable(instance_id: &str, value: &Value, secrets_dir: &Path) -> Option<Value> {
    let entry = value.as_object()?;
    if !only_known_keys(
        entry,
        &["name", "value", "sensitive", "valueRedacted", "secret"],
    ) {
        return None;
    }
    let name = environment_variable_name(entry.get("name")?)?;
    let text = match entry.get("value") {
        None => String::new(),
        Some(value) => value.as_str()?.to_owned(),
    };
    let sensitive = match entry.get("sensitive") {
        None => false,
        Some(value) => value.as_bool()?,
    };
    let value_redacted = match entry.get("valueRedacted") {
        None => false,
        Some(value) => value.as_bool()?,
    };
    let reference = match entry.get("secret") {
        None => None,
        Some(value) => Some(secret_reference(value)?),
    };

    let mut out = Map::new();
    out.insert("name".to_owned(), Value::String(name.clone()));
    out.insert("value".to_owned(), Value::String(String::new()));
    if let Some(reference) = reference {
        out.insert("sensitive".to_owned(), Value::Bool(true));
        out.insert("secret".to_owned(), reference);
        return Some(Value::Object(out));
    }
    out.insert("sensitive".to_owned(), Value::Bool(sensitive));
    if !sensitive {
        out.insert("value".to_owned(), Value::String(text));
        return Some(Value::Object(out));
    }
    if value_redacted {
        let secret_name = format!(
            "provider-env-{}-{}",
            crate::auth_utils::base64_url_encode(instance_id),
            crate::auth_utils::base64_url_encode(&name)
        );
        stored_secret(secrets_dir, &secret_name)?;
    }
    if value_redacted || !text.is_empty() {
        out.insert("valueRedacted".to_owned(), Value::Bool(true));
    }
    Some(Value::Object(out))
}

/// `Schema.Record(ProjectId, keepUnknownOverrideKeys(ProjectSettingsOverrides))` (with the
/// persisted `responseStreamingMode`) as Node sends it. Node reads the file's entries as they are:
/// `foldLegacyProjectSettings` returns early once folded, and `deriveLegacyProjectOverrides` only
/// runs when Node writes. No field here is a secret (`mapSettingsSecrets` does not walk it), so the
/// answer is the same for every `SettingsClient`.
///
/// A project id that is not already trimmed and non-empty or that JavaScript reorders, an entry
/// that is not an object, any value [`project_override_field`] cannot promise, and an unknown key
/// JavaScript reorders or whose value serde would print differently go to Node.
fn project_settings_overrides(value: &Value) -> Option<Value> {
    let mut out = Map::new();
    for (project_id, entry) in value.as_object()? {
        // `ProjectId` is a `TrimmedNonEmptyString`.
        if js_reorders_key(project_id)
            || trimmed_non_empty(&Value::String(project_id.clone()))? != *project_id
        {
            return None;
        }
        let entry = entry.as_object()?;
        let mut encoded = Map::new();
        for field in PROJECT_OVERRIDE_FIELDS {
            if let Some(value) = entry.get(field) {
                encoded.insert(field.to_owned(), project_override_field(field, value)?);
            }
        }
        // `StructWithRest`'s rest (`Record(String, Unknown)`): the other keys, as written.
        for (key, value) in entry {
            if PROJECT_OVERRIDE_FIELDS.contains(&key.as_str()) {
                continue;
            }
            if js_reorders_key(key) || !round_trips_verbatim(value) {
                return None;
            }
            encoded.insert(key.clone(), value.clone());
        }
        out.insert(project_id.clone(), Value::Object(encoded));
    }
    Some(Value::Object(out))
}

/// One known `ProjectSettingsOverrides` field, decoded and encoded.
///
/// - Most share the base schema of the `ServerSettings` field of that name (only its decoding
///   default differs, and a present key never uses it), so they decode like a file holding just
///   that key.
/// - `defaultThreadEnvMode` (`ThreadEnvMode`) and `worktreeSubmodules`
///   (`ForwardCompatibleOptional`, which drops an unreadable value) are narrower here than at the
///   top level (`OmittedWhenNull`, `ForwardCompatibleNullable`): only a valid literal is answered.
/// - `providerInstances` is `Record(ProviderInstanceId, { enabled? })`; ids that decode to
///   another string and any other key in an entry go to Node.
fn project_override_field(field: &str, value: &Value) -> Option<Value> {
    match field {
        "defaultThreadEnvMode" => {
            matches!(value.as_str(), Some("local" | "worktree")).then(|| value.clone())
        }
        "worktreeSubmodules" => matches!(value.as_str(), Some("recursive" | "top-level" | "none"))
            .then(|| value.clone()),
        "providerInstances" => {
            let mut out = Map::new();
            for (id, entry) in value.as_object()? {
                if provider_instance_id(&Value::String(id.clone()))? != *id {
                    return None;
                }
                let entry = entry.as_object()?;
                if !only_known_keys(entry, &["enabled"]) {
                    return None;
                }
                let mut encoded = Map::new();
                if let Some(enabled) = entry.get("enabled") {
                    encoded.insert("enabled".to_owned(), Value::Bool(enabled.as_bool()?));
                }
                out.insert(id.clone(), Value::Object(encoded));
            }
            Some(Value::Object(out))
        }
        _ => {
            let mut file = Map::new();
            file.insert(field.to_owned(), value.clone());
            decode_plain_fields(&file)?
                .into_iter()
                .chain(decode_nested_fields(&file)?)
                .chain(decode_model_fields(&file)?)
                .find(|(name, _)| *name == field)
                .map(|(_, value)| value)
        }
    }
}

/// `foldProviderInstanceEnabledFlags`: a boolean `config.enabled` moves to the instance, and
/// either flag at `false` wins.
pub(crate) fn fold_enabled_flags(instances: Map<String, Value>) -> Map<String, Value> {
    instances
        .into_iter()
        .map(|(id, mut instance)| {
            if let Some(object) = instance.as_object_mut()
                && let Some(Value::Object(config)) = object.get_mut("config")
                && let Some(Value::Bool(config_enabled)) = config.get("enabled").cloned()
            {
                config.shift_remove("enabled");
                let resolved = match object.get("enabled") {
                    Some(Value::Bool(false)) => false,
                    _ if !config_enabled => false,
                    Some(Value::Bool(enabled)) => *enabled,
                    _ => config_enabled,
                };
                let config = object.shift_remove("config");
                object.insert("enabled".to_owned(), Value::Bool(resolved));
                if let Some(config) = config {
                    object.insert("config".to_owned(), config);
                }
            }
            (id, instance)
        })
        .collect()
}

/// `resolveProviderInstanceEnabled` for a configured instance, or `None` when it falls to the
/// driver's default, which only Node's driver list knows.
fn configured_instance_enabled(instance: &Value) -> Option<bool> {
    let config_enabled = instance
        .get("config")
        .and_then(|config| config.get("enabled"))
        .and_then(Value::as_bool);
    let enabled = instance.get("enabled").and_then(Value::as_bool);
    if enabled == Some(false) || config_enabled == Some(false) {
        return Some(false);
    }
    enabled.or(config_enabled)
}

/// Whether `resolveTextGenerationProvider` keeps `textGenerationModelSelection`: it is kept when
/// its instance is enabled, or when no fallback candidate is enabled. `Some(false)` when Node
/// would pick a fallback; `None` when this port cannot tell.
fn keeps_text_generation_selection(fields: &Map<String, Value>) -> Option<bool> {
    let instances = fields.get("providerInstances")?.as_object()?;
    let selection = fields
        .get("textGenerationModelSelection")?
        .get("instanceId")?
        .as_str()?;
    // `isModelSelectionProviderEnabled`: a text generator of that id wins over an instance; an
    // unconfigured instance is off (`DEFAULT_ENABLED_DEFAULT_INSTANCES` is empty).
    let generators = fields.get("textGenerators")?.as_object()?;
    if let Some(generator) = generators.get(selection) {
        if generator.get("enabled")?.as_bool()? {
            return Some(true);
        }
    } else if let Some(instance) = instances.get(selection)
        && configured_instance_enabled(instance)?
    {
        return Some(true);
    }
    let policy = fields.get("textGenerationFallback")?.as_str()?;
    if policy == "none" {
        return Some(true);
    }
    if policy != "local" && policy != "any" {
        return None;
    }
    // `isLocalProviderInstance`: a linked instance is local while its registered server is
    // enabled; any other uses the manual mark.
    let servers = fields.get("inferenceServers")?.as_object()?;
    let is_local = |id: &str| {
        let Some(instance) = instances.get(id) else {
            return false;
        };
        match instance.get("inferenceServerId").and_then(Value::as_str) {
            Some(server) => {
                servers
                    .get(server)
                    .and_then(|server| server.get("enabled"))
                    .and_then(Value::as_bool)
                    == Some(true)
            }
            None => instance.get("inference").and_then(Value::as_str) == Some("local"),
        }
    };
    let defaults = TEXT_GENERATION_FALLBACK_DRIVERS.iter().copied();
    let configured = instances.iter().filter_map(|(id, instance)| {
        let driver = instance.get("driver")?.as_str()?;
        TEXT_GENERATION_FALLBACK_DRIVERS
            .contains(&driver)
            .then_some(id.as_str())
    });
    for id in defaults.chain(configured) {
        if policy == "local" && !is_local(id) {
            continue;
        }
        let enabled = match instances.get(id) {
            Some(instance) => configured_instance_enabled(instance)?,
            None => false,
        };
        if enabled {
            return Some(false);
        }
    }
    Some(true)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::path::PathBuf;

    /// The answer with no secret store folder (every stored secret is missing).
    fn answer(text: &str) -> Option<Value> {
        answer_from_file(
            text,
            Path::new("<no secrets folder>"),
            SettingsClient::default(),
        )
    }

    fn fixture_secrets(fixture: &str) -> PathBuf {
        golden_dir().join("fixtures").join(fixture).join("secrets")
    }

    fn golden_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/golden/server.getSettings")
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {}", path.display()))
    }

    struct Golden {
        fixture: String,
        client: Value,
        /// The value exactly as Node printed it.
        value_text: String,
    }

    fn goldens() -> Vec<Golden> {
        read(golden_dir().join("node.ndjson"))
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                let record: Value = serde_json::from_str(line).unwrap();
                let start = line.find(r#","value":"#).unwrap() + r#","value":"#.len();
                Golden {
                    fixture: record["fixture"].as_str().unwrap().to_owned(),
                    client: record["client"].clone(),
                    value_text: line[start..line.len() - 1].to_owned(),
                }
            })
            .collect()
    }

    fn expectations() -> Map<String, Value> {
        serde_json::from_str::<Value>(&read(golden_dir().join("expectations.json")))
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    }

    /// `settings.json` as the fixture wrote it, or (`after`) as Node left it once it answered.
    fn fixture_text(fixture: &str, after: bool) -> String {
        let name = if after {
            "settings.after.json"
        } else {
            "settings.json"
        };
        read(golden_dir().join("fixtures").join(fixture).join(name))
    }

    fn client_of(golden: &Golden) -> SettingsClient {
        SettingsClient {
            secret_references: golden.client["secretReferences"] == Value::Bool(true),
            http_usage_limit_sources: golden.client["httpUsageLimitSources"] == Value::Bool(true),
        }
    }

    fn expect(fixture: &str, file: &str, expected: &Value, rust: &Option<Value>) {
        match expected.as_str() {
            Some("answers") => assert!(rust.is_some(), "{fixture} {file}: Rust handed back"),
            Some("handsBack") => assert_eq!(rust, &None, "{fixture} {file}: must go to Node"),
            other => panic!("{fixture}: unknown expectation {other:?}"),
        }
    }

    #[test]
    fn matches_node_for_every_fixture_and_client() {
        let goldens = goldens();
        let expectations = expectations();
        let clients = [(false, false), (true, false), (false, true), (true, true)];
        assert_eq!(
            expectations.len(),
            std::fs::read_dir(golden_dir().join("fixtures"))
                .unwrap()
                .count()
        );
        for (fixture, expectation) in &expectations {
            let node: Vec<&Golden> = goldens.iter().filter(|g| g.fixture == *fixture).collect();
            assert_eq!(
                node.len(),
                clients.len(),
                "{fixture}: one answer per client"
            );
            for (secret_references, http_sources) in clients {
                assert!(
                    node.iter()
                        .any(|g| g.client["secretReferences"] == secret_references
                            && g.client["httpUsageLimitSources"] == http_sources),
                    "{fixture}: missing client {secret_references}/{http_sources}"
                );
            }
            for golden in node {
                let client = client_of(golden);
                let input = answer_from_file(
                    &fixture_text(fixture, false),
                    &fixture_secrets(fixture),
                    client,
                );
                expect(fixture, "settings.json", &expectation["input"], &input);
                // Node answered from the file as it left it; compare with that file.
                let after = answer_from_file(
                    &fixture_text(fixture, true),
                    &fixture_secrets(fixture),
                    client,
                );
                expect(
                    fixture,
                    "settings.after.json",
                    &expectation["after"],
                    &after,
                );
                if let Some(after) = after {
                    // Byte for byte with what Node sent this SettingsClient.
                    assert_eq!(
                        serde_json::to_string(&after).unwrap(),
                        golden.value_text,
                        "{fixture} for client {}",
                        golden.client
                    );
                }
            }
        }
    }

    #[test]
    fn hands_back_every_file_that_node_migrates_on_load() {
        let expectations = expectations();
        let mut migrating = 0;
        for (fixture, expectation) in &expectations {
            if expectation["migratesOnLoad"] == Value::Bool(true) {
                migrating += 1;
                assert_eq!(
                    answer_from_file(
                        &fixture_text(fixture, false),
                        &fixture_secrets(fixture),
                        SettingsClient::default()
                    ),
                    None,
                    "{fixture}: Node migrates this file"
                );
            }
        }
        assert!(migrating > 0);
    }

    #[test]
    fn node_redacts_or_hides_every_fake_secret() {
        // Every fake secret in the fixtures starts with "fake-". Node hides all of them except
        // a config of a driver it has no secret fields for and a source control host kind it
        // has none for: those round-trip verbatim (`Schema.Unknown`), and Rust hands both back.
        const NODE_PASSES_THROUGH: [&str; 2] = [
            "fake-unknown-driver-token-0001",
            "fake-future-host-token-0001",
        ];
        for golden in goldens() {
            for (index, _) in golden.value_text.match_indices("fake-") {
                let rest = &golden.value_text[index..];
                assert!(
                    NODE_PASSES_THROUGH
                        .iter()
                        .any(|value| rest.starts_with(value)),
                    "{} leaks {}",
                    golden.fixture,
                    &rest[..rest.len().min(40)]
                );
            }
        }
    }

    #[test]
    fn reads_the_settings_client_like_ws_ts() {
        let client = |query: &str| SettingsClient::from_query(query);
        assert_eq!(client(""), SettingsClient::default());
        assert_eq!(
            client("orchestrationProtocol=2&clientCapabilities=settingsSecretReferences"),
            SettingsClient {
                secret_references: true,
                http_usage_limit_sources: false
            }
        );
        assert_eq!(
            client("clientCapabilities=httpUsageLimitSources%2CsettingsSecretReferences"),
            SettingsClient {
                secret_references: true,
                http_usage_limit_sources: true
            }
        );
        // `searchParams.get` reads the first pair only; items match exactly.
        assert_eq!(
            client("clientCapabilities=x&clientCapabilities=settingsSecretReferences"),
            SettingsClient::default()
        );
        assert_eq!(
            client("clientCapabilities=settingsSecretReferences+"),
            SettingsClient::default()
        );
        assert_eq!(
            client("client%43apabilities=httpUsageLimitSources"),
            SettingsClient {
                secret_references: false,
                http_usage_limit_sources: true
            }
        );
    }

    #[test]
    fn answers_usage_limit_sources_per_client() {
        let secrets = tempfile::tempdir().unwrap();
        let sources = |sources: &str, client: SettingsClient| {
            answer_from_file(
                &format!(r#"{{"projectSettingsFolded":true,"usageLimitSources":{sources}}}"#),
                secrets.path(),
                client,
            )
            .map(|answer| answer["usageLimitSources"].clone())
        };
        let old = SettingsClient::default();
        let http = SettingsClient {
            secret_references: false,
            http_usage_limit_sources: true,
        };
        let both = SettingsClient {
            secret_references: true,
            http_usage_limit_sources: true,
        };
        let pair = r#"{"c":{"kind":"cliproxy","url":"u"},"h":{"kind":"http","url":" v ","managementKey":{"provider":"p","reference":"r"}}}"#;
        assert_eq!(
            sources(pair, old),
            Some(serde_json::json!({
                "c": { "kind": "cliproxy", "url": "u", "managementKey": "", "enabled": true }
            }))
        );
        assert_eq!(
            sources(pair, http).unwrap()["h"],
            serde_json::json!({
                "kind": "http", "url": "v", "managementKey": SECRET_REDACTED, "enabled": true
            })
        );
        assert_eq!(
            sources(pair, both).unwrap()["h"]["managementKey"],
            serde_json::json!({ "provider": "p", "reference": "r" })
        );
        // Node materializes before it filters: a failed read of a hidden http source still fails.
        std::fs::create_dir(secrets.path().join("usage-limit-source-aA.bin")).unwrap();
        let unreadable =
            format!(r#"{{"h":{{"kind":"http","url":"u","managementKey":"{SECRET_REDACTED}"}}}}"#);
        assert_eq!(sources(&unreadable, old), None);
        assert_eq!(sources(&unreadable, http), None);
        // What Node's decode or JavaScript's key order decide goes to Node.
        for rejected in [
            r#"{"1":{"kind":"cliproxy","url":"u"}}"#,
            r#"{"c":{"kind":"other","url":"u"}}"#,
            r#"{"c":{"kind":"cliproxy","url":"  "}}"#,
            r#"{"c":{"kind":"cliproxy","url":"u","label":""}}"#,
            r#"{"c":{"kind":"cliproxy","url":"u","label":null}}"#,
            r#"{"c":{"kind":"cliproxy","url":"u","enabled":"yes"}}"#,
            r#"{"c":{"kind":"cliproxy","url":"u","managementKey":"fake-inline-0001"}}"#,
            // An unknown key may be a secret field a newer Node added.
            r#"{"c":{"kind":"cliproxy","url":"u","x":1}}"#,
            r#"{"c":"cliproxy"}"#,
            r#"[]"#,
        ] {
            assert_eq!(sources(rejected, both), None, "{rejected}");
        }
    }

    #[test]
    fn answers_like_the_file_node_rewrote() {
        // Node normalizes these on load and writes the file back (it also enables a detected
        // provider at startup); the input answers these fields as the after file does. The
        // inputs of `device-hosts`, `secret-providers`, `inference-servers` and `text-generators`
        // hold keys their structs do not list, which Node drops while Rust hands them back.
        for (fixture, fields) in [("source-control-hosts", &["sourceControlHosts"][..])] {
            for client in [
                SettingsClient::default(),
                SettingsClient {
                    secret_references: true,
                    http_usage_limit_sources: true,
                },
            ] {
                let secrets = fixture_secrets(fixture);
                let input =
                    answer_from_file(&fixture_text(fixture, false), &secrets, client).unwrap();
                let after =
                    answer_from_file(&fixture_text(fixture, true), &secrets, client).unwrap();
                for field in fields {
                    assert_eq!(
                        serde_json::to_string(&input[field]).unwrap(),
                        serde_json::to_string(&after[field]).unwrap(),
                        "{fixture} {field}"
                    );
                }
            }
        }
    }

    #[test]
    fn host_tables_match_node() {
        let recorded: Value =
            serde_json::from_str(&read(golden_dir().join("host-secret-fields.json"))).unwrap();
        let hosts = recorded["sourceControlHosts"].as_object().unwrap();
        assert_eq!(hosts.len(), SOURCE_CONTROL_HOST_FIELDS.len());
        let names = |value: &Value| -> Vec<String> {
            value
                .as_array()
                .unwrap()
                .iter()
                .map(|field| field.as_str().unwrap().to_owned())
                .collect()
        };
        for (kind, plain, secret) in SOURCE_CONTROL_HOST_FIELDS {
            assert_eq!(names(&hosts[kind]["plain"]), plain.to_vec(), "{kind}");
            assert_eq!(names(&hosts[kind]["secret"]), secret.to_vec(), "{kind}");
        }
        let kinds = names(&recorded["secretProviderKinds"]);
        assert_eq!(
            kinds,
            SECRET_PROVIDER_CONFIG_FIELDS
                .iter()
                .map(|(kind, _)| (*kind).to_owned())
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn answers_device_hosts_per_client() {
        let secrets = tempfile::tempdir().unwrap();
        let hosts = |field: &str, hosts: &str, client: SettingsClient| {
            answer_from_file(
                &format!(r#"{{"projectSettingsFolded":true,"{field}":{hosts}}}"#),
                secrets.path(),
                client,
            )
            .map(|answer| answer[field].clone())
        };
        let new_client = SettingsClient {
            secret_references: true,
            http_usage_limit_sources: false,
        };
        let eas = |body: &str| format!(r#"[{{"kind":"eas","id":"e","label":"E"{body}}}]"#);
        let simlock = |body: &str| {
            format!(r#"[{{"kind":"simlock","id":"s","label":"S","gatewayUrl":"https://g"{body}}}]"#)
        };
        let ssh = |body: &str| format!(r#"[{{"id":"h","label":"H","target":"t"{body}}}]"#);
        // A stored token is only ever the marker; the secret's bytes never reach the answer.
        std::fs::write(
            secrets.path().join("device-host-ZQ-YWNjZXNzVG9rZW4.bin"),
            "fake-expo-token-0009",
        )
        .unwrap();
        let stored = format!(r#","accessToken":"{SECRET_REDACTED}""#);
        let answered = hosts("easDeviceHosts", &eas(&stored), new_client).unwrap();
        assert_eq!(answered[0]["accessToken"], SECRET_REDACTED);
        assert!(!answered.to_string().contains("fake-"));
        // The Simlock token of a host with the same id has its own name, and no file here.
        let simlock_stored = format!(r#","agentToken":"{SECRET_REDACTED}""#);
        assert_eq!(
            hosts("simlockDeviceHosts", &simlock(&simlock_stored), new_client).unwrap()[0]["agentToken"],
            ""
        );
        let reference = r#","agentToken":{"provider":"v","reference":" r "}"#;
        assert_eq!(
            hosts("simlockDeviceHosts", &simlock(reference), new_client).unwrap()[0]["agentToken"],
            serde_json::json!({ "provider": "v", "reference": "r" })
        );
        assert_eq!(
            hosts(
                "simlockDeviceHosts",
                &simlock(reference),
                SettingsClient::default()
            )
            .unwrap()[0]["agentToken"],
            SECRET_REDACTED
        );
        // A store Node cannot read fails its RPC.
        std::fs::create_dir(
            secrets
                .path()
                .join("simlock-device-host-cw-YWdlbnRUb2tlbg.bin"),
        )
        .unwrap();
        assert_eq!(
            hosts("simlockDeviceHosts", &simlock(&simlock_stored), new_client),
            None
        );
        // Whatever Node's decode rejects or moves goes to Node.
        for (field, rejected) in [
            (
                "easDeviceHosts",
                eas(r#","accessToken":"fake-inline-0009""#),
            ),
            ("easDeviceHosts", eas(r#","accessToken":" ""#)),
            ("easDeviceHosts", eas(r#","idleMinutes":30"#)),
            ("easDeviceHosts", eas(r#","maxSessionMinutes":116"#)),
            ("easDeviceHosts", eas(r#","maxConcurrentSessions":2.0"#)),
            ("easDeviceHosts", eas(r#","appId":"  ""#)),
            // An unknown key may be a secret field a newer Node added.
            (
                "easDeviceHosts",
                eas(r#","refreshToken":"fake-refresh-0009""#),
            ),
            ("simlockDeviceHosts", simlock(r#","x":1"#)),
            ("deviceHosts", ssh(r#","password":"fake-ssh-0009""#)),
            (
                "easDeviceHosts",
                r#"[{"kind":"ssh","id":"e","label":"E"}]"#.to_owned(),
            ),
            (
                "easDeviceHosts",
                r#"[{"kind":"eas","id":"local","label":"E"}]"#.to_owned(),
            ),
            (
                "easDeviceHosts",
                r#"[{"kind":"eas","id":"-e","label":"E"}]"#.to_owned(),
            ),
            (
                "easDeviceHosts",
                r#"[{"kind":"eas","id":"e","label":"E"},{"kind":"eas","id":" e ","label":"F"}]"#
                    .to_owned(),
            ),
            ("simlockDeviceHosts", simlock(r#","maxLeaseMinutes":4"#)),
            (
                "simlockDeviceHosts",
                r#"[{"kind":"simlock","id":"s","label":"S","gatewayUrl":"https://g/x"}]"#
                    .to_owned(),
            ),
            (
                "simlockDeviceHosts",
                r#"[{"kind":"simlock","id":"s","label":"S","gatewayUrl":"ftp://g"}]"#.to_owned(),
            ),
            ("deviceHosts", ssh(r#","kind":"eas""#)),
            ("deviceHosts", ssh(r#","port":0"#)),
            ("deviceHosts", ssh(r#","identityFile":null"#)),
            (
                "deviceHosts",
                r#"[{"id":"h","label":"H","target":"-oProxy"}]"#.to_owned(),
            ),
            (
                "deviceHosts",
                r#"[{"id":"h","label":"H","target":"a b"}]"#.to_owned(),
            ),
            (
                "deviceHosts",
                "[{\"id\":\"h\",\"label\":\"H\",\"target\":\"a\u{a0}b\"}]".to_owned(),
            ),
            ("deviceHosts", "{}".to_owned()),
        ] {
            assert_eq!(hosts(field, &rejected, new_client), None, "{rejected}");
        }
    }

    #[test]
    fn answers_source_control_hosts_per_client() {
        let secrets = tempfile::tempdir().unwrap();
        let hosts = |hosts: &str, client: SettingsClient| {
            answer_from_file(
                &format!(r#"{{"projectSettingsFolded":true,"sourceControlHosts":{hosts}}}"#),
                secrets.path(),
                client,
            )
            .map(|answer| answer["sourceControlHosts"].clone())
        };
        let new_client = SettingsClient {
            secret_references: true,
            http_usage_limit_sources: false,
        };
        // References come first and host keys are normalized, as `writeSecretFieldValues` does.
        let mixed = format!(
            r#"{{"github":{{"tokens":{{"A.test":"{SECRET_REDACTED}"," B.Test ":{{"provider":"v","reference":"r"}}}}}}}}"#
        );
        assert_eq!(
            serde_json::to_string(&hosts(&mixed, new_client).unwrap()).unwrap(),
            r#"{"github":{"tokens":{"b.test":{"provider":"v","reference":"r"},"a.test":""}}}"#
        );
        assert_eq!(
            serde_json::to_string(&hosts(&mixed, SettingsClient::default()).unwrap()).unwrap(),
            format!(r#"{{"github":{{"tokens":{{"b.test":"{SECRET_REDACTED}","a.test":""}}}}}}"#)
        );
        std::fs::write(
            secrets
                .path()
                .join("source-control-Z2l0aHVi-dG9rZW5z-YS50ZXN0.bin"),
            "fake-github-token-0009",
        )
        .unwrap();
        let stored = hosts(&mixed, new_client).unwrap();
        assert_eq!(stored["github"]["tokens"]["a.test"], SECRET_REDACTED);
        assert!(!stored.to_string().contains("fake-"));
        // Whatever Node passes through unchecked, reorders, drops or moves goes to Node.
        for rejected in [
            r#"{"futurehost":{"token":"x"}}"#,
            r#"{"gitlab":{}}"#,
            r#"{"github":{"apiKey":""}}"#,
            r#"{"github":"x"}"#,
            r#"{"github":{"tokens":"fake-inline-0009"}}"#,
            r#"{"github":{"tokens":1}}"#,
            r#"{"github":{"tokens":null}}"#,
            r#"{"github":{"tokens":{"a":1}}}"#,
            r#"{"github":{"tokens":{"a":"","A":""}}}"#,
            r#"{"github":{"tokens":{"":""}}}"#,
            r#"{"github":{"tokens":{"1":""}}}"#,
            r#"{"github":{"tokens":{"é.test":""}}}"#,
            r#"{"github":{"tokens":{"provider":"v","reference":" r "}}}"#,
            r#"{"github":{"tokens":{"provider":"v","reference":"r","x":1}}}"#,
            r#"{"github":{"tokens":{"a":{"reference":"r","provider":"v","x":1}}}}"#,
            r#"{"github":{"hosts":[1.5]}}"#,
            r#"{"github":{"hosts":{"2":"x"}}}"#,
            r#"{"bitbucket":{"email":9007199254740993}}"#,
        ] {
            assert_eq!(hosts(rejected, new_client), None, "{rejected}");
        }
    }

    #[test]
    fn answers_secret_providers_without_unknown_configs() {
        let providers = |providers: &str| {
            answer(&format!(
                r#"{{"projectSettingsFolded":true,"secretProviders":{providers}}}"#
            ))
            .map(|answer| answer["secretProviders"].clone())
        };
        assert_eq!(
            providers(r#"{"f":{"kind":"future","label":"F","config":{"token":"fake-0009"}}}"#),
            Some(serde_json::json!({ "f": { "kind": "future", "label": "F" } }))
        );
        for rejected in [
            r#"{"v":{"kind":"one_password","label":"V","config":{"token":"x"}}}"#,
            r#"{"v":{"kind":"one_password","label":"V","config":"x"}}"#,
            r#"{"v":{"kind":"one_password","label":"V","config":{"account":1.5}}}"#,
            r#"{" v":{"kind":"one_password","label":"V"}}"#,
            r#"{"1":{"kind":"one_password","label":"V"}}"#,
            r#"{"v":{"kind":"-x","label":"V"}}"#,
            r#"{"v":{"kind":"x","label":" "}}"#,
            r#"{"v":"x"}"#,
            // An unknown key next to `config` may be a credential a newer Node added.
            r#"{"v":{"kind":"one_password","label":"V","token":"fake-0009"}}"#,
        ] {
            assert_eq!(providers(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn answers_cloud_speech_field_secrets_per_client() {
        let secrets = tempfile::tempdir().unwrap();
        let file = |credentials: &str| {
            format!(r#"{{"projectSettingsFolded":true,"cloudSpeechCredentials":{credentials}}}"#)
        };
        let speech = |credentials: &str, client: SettingsClient| {
            answer_from_file(&file(credentials), secrets.path(), client)
                .map(|answer| answer["cloudSpeechCredentials"].clone())
        };
        let new_client = SettingsClient {
            secret_references: true,
            http_usage_limit_sources: false,
        };
        let reference = r#"{"provider":"vault","reference":" op://Fake/x "}"#;
        let stored = format!(
            r#"{{"openai":"{SECRET_REDACTED}","xai":{reference},"openrouter":"{SECRET_REDACTED}"}}"#
        );
        std::fs::write(
            secrets.path().join("voice-cloud-openai.bin"),
            "fake-voice-0009",
        )
        .unwrap();
        // openrouter has no stored file: Node reads "" and answers "".
        assert_eq!(
            speech(&stored, SettingsClient::default()),
            Some(
                serde_json::json!({ "openai": SECRET_REDACTED, "xai": SECRET_REDACTED, "openrouter": "" })
            )
        );
        assert_eq!(
            speech(&stored, new_client),
            Some(serde_json::json!({
                "openai": SECRET_REDACTED,
                "xai": { "provider": "vault", "reference": "op://Fake/x" },
                "openrouter": ""
            }))
        );
        // A stored file that decodes to "" (empty, or a BOM alone) answers "".
        for empty in [&b""[..], &[0xef, 0xbb, 0xbf][..]] {
            std::fs::write(secrets.path().join("voice-cloud-openai.bin"), empty).unwrap();
            assert_eq!(
                speech(&stored, SettingsClient::default()).unwrap()["openai"],
                ""
            );
        }
        std::fs::write(
            secrets.path().join("voice-cloud-openai.bin"),
            [0xef, 0xbb, 0xbf, b'k'],
        )
        .unwrap();
        assert_eq!(
            speech(&stored, SettingsClient::default()).unwrap()["openai"],
            SECRET_REDACTED
        );
        // A store Node cannot read fails its RPC.
        std::fs::remove_file(secrets.path().join("voice-cloud-openai.bin")).unwrap();
        std::fs::create_dir(secrets.path().join("voice-cloud-openai.bin")).unwrap();
        assert_eq!(speech(&stored, SettingsClient::default()), None);
        // Missing keys default to "".
        assert_eq!(
            speech("{}", SettingsClient::default()),
            Some(serde_json::json!({ "openai": "", "xai": "", "openrouter": "" }))
        );
        // Inline secrets (Node moves them and writes), untrimmed text, unknown keys, bad
        // references and non-objects go to Node.
        for credentials in [
            r#"{"openai":"fake-inline-0009"}"#,
            r#"{"openai":" "}"#,
            r#"{"google":""}"#,
            r#"{"openai":{"provider":"vault"}}"#,
            // A key `SecretReference` does not list may be a field a newer Node added.
            r#"{"openai":{"provider":"vault","reference":"r","extra":1}}"#,
            r#"{"openai":1}"#,
            r#"{"openai":null}"#,
            "[]",
            "null",
        ] {
            assert_eq!(speech(credentials, new_client), None, "{credentials}");
        }
    }

    #[test]
    fn answers_inference_servers_per_client() {
        let secrets = tempfile::tempdir().unwrap();
        let servers = |body: &str, client: SettingsClient| {
            answer_from_file(
                &format!(r#"{{"projectSettingsFolded":true,"inferenceServers":{body}}}"#),
                secrets.path(),
                client,
            )
            .map(|answer| answer["inferenceServers"].clone())
        };
        let old = SettingsClient::default();
        let new = SettingsClient {
            secret_references: true,
            http_usage_limit_sources: false,
        };
        let marker = SECRET_REDACTED;
        // A stored key: only whether it decodes to a non-empty text reaches the answer.
        let stored = format!(r#"{{"s":{{"baseUrl":"http://h","apiKey":"{marker}"}}}}"#);
        assert_eq!(servers(&stored, old).unwrap()["s"]["apiKey"], "");
        let name = "inference-server-cw-YXBpS2V5.bin";
        std::fs::write(secrets.path().join(name), "fake-stored-inference-0009").unwrap();
        let answered = servers(&stored, old).unwrap();
        assert_eq!(answered["s"]["apiKey"], marker);
        assert!(!answered.to_string().contains("fake-"));
        // Unreadable: Node's materialize fails, so Node answers.
        std::fs::remove_file(secrets.path().join(name)).unwrap();
        std::fs::create_dir(secrets.path().join(name)).unwrap();
        assert_eq!(servers(&stored, old), None);
        // A reference: as written for a `secretReferences` client, the marker for any other.
        let reference =
            r#"{"r":{"baseUrl":"http://h","apiKey":{"provider":"v","reference":"op://x"}}}"#;
        assert_eq!(servers(reference, old).unwrap()["r"]["apiKey"], marker);
        assert_eq!(
            servers(reference, new).unwrap()["r"]["apiKey"],
            serde_json::json!({ "provider": "v", "reference": "op://x" })
        );
        assert_eq!(
            servers(r#"{"b":{"baseUrl":"http://h"}}"#, old).unwrap(),
            serde_json::json!({ "b": { "baseUrl": "http://h", "apiKey": "", "enabled": true } })
        );
        for body in [
            r#"{"i":{"baseUrl":"http://h","apiKey":"fake-inline-0009"}}"#,
            r#"{"i":{"baseUrl":"http://h","apiKey":" "}}"#,
            r#"{"i":{"baseUrl":"http://h","apiKey":1}}"#,
            r#"{" i":{"baseUrl":"http://h"}}"#,
            r#"{"1":{"baseUrl":"http://h"}}"#,
            r#"{"i":{"baseUrl":" "}}"#,
            r#"{"i":{}}"#,
            r#"{"i":[]}"#,
            r#"[]"#,
            r#"{"i":{"baseUrl":"http://h","displayName":""}}"#,
            r#"{"i":{"baseUrl":"http://h","enabled":"yes"}}"#,
            r#"{"i":{"baseUrl":"http://h","maxConcurrency":0}}"#,
            r#"{"i":{"baseUrl":"http://h","maxConcurrency":2.0}}"#,
            r#"{"i":{"baseUrl":"http://h","maxConcurrency":1.5}}"#,
            r#"{"i":{"baseUrl":"http://h","maxConcurrency":9007199254740992}}"#,
            r#"{"i":{"baseUrl":"http://h","fallbackServerId":"1x"}}"#,
            r#"{"i":{"baseUrl":"http://h","watchdog":{"enabled":1}}}"#,
            r#"{"i":{"baseUrl":"http://h","watchdog":true}}"#,
            r#"{"i":{"baseUrl":"http://h","thinkingLevels":["none"]}}"#,
            r#"{"i":{"baseUrl":"http://h","thinkingLevels":"low"}}"#,
            // An unknown key, here or in `watchdog`, may be a secret field a newer Node added.
            r#"{"i":{"baseUrl":"http://h","headerToken":"fake-header-0009"}}"#,
            r#"{"i":{"baseUrl":"http://h","watchdog":{"enabled":true,"x":1}}}"#,
            r#"{"i":{"baseUrl":"http://h","apiKey":{"provider":"v","reference":"r","x":1}}}"#,
        ] {
            assert_eq!(servers(body, new), None, "{body}");
        }
    }

    #[test]
    fn answers_text_generators_per_client() {
        let secrets = tempfile::tempdir().unwrap();
        let generators = |body: &str| {
            answer_from_file(
                &format!(r#"{{"projectSettingsFolded":true,"textGenerators":{body}}}"#),
                secrets.path(),
                SettingsClient::default(),
            )
            .map(|answer| answer["textGenerators"].clone())
        };
        let marker = SECRET_REDACTED;
        std::fs::write(
            secrets.path().join("text-generator-Zw-YXBpS2V5.bin"),
            "fake-stored-generator-0009",
        )
        .unwrap();
        let answered = generators(&format!(
            r#"{{"g":{{"kind":"anthropic","label":" L ","baseUrl":" https://a.example.test/v1 ","apiKey":"{marker}"}}}}"#
        ))
        .unwrap();
        assert_eq!(
            answered,
            serde_json::json!({ "g": { "kind": "anthropic", "label": "L", "baseUrl": "https://a.example.test/v1", "apiKey": marker, "enabled": true } })
        );
        for body in [
            r#"{"g":{"kind":"openai","baseUrl":"http://h"}}"#,
            r#"{"g":{"baseUrl":"http://h"}}"#,
            r#"{"g":{"kind":"anthropic","baseUrl":"http://h","apiKey":"fake-inline-0009"}}"#,
            r#"{"g":{"kind":"anthropic","baseUrl":"ftp://h"}}"#,
            r#"{"g":{"kind":"anthropic","baseUrl":"http://u:p@h"}}"#,
            r#"{"g":{"kind":"anthropic","baseUrl":"http://h/?q"}}"#,
            r#"{"g":{"kind":"anthropic","baseUrl":"http://h/#x"}}"#,
            r#"{"g":{"kind":"anthropic","label":"","baseUrl":"http://h"}}"#,
            r#"{"_g":{"kind":"anthropic","baseUrl":"http://h"}}"#,
            // An unknown key may be a secret field a newer Node added.
            r#"{"g":{"kind":"anthropic","baseUrl":"http://h","x":1}}"#,
            r#"{"g":{"kind":"anthropic","baseUrl":"http://h","headerToken":"fake-header-0009"}}"#,
        ] {
            assert_eq!(generators(body), None, "{body}");
        }
    }

    #[test]
    fn accepts_only_urls_the_whatwg_parser_surely_takes() {
        for url in [
            "http://h",
            "https://a.example.test/v1",
            "http://127.0.0.1:8080/v1",
            "http://localhost:59409/",
            "https://A-1.Example.test:65535/a_b.c~d/",
        ] {
            assert!(surely_plain_http_url(url), "{url}");
        }
        for url in [
            "",
            "http://",
            "http:///p",
            "HTTP://h",
            "ws://h",
            "http://u@h",
            "http://h?q",
            "http://h#x",
            "http://h/a b",
            "http://h/%41",
            "http://h\\p",
            "http://h:",
            "http://h:0",
            "http://h:65536",
            "http://h:080",
            "http://[::1]/",
            "http://1.2.3.256",
            "http://1.2.3",
            "http://01.2.3.4",
            "http://a.0x1",
            "http://a.1",
            "http://a..b",
            "http://a.",
            "http://-a",
            "http://xn--a",
            "http://h\u{e9}",
        ] {
            assert!(!surely_plain_http_url(url), "{url}");
        }
    }

    #[test]
    fn checks_text_generators_and_linked_servers_for_the_fallback() {
        let file = |rest: &str| {
            answer(&format!(
                r#"{{"projectSettingsFolded":true,"textGenerationModelSelection":{{"instanceId":"g","model":"m"}}{rest}}}"#
            ))
        };
        let on = r#","textGenerationFallback":"any","providerInstances":{"claudeAgent":{"driver":"claudeAgent","enabled":true}}"#;
        // An enabled generator keeps its selection even when a fallback is enabled.
        let generator = |enabled: bool| {
            format!(
                r#","textGenerators":{{"g":{{"kind":"anthropic","baseUrl":"http://h","enabled":{enabled}}}}}"#
            )
        };
        assert!(file(&format!("{}{on}", generator(true))).is_some());
        // A disabled one falls back to the enabled instance: Node's.
        assert_eq!(file(&format!("{}{on}", generator(false))), None);
        assert!(file(&generator(false)).is_some());
        // Under "local", a linked instance is local exactly while its server is enabled.
        let linked = |server_enabled: bool| {
            file(&format!(
                r#",{},"textGenerationFallback":"local","inferenceServers":{{"s":{{"baseUrl":"http://h","enabled":{server_enabled}}}}},"providerInstances":{{"pi":{{"driver":"pi","enabled":true,"inferenceServerId":"s","inference":"cloud"}}}}"#,
                &generator(false)[1..]
            ))
        };
        assert_eq!(linked(true), None);
        assert!(linked(false).is_some());
    }

    #[test]
    fn answers_provider_config_secret_fields_per_client() {
        let secrets = tempfile::tempdir().unwrap();
        let config = |driver: &str, body: &str, client: SettingsClient| {
            answer_from_file(
                &format!(
                    r#"{{"projectSettingsFolded":true,"providerInstances":{{"p":{{"driver":"{driver}","enabled":false,"config":{body}}}}}}}"#
                ),
                secrets.path(),
                client,
            )
            .map(|answer| answer["providerInstances"]["p"]["config"].clone())
        };
        let old = SettingsClient::default();
        let new = SettingsClient {
            secret_references: true,
            http_usage_limit_sources: false,
        };
        let marker = SECRET_REDACTED;
        let name = "provider-config-cA-YW50aWdyYXZpdHk-YXBpS2V5.bin";
        let stored = format!(r#"{{"apiKey":"{marker}","authMethod":"apiKey"}}"#);
        assert_eq!(
            config("antigravity", &stored, old).unwrap(),
            serde_json::json!({ "apiKey": "", "authMethod": "apiKey" })
        );
        std::fs::write(secrets.path().join(name), "fake-stored-config-0009").unwrap();
        let answered = config("antigravity", &stored, old).unwrap();
        assert_eq!(answered["apiKey"], marker);
        assert!(!answered.to_string().contains("fake-"));
        std::fs::remove_file(secrets.path().join(name)).unwrap();
        std::fs::create_dir(secrets.path().join(name)).unwrap();
        assert_eq!(config("antigravity", &stored, old), None);
        // Per server host: keys normalized, references first.
        let hosts = format!(
            r#"{{"serverPassword":{{" A.test ":"{marker}","b.test":{{"provider":"v","reference":"r"}}}}}}"#
        );
        assert_eq!(
            config("opencode", &hosts, new).unwrap(),
            serde_json::json!({ "serverPassword": { "b.test": { "provider": "v", "reference": "r" }, "a.test": "" } })
        );
        assert_eq!(
            config("opencode", &hosts, old).unwrap()["serverPassword"]["b.test"],
            marker
        );
        for (driver, body) in [
            ("antigravity", r#"{"apiKey":"fake-inline-0009"}"#),
            ("antigravity", r#"{"apiKey":1}"#),
            ("antigravity", r#"{"apiKey":null}"#),
            ("antigravity", r#"{"apiKey":["x"]}"#),
            ("antigravity", r#"{"serverPassword":""}"#),
            ("opencode", r#"{"apiKey":""}"#),
            ("opencode", r#"{"serverPassword":{"h\u00e9":""}}"#),
            ("opencode", r#"{"serverPassword":{"a":"","A":""}}"#),
            ("opencode", r#"{"serverPassword":{"a":1}}"#),
            ("opencode", r#"{"serverPassword":{"provider":"v"}}"#),
            ("codex", r#"{"apiKey":""}"#),
        ] {
            assert_eq!(config(driver, body, new), None, "{driver} {body}");
        }
    }

    #[test]
    fn driver_table_matches_node() {
        let recorded: Value =
            serde_json::from_str(&read(golden_dir().join("driver-config-fields.json"))).unwrap();
        let recorded = recorded.as_object().unwrap();
        assert_eq!(recorded.len(), DRIVER_PLAIN_CONFIG_FIELDS.len());
        for (driver, plain) in DRIVER_PLAIN_CONFIG_FIELDS {
            let node: Vec<&str> = recorded[driver]["plain"]
                .as_array()
                .unwrap()
                .iter()
                .map(|field| field.as_str().unwrap())
                .collect();
            assert_eq!(node, plain.to_vec(), "{driver}");
            let secret: Vec<&str> = recorded[driver]["secret"]
                .as_array()
                .unwrap()
                .iter()
                .map(|field| field.as_str().unwrap())
                .collect();
            let ported = DRIVER_SECRET_CONFIG_FIELDS
                .iter()
                .find(|(name, _)| *name == driver)
                .map_or(Vec::new(), |(_, fields)| fields.to_vec());
            assert_eq!(secret, ported, "{driver}");
        }
    }

    #[test]
    fn field_order_has_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        assert!(FIELD_ORDER.iter().all(|field| seen.insert(*field)));
    }

    #[test]
    fn answers_project_settings_overrides() {
        let overrides = |body: &str| {
            answer(&format!(
                r#"{{"projectSettingsFolded":true,"projectSettingsOverrides":{body}}}"#
            ))
            .map(|answer| serde_json::to_string(&answer["projectSettingsOverrides"]).unwrap())
        };
        // Known keys in `ProjectSettingsOverrides` order, decoded; unknown keys after, as written.
        assert_eq!(
            overrides(
                r#"{"p":{"z":{"b":[1,"x",null],"a":true},"responseStreamingMode":"token","branchNamePrefix":" f ","defaultThreadEnvMode":"local","providerInstances":{"codex":{}},"a":1}}"#
            )
            .as_deref(),
            Some(
                r#"{"p":{"defaultThreadEnvMode":"local","branchNamePrefix":"f","responseStreamingMode":"paragraph","providerInstances":{"codex":{}},"z":{"b":[1,"x",null],"a":true},"a":1}}"#
            )
        );
        assert_eq!(overrides(r#"{"p":{}}"#).as_deref(), Some(r#"{"p":{}}"#));
        // The file's legacy maps are answered as written: Node derives them only when it writes.
        let answered = answer(
            r#"{"projectSettingsFolded":true,"projectSettingsOverrides":{"p":{"defaultAutoPull":true}}}"#,
        )
        .unwrap();
        assert_eq!(answered["projectAutoPullOverrides"], serde_json::json!({}));
        for rejected in [
            // Ids `ProjectId` would trim or reject, and keys JavaScript reorders.
            r#"{" p":{}}"#,
            r#"{"":{}}"#,
            r#"{"1":{}}"#,
            r#"{"p":{"1":true}}"#,
            r#"{"p":{"__proto__":{}}}"#,
            // Unknown values serde may print differently from `JSON.stringify`.
            r#"{"p":{"future":1.5}}"#,
            r#"{"p":{"future":{"2":true}}}"#,
            // Values the decode rejects, or that `ForwardCompatibleOptional` would drop.
            r#"{"p":"x"}"#,
            r#"{"p":{"defaultThreadEnvMode":null}}"#,
            r#"{"p":{"worktreeSubmodules":"some"}}"#,
            r#"{"p":{"worktreeSubmodules":null}}"#,
            r#"{"p":{"responseStreamingMode":"word"}}"#,
            r#"{"p":{"textGenerationModelSelection":null}}"#,
            r#"{"p":{"defaultModelSelection":{"provider":"codex","model":"m"}}}"#,
            r#"{"p":{"defaultAutoPull":"yes"}}"#,
            r#"{"p":{"sidebarAutoSettleAfterDays":0}}"#,
            r#"{"p":{"speechProjectCustomWords":[{"term":"t","aliases":["T"]}]}}"#,
            r#"{"p":{"providerInstances":{" codex":{}}}}"#,
            r#"{"p":{"providerInstances":{"codex":{"enabled":1}}}}"#,
            r#"{"p":{"providerInstances":{"codex":{"enabled":true,"x":1}}}}"#,
            "[]",
        ] {
            assert_eq!(overrides(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn hands_back_what_it_cannot_promise() {
        let folded = |rest: &str| format!(r#"{{"projectSettingsFolded":true{rest}}}"#);
        assert!(answer(&folded("")).is_some());
        assert_eq!(answer(&format!("\u{feff}{}", folded(""))), None);
        assert_eq!(answer("{}"), None);
        assert_eq!(answer(r#"{"projectSettingsFolded":false}"#), None);
        assert_eq!(answer("[]"), None);
        assert_eq!(answer(""), None);
        for field in LEGACY_FIELDS {
            assert_eq!(
                answer(&folded(&format!(r#","{field}":{{}}"#))),
                None,
                "{field}"
            );
        }
        assert_eq!(answer(&folded(r#","__proto__":{}"#)), None);
        // A top-level key `ServerSettings` does not list may be a secret a newer Node added.
        assert_eq!(answer(&folded(r#","someFutureSetting":1"#)), None);
        assert_eq!(
            answer(&folded(r#","futureApiKey":"fake-future-0009""#)),
            None
        );
        let instance = |body: &str| {
            answer(&folded(&format!(
                r#","providerInstances":{{"x":{{"driver":"codex",{body}}}}}"#
            )))
        };
        assert!(instance(r#""enabled":false,"config":{"binaryPath":"/b"}"#).is_some());
        assert!(instance(r#""environment":[]"#).is_some());
        assert!(instance(r#""environment":[{"name":" X "}]"#).is_some());
        // A key the struct does not list may be a secret field a newer Node added.
        assert_eq!(
            instance(r#""environment":[{"name":" X ","extra":1}]"#),
            None
        );
        assert_eq!(instance(r#""futureEnvelopeKey":true"#), None);
        for environment in [
            r#"{}"#,
            r#"[1]"#,
            r#"[{}]"#,
            r#"[{"name":"1X"}]"#,
            r#"[{"name":"X-Y"}]"#,
            r#"[{"name":"X","value":1}]"#,
            r#"[{"name":"X","sensitive":"yes"}]"#,
            r#"[{"name":"X","valueRedacted":null}]"#,
            r#"[{"name":"X","secret":{"provider":"v"}}]"#,
            r#"[{"name":"X","secret":{"provider":"-v","reference":"r"}}]"#,
            r#"[{"name":"X","secret":{"provider":"v","reference":"a
b"}}]"#,
        ] {
            assert_eq!(
                instance(&format!(r#""environment":{environment}"#)),
                None,
                "{environment}"
            );
        }
        assert_eq!(
            instance(r#""inferenceServerId":" llama ""#).unwrap()["providerInstances"]["x"]["inferenceServerId"],
            "llama"
        );
        for id in [r#""""#, r#""1x""#, r#""a b""#, "1", "null"] {
            assert_eq!(
                instance(&format!(r#""inferenceServerId":{id}"#)),
                None,
                "{id}"
            );
        }
        // A plain config value serde would print differently goes to Node.
        assert_eq!(instance(r#""config":{"binaryPath":1.5}"#), None);
        assert_eq!(instance(r#""config":{"apiKey":"k"}"#), None);
        assert_eq!(instance(r#""config":"text""#), None);
        assert_eq!(instance(r#""displayName":"  ""#), None);
        assert_eq!(instance(r#""inference":"remote""#), None);
        assert_eq!(instance(r#""enabled":"yes""#), None);
        // A driver outside the table may hold any secret field: only a config-less one is kept.
        let other = |body: &str| {
            answer(&folded(&format!(
                r#","providerInstances":{{"x":{{"driver":"fx"{body}}}}}"#
            )))
        };
        assert!(other("").is_some());
        assert_eq!(other(r#","config":{}"#), None);
        // Keys and drivers that decode to another string.
        assert_eq!(
            answer(&folded(r#","providerInstances":{" x":{"driver":"codex"}}"#)),
            None
        );
        assert_eq!(
            answer(&folded(r#","providerInstances":{"x":{"driver":" codex"}}"#)),
            None
        );
    }

    #[test]
    fn hands_back_when_node_could_not_read_a_stored_environment_secret() {
        let file = r#"{"projectSettingsFolded":true,"providerInstances":{"codex":{"driver":"codex","enabled":true,"environment":[{"name":"FAKE_STORED","sensitive":true,"valueRedacted":true}]}}}"#;
        let secrets = tempfile::tempdir().unwrap();
        // Missing: Node reads "" and answers.
        let answered = answer_from_file(file, secrets.path(), SettingsClient::default()).unwrap();
        assert_eq!(
            answered["providerInstances"]["codex"]["environment"][0],
            serde_json::json!({ "name": "FAKE_STORED", "value": "", "sensitive": true, "valueRedacted": true })
        );
        // Readable: the stored value never reaches the answer.
        let name = "provider-env-Y29kZXg-RkFLRV9TVE9SRUQ.bin";
        std::fs::write(secrets.path().join(name), "fake-stored-env-0009").unwrap();
        let with_file = answer_from_file(file, secrets.path(), SettingsClient::default()).unwrap();
        assert_eq!(with_file, answered);
        assert!(!serde_json::to_string(&with_file).unwrap().contains("fake-"));
        // Unreadable (a folder): Node's `ServerSecretStore.get` fails, so Node answers.
        std::fs::remove_file(secrets.path().join(name)).unwrap();
        std::fs::create_dir(secrets.path().join(name)).unwrap();
        assert_eq!(
            answer_from_file(file, secrets.path(), SettingsClient::default()),
            None
        );
        // An unflagged sensitive value is never read from the store.
        let unflagged = file.replace(r#","valueRedacted":true"#, "");
        assert!(answer_from_file(&unflagged, secrets.path(), SettingsClient::default()).is_some());
    }

    #[test]
    fn hands_back_when_node_would_pick_a_text_generation_fallback() {
        let file = |policy: &str, instance: &str| {
            format!(
                r#"{{"projectSettingsFolded":true,"textGenerationFallback":"{policy}","providerInstances":{{"claudeAgent":{instance}}}}}"#
            )
        };
        let on = r#"{"driver":"claudeAgent","enabled":true}"#;
        let on_local = r#"{"driver":"claudeAgent","enabled":true,"inference":"local"}"#;
        let unknown = r#"{"driver":"claudeAgent"}"#;
        assert_eq!(answer(&file("any", on)), None);
        assert!(answer(&file("local", on)).is_some());
        assert_eq!(answer(&file("local", on_local)), None);
        assert!(answer(&file("none", on)).is_some());
        // Its default is the driver's, which only Node knows.
        assert_eq!(answer(&file("any", unknown)), None);
        // An enabled selection is kept whatever the policy.
        let selected = r#"{"projectSettingsFolded":true,"textGenerationFallback":"any","textGenerationModelSelection":{"instanceId":"claudeAgent","model":"m"},"providerInstances":{"claudeAgent":{"driver":"claudeAgent","enabled":true}}}"#;
        assert!(answer(selected).is_some());
    }

    #[test]
    fn reads_the_file_each_time_and_hands_back_without_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(get_settings(&path, false, SettingsClient::default()), None);
        std::fs::write(&path, r#"{"projectSettingsFolded":true}"#).unwrap();
        let first = get_settings(&path, false, SettingsClient::default()).unwrap();
        assert_eq!(get_settings(&path, true, SettingsClient::default()), None);
        std::fs::write(
            &path,
            r#"{"projectSettingsFolded":true,"defaultTheme":"x"}"#,
        )
        .unwrap();
        let second = get_settings(&path, false, SettingsClient::default()).unwrap();
        assert_ne!(first, second);
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(get_settings(&path, false, SettingsClient::default()), None);
    }
}
