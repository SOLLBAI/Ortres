#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! The JSON below is what the TypeScript answers, recorded by running its source.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

/// `listManageableSettings`: `[path, default]`, or `[path]` for a setting without a default.
const LISTED: &str = r##"[
["addProjectBaseDirectory",""],
["automaticGitFetchInterval",30000],
["autoResumeLimitedThreads",false],
["backgroundActivity.baseProfile"],
["backgroundActivity.overrides.automaticGitFetchInterval"],
["backgroundActivity.overrides.hostPowerMonitorActiveInterval"],
["backgroundActivity.overrides.hostPowerMonitorIdleInterval"],
["backgroundActivity.overrides.pauseWhenClientLowPower"],
["backgroundActivity.overrides.pauseWhenHostLocked"],
["backgroundActivity.overrides.pauseWhenHostLowPower"],
["backgroundActivity.overrides.pauseWhenOnBattery"],
["backgroundActivity.overrides.providerHealthRefreshInterval"],
["backgroundActivity.profile","balanced"],
["backgroundActivity.schemaVersion",1],
["backgroundActivityProfile","balanced"],
["branchNameInstructions",""],
["branchNamePrefix","ortres"],
["branchNamingMode","static"],
["cloudSpeechCredentials.openai",""],
["cloudSpeechCredentials.openrouter",""],
["cloudSpeechCredentials.xai",""],
["continueThreadsAfterServerUpdate",false],
["defaultAppearance",""],
["defaultAppearanceSetAt",""],
["defaultAutoPull",false],
["defaultModelSelection",null],
["defaultProjectScripts",[]],
["defaultRuntimeMode","full-access"],
["defaultTheme",""],
["defaultThemeSetAt",""],
["defaultThreadEnvMode"],
["deviceHosts",[]],
["deviceOnboardingCompleted",false],
["e2eeMode","off"],
["easDeviceHosts",[]],
["enableAgentBrowserAccess",true],
["enableAgentDeviceAccess",false],
["enableAgentHistoryImport",false],
["enableDeviceSupport",false],
["enablePreviewTunnel",true],
["enableProviderUpdateChecks",true],
["environmentIcon",null],
["fallbackModelSelection",null],
["fastWorktreeCheckout",false],
["favorites",null],
["ghqCloneLayout",false],
["guestSharingEnabled",false],
["hiddenThreadTags",[]],
["hideTaggedThreads",false],
["idleCompaction"],
["inferenceServers",{}],
["keepAwakeWhileAgentsWork",true],
["linkedEnvironmentsEnabled",false],
["modelUsage",[]],
["newWorktreesStartFromOrigin",true],
["offeredSourceControlProviders",{}],
["previousWorktreesDirectories",[]],
["projectSettingsFolded",false],
["promptSuggestionsEnabled",false],
["providerHealthRefreshInterval",300000],
["providerInstances",{}],
["providerModelPreferences",null],
["pullRequestMergeMethod",null],
["remoteTransportPolicy","any"],
["removeAgentCreditsOnMerge",false],
["requireConnectDeviceApproval",false],
["responseStreamingMode","paragraph"],
["reviewGuideInstructions",""],
["reviewGuideModelSelection",null],
["reviewGuidesEnabled",false],
["secretProviders",{}],
["sidebarAutoSettleAfterDays",7],
["sidebarAutoSettleKeepPullRequests",false],
["sidebarAutoSettleOnMerge",true],
["simlockDeviceHosts",[]],
["simlockDeviceHostsEnabled",false],
["snoozeLimitedThreads",false],
["snoozePresets",[{"kind":"after","minutes":60},{"kind":"after","minutes":180},{"kind":"at","day":"today","time":"18:00"},{"kind":"at","day":"tomorrow","time":"09:00"},{"kind":"at","day":"monday","time":"09:00"}]],
["sourceControlAuthorizedRepositories",{}],
["sourceControlHosts",{}],
["sourceControlWriterModelSelection",null],
["sourceControlWritingStyle.customInstructions",""],
["sourceControlWritingStyle.followChangeRequestTemplates",true],
["sourceControlWritingStyle.mode","repo_conventions"],
["speechAcceleration","auto"],
["speechModelId","handy-computer/parakeet-unified-en-0.6b-gguf"],
["speechModelUnloadTimeout","min_15"],
["speechPostProcessingModelSelection",null],
["speechProjectCustomWords",[]],
["storageCleanup.browserArtifactsAfterDays",null],
["storageCleanup.logsAfterDays",null],
["storageCleanup.worktreeAfterDays",null],
["storageCleanup.worktreeKeepWhen","uncommitted-changes"],
["storageCleanup.worktreeOnDelete",false],
["storageCleanup.worktreeOnMerge",false],
["storageCleanup.worktreeSettledAfterDays",null],
["storageCleanup.worktreeUnchanged",false],
["textGenerationFallback","local"],
["textGenerationModelSelection.instanceId","codex"],
["textGenerationModelSelection.model","gpt-6-luna"],
["textGenerationModelSelection.options",[{"id":"reasoningEffort","value":"low"}]],
["textGenerationModelSelectionExplicit",false],
["textGenerators",{}],
["threadTitleInstructions",""],
["usageHistoryRetentionDays",92],
["usageLimitSources",{}],
["usageModelAliases",{}],
["usageModelFilter"],
["usagePriceOverrides",{}],
["workflowsEnabled",false],
["workflowSkippedRunsKept",500],
["worktreeCleanup",null],
["worktreesDirectory",""],
["worktreeSubmodules",null]
]"##;

