#![allow(dead_code)]
//! `ServerSettings` (`packages/contracts/src/settings.ts`): `Schema.decode`, `Schema.encode` and
//! `DEFAULT_SERVER_SETTINGS`. `crate::server_settings` answers `server.getSettings` instead: it
//! redacts secrets, and leaves to Node what it does not follow.

pub mod patch;
pub mod schema;

use std::collections::HashSet;
use std::sync::LazyLock;

use ortres_shared::palette_search::nfc;
use serde_json::{Map, Value, json};

use schema::{Field, Presence, Schema, Struct, has_space, is_slug, longer_than};

const THREAD_ENV_MODES: Schema = Schema::Literals(&["local", "worktree"]);
const WORKTREE_SUBMODULES: Schema = Schema::Literals(&["recursive", "top-level", "none"]);
const RUNTIME_MODES: Schema = Schema::Literals(&[
    "approval-required",
    "auto-accept-edits",
    "auto",
    "full-access",
]);
const BRANCH_NAMING_MODES: Schema = Schema::Literals(&["static", "semantic", "custom"]);
const RESPONSE_STREAMING_MODES: Schema = Schema::Literals(&["turn", "paragraph"]);
const MERGE_METHODS: Schema = Schema::Literals(&["merge", "squash", "rebase", "fast-forward"]);
const IDLE_COMPACTION_MODES: Schema = Schema::Literals(&["onReturn", "beforeCacheExpires", "off"]);
const ACTIVITY_PROFILES: Schema = Schema::Literals(&["balanced", "performance", "battery-saver"]);
const POSITIVE_INT: Schema = Schema::Int(1, i64::MAX);
/// `SidebarAutoSettleAfterDays`.
const SETTLE_DAYS: Schema = Schema::Number(|days| (1.0..=90.0).contains(&days));
const TOKEN_PRICE: Schema = Schema::Number(|price| price >= 0.0);

fn required(name: &'static str, schema: Schema) -> Field {
    Field {
        name,
        presence: Presence::Required,
        schema,
    }
}

fn optional(name: &'static str, schema: Schema) -> Field {
    Field {
        name,
        presence: Presence::Optional,
        schema,
    }
}

pub(crate) fn defaulted(name: &'static str, default: impl Into<Value>, schema: Schema) -> Field {
    Field {
        name,
        presence: Presence::Default(default.into()),
        schema,
    }
}

pub(crate) fn flag(name: &'static str, default: bool) -> Field {
    defaulted(name, default, Schema::Boolean)
}

fn shape(fields: Vec<Field>) -> Struct {
    Struct {
        fields,
        open: false,
        check: |_| true,
    }
}

pub(crate) fn object(fields: Vec<Field>) -> Schema {
    Schema::Struct(shape(fields))
}

fn nullable(schema: Schema) -> Schema {
    Schema::Nullable(Box::new(schema))
}

pub(crate) fn array(item: Schema) -> Schema {
    Schema::Array(Box::new(item), |_| true)
}

fn record(key: Schema, item: Schema) -> Schema {
    Schema::Record(Box::new(key), Box::new(item))
}

pub(crate) fn text() -> Schema {
    Schema::Text(|_| true)
}

pub(crate) fn trimmed() -> Schema {
    Schema::Trimmed(|_| true)
}

/// `TrimmedNonEmptyString`, and the ids that add only a brand to it, such as `ProjectId`.
fn non_empty() -> Schema {
    Schema::Trimmed(|text| !text.is_empty())
}

/// `ProviderInstanceId`, `ProviderDriverKind` and `InferenceServerId`.
fn slug() -> Schema {
    Schema::Trimmed(|text| is_slug(text, 64, |c| c.is_ascii_alphabetic()))
}

/// `SecretProviderSlug`.
fn secret_provider_slug() -> Schema {
    Schema::Trimmed(|text| is_slug(text, 64, |c| c.is_ascii_alphanumeric()))
}

fn secret_reference() -> Schema {
    object(vec![
        required("provider", secret_provider_slug()),
        required(
            "reference",
            Schema::Trimmed(|text| {
                !text.is_empty() && !longer_than(text, 1024) && !text.contains(['\r', '\n'])
            }),
        ),
    ])
}

/// `SettingsSecretValue`.
fn secret_value() -> Schema {
    Schema::Union(vec![trimmed(), secret_reference()])
}

pub(crate) fn secret(name: &'static str) -> Field {
    defaulted(name, "", secret_value())
}

