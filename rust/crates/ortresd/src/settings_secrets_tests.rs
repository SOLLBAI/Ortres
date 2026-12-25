#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! The JSON below is what the TypeScript answers, recorded by running its source.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::server_settings_codec::{decode_server_settings, encode_server_settings};

/// Encoded settings with a secret in every kind of slot.
const SETTINGS: &str = r##"{"favorites":null,"providerModelPreferences":null,"modelUsage":[],"worktreeCleanup":null,"storageCleanup":{"worktreeKeepWhen":"uncommitted-changes","worktreeAfterDays":null,"worktreeSettledAfterDays":null,"worktreeOnMerge":false,"worktreeOnDelete":false,"worktreeUnchanged":false,"browserArtifactsAfterDays":null,"logsAfterDays":null},"worktreesDirectory":"","fastWorktreeCheckout":false,"previousWorktreesDirectories":[],"responseStreamingMode":"paragraph","enableProviderUpdateChecks":true,"enableAgentHistoryImport":false,"continueThreadsAfterServerUpdate":false,"keepAwakeWhileAgentsWork":true,"requireConnectDeviceApproval":false,"remoteTransportPolicy":"any","e2eeMode":"off","enableAgentBrowserAccess":true,"enablePreviewTunnel":true,"cloudSpeechCredentials":{"openai":"k7","xai":"","openrouter":""},"speechModelId":"handy-computer/parakeet-unified-en-0.6b-gguf","speechAcceleration":"auto","speechModelUnloadTimeout":"min_15","speechProjectCustomWords":[],"speechPostProcessingModelSelection":null,"projectAgentBrowserAccessOverrides":{},"defaultAutoPull":false,"defaultProjectScripts":[],"projectScriptOverrides":{},"projectAutoPullOverrides":{},"defaultModelSelection":null,"fallbackModelSelection":null,"defaultRuntimeMode":"full-access","projectSettingsOverrides":{},"projectSettingsFolded":false,"enableAgentDeviceAccess":false,"enableDeviceSupport":false,"deviceOnboardingCompleted":false,"deviceHosts":[],"easDeviceHosts":[{"kind":"eas","id":"e","label":"E","accessToken":"k5","maxSessionMinutes":30,"idleMinutes":10,"maxConcurrentSessions":2}],"simlockDeviceHosts":[{"kind":"simlock","id":"s","label":"S","gatewayUrl":"https://g:1","agentToken":"k6","maxLeases":2,"maxLeaseMinutes":60}],"simlockDeviceHostsEnabled":false,"sidebarAutoSettleAfterDays":7,"compactIdleThreads":false,"snoozeLimitedThreads":false,"autoResumeLimitedThreads":false,"snoozePresets":[{"kind":"after","minutes":60},{"kind":"after","minutes":180},{"kind":"at","day":"today","time":"18:00"},{"kind":"at","day":"tomorrow","time":"09:00"},{"kind":"at","day":"monday","time":"09:00"}],"hiddenThreadTags":[],"hideTaggedThreads":false,"guestSharingEnabled":false,"linkedEnvironmentsEnabled":false,"workflowsEnabled":false,"workflowSkippedRunsKept":500,"promptSuggestionsEnabled":false,"sidebarAutoSettleKeepPullRequests":false,"sidebarAutoSettleOnMerge":true,"backgroundActivity":{"schemaVersion":1,"profile":"balanced","overrides":{}},"automaticGitFetchInterval":30000,"providerHealthRefreshInterval":300000,"backgroundActivityProfile":"balanced","defaultTheme":"","defaultThemeSetAt":"","defaultAppearance":"","defaultAppearanceSetAt":"","environmentIcon":null,"newWorktreesStartFromOrigin":true,"worktreeSubmodules":null,"addProjectBaseDirectory":"","ghqCloneLayout":false,"textGenerationModelSelection":{"instanceId":"codex","model":"gpt-6-luna","options":[{"id":"reasoningEffort","value":"low"}]},"textGenerationModelSelectionExplicit":false,"textGenerationFallback":"local","threadTitleInstructions":"","branchNamingMode":"static","branchNamePrefix":"ortres","branchNameInstructions":"","removeAgentCreditsOnMerge":false,"sourceControlWritingStyle":{"mode":"repo_conventions","customInstructions":"","followChangeRequestTemplates":true},"sourceControlWriterModelSelection":null,"reviewGuidesEnabled":false,"reviewGuideModelSelection":null,"reviewGuideInstructions":"","pullRequestMergeMethod":null,"providerInstances":{"gem":{"driver":"antigravity","config":{"apiKey":"k1"}},"oc":{"driver":"opencode","config":{"serverPassword":{"provider":"op","reference":"op://a/b"}}},"oc2":{"driver":"opencode","config":{"serverPassword":"••••••"}},"cx":{"driver":"codex","environment":[{"name":"A","value":"v","sensitive":true},{"name":"B","value":"","sensitive":true,"valueRedacted":true},{"name":"C","value":"","sensitive":true,"secret":{"provider":"op","reference":"op://a/b"}}],"config":{"apiKey":"x"}}},"sourceControlHosts":{"github":{"tokens":{" GitHub.com ":"t1","b":{"provider":"op","reference":"op://a/b"}},"hosts":["x"]},"gitcafe":{"token":"t2"},"other":{"token":"no"}},"sourceControlAuthorizedRepositories":{},"offeredSourceControlProviders":{},"usageLimitSources":{"u 1":{"kind":"http","url":"u","managementKey":"k2","enabled":true}},"inferenceServers":{"s":{"baseUrl":"u","apiKey":"k3","enabled":true}},"textGenerators":{"g":{"kind":"anthropic","baseUrl":"https://x","apiKey":"k4","enabled":true}},"secretProviders":{},"usageHistoryRetentionDays":92,"usagePriceOverrides":{},"usageModelAliases":{}}"##;