/// `[policy settings, maxRuntimeMode, reason or what a valid policy holds]`; `defaults` lists only
/// the settings that differ from the built-in ones.
const POLICIES: &str = r##"[
[{"a..b":{"value":1,"locked":true}},null,"\"a..b\" is not a settings path"],
[{"":{"value":1,"locked":true}},null,"\"\" is not a settings path"],
[{"notASetting":{"value":1,"locked":true}},null,"\"notASetting\" is not a setting this version can manage"],
[{"projectScriptOverrides":{"value":{},"locked":true}},null,"\"projectScriptOverrides\" is not a setting this version can manage"],
[{"compactIdleThreads":{"value":false,"locked":false}},null,"\"compactIdleThreads\" follows \"idleCompaction\"; manage \"idleCompaction\" instead"],
[{"storageCleanup.worktreeAfterDays":{"value":7,"locked":true}},null,"\"storageCleanup.worktreeAfterDays\" can be overridden by \"worktreeCleanup\"; lock \"worktreeCleanup\" too"],
[{"storageCleanup":{"value":{},"locked":true}},null,"\"storageCleanup\" can be overridden by \"worktreeCleanup\"; lock \"worktreeCleanup\" too"],
[{"storageCleanup.worktreeAfterDays":{"value":7,"locked":true},"worktreeCleanup":{"value":null,"locked":true}},null,{"defaults":{},"locked":["storageCleanup.worktreeAfterDays","worktreeCleanup"],"keeps":false}],
[{"providerInstances.codex.driver":{"value":"codex","locked":true}},null,"\"providerInstances.codex.driver\" is one field of a provider instance whose fields override each other; lock \"providerInstances.codex\" as a whole, or pin fields with limits.providers.instances"],
[{"defaultModelSelection.model":{"value":"m","locked":true}},null,"\"defaultModelSelection.model\" is inside a setting that can be empty; manage \"defaultModelSelection\" as a whole"],
[{"favorites.x":{"value":1,"locked":false}},null,"\"favorites.x\" is inside a setting that can be empty; manage \"favorites\" as a whole"],
[{"defaultRuntimeMode":{"value":"yolo","locked":true}},null,"a managed setting has a value of the wrong type"],
[{"storageCleanup.logsAfterDayz":{"value":30,"locked":true}},null,"\"storageCleanup.logsAfterDayz\" is not a setting this version can manage, or its value is invalid"],
[{"worktreesDirectory":{"value":" x ","locked":false}},null,"\"worktreesDirectory\" is not a setting this version can manage, or its value is invalid"],
[{"providerInstances":{"value":{"g":{"driver":"antigravity","config":{"apiKey":"k"}}},"locked":true}},null,"a managed setting holds a credential, which every user can read in the policy; deploy credentials another way"],
[{"providerInstances":{"value":{"g":{"driver":"codex","environment":[{"name":"A","value":"v","sensitive":true}]}},"locked":true}},null,"a managed setting holds a credential, which every user can read in the policy; deploy credentials another way"],
[{"providerInstances":{"value":{"g":{"driver":"codex","environment":[{"name":"A","value":"v","sensitive":false}]}},"locked":true}},null,{"defaults":{},"locked":["providerInstances"],"keeps":false}],
[{"cloudSpeechCredentials.openai":{"value":"k","locked":true}},null,"a managed setting holds a credential, which every user can read in the policy; deploy credentials another way"],
[{"providerInstances":{"value":{"c":{"driver":"codex"}},"locked":false}},null,"\"providerInstances\" adds entries users could not remove; lock it instead"],
[{"providerInstances.c":{"value":{"driver":"codex"},"locked":false}},null,"\"providerInstances.c\" adds entries users could not remove; lock it instead"],
[{"backgroundActivity.baseProfile":{"value":"performance","locked":false}},null,"\"backgroundActivity.baseProfile\" adds entries users could not remove; lock it instead"],
[{"idleCompaction":{"value":"off","locked":false}},null,{"defaults":{"idleCompaction":"off"},"locked":[],"keeps":true}],
[{"defaultRuntimeMode":{"value":"auto","locked":false}},"auto-accept-edits","\"defaultRuntimeMode\" is above \"limits.maxRuntimeMode\""],
[{"defaultRuntimeMode":{"value":"auto","locked":false}},"auto",{"defaults":{"defaultRuntimeMode":"auto"},"locked":[],"keeps":true}],
[{"providerInstances.c":{"value":{"driver":"codex"},"locked":true}},null,{"defaults":{},"locked":["providerInstances.c"],"keeps":false}],
[{"sourceControlHosts.github.hosts":{"value":["h"],"locked":true}},null,{"defaults":{},"locked":["sourceControlHosts.github.hosts"],"keeps":false}],
[{"defaultThreadEnvMode":{"value":null,"locked":true}},null,"\"defaultThreadEnvMode\" is not a setting this version can manage, or its value is invalid"],
[{"defaultThreadEnvMode":{"value":"worktree","locked":true}},null,{"defaults":{},"locked":["defaultThreadEnvMode"],"keeps":false}],
[{},null,{"defaults":{},"locked":[],"keeps":false}],
[{"automaticGitFetchInterval":{"value":1000,"locked":true},"backgroundActivity.overrides.pauseWhenOnBattery":{"value":true,"locked":false}},null,"\"backgroundActivity.overrides.pauseWhenOnBattery\" adds entries users could not remove; lock it instead"]
]"##;