fn model_selection() -> Schema {
    let selections = || {
        array(object(vec![
            required("id", non_empty()),
            required("value", Schema::Union(vec![non_empty(), Schema::Boolean])),
        ]))
    };
    let options = Schema::Union(vec![
        selections(),
        Schema::LegacyOptions(Box::new(selections())),
    ]);
    Schema::ModelSelection(shape(vec![
        required("instanceId", slug()),
        required("model", non_empty()),
        optional("options", options),
    ]))
}

fn project_script() -> Schema {
    let icons = Schema::Literals(&["play", "test", "lint", "configure", "build", "debug"]);
    object(vec![
        required("id", non_empty()),
        required("name", non_empty()),
        required("command", non_empty()),
        required("icon", icons),
        required("runOnWorktreeCreate", Schema::Boolean),
        optional("runOnSettle", Schema::Boolean),
        optional("stopOnSettle", Schema::Boolean),
        optional("async", Schema::Boolean),
        optional("previewUrl", non_empty()),
        optional("autoOpenPreview", Schema::Boolean),
    ])
}

fn custom_words() -> Schema {
    let word = || Schema::Text(|text| !text.is_empty() && !longer_than(text, 50));
    let aliases = Schema::Array(Box::new(word()), |aliases| aliases.len() <= 8);
    let entry = object(vec![required("term", word()), required("aliases", aliases)]);
    Schema::Array(Box::new(entry), |entries| {
        let spellings = entries.iter().flat_map(|entry| {
            let aliases = entry["aliases"].as_array().into_iter().flatten();
            std::iter::once(&entry["term"]).chain(aliases)
        });
        let mut seen = HashSet::new();
        entries.len() <= 100
            && spellings.filter_map(Value::as_str).all(|spelling| {
                let key = nfc(ortres_shared::js_text::js_trim(spelling)).to_lowercase();
                !key.is_empty() && seen.insert(key)
            })
    })
}

/// `SpeechCustomWords`, whose decoded form is also its encoded one.
pub fn decode_custom_words(encoded: &Value) -> Option<Value> {
    static CUSTOM_WORDS: LazyLock<Schema> = LazyLock::new(custom_words);
    CUSTOM_WORDS.decode(encoded)
}

fn retention_days(minimum: i64) -> Schema {
    nullable(Schema::Int(minimum, 3650))
}

fn keep_when() -> Field {
    defaulted(
        "worktreeKeepWhen",
        "uncommitted-changes",
        Schema::Literals(&["any-local-files", "uncommitted-changes", "tracked-changes"]),
    )
}

fn worktree_cleanup() -> Schema {
    let rules = object(vec![
        keep_when(),
        required("worktreeAfterDays", retention_days(1)),
        defaulted("worktreeSettledAfterDays", Value::Null, retention_days(0)),
        required("worktreeOnMerge", Schema::Boolean),
        required("worktreeOnDelete", Schema::Boolean),
        required("worktreeUnchanged", Schema::Boolean),
    ]);
    nullable(Schema::Union(vec![
        object(vec![required("mode", Schema::Literals(&["off"]))]),
        object(vec![
            required("mode", Schema::Literals(&["custom"])),
            required("rules", rules),
        ]),
    ]))
}

fn storage_cleanup() -> Schema {
    object(vec![
        keep_when(),
        defaulted("worktreeAfterDays", Value::Null, retention_days(1)),
        defaulted("worktreeSettledAfterDays", Value::Null, retention_days(0)),
        flag("worktreeOnMerge", false),
        flag("worktreeOnDelete", false),
        flag("worktreeUnchanged", false),
        defaulted("browserArtifactsAfterDays", Value::Null, retention_days(1)),
        defaulted("logsAfterDays", Value::Null, retention_days(1)),
    ])
}

fn writing_style() -> Schema {
    let modes = Schema::Literals(&["repo_conventions", "conventional_commits", "custom"]);
    Schema::Union(vec![
        object(vec![
            defaulted("mode", "repo_conventions", modes),
            defaulted("customInstructions", "", trimmed()),
            flag("followChangeRequestTemplates", true),
        ]),
        Schema::LegacyWritingStyle,
    ])
}