/// Each `SettingsSecret` in the order the TypeScript visits them.
const SLOTS: &str = r##"[
{"secretName":"provider-config-Z2Vt-YW50aWdyYXZpdHk-YXBpS2V5","kind":"field","value":"k1","redacted":false,"sensitive":true},
{"secretName":"provider-config-b2My-b3BlbmNvZGU-c2VydmVyUGFzc3dvcmQ","kind":"field","value":"••••••","redacted":true,"sensitive":true},
{"secretName":"provider-env-Y3g-QQ","kind":"environment","value":"v","redacted":false,"sensitive":true,"providerInstanceId":"cx","environmentVariable":"A"},
{"secretName":"provider-env-Y3g-Qg","kind":"environment","value":"","redacted":true,"sensitive":true,"providerInstanceId":"cx","environmentVariable":"B"},
{"secretName":"provider-env-Y3g-Qw","kind":"environment","value":"","redacted":false,"sensitive":true,"providerInstanceId":"cx","environmentVariable":"C"},
{"secretName":"source-control-Z2l0aHVi-dG9rZW5z-Z2l0aHViLmNvbQ","kind":"field","value":"t1","redacted":false,"sensitive":true},
{"secretName":"source-control-Z2l0Y2FmZQ-dG9rZW4","kind":"field","value":"t2","redacted":false,"sensitive":true},
{"secretName":"usage-limit-source-dSAx","kind":"field","value":"k2","redacted":false,"sensitive":true},
{"secretName":"inference-server-cw-YXBpS2V5","kind":"field","value":"k3","redacted":false,"sensitive":true},
{"secretName":"text-generator-Zw-YXBpS2V5","kind":"field","value":"k4","redacted":false,"sensitive":true},
{"secretName":"device-host-ZQ-YWNjZXNzVG9rZW4","kind":"field","value":"k5","redacted":false,"sensitive":true},
{"secretName":"simlock-device-host-cw-YWdlbnRUb2tlbg","kind":"field","value":"k6","redacted":false,"sensitive":true},
{"secretName":"voice-cloud-openai","kind":"field","value":"k7","redacted":false,"sensitive":true},
{"secretName":"voice-cloud-xai","kind":"field","value":"","redacted":false,"sensitive":true},
{"secretName":"voice-cloud-openrouter","kind":"field","value":"","redacted":false,"sensitive":true}
]"##;