/// `applyLocks`: `[policy settings, maxRuntimeMode, stored settings, result]`.
const LOCKED: &str = r##"[
[{"enableAgentBrowserAccess":{"value":false,"locked":true}},null,{"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","enableAgentBrowserAccess":true,"defaultAutoPull":true},"q":{"defaultAutoPull":true}}},{"enableAgentBrowserAccess":false,"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","defaultAutoPull":true,"enableAgentBrowserAccess":false},"q":{"defaultAutoPull":true}}}],
[{"idleCompaction":{"value":"beforeCacheExpires","locked":true}},null,{"idleCompaction":"off"},{"compactIdleThreads":true,"idleCompaction":"beforeCacheExpires"}],
[{},"auto-accept-edits",{"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","enableAgentBrowserAccess":true,"defaultAutoPull":true},"q":{"defaultAutoPull":true}}},{"defaultRuntimeMode":"auto-accept-edits","projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto-accept-edits","defaultAutoPull":true,"enableAgentBrowserAccess":true},"q":{"defaultAutoPull":true}}}],
[{},"auto-accept-edits",{"defaultRuntimeMode":"approval-required"},{"defaultRuntimeMode":"approval-required"}],
[{"defaultRuntimeMode":{"value":"approval-required","locked":true}},"auto-accept-edits",{"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","enableAgentBrowserAccess":true,"defaultAutoPull":true},"q":{"defaultAutoPull":true}}},{"defaultRuntimeMode":"approval-required","projectSettingsOverrides":{"p":{"defaultRuntimeMode":"approval-required","defaultAutoPull":true,"enableAgentBrowserAccess":true},"q":{"defaultAutoPull":true}}}],
[{"storageCleanup.logsAfterDays":{"value":30,"locked":true}},null,{"storageCleanup":{"logsAfterDays":3,"browserArtifactsAfterDays":4}},{"storageCleanup":{"worktreeKeepWhen":"uncommitted-changes","worktreeAfterDays":null,"worktreeSettledAfterDays":null,"worktreeOnMerge":false,"worktreeOnDelete":false,"worktreeUnchanged":false,"browserArtifactsAfterDays":4,"logsAfterDays":30}}],
[{"providerInstances":{"value":{"c":{"driver":"codex","enabled":false}},"locked":true}},null,{"providerInstances":{"d":{"driver":"codex"}}},{"providerInstances":{"c":{"driver":"codex","enabled":false}}}],
[{"defaultThreadEnvMode":{"value":"worktree","locked":true}},null,{"defaultThreadEnvMode":"local"},{"defaultThreadEnvMode":"worktree"}]
]"##;