/// `ProjectSettingsOverrides` with `keepUnknownOverrideKeys`.
fn project_settings_overrides() -> Schema {
    let instances = record(slug(), object(vec![optional("enabled", Schema::Boolean)]));
    Schema::Struct(Struct {
        fields: vec![
            optional("worktreeCleanup", worktree_cleanup()),
            optional("defaultModelSelection", nullable(model_selection())),
            optional("defaultRuntimeMode", RUNTIME_MODES),
            optional("defaultThreadEnvMode", THREAD_ENV_MODES),
            optional("newWorktreesStartFromOrigin", Schema::Boolean),
            Field {
                name: "worktreeSubmodules",
                presence: Presence::ForwardCompatible,
                schema: WORKTREE_SUBMODULES,
            },
            optional("defaultAutoPull", Schema::Boolean),
            optional("defaultProjectScripts", array(project_script())),
            optional("enableAgentBrowserAccess", Schema::Boolean),
            optional("enableAgentDeviceAccess", Schema::Boolean),
            optional("textGenerationModelSelection", model_selection()),
            optional("threadTitleInstructions", trimmed()),
            optional(
                "sourceControlWriterModelSelection",
                nullable(model_selection()),
            ),
            optional("reviewGuideModelSelection", nullable(model_selection())),
            optional("reviewGuideInstructions", trimmed()),
            optional("sourceControlWritingStyle", writing_style()),
            optional("removeAgentCreditsOnMerge", Schema::Boolean),
            optional("branchNamingMode", BRANCH_NAMING_MODES),
            optional("branchNamePrefix", trimmed()),
            optional("branchNameInstructions", trimmed()),
            optional("pullRequestMergeMethod", nullable(MERGE_METHODS)),
            optional("sidebarAutoSettleOnMerge", Schema::Boolean),
            optional("sidebarAutoSettleAfterDays", nullable(SETTLE_DAYS)),
            optional("sidebarAutoSettleKeepPullRequests", Schema::Boolean),
            optional("continueThreadsAfterServerUpdate", Schema::Boolean),
            optional("responseStreamingMode", RESPONSE_STREAMING_MODES),
            optional("speechProjectCustomWords", custom_words()),
            optional("providerInstances", instances),
        ],
        open: true,
        check: |_| true,
    })
}

/// `ConfiguredDeviceHostId`.
fn device_host_id() -> Schema {
    Schema::Trimmed(|id| is_slug(id, 128, |c| c.is_ascii_alphanumeric()) && id != "local")
}

fn device_hosts(host: Schema) -> Schema {
    Schema::Array(Box::new(host), |hosts| {
        let ids: HashSet<_> = hosts.iter().map(|host| host["id"].as_str()).collect();
        ids.len() == hosts.len()
    })
}

fn ssh_device_hosts() -> Schema {
    device_hosts(object(vec![
        defaulted("kind", "ssh", Schema::Literals(&["ssh"])),
        required("id", device_host_id()),
        required("label", non_empty()),
        required(
            "target",
            Schema::Trimmed(|text| !text.is_empty() && !text.starts_with('-') && !has_space(text)),
        ),
        optional("identityFile", non_empty()),
        optional("port", Schema::Int(1, 65_535)),
    ]))
}

fn eas_device_hosts() -> Schema {
    device_hosts(Schema::Struct(Struct {
        fields: vec![
            required("kind", Schema::Literals(&["eas"])),
            required("id", device_host_id()),
            required("label", non_empty()),
            optional("appId", non_empty()),
            secret("accessToken"),
            defaulted("maxSessionMinutes", 30, Schema::Int(1, 115)),
            defaulted("idleMinutes", 10, Schema::Int(1, 60)),
            defaulted("maxConcurrentSessions", 2, Schema::Int(1, 20)),
        ],
        open: false,
        check: |host| {
            let minutes = |name: &str| host.get(name).and_then(Value::as_i64);
            minutes("idleMinutes") < minutes("maxSessionMinutes")
        },
    }))
}

/// `/^https?:\/\/[^\s/]+\/?$/`.
fn is_gateway_origin(url: &str) -> bool {
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .map(|rest| rest.strip_suffix('/').unwrap_or(rest));
    host.is_some_and(|host| !host.is_empty() && !host.contains('/') && !has_space(host))
}

fn simlock_device_hosts() -> Schema {
    device_hosts(object(vec![
        required("kind", Schema::Literals(&["simlock"])),
        required("id", device_host_id()),
        required("label", non_empty()),
        required("gatewayUrl", Schema::Trimmed(is_gateway_origin)),
        secret("agentToken"),
        defaulted("maxLeases", 2, Schema::Int(1, 20)),
        defaulted("maxLeaseMinutes", 60, Schema::Int(5, 240)),
    ]))
}

