//! `server.getSettings` (apps/server/src/ws.ts).
//!
//! Node answers with `redactServerSettingsForClient(getMaterializedSettings, settingsClient)`
//! (apps/server/src/serverSettings.ts). This port answers only when it can follow that pipeline
//! exactly for the connection's `SettingsClient` ([`SettingsClient::from_query`], ws.ts
//! `readSettingsClient`); anything else goes back to Node:
//!
//! - an administrator's policy (`managed.withDefaults`, `applyLocks`, `applyLimits`);
//! - a file that is missing, unreadable, not UTF-8, starts with a BOM, or that
//!   `decodeSettingsFile` rejects (Node then answers with fallback defaults and logs);
//! - any secret-bearing field (`SECRET_BEARING_FIELDS`), whose decode decides what is a secret;
//! - the legacy `providers`, `bitbucket` and `github` blocks, which `loadSettingsFromDisk`
//!   migrates and writes back;
//! - `projectSettingsFolded` not `true`, where Node may fold `projection_projects` rows and
//!   write the file;
//! - a provider instance with an `inferenceServerId`, or a `config` key the driver's settings
//!   schema does not list as a plain field (`DRIVER_PLAIN_CONFIG_FIELDS`);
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
//! The file is read on every request, so a hand edit or a `server.updateSettings` that Node
//! wrote is seen at once; Node's cache follows the same file through its watcher.

use crate::settings_models::decode_model_fields;
use crate::settings_nested::decode_nested_fields;
use crate::settings_plain::{decode_plain_fields, provider_instance_id, trimmed_non_empty};
use serde_json::{Map, Value};
use std::path::Path;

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

/// Fields `mapSettingsSecrets` (apps/server/src/settingsSecrets.ts) walks, plus
/// `projectSettingsOverrides`, whose unknown keys round-trip. A file holding any of them goes to
/// Node. `providerInstances`, `cloudSpeechCredentials` and `usageLimitSources` are decoded here,
/// under the narrower rules of `provider_instances`, `cloud_speech_credentials` and
/// `usage_limit_sources`.
const SECRET_BEARING_FIELDS: [&str; 8] = [
    "deviceHosts",
    "easDeviceHosts",
    "simlockDeviceHosts",
    "sourceControlHosts",
    "inferenceServers",
    "textGenerators",
    "secretProviders",
    "projectSettingsOverrides",
];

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

/// Node's `server.getSettings` answer for the settings file at `path`, or `None` for Node to
/// answer. `managed_policy` says an administrator's policy applies.
pub fn get_settings(path: &Path, managed_policy: bool, client: SettingsClient) -> Option<Value> {
    if managed_policy {
        return None;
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
    if file.contains_key("__proto__")
        || SECRET_BEARING_FIELDS
            .iter()
            .chain(LEGACY_FIELDS.iter())
            .any(|field| file.contains_key(*field))
    {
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
        Some(value) => provider_instances(value, secrets_dir)?,
    };
    fields.insert(
        "providerInstances".to_owned(),
        Value::Object(fold_enabled_flags(instances)),
    );
    for (name, value) in secret_bearing_defaults() {
        fields.insert(name.to_owned(), value);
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

/// The decoding defaults of the fields in `SECRET_BEARING_FIELDS`.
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

/// `Schema.Record(ProviderInstanceId, ProviderInstanceConfig)`, for instances that carry no
/// secret. Keys that decode to another string go to Node.
fn provider_instances(value: &Value, secrets_dir: &Path) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for (key, entry) in value.as_object()? {
        if provider_instance_id(&Value::String(key.clone()))? != *key {
            return None;
        }
        out.insert(key.clone(), provider_instance(key, entry, secrets_dir)?);
    }
    Some(out)
}

/// One `ProviderInstanceConfig`, encoded in its field order; unknown keys are dropped.
fn provider_instance(instance_id: &str, value: &Value, secrets_dir: &Path) -> Option<Value> {
    let entry = value.as_object()?;
    if entry.contains_key("inferenceServerId") {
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
        if !config
            .as_object()?
            .keys()
            .all(|key| plain.contains(&key.as_str()))
        {
            return None;
        }
        out.insert("config".to_owned(), config.clone());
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

/// `SecretReference`, encoded as `{ provider, reference }` (unknown keys dropped).
fn secret_reference(value: &Value) -> Option<Value> {
    let entry = value.as_object()?;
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
/// - each source encoded as `{ kind, label?, url, managementKey, enabled }` (unknown keys
///   dropped; `label` and `url` trimmed; `managementKey` defaults to `""`, `enabled` to `true`);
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

/// `foldProviderInstanceEnabledFlags`: a boolean `config.enabled` moves to the instance, and
/// either flag at `false` wins.
fn fold_enabled_flags(instances: Map<String, Value>) -> Map<String, Value> {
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
    // `textGenerators` is empty here, and an unconfigured instance is off
    // (`DEFAULT_ENABLED_DEFAULT_INSTANCES` is empty).
    if let Some(instance) = instances.get(selection)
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
    // `inferenceServerId` is never set here, so only the manual mark makes an instance local.
    let is_local = |id: &str| {
        instances
            .get(id)
            .and_then(|instance| instance.get("inference"))
            .and_then(Value::as_str)
            == Some("local")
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
            r#"{"c":"cliproxy"}"#,
            r#"[]"#,
        ] {
            assert_eq!(sources(rejected, both), None, "{rejected}");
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
        let reference = r#"{"provider":"vault","reference":" op://Fake/x ","extra":1}"#;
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
            r#"{"openai":1}"#,
            r#"{"openai":null}"#,
            "[]",
            "null",
        ] {
            assert_eq!(speech(credentials, new_client), None, "{credentials}");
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
        }
    }

    #[test]
    fn field_order_has_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        assert!(FIELD_ORDER.iter().all(|field| seen.insert(*field)));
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
        for field in SECRET_BEARING_FIELDS.iter().chain(LEGACY_FIELDS.iter()) {
            assert_eq!(
                answer(&folded(&format!(r#","{field}":{{}}"#))),
                None,
                "{field}"
            );
        }
        assert_eq!(answer(&folded(r#","__proto__":{}"#)), None);
        let instance = |body: &str| {
            answer(&folded(&format!(
                r#","providerInstances":{{"x":{{"driver":"codex",{body}}}}}"#
            )))
        };
        assert!(instance(r#""enabled":false,"config":{"binaryPath":"/b"}"#).is_some());
        assert!(instance(r#""environment":[]"#).is_some());
        assert!(instance(r#""environment":[{"name":" X ","extra":1}]"#).is_some());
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
        assert_eq!(instance(r#""inferenceServerId":"llama""#), None);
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