/// `vetWrite`: `[policy settings, current, next, patch, verdict]`.
const WRITES: &str = r##"[
[{"enableAgentBrowserAccess":{"value":false,"locked":true}},{},{"enableAgentBrowserAccess":true},{"enableAgentBrowserAccess":true},{"locked":"enableAgentBrowserAccess"}],
[{"enableAgentBrowserAccess":{"value":false,"locked":true}},{},{"enableAgentBrowserAccess":false},{"enableAgentBrowserAccess":false},{"allowed":{}}],
[{"enableAgentBrowserAccess":{"value":false,"locked":true}},{},{"defaultAutoPull":true},{"defaultAutoPull":true},{"allowed":{"defaultAutoPull":true}}],
[{"enableAgentBrowserAccess":{"value":true,"locked":true}},{"enableAgentBrowserAccess":false},{"enableAgentBrowserAccess":false},{"enableAgentBrowserAccess":false},{"locked":"enableAgentBrowserAccess"}],
[{"enableAgentBrowserAccess":{"value":false,"locked":true}},{},{"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","enableAgentBrowserAccess":true,"defaultAutoPull":true},"q":{"defaultAutoPull":true}}},{"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","enableAgentBrowserAccess":true,"defaultAutoPull":true},"q":{"defaultAutoPull":true}}},{"locked":"enableAgentBrowserAccess"}],
[{"enableAgentBrowserAccess":{"value":true,"locked":true}},{},{"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","enableAgentBrowserAccess":true,"defaultAutoPull":true},"q":{"defaultAutoPull":true}}},{"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","enableAgentBrowserAccess":true,"defaultAutoPull":true},"q":{"defaultAutoPull":true}}},{"allowed":{"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","defaultAutoPull":true,"enableAgentBrowserAccess":true},"q":{"defaultAutoPull":true}}}}],
[{"enableAgentBrowserAccess":{"value":false,"locked":true}},{"projectSettingsOverrides":{"p":{"defaultRuntimeMode":"auto","enableAgentBrowserAccess":true,"defaultAutoPull":true},"q":{"defaultAutoPull":true}}},{"projectSettingsOverrides":{"q":{"defaultAutoPull":true}}},{},{"allowed":{"projectSettingsOverrides":{"q":{"defaultAutoPull":true}}}}],
[{"storageCleanup.logsAfterDays":{"value":30,"locked":true}},{},{"storageCleanup":{"logsAfterDays":5}},{"storageCleanup":{"logsAfterDays":5}},{"locked":"storageCleanup.logsAfterDays"}],
[{"storageCleanup.logsAfterDays":{"value":30,"locked":true}},{},{"storageCleanup":{"browserArtifactsAfterDays":5}},{"storageCleanup":{"browserArtifactsAfterDays":5}},{"allowed":{"storageCleanup":{"worktreeKeepWhen":"uncommitted-changes","worktreeAfterDays":null,"worktreeSettledAfterDays":null,"worktreeOnMerge":false,"worktreeOnDelete":false,"worktreeUnchanged":false,"browserArtifactsAfterDays":5,"logsAfterDays":null}}}],
[{"providerInstances":{"value":{"c":{"driver":"codex","enabled":false}},"locked":true}},{},{"providerInstances":{"c":{"driver":"codex","enabled":false}}},{"providerInstances":{"c":{"enabled":false}}},{"allowed":{}}],
[{"providerInstances":{"value":{"c":{"driver":"codex","enabled":false}},"locked":true}},{},{"providerInstances":{"c":{"driver":"codex","enabled":true}}},{},{"locked":"providerInstances"}],
[{"defaultThreadEnvMode":{"value":"worktree","locked":true}},{"defaultThreadEnvMode":"local"},{"defaultThreadEnvMode":"worktree"},{"defaultThreadEnvMode":"worktree"},{"allowed":{"defaultThreadEnvMode":"local"}}],
[{},{},{"defaultAutoPull":true},{},{"allowed":{"defaultAutoPull":true}}]
]"##;