/// `/^([01]\d|2[0-3]):[0-5]\d$/`.
fn is_time_of_day(text: &str) -> bool {
    let part = |text: &str, below: u8| {
        text.len() == 2
            && text.bytes().all(|byte| byte.is_ascii_digit())
            && text.parse::<u8>().is_ok_and(|value| value < below)
    };
    text.split_once(':')
        .is_some_and(|(hours, minutes)| part(hours, 24) && part(minutes, 60))
}

fn snooze_presets() -> Schema {
    let days = Schema::Literals(&[
        "today",
        "tomorrow",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ]);
    let preset = Schema::Union(vec![
        object(vec![
            required("kind", Schema::Literals(&["after"])),
            required("minutes", Schema::Int(1, 30 * 24 * 60)),
        ]),
        object(vec![
            required("kind", Schema::Literals(&["at"])),
            required("day", days),
            required("time", Schema::Text(is_time_of_day)),
        ]),
    ]);
    Schema::Array(Box::new(preset), |presets| presets.len() <= 8)
}

fn background_activity() -> Schema {
    let overrides = object(vec![
        optional("automaticGitFetchInterval", Schema::Duration),
        optional("providerHealthRefreshInterval", Schema::Duration),
        optional("hostPowerMonitorActiveInterval", Schema::Duration),
        optional("hostPowerMonitorIdleInterval", Schema::Duration),
        optional("pauseWhenHostLocked", Schema::Boolean),
        optional("pauseWhenHostLowPower", Schema::Boolean),
        optional("pauseWhenClientLowPower", Schema::Boolean),
        optional("pauseWhenOnBattery", Schema::Boolean),
    ]);
    let selections = Schema::Literals(&["balanced", "performance", "battery-saver", "custom"]);
    object(vec![
        defaulted("schemaVersion", 1, Schema::One),
        defaulted("profile", "balanced", selections),
        optional("baseProfile", ACTIVITY_PROFILES),
        defaulted("overrides", json!({}), overrides),
    ])
}

fn is_environment_name(text: &str) -> bool {
    !longer_than(text, 128)
        && text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn provider_instance() -> Schema {
    let variable = shape(vec![
        required("name", Schema::Trimmed(is_environment_name)),
        defaulted("value", "", text()),
        flag("sensitive", false),
        optional("valueRedacted", Schema::Boolean),
        optional("secret", secret_reference()),
    ]);
    let variable = Schema::EnvironmentVariable(variable, Box::new(secret_reference()));
    object(vec![
        required("driver", slug()),
        optional("displayName", non_empty()),
        optional("accentColor", non_empty()),
        optional("inference", Schema::Literals(&["local", "cloud"])),
        optional("inferenceServerId", slug()),
        optional("environment", array(variable)),
        optional("enabled", Schema::Boolean),
        optional("config", Schema::Unknown),
    ])
}

fn is_generator_url(text: &str) -> bool {
    !longer_than(text, 2048)
        && reqwest::Url::parse(text).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().unwrap_or_default().is_empty()
                && url.query().unwrap_or_default().is_empty()
                && url.fragment().unwrap_or_default().is_empty()
        })
}

fn inference_server() -> Schema {
    let levels = Schema::Literals(&["minimal", "low", "medium", "high", "xhigh", "max"]);
    object(vec![
        optional("displayName", non_empty()),
        required("baseUrl", non_empty()),
        secret("apiKey"),
        flag("enabled", true),
        optional("maxConcurrency", POSITIVE_INT),
        optional("fallbackServerId", slug()),
        optional(
            "watchdog",
            object(vec![optional("enabled", Schema::Boolean)]),
        ),
        optional("thinkingLevels", array(levels)),
    ])
}