/// The settings after every value got a `!`, and `k3` and `v` were redacted.
const MAPPED: &str = r##"{"favorites":null,"providerModelPreferences":null,"modelUsage":[],"worktreeCleanup":null,"storageCleanup":{"worktreeKeepWhen":"uncommitted-changes","worktreeAfterDays":null,"worktreeSettledAfterDays":null,"worktreeOnMerge":false,"worktreeOnDelete":false,"worktreeUnchanged":false,"browserArtifactsAfterDays":null,"logsAfterDays":null},"worktreesDirectory":"","fastWorktreeCheckout":false,"previousWorktreesDirectories":[],"responseStreamingMode":"paragraph","enableProviderUpdateChecks":true,"enableAgentHistoryImport":false,"continueThreadsAfterServerUpdate":false,"keepAwakeWhileAgentsWork":true,"requireConnectDeviceApproval":false,"remoteTransportPolicy":"any","e2eeMode":"off","enableAgentBrowserAccess":true,"enablePreviewTunnel":true,"cloudSpeechCredentials":{"openai":"k7!","xai":"!","openrouter":"!"},"speechModelId":"handy-computer/parakeet-unified-en-0.6b-gguf","speechAcceleration":"auto","speechModelUnloadTimeout":"min_15","speechProjectCustomWords":[],"speechPostProcessingModelSelection":null,"projectAgentBrowserAccessOverrides":{},"defaultAutoPull":false,"defaultProjectScripts":[],"projectScriptOverrides":{},"projectAutoPullOverrides":{},"defaultModelSelection":null,"fallbackModelSelection":null,"defaultRuntimeMode":"full-access","projectSettingsOverrides":{},"projectSettingsFolded":false,"enableAgentDeviceAccess":false,"enableDeviceSupport":false,"deviceOnboardingCompleted":false,"deviceHosts":[],"easDeviceHosts":[{"kind":"eas","id":"e","label":"E","accessToken":"k5!","maxSessionMinutes":30,"idleMinutes":10,"maxConcurrentSessions":2}],"simlockDeviceHosts":[{"kind":"simlock","id":"s","label":"S","gatewayUrl":"https://g:1","agentToken":"k6!","maxLeases":2,"maxLeaseMinutes":60}],"simlockDeviceHostsEnabled":false,"sidebarAutoSettleAfterDays":7,"compactIdleThreads":false,"snoozeLimitedThreads":false,"autoResumeLimitedThreads":false,"snoozePresets":[{"kind":"after","minutes":60},{"kind":"after","minutes":180},{"kind":"at","day":"today","time":"18:00"},{"kind":"at","day":"tomorrow","time":"09:00"},{"kind":"at","day":"monday","time":"09:00"}],"hiddenThreadTags":[],"hideTaggedThreads":false,"guestSharingEnabled":false,"linkedEnvironmentsEnabled":false,"workflowsEnabled":false,"workflowSkippedRunsKept":500,"promptSuggestionsEnabled":false,"sidebarAutoSettleKeepPullRequests":false,"sidebarAutoSettleOnMerge":true,"backgroundActivity":{"schemaVersion":1,"profile":"balanced","overrides":{}},"automaticGitFetchInterval":30000,"providerHealthRefreshInterval":300000,"backgroundActivityProfile":"balanced","defaultTheme":"","defaultThemeSetAt":"","defaultAppearance":"","defaultAppearanceSetAt":"","environmentIcon":null,"newWorktreesStartFromOrigin":true,"worktreeSubmodules":null,"addProjectBaseDirectory":"","ghqCloneLayout":false,"textGenerationModelSelection":{"instanceId":"codex","model":"gpt-6-luna","options":[{"id":"reasoningEffort","value":"low"}]},"textGenerationModelSelectionExplicit":false,"textGenerationFallback":"local","threadTitleInstructions":"","branchNamingMode":"static","branchNamePrefix":"ortres","branchNameInstructions":"","removeAgentCreditsOnMerge":false,"sourceControlWritingStyle":{"mode":"repo_conventions","customInstructions":"","followChangeRequestTemplates":true},"sourceControlWriterModelSelection":null,"reviewGuidesEnabled":false,"reviewGuideModelSelection":null,"reviewGuideInstructions":"","pullRequestMergeMethod":null,"providerInstances":{"gem":{"driver":"antigravity","config":{"apiKey":"k1!"}},"oc":{"driver":"opencode","config":{"serverPassword":{"provider":"op","reference":"op://a/b"}}},"oc2":{"driver":"opencode","config":{"serverPassword":"••••••"}},"cx":{"driver":"codex","environment":[{"name":"A","value":"v!","sensitive":true,"valueRedacted":true},{"name":"B","value":"!","sensitive":true,"valueRedacted":true},{"name":"C","value":"","sensitive":true,"secret":{"provider":"op","reference":"op://a/b"}}],"config":{"apiKey":"x"}}},"sourceControlHosts":{"github":{"tokens":{"b":{"provider":"op","reference":"op://a/b"},"github.com":"t1!"},"hosts":["x"]},"gitcafe":{"token":"t2!"},"other":{"token":"no"}},"sourceControlAuthorizedRepositories":{},"offeredSourceControlProviders":{},"usageLimitSources":{"u 1":{"kind":"http","url":"u","managementKey":"k2!","enabled":true}},"inferenceServers":{"s":{"baseUrl":"u","apiKey":"••••••","enabled":true}},"textGenerators":{"g":{"kind":"anthropic","baseUrl":"https://x","apiKey":"k4!","enabled":true}},"secretProviders":{},"usageHistoryRetentionDays":92,"usagePriceOverrides":{},"usageModelAliases":{}}"##;

#[test]
fn visits_and_replaces_the_secrets_the_typescript_does() {
    let settings: Value = serde_json::from_str(SETTINGS).unwrap();
    let settings = decode_server_settings(&settings).unwrap();
    let mut slots = Vec::new();
    let mapped = map_settings_secrets(&settings, |secret| {
        let mut slot = json!({
            "secretName": secret.secret_name,
            "kind": match secret.kind {
                SettingsSecretKind::Field => "field",
                SettingsSecretKind::Environment => "environment",
            },
            "value": secret.value,
            "redacted": secret.redacted,
            "sensitive": secret.sensitive,
        });
        if let Some(id) = &secret.provider_instance_id {
            slot["providerInstanceId"] = json!(id);
        }
        if let Some(name) = &secret.environment_variable {
            slot["environmentVariable"] = json!(name);
        }
        slots.push(slot);
        SecretValue {
            value: format!("{}!", secret.value),
            redacted: secret.redacted || matches!(secret.value.as_str(), "k3" | "v"),
        }
    });
    let expected: Value = serde_json::from_str(SLOTS).unwrap();
    assert_eq!(Value::Array(slots), expected);
    let expected: Value = serde_json::from_str(MAPPED).unwrap();
    assert_eq!(encode_server_settings(&mapped), Some(expected));
}