/// `withDefaults`: `[policy settings, persisted, result]`.
const FILLED: &str = r##"[
[{"enableAgentBrowserAccess":{"value":false,"locked":false},"storageCleanup.logsAfterDays":{"value":9,"locked":false}},{"storageCleanup":{"worktreeOnMerge":true}},{"storageCleanup":{"worktreeOnMerge":true,"logsAfterDays":9},"enableAgentBrowserAccess":false}],
[{"enableAgentBrowserAccess":{"value":false,"locked":false}},{"enableAgentBrowserAccess":true},{"enableAgentBrowserAccess":true}],
[{"idleCompaction":{"value":"off","locked":false}},{"compactIdleThreads":true},{"compactIdleThreads":true}],
[{"idleCompaction":{"value":"off","locked":false}},{"compactIdleThreads":true,"idleCompaction":"onReturn"},{"compactIdleThreads":true,"idleCompaction":"onReturn"}],
[{"idleCompaction":{"value":"off","locked":false}},{},{"idleCompaction":"off"}],
[{"idleCompaction":{"value":"off","locked":false}},null,null],
[{"idleCompaction":{"value":"off","locked":false}},[1],[1]]
]"##;

/// `keepStored`: `[policy settings, stripped, settings, stored, result]`, with
/// `backgroundActivity` atomic.
const KEPT: &str = r##"[
[{"enableAgentBrowserAccess":{"value":false,"locked":false}},{},{"enableAgentBrowserAccess":false},{"enableAgentBrowserAccess":false},{"enableAgentBrowserAccess":false}],
[{"enableAgentBrowserAccess":{"value":false,"locked":false}},{},{"enableAgentBrowserAccess":false},{},{}],
[{"enableAgentBrowserAccess":{"value":false,"locked":false}},{"enableAgentBrowserAccess":true},{"enableAgentBrowserAccess":true},{"enableAgentBrowserAccess":false},{"enableAgentBrowserAccess":true}],
[{"storageCleanup.logsAfterDays":{"value":9,"locked":false}},{"x":1},{"storageCleanup":{"logsAfterDays":9}},{"storageCleanup":{"logsAfterDays":9,"worktreeOnMerge":true}},{"x":1,"storageCleanup":{"logsAfterDays":9}}],
[{"storageCleanup":{"value":{"logsAfterDays":9,"worktreeKeepWhen":"uncommitted-changes","worktreeAfterDays":null,"worktreeSettledAfterDays":null,"worktreeOnMerge":false,"worktreeOnDelete":false,"worktreeUnchanged":false,"browserArtifactsAfterDays":null},"locked":false}},{},{"storageCleanup":{"logsAfterDays":9}},{"storageCleanup":{"logsAfterDays":9,"worktreeOnMerge":true,"worktreeOnDelete":false}},{"storageCleanup":{"logsAfterDays":9,"worktreeOnDelete":false}}],
[{"backgroundActivity.profile":{"value":"custom","locked":false}},{},{"backgroundActivity":{"profile":"custom","overrides":{"pauseWhenOnBattery":true}}},{"backgroundActivity":{"schemaVersion":1,"profile":"custom","overrides":{"pauseWhenOnBattery":true}}},{"backgroundActivity":{"schemaVersion":1,"profile":"custom","overrides":{"pauseWhenOnBattery":true}}}],
[{"backgroundActivity.profile":{"value":"custom","locked":false}},{},{"backgroundActivity":{"profile":"custom"}},{"backgroundActivity":{"profile":"custom","overrides":{"pauseWhenOnBattery":true}}},{}],
[{"idleCompaction":{"value":"beforeCacheExpires","locked":false}},{},{"idleCompaction":"beforeCacheExpires","compactIdleThreads":true},{"compactIdleThreads":true},{"compactIdleThreads":true}]
]"##;

fn cases(recorded: &str) -> Vec<Vec<Value>> {
    let cases: Vec<Vec<Value>> = serde_json::from_str(recorded).unwrap();
    assert!(!cases.is_empty());
    cases
}

fn mode(value: &Value) -> Option<RuntimeMode> {
    match value.as_str() {
        Some("auto-accept-edits") => Some(RuntimeMode::AutoAcceptEdits),
        Some("auto") => Some(RuntimeMode::Auto),
        None => None,
        Some(other) => panic!("no such mode in the cases: {other}"),
    }
}

fn make(settings: &Value, max: Option<RuntimeMode>) -> Result<ManagedSettings, String> {
    make_managed_settings(settings.as_object().unwrap(), max)
}

fn decoded(encoded: &Value) -> Value {
    decode_server_settings(encoded).unwrap()
}

