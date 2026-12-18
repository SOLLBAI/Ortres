//! `server.getSettings` (apps/server/src/ws.ts) for settings that hold no secret.
//!
//! Node answers with `redactServerSettingsForClient(getMaterializedSettings, settingsClient)`
//! (apps/server/src/serverSettings.ts). This port answers only when that pipeline provably
//! has nothing to redact, materialize, migrate or lock, so the answer is the same for every
//! `SettingsClient`; anything else goes back to Node:
//!
//! - an administrator's policy (`managed.withDefaults`, `applyLocks`, `applyLimits`);
//! - a file that is missing, unreadable, not UTF-8, starts with a BOM, or that
//!   `decodeSettingsFile` rejects (Node then answers with fallback defaults and logs);
//! - any secret-bearing field (`SECRET_BEARING_FIELDS`), whose decode decides what is a secret;
//! - the legacy `providers`, `bitbucket` and `github` blocks, which `loadSettingsFromDisk`
//!   migrates and writes back;
//! - `projectSettingsFolded` not `true`, where Node may fold `projection_projects` rows and
//!   write the file;
//! - a provider instance with an `environment`, an `inferenceServerId`, or a `config` key the
//!   driver's settings schema does not list as a plain field (`DRIVER_PLAIN_CONFIG_FIELDS`);
//! - a text generation selection `resolveTextGenerationProvider` would replace.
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
/// Node. `providerInstances` is decoded here, under the narrower rules of `provider_instances`.
const SECRET_BEARING_FIELDS: [&str; 10] = [
    "cloudSpeechCredentials",
    "deviceHosts",
    "easDeviceHosts",
    "simlockDeviceHosts",
    "sourceControlHosts",
    "usageLimitSources",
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

/// Node's `server.getSettings` answer for the settings file at `path`, or `None` for Node to
/// answer. `managed_policy` says an administrator's policy applies.
pub fn get_settings(path: &Path, managed_policy: bool) -> Option<Value> {
    if managed_policy {
        return None;
    }
    // A missing file reads as the defaults, which are not folded: Node may fold and write.
    let raw = std::fs::read(path).ok()?;
    answer_from_file(&String::from_utf8(raw).ok()?)
}

/// The answer for this settings file text, the same for every `SettingsClient`.
pub fn answer_from_file(text: &str) -> Option<Value> {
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
        Some(value) => provider_instances(value)?,
    };
    fields.insert(
        "providerInstances".to_owned(),
        Value::Object(fold_enabled_flags(instances)),
    );
    for (name, value) in secret_bearing_defaults() {
        fields.insert(name.to_owned(), value);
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
fn provider_instances(value: &Value) -> Option<Map<String, Value>> {
    let mut out = Map::new();
    for (key, entry) in value.as_object()? {
        if provider_instance_id(&Value::String(key.clone()))? != *key {
            return None;
        }
        out.insert(key.clone(), provider_instance(entry)?);
    }
    Some(out)
}

/// One `ProviderInstanceConfig`, encoded in its field order; unknown keys are dropped.
fn provider_instance(value: &Value) -> Option<Value> {
    let entry = value.as_object()?;
    if entry.contains_key("environment") || entry.contains_key("inferenceServerId") {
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
            let input = answer_from_file(&fixture_text(fixture, false));
            expect(fixture, "settings.json", &expectation["input"], &input);
            // Node answered from the file as it left it; compare with that file.
            let after = answer_from_file(&fixture_text(fixture, true));
            expect(
                fixture,
                "settings.after.json",
                &expectation["after"],
                &after,
            );
            if let Some(after) = after {
                let rust_text = serde_json::to_string(&after).unwrap();
                for golden in node {
                    // Byte for byte with what Node sent, for every SettingsClient.
                    assert_eq!(
                        rust_text, golden.value_text,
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
                    answer_from_file(&fixture_text(fixture, false)),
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
        assert!(answer_from_file(&folded("")).is_some());
        assert_eq!(answer_from_file(&format!("\u{feff}{}", folded(""))), None);
        assert_eq!(answer_from_file("{}"), None);
        assert_eq!(answer_from_file(r#"{"projectSettingsFolded":false}"#), None);
        assert_eq!(answer_from_file("[]"), None);
        assert_eq!(answer_from_file(""), None);
        for field in SECRET_BEARING_FIELDS.iter().chain(LEGACY_FIELDS.iter()) {
            assert_eq!(
                answer_from_file(&folded(&format!(r#","{field}":{{}}"#))),
                None,
                "{field}"
            );
        }
        assert_eq!(answer_from_file(&folded(r#","__proto__":{}"#)), None);
        let instance = |body: &str| {
            answer_from_file(&folded(&format!(
                r#","providerInstances":{{"x":{{"driver":"codex",{body}}}}}"#
            )))
        };
        assert!(instance(r#""enabled":false,"config":{"binaryPath":"/b"}"#).is_some());
        assert_eq!(instance(r#""environment":[]"#), None);
        assert_eq!(instance(r#""inferenceServerId":"llama""#), None);
        assert_eq!(instance(r#""config":{"apiKey":"k"}"#), None);
        assert_eq!(instance(r#""config":"text""#), None);
        assert_eq!(instance(r#""displayName":"  ""#), None);
        assert_eq!(instance(r#""inference":"remote""#), None);
        assert_eq!(instance(r#""enabled":"yes""#), None);
        // A driver outside the table may hold any secret field: only a config-less one is kept.
        let other = |body: &str| {
            answer_from_file(&folded(&format!(
                r#","providerInstances":{{"x":{{"driver":"fx"{body}}}}}"#
            )))
        };
        assert!(other("").is_some());
        assert_eq!(other(r#","config":{}"#), None);
        // Keys and drivers that decode to another string.
        assert_eq!(
            answer_from_file(&folded(r#","providerInstances":{" x":{"driver":"codex"}}"#)),
            None
        );
        assert_eq!(
            answer_from_file(&folded(r#","providerInstances":{"x":{"driver":" codex"}}"#)),
            None
        );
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
        assert_eq!(answer_from_file(&file("any", on)), None);
        assert!(answer_from_file(&file("local", on)).is_some());
        assert_eq!(answer_from_file(&file("local", on_local)), None);
        assert!(answer_from_file(&file("none", on)).is_some());
        // Its default is the driver's, which only Node knows.
        assert_eq!(answer_from_file(&file("any", unknown)), None);
        // An enabled selection is kept whatever the policy.
        let selected = r#"{"projectSettingsFolded":true,"textGenerationFallback":"any","textGenerationModelSelection":{"instanceId":"claudeAgent","model":"m"},"providerInstances":{"claudeAgent":{"driver":"claudeAgent","enabled":true}}}"#;
        assert!(answer_from_file(selected).is_some());
    }

    #[test]
    fn reads_the_file_each_time_and_hands_back_without_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(get_settings(&path, false), None);
        std::fs::write(&path, r#"{"projectSettingsFolded":true}"#).unwrap();
        let first = get_settings(&path, false).unwrap();
        assert_eq!(get_settings(&path, true), None);
        std::fs::write(
            &path,
            r#"{"projectSettingsFolded":true,"defaultTheme":"x"}"#,
        )
        .unwrap();
        let second = get_settings(&path, false).unwrap();
        assert_ne!(first, second);
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(get_settings(&path, false), None);
    }
}