/// `/^gpu:.+/`; the dot of JavaScript takes no line terminator.
fn is_gpu(text: &str) -> bool {
    !longer_than(text, 500)
        && text
            .strip_prefix("gpu:")
            .and_then(|device| device.chars().next())
            .is_some_and(|c| !matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
}

fn server_settings() -> Struct {
    let records = || json!({});
    let list = || json!([]);
    let favorites = array(object(vec![
        required("provider", slug()),
        required("model", non_empty()),
    ]));
    let model_preferences = record(
        slug(),
        object(vec![
            defaulted("hiddenModels", list(), array(text())),
            defaulted("modelOrder", list(), array(text())),
        ]),
    );
    let model_usage = array(object(vec![
        required("provider", slug()),
        required("model", non_empty()),
        required("count", POSITIVE_INT),
        required("lastUsedAt", Schema::Number(|_| true)),
    ]));
    let unload_timeouts = Schema::Literals(&[
        "never",
        "immediately",
        "min_2",
        "min_5",
        "min_10",
        "min_15",
        "hour_1",
    ]);
    let machine_kinds = Schema::Literals(&[
        "server",
        "cloud",
        "linux",
        "desktop",
        "laptop",
        "mac-mini",
        "mac-studio",
    ]);
    let short_text = || Schema::Text(|text| !longer_than(text, 64));
    let usage_limit_source = object(vec![
        required("kind", Schema::Literals(&["cliproxy", "http"])),
        optional("label", non_empty()),
        required("url", non_empty()),
        secret("managementKey"),
        flag("enabled", true),
    ]);
    let text_generator = object(vec![
        required("kind", Schema::Literals(&["openaiCompatible", "anthropic"])),
        optional("label", non_empty()),
        required("baseUrl", Schema::Trimmed(is_generator_url)),
        secret("apiKey"),
        flag("enabled", true),
    ]);
    let secret_provider = object(vec![
        required("kind", secret_provider_slug()),
        required("label", non_empty()),
        optional("config", Schema::Unknown),
    ]);
    let price = object(vec![
        required("inputCostPerMillionTokens", TOKEN_PRICE),
        required("outputCostPerMillionTokens", TOKEN_PRICE),
        optional("cacheReadCostPerMillionTokens", TOKEN_PRICE),
        optional("cacheWriteCostPerMillionTokens", TOKEN_PRICE),
    ]);
    let selectors = || {
        array(object(vec![
            optional("provider", non_empty()),
            required("model", non_empty()),
        ]))
    };
    let usage_model_filter = object(vec![
        optional("include", selectors()),
        optional("exclude", selectors()),
    ]);
    shape(vec![
        defaulted("favorites", Value::Null, nullable(favorites)),
        defaulted(
            "providerModelPreferences",
            Value::Null,
            nullable(model_preferences),
        ),
        defaulted("modelUsage", list(), model_usage),
        defaulted("worktreeCleanup", Value::Null, worktree_cleanup()),
        defaulted("storageCleanup", records(), storage_cleanup()),
        defaulted("worktreesDirectory", "", trimmed()),
        flag("fastWorktreeCheckout", false),
        defaulted("previousWorktreesDirectories", list(), array(trimmed())),
        defaulted(
            "responseStreamingMode",
            "paragraph",
            RESPONSE_STREAMING_MODES,
        ),
        flag("enableProviderUpdateChecks", true),
        flag("enableAgentHistoryImport", false),
        flag("continueThreadsAfterServerUpdate", false),
        flag("keepAwakeWhileAgentsWork", true),
        flag("requireConnectDeviceApproval", false),
        defaulted(
            "remoteTransportPolicy",
            "any",
            Schema::Literals(&["any", "private-e2ee-only"]),
        ),
        defaulted(
            "e2eeMode",
            "off",
            Schema::Literals(&["off", "prefer", "require"]),
        ),
        flag("enableAgentBrowserAccess", true),
        flag("enablePreviewTunnel", true),
        defaulted(
            "cloudSpeechCredentials",
            records(),
            object(vec![secret("openai"), secret("xai"), secret("openrouter")]),
        ),
        defaulted(
            "speechModelId",
            "handy-computer/parakeet-unified-en-0.6b-gguf",
            text(),
        ),
        defaulted(
            "speechAcceleration",
            "auto",
            Schema::Text(|text| matches!(text, "auto" | "cpu") || is_gpu(text)),
        ),
        defaulted("speechModelUnloadTimeout", "min_15", unload_timeouts),
        defaulted("speechProjectCustomWords", list(), custom_words()),
        defaulted(
            "speechPostProcessingModelSelection",
            Value::Null,
            nullable(model_selection()),
        ),
        defaulted(
            "projectAgentBrowserAccessOverrides",
            records(),
            record(non_empty(), Schema::Boolean),
        ),
        flag("defaultAutoPull", false),
        defaulted("defaultProjectScripts", list(), array(project_script())),
        defaulted(
            "projectScriptOverrides",
            records(),
            record(non_empty(), nullable(array(project_script()))),
        ),
        defaulted(
            "projectAutoPullOverrides",
            records(),
            record(non_empty(), Schema::Boolean),
        ),
        defaulted(
            "defaultModelSelection",
            Value::Null,
            nullable(model_selection()),
        ),
        defaulted(
            "fallbackModelSelection",
            Value::Null,
            nullable(model_selection()),
        ),
        defaulted("defaultRuntimeMode", "full-access", RUNTIME_MODES),
        defaulted(
            "projectSettingsOverrides",
            records(),
            record(non_empty(), project_settings_overrides()),
        ),
        flag("projectSettingsFolded", false),
        flag("enableAgentDeviceAccess", false),
        flag("enableDeviceSupport", false),
        flag("deviceOnboardingCompleted", false),
        defaulted("deviceHosts", list(), ssh_device_hosts()),
        defaulted("easDeviceHosts", list(), eas_device_hosts()),
        defaulted("simlockDeviceHosts", list(), simlock_device_hosts()),
        flag("simlockDeviceHostsEnabled", false),
        defaulted("sidebarAutoSettleAfterDays", 7, nullable(SETTLE_DAYS)),
        defaulted(
            "compactIdleThreads",
            false,
            Schema::Union(vec![Schema::Boolean, IDLE_COMPACTION_MODES]),
        ),
        optional("idleCompaction", IDLE_COMPACTION_MODES),
        flag("snoozeLimitedThreads", false),
        flag("autoResumeLimitedThreads", false),
        defaulted(
            "snoozePresets",
            json!([
                { "kind": "after", "minutes": 60 },
                { "kind": "after", "minutes": 180 },
                { "kind": "at", "day": "today", "time": "18:00" },
                { "kind": "at", "day": "tomorrow", "time": "09:00" },
                { "kind": "at", "day": "monday", "time": "09:00" },
            ]),
            snooze_presets(),
        ),
        defaulted("hiddenThreadTags", list(), Schema::KnownTexts),
        flag("hideTaggedThreads", false),
        flag("guestSharingEnabled", false),
        flag("linkedEnvironmentsEnabled", false),
        flag("workflowsEnabled", false),
        defaulted("workflowSkippedRunsKept", 500, Schema::Int(0, 10_000)),
        flag("promptSuggestionsEnabled", false),
        flag("sidebarAutoSettleKeepPullRequests", false),
        flag("sidebarAutoSettleOnMerge", true),
        defaulted("backgroundActivity", records(), background_activity()),
        defaulted("automaticGitFetchInterval", 30_000, Schema::Duration),
        defaulted("providerHealthRefreshInterval", 300_000, Schema::Duration),
        defaulted("backgroundActivityProfile", "balanced", ACTIVITY_PROFILES),
        defaulted("defaultTheme", "", short_text()),
        defaulted("defaultThemeSetAt", "", short_text()),
        defaulted(
            "defaultAppearance",
            "",
            Schema::Literals(&["", "light", "dark", "system"]),
        ),
        defaulted("defaultAppearanceSetAt", "", short_text()),
        defaulted(
            "environmentIcon",
            Value::Null,
            Schema::ForwardCompatibleNullable(Box::new(machine_kinds)),
        ),
        Field {
            name: "defaultThreadEnvMode",
            presence: Presence::OmittedWhenNull,
            schema: THREAD_ENV_MODES,
        },
        flag("newWorktreesStartFromOrigin", true),
        defaulted(
            "worktreeSubmodules",
            Value::Null,
            Schema::ForwardCompatibleNullable(Box::new(WORKTREE_SUBMODULES)),
        ),
        defaulted("addProjectBaseDirectory", "", trimmed()),
        flag("ghqCloneLayout", false),
        defaulted(
            "textGenerationModelSelection",
            json!({
                "instanceId": "codex",
                "model": "gpt-6-luna",
                "options": [{ "id": "reasoningEffort", "value": "low" }],
            }),
            model_selection(),
        ),
        flag("textGenerationModelSelectionExplicit", false),
        defaulted(
            "textGenerationFallback",
            "local",
            Schema::Literals(&["local", "any", "none"]),
        ),
        defaulted("threadTitleInstructions", "", trimmed()),
        defaulted("branchNamingMode", "static", BRANCH_NAMING_MODES),
        defaulted("branchNamePrefix", "ortres", trimmed()),
        defaulted("branchNameInstructions", "", trimmed()),
        flag("removeAgentCreditsOnMerge", false),
        defaulted("sourceControlWritingStyle", records(), writing_style()),
        defaulted(
            "sourceControlWriterModelSelection",
            Value::Null,
            nullable(model_selection()),
        ),
        flag("reviewGuidesEnabled", false),
        defaulted(
            "reviewGuideModelSelection",
            Value::Null,
            nullable(model_selection()),
        ),
        defaulted("reviewGuideInstructions", "", trimmed()),
        defaulted(
            "pullRequestMergeMethod",
            Value::Null,
            nullable(MERGE_METHODS),
        ),
        defaulted(
            "providerInstances",
            records(),
            record(slug(), provider_instance()),
        ),
        defaulted(
            "sourceControlHosts",
            records(),
            record(text(), record(text(), Schema::Unknown)),
        ),
        defaulted(
            "sourceControlAuthorizedRepositories",
            records(),
            record(text(), array(trimmed())),
        ),
        defaulted(
            "offeredSourceControlProviders",
            records(),
            record(text(), Schema::Boolean),
        ),
        defaulted(
            "usageLimitSources",
            records(),
            record(text(), usage_limit_source),
        ),
        defaulted(
            "inferenceServers",
            records(),
            record(slug(), inference_server()),
        ),
        defaulted("textGenerators", records(), record(slug(), text_generator)),
        defaulted(
            "secretProviders",
            records(),
            record(secret_provider_slug(), secret_provider),
        ),
        defaulted(
            "usageHistoryRetentionDays",
            92,
            Schema::Union(vec![POSITIVE_INT, Schema::Literals(&["unlimited"])]),
        ),
        defaulted("usagePriceOverrides", records(), record(non_empty(), price)),
        defaulted(
            "usageModelAliases",
            records(),
            record(non_empty(), non_empty()),
        ),
        Field {
            name: "usageModelFilter",
            presence: Presence::ForwardCompatible,
            schema: usage_model_filter,
        },
    ])
}

static SERVER_SETTINGS: LazyLock<Schema> = LazyLock::new(|| Schema::Struct(server_settings()));

static DEFAULTS: LazyLock<Value> =
    LazyLock::new(|| decode_server_settings(&Value::Object(Map::new())).unwrap_or_default());

/// `Schema.fromJsonString(Schema.NullOr(ModelSelection))`; null too for text it cannot read.
pub fn decode_model_selection_json(text: &str) -> Value {
    static SELECTION: LazyLock<Schema> = LazyLock::new(model_selection);
    let read = || SELECTION.decode(&ortres_shared::js_json::parse(text)?);
    read().unwrap_or(Value::Null)
}

/// `Schema.fromJsonString(Schema.Array(ProjectScript))`; none too for text it cannot read.
pub fn decode_project_scripts_json(text: &str) -> Vec<Value> {
    static SCRIPTS: LazyLock<Schema> = LazyLock::new(|| array(project_script()));
    let read = || SCRIPTS.decode(&ortres_shared::js_json::parse(text)?);
    match read() {
        Some(Value::Array(scripts)) => scripts,
        _ => Vec::new(),
    }
}

/// `Schema.decode(InferenceServerConfig)`.
pub fn decode_inference_server(encoded: &Value) -> Option<Value> {
    static SERVER: LazyLock<Schema> = LazyLock::new(inference_server);
    SERVER.decode(encoded)
}

/// `Schema.is(ProviderInstanceId)`, which the ids of model servers share.
pub fn is_instance_id(id: &str) -> bool {
    is_slug(id, 64, |c| c.is_ascii_alphabetic())
}

/// `ServerSettings.fields`.
pub fn server_settings_fields() -> &'static [Field] {
    SERVER_SETTINGS.fields()
}

/// `Schema.decodeUnknownOption(ServerSettings)`.
pub fn decode_server_settings(encoded: &Value) -> Option<Value> {
    SERVER_SETTINGS.decode(encoded)
}

/// `Schema.encodeOption(ServerSettings)`.
pub fn encode_server_settings(settings: &Value) -> Option<Value> {
    SERVER_SETTINGS.encode(settings)
}

/// `DEFAULT_SERVER_SETTINGS`.
pub fn default_server_settings() -> &'static Value {
    &DEFAULTS
}

#[cfg(test)]
#[path = "codec_tests.rs"]
mod codec_tests;