/// The settings that differ from the built-in defaults.
fn differences(settings: &Value) -> Value {
    let defaults = default_server_settings();
    settings
        .as_object()
        .unwrap()
        .iter()
        .filter(|(key, value)| defaults.get(*key) != Some(value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<Map<_, _>>()
        .into()
}

// ManagedPolicy.test.ts "lists only settings a policy can manage"
#[test]
fn lists_only_settings_a_policy_can_manage() {
    let listed = list_manageable_settings().unwrap();
    let rows: Vec<Vec<Value>> = listed
        .iter()
        .map(|(path, value)| {
            let path = Value::from(path.as_str());
            std::iter::once(path).chain(value.clone()).collect()
        })
        .collect();
    assert_eq!(rows, cases(LISTED));
    let has = |wanted: &str| listed.iter().any(|(path, _)| path == wanted);
    assert!(has("storageCleanup.logsAfterDays"));
    assert!(has("backgroundActivity.baseProfile"));
    assert!(has("backgroundActivity.overrides.pauseWhenOnBattery"));
    assert!(!has("backgroundActivity.overrides"));
    assert!(!has("projectSettingsOverrides"));
    assert!(!has("compactIdleThreads"));
    assert!(
        !listed
            .iter()
            .any(|(path, _)| path.starts_with("observability"))
    );
    for (path, value) in listed {
        if let Some(value) = value {
            let policy = json!({ path.as_str(): { "value": value, "locked": false } });
            assert!(make(&policy, None).is_ok(), "{path}");
        }
    }
}

#[test]
fn accepts_and_refuses_the_policies_the_typescript_does() {
    for case in cases(POLICIES) {
        let answer = match make(&case[0], mode(&case[1])) {
            Ok(managed) => json!({
                "defaults": differences(&managed.defaults),
                "locked": managed.locked_paths,
                "keeps": managed.keeps_stored(),
            }),
            Err(reason) => Value::from(reason),
        };
        assert_eq!(answer, case[2], "{case:?}");
    }
}

#[test]
fn lays_locks_and_the_runtime_mode_ceiling_over_settings() {
    for case in cases(LOCKED) {
        let managed = make(&case[0], mode(&case[1])).unwrap();
        let applied = managed.apply_locks(&decoded(&case[2])).unwrap();
        assert_eq!(differences(&applied), case[3], "{case:?}");
    }
}

#[test]
fn vets_writes_against_the_locks() {
    for case in cases(WRITES) {
        let managed = make(&case[0], None).unwrap();
        let verdict = managed
            .vet_write(&decoded(&case[1]), &decoded(&case[2]), &case[3])
            .unwrap();
        let answer = match verdict {
            SettingsWriteVerdict::Allowed { settings } => {
                json!({ "allowed": differences(&settings) })
            }
            SettingsWriteVerdict::Locked { path } => json!({ "locked": path }),
        };
        assert_eq!(answer, case[4], "{case:?}");
    }
}

#[test]
fn fills_policy_defaults_into_a_settings_file() {
    for case in cases(FILLED) {
        let managed = make(&case[0], None).unwrap();
        assert_eq!(managed.with_defaults(&case[1]), case[2], "{case:?}");
    }
}

#[test]
fn keeps_stored_choices_that_equal_a_policy_default() {
    let is_atomic = |key: &str| key == "backgroundActivity";
    for case in cases(KEPT) {
        let managed = make(&case[0], None).unwrap();
        let kept = managed
            .keep_stored(&case[1], &decoded(&case[2]), &case[3], &is_atomic)
            .unwrap();
        assert_eq!(kept, case[4], "{case:?}");
    }
}

#[test]
fn unmanaged_settings_change_nothing() {
    let managed = unmanaged_settings();
    let settings = decoded(&json!({ "defaultAutoPull": true }));
    assert_eq!(&managed.defaults, default_server_settings());
    assert_eq!(managed.with_defaults(&json!({ "a": 1 })), json!({ "a": 1 }));
    assert_eq!(managed.apply_locks(&settings), Ok(settings.clone()));
    assert_eq!(
        managed.vet_write(&managed.defaults, &settings, &json!({})),
        Ok(SettingsWriteVerdict::Allowed {
            settings: settings.clone()
        })
    );
    assert!(!managed.keeps_stored());
}

#[test]
fn refuses_to_lock_over_settings_it_cannot_encode() {
    let policy = json!({ "defaultAutoPull": { "value": true, "locked": true } });
    let managed = make(&policy, None).unwrap();
    assert_eq!(
        managed.apply_locks(&json!({})),
        Err(NOT_SERVER_SETTINGS.to_string())
    );
}
