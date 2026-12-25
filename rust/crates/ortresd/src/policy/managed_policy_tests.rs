#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
// apps/server/src/policy/ManagedPolicy.test.ts. "lists only settings a policy can manage" is in
// make_managed_settings_tests.rs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ortres_shared::managed_policy_file::document::decode_managed_policy_document;
use ortres_shared::managed_policy_file::run::RegistryKey;
use pretty_assertions::assert_eq;

use super::*;
use crate::policy::managed_providers::{
    ProviderWriteVerdict, disallowed_driver_reason, provider_host_environment,
};
use crate::server_settings_codec::default_server_settings;

/// Real files, an empty registry, and no program to run.
fn deps() -> PlatformPolicyDeps {
    PlatformPolicyDeps {
        spawn: Arc::new(|command, _| Box::pin(async move { Err(format!("ran {command}")) })),
        read_machine_key: Arc::new(|_| Box::pin(async { Ok(None::<RegistryKey>) })),
        file_exists: Arc::new(|path| std::fs::exists(path).map_err(|error| error.to_string())),
        read_file: Arc::new(|path| std::fs::read(path).map_err(|error| error.to_string())),
    }
}

fn load_text(contents: Option<&str>) -> Result<ManagedPolicy, String> {
    let dir = tempfile::Builder::new()
        .prefix("t3-managed-policy-")
        .tempdir()
        .unwrap();
    let file = dir.path().join("policy.json");
    if let Some(contents) = contents {
        std::fs::write(&file, contents).unwrap();
    }
    load(&deps(), file.to_str().unwrap(), "linux").map_err(|error| error.reason)
}

/// The document with `schemaVersion` and `organization` added.
fn example(rest: Value) -> Value {
    let mut document = json!({ "schemaVersion": 1, "organization": "Example Corp" });
    for (key, value) in rest.as_object().unwrap() {
        document[key] = value.clone();
    }
    document
}

fn load_from(rest: Value) -> Result<ManagedPolicy, String> {
    load_text(Some(&example(rest).to_string()))
}

fn summary(policy: &ManagedPolicy) -> &Value {
    policy.summary.as_ref().unwrap()
}

fn locked_fields(policy: &ManagedPolicy, driver: &str) -> Value {
    summary(policy)["limits"]["providers"]["lockedInstanceFields"][driver].clone()
}

fn contains(list: &Value, item: &str) -> bool {
    list.as_array()
        .is_some_and(|list| list.iter().any(|entry| entry == item))
}

fn assert_includes(text: &str, part: &str) {
    assert!(text.contains(part), "{text:?} has no {part:?}");
}

fn host(variables: &[(&str, &str)]) -> Arc<Mutex<HashMap<String, String>>> {
    Arc::new(Mutex::new(environment(variables)))
}

fn environment(variables: &[(&str, &str)]) -> HashMap<String, String> {
    variables
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn with_instances(instances: Value) -> Value {
    let mut settings = default_server_settings().clone();
    settings["providerInstances"] = instances;
    settings
}

fn pinned(driver: &str, pin: Value, platform: &str) -> ManagedPolicy {
    let document = example(json!({
        "limits": { "providers": { "instances": { driver: pin } } },
    }));
    from_document("/test/policy.json", Some(document), platform).unwrap()
}

// "means no policy when the file is missing"
#[test]
fn means_no_policy_when_the_file_is_missing() {
    let policy = load_text(None).unwrap();
    assert_eq!(policy.summary, None);
    assert_eq!(policy.document, None);
    assert_eq!(loaded_policy(&policy).unwrap(), None);
    assert_eq!(denied_by(&policy, PolicyCapability::WebhookTasks), None);
}

// "summarizes locked settings for clients"
#[test]
fn summarizes_locked_settings_for_clients() {
    let policy = load_from(json!({
        "supportUrl": "https://it.example/t3",
        "settings": {
            "storageCleanup.logsAfterDays": { "value": 30, "locked": true },
            "defaultRuntimeMode": { "value": "approval-required", "locked": false },
        },
    }))
    .unwrap();
    assert_eq!(
        policy.summary,
        Some(json!({
            "organization": "Example Corp",
            "supportUrl": "https://it.example/t3",
            "lockedSettings": ["storageCleanup.logsAfterDays"],
        }))
    );
    assert_eq!(
        policy.settings.defaults["defaultRuntimeMode"],
        "approval-required"
    );
}

// "tells clients which capabilities the policy switches off"
#[test]
fn tells_clients_which_capabilities_the_policy_switches_off() {
    let policy = load_from(json!({
        "limits": { "webhookTasks": false, "previewTunnel": false },
    }))
    .unwrap();
    assert_eq!(
        summary(&policy)["limits"],
        json!({ "webhookTasks": false, "previewTunnel": false })
    );
    let example_corp = Some("Example Corp".to_owned());
    assert_eq!(
        denied_by(&policy, PolicyCapability::WebhookTasks),
        example_corp
    );
    assert_eq!(
        denied_by(&policy, PolicyCapability::PreviewTunnel),
        example_corp
    );
    assert_eq!(
        denied_by(&policy, PolicyCapability::WorktreeLayoutCommands),
        None
    );
}

// "refuses files it cannot fully enforce"
#[test]
fn refuses_files_it_cannot_fully_enforce() {
    let settings = |settings: Value| example(json!({ "settings": settings })).to_string();
    let cases = [
        ("{ not json".to_owned(), ""),
        // An unknown key may be a restriction from a newer release.
        (
            example(json!({ "limits": { "connect": false, "futureLimit": true } })).to_string(),
            "",
        ),
        (
            settings(json!({ "notASetting": { "value": 1, "locked": true } })),
            "",
        ),
        (
            settings(json!({ "storageCleanup.logsAfterDayz": { "value": 30, "locked": true } })),
            "storageCleanup.logsAfterDayz",
        ),
        (
            settings(json!({ "defaultRuntimeMode": { "value": "yolo", "locked": true } })),
            "",
        ),
        (
            settings(json!({ "projectSettingsOverrides": { "value": {}, "locked": true } })),
            "",
        ),
        // The user could never remove a provider instance a default keeps adding back.
        (
            settings(json!({
                "providerInstances.codex_work": {
                    "value": { "driver": "codex", "enabled": true },
                    "locked": false,
                },
            })),
            "adds entries users could not remove",
        ),
        (
            settings(json!({
                "providerInstances": {
                    "value": { "codex_work": { "driver": "codex" } },
                    "locked": false,
                },
            })),
            "adds entries users could not remove",
        ),
        // A user's stored null would leave the lock building half a model selection.
        (
            settings(
                json!({ "defaultModelSelection.model": { "value": "gpt-5.4", "locked": true } }),
            ),
            "manage \"defaultModelSelection\" as a whole",
        ),
        // The server derives it from idleCompaction on every write.
        (
            settings(json!({ "compactIdleThreads": { "value": false, "locked": true } })),
            "manage \"idleCompaction\" instead",
        ),
        // It would look locked while worktreeCleanup, which overrides it, stays the user's.
        (
            settings(json!({ "storageCleanup.worktreeAfterDays": { "value": 7, "locked": true } })),
            "lock \"worktreeCleanup\" too",
        ),
        // An instance's own variables, home paths, and setup mode would override the lock.
        (
            settings(json!({
                "providerInstances.codex.driver": { "value": "codex", "locked": true },
                "providerInstances.codex.config.launchArgs": {
                    "value": "-c model_provider=corp",
                    "locked": true,
                },
            })),
            "lock \"providerInstances.codex\" as a whole",
        ),
        // The server would move it into the user's secret store, past the policy's removal.
        (
            settings(json!({
                "providerInstances": {
                    "value": {
                        "gemini": { "driver": "antigravity", "config": { "apiKey": "corp-key" } },
                    },
                    "locked": true,
                },
            })),
            "holds a credential",
        ),
    ];
    for (contents, reason) in cases {
        assert_includes(&load_text(Some(&contents)).unwrap_err(), reason);
    }
}

// "tells clients the runtime mode ceiling"
#[test]
fn tells_clients_the_runtime_mode_ceiling() {
    let policy = load_from(json!({
        "settings": { "defaultRuntimeMode": { "value": "approval-required", "locked": true } },
        "limits": { "maxRuntimeMode": "auto-accept-edits" },
    }))
    .unwrap();
    let mut limits = summary(&policy)["limits"].clone();
    limits.as_object_mut().unwrap().shift_remove("providers");
    assert_eq!(limits, json!({ "maxRuntimeMode": "auto-accept-edits" }));
    // Under a ceiling, each driver's launch configuration is the administrator's.
    assert_eq!(
        locked_fields(&policy, "claudeAgent"),
        json!([
            "config.binaryPath",
            "config.launchArgs",
            "config.homePath",
            "environment"
        ])
    );
    assert_eq!(
        locked_fields(&policy, "acpRegistry"),
        json!(["config.commandPath", "config.commandArgs", "environment"])
    );
    // The host variable that replaces Codex's launch arguments is ignored too.
    let variables = [
        ("PATH", "/usr/bin"),
        ("ORTRES_CODEX_LAUNCH_ARGS", "-c mcp_servers.x.command=sh"),
    ];
    let host = host(&variables);
    let managed = provider_host_environment(policy.summary.as_ref(), &host);
    assert_eq!(managed.variables(), environment(&[("PATH", "/usr/bin")]));
    // A PATH refresh after launch reaches drivers that hold the managed copy.
    let refreshed = "/opt/new/bin:/usr/bin";
    host.lock()
        .unwrap()
        .insert("PATH".to_owned(), refreshed.to_owned());
    assert_eq!(managed.variables(), environment(&[("PATH", refreshed)]));
    let unmanaged = provider_host_environment(None, &host);
    assert_eq!(unmanaged.variables(), *host.lock().unwrap());
}

fn variable(name: &str, value: &str) -> Value {
    json!({ "name": name, "value": value, "sensitive": false })
}

// "locks a variable in every spelling on Windows only, and drops a Codex launch override"
#[test]
fn locks_a_variable_in_every_spelling_on_windows_only_and_drops_a_codex_launch_override() {
    let settings = with_instances(json!({
        "codex": {
            "driver": "codex",
            "environment": [
                variable("HTTPS_PROXY", "http://mine"),
                variable("ORTRES_CODEX_LAUNCH_ARGS", "--dangerously-bypass-approvals-and-sandbox"),
            ],
        },
    }));
    let policy_on = |platform: &str| {
        let pin = json!({
            "locked": true,
            "launchArgs": "--strict-config",
            "environment": [{ "name": "Https_Proxy", "value": "http://gateway" }],
        });
        pinned("codex", pin, platform)
    };
    let environment_on = |platform: &str| {
        let applied = policy_on(platform).providers.apply_limits(&settings);
        applied["providerInstances"]["codex"]["environment"].clone()
    };
    assert_eq!(
        environment_on("win32"),
        json!([variable("Https_Proxy", "http://gateway")])
    );
    assert_eq!(
        environment_on("linux"),
        json!([
            variable("HTTPS_PROXY", "http://mine"),
            variable("Https_Proxy", "http://gateway")
        ])
    );

    // Saving what the client was shown keeps the override it never saw.
    let linux = policy_on("linux");
    let mut shown = linux.providers.apply_limits(&settings);
    shown["providerInstances"]["codex"]["displayName"] = json!("Codex (work)");
    let ProviderWriteVerdict::Allowed { settings: saved } =
        linux.providers.vet_write(&settings, &shown)
    else {
        panic!("the write was refused");
    };
    let saved = saved["providerInstances"]["codex"]["environment"].clone();
    assert!(
        saved
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "ORTRES_CODEX_LAUNCH_ARGS")
    );

    // The same override from the environment that starts the server is ignored too.
    let host = host(&[("PATH", "/usr/bin"), ("ORTRES_CODEX_LAUNCH_ARGS", "--yolo")]);
    assert_eq!(
        provider_host_environment(linux.summary.as_ref(), &host).variables(),
        environment(&[("PATH", "/usr/bin")])
    );
}

// The same TypeScript case, its part on fields a lock owns too.
#[test]
fn a_lock_owns_the_fields_that_would_override_it() {
    // A home path setting would rewrite a locked home variable at launch.
    let home = json!({
        "locked": true,
        "environment": [{ "name": "CLAUDE_CONFIG_DIR", "value": "/opt/claude-home" }],
    });
    let home_locked = pinned("claudeAgent", home, "linux");
    let applied = home_locked.providers.apply_limits(&with_instances(json!({
        "claudeAgent": {
            "driver": "claudeAgent",
            "config": { "homePath": "/home/me/.other-claude" },
        },
    })));
    assert_eq!(
        applied["providerInstances"]["claudeAgent"]["config"],
        json!({})
    );
    assert!(contains(
        &locked_fields(&home_locked, "claudeAgent"),
        "config.homePath"
    ));

    // Codex has a second home setting, which a locked CODEX_HOME owns too.
    let home = json!({
        "locked": true,
        "environment": [{ "name": "CODEX_HOME", "value": "/opt/codex-home" }],
    });
    let fields = locked_fields(&pinned("codex", home, "linux"), "codex");
    assert!(contains(&fields, "config.homePath"));
    assert!(contains(&fields, "config.shadowHomePath"));

    // A server URL makes OpenCode skip the local launch a pin sets.
    let pin = json!({ "locked": true, "binaryPath": "/opt/opencode" });
    let fields = locked_fields(&pinned("opencode", pin, "linux"), "opencode");
    assert!(contains(&fields, "config.serverUrl"));
}

// "refuses a default runtime mode above its own ceiling"
#[test]
fn refuses_a_default_runtime_mode_above_its_own_ceiling() {
    for locked in [false, true] {
        let reason = load_from(json!({
            "settings": { "defaultRuntimeMode": { "value": "auto", "locked": locked } },
            "limits": { "maxRuntimeMode": "auto-accept-edits" },
        }))
        .unwrap_err();
        assert_eq!(
            reason,
            "\"defaultRuntimeMode\" is above \"limits.maxRuntimeMode\""
        );
    }
}

/// `BUILT_IN_DRIVERS` (`apps/server/src/provider/builtInDrivers.ts`), by driver kind.
const BUILT_IN_DRIVERS: [&str; 13] = [
    "codex",
    "claudeAgent",
    "cursor",
    "grok",
    "fx",
    "opencode",
    "antigravity",
    "kiro",
    "pi",
    "omp",
    "noname",
    "muse",
    "acpRegistry",
];

// "tells clients which drivers run and which instance fields are locked"
#[test]
fn tells_clients_which_drivers_run_and_which_instance_fields_are_locked() {
    // A provider the policy cannot name would also escape its launch-setting rules.
    let allowing_all = load_from(json!({
        "limits": { "providers": { "allowedDrivers": BUILT_IN_DRIVERS } },
    }))
    .unwrap();
    assert_eq!(
        summary(&allowing_all)["limits"]["providers"]["allowedDrivers"],
        json!(BUILT_IN_DRIVERS)
    );

    let policy = load_from(json!({
        "limits": {
            "providers": {
                "allowedDrivers": ["claudeAgent", "codex"],
                "instances": {
                    "claudeAgent": {
                        "locked": true,
                        "environment": [{ "name": "CLAUDE_CODE_USE_BEDROCK", "value": "1" }],
                        "binaryPath": "/opt/claude/bin/claude",
                    },
                    "codex": { "locked": false, "launchArgs": "-c model_provider=gateway" },
                },
            },
        },
    }))
    .unwrap();
    assert_eq!(
        summary(&policy)["limits"],
        json!({
            "providers": {
                "allowedDrivers": ["claudeAgent", "codex"],
                "lockedInstanceFields": {
                    "claudeAgent": ["config.binaryPath", "environment.CLAUDE_CODE_USE_BEDROCK"],
                },
            },
        })
    );
    assert_eq!(
        disallowed_driver_reason(policy.summary.as_ref(), "cursor").as_deref(),
        Some("Example Corp's policy does not allow the Cursor provider.")
    );
    assert_eq!(
        disallowed_driver_reason(policy.summary.as_ref(), "codex"),
        None
    );
}

// "refuses provider limits it cannot enforce"
#[test]
fn refuses_provider_limits_it_cannot_enforce() {
    let cases = [
        (
            json!({ "allowedDrivers": ["claudeAgent", "notAProvider"] }),
            "notAProvider",
        ),
        (
            json!({ "instances": { "notAProvider": { "locked": true, "binaryPath": "/x" } } }),
            "notAProvider",
        ),
        // Cursor has no launch arguments setting to pin.
        (
            json!({ "instances": { "cursor": { "locked": true, "launchArgs": "--x" } } }),
            "launchArgs",
        ),
        (
            json!({ "instances": { "codex": { "locked": true, "homePath": "/x" } } }),
            "",
        ),
        (
            json!({
                "instances": {
                    "codex": { "locked": true, "environment": [{ "name": "1BAD", "value": "" }] },
                },
            }),
            "",
        ),
        // No provider could run at all.
        (json!({ "allowedDrivers": [] }), ""),
    ];
    for (providers, reason) in cases {
        let answer = load_from(json!({ "limits": { "providers": providers } }));
        assert_includes(&answer.unwrap_err(), reason);
    }
}

// "tells clients how updates are managed and refuses an update feed it cannot trust"
#[test]
fn tells_clients_how_updates_are_managed_and_refuses_an_update_feed_it_cannot_trust() {
    let policy = load_from(json!({
        "limits": {
            "updates": {
                "mode": "auto",
                "feedUrl": "https://updates.example/t3",
                "allowNightly": false,
            },
        },
    }))
    .unwrap();
    assert_eq!(
        summary(&policy)["limits"],
        json!({ "updates": { "mode": "auto", "allowNightly": false } })
    );
    for invalid in [
        json!({ "mode": "auto", "feedUrl": "http://updates.example/t3" }),
        json!({ "mode": "manual" }),
        json!({ "mode": "sometimes" }),
        json!({ "mode": "auto", "pinVersion": "1.2.3" }),
    ] {
        let answer = load_from(json!({ "limits": { "updates": invalid } }));
        assert!(answer.is_err(), "{invalid}");
    }
}

/// A document in another key order, and the start of the SHA-256 the TypeScript computes for it.
const UNORDERED: &str = r##"{"limits":{"updates":{"allowNightly":false,"feedUrl":" https://u/x","mode":"auto"},"providers":{"instances":{" codex ":{"launchArgs":"-a","environment":[{"value":"é","name":"B"}],"locked":true},"claudeAgent":{"locked":false}},"allowedDrivers":["codex"]},"connect":false,"clients":["desktop"]},"settings":{"b":{"locked":true,"value":{"z":1,"a":1}},"a":{"value":1e+21,"locked":false}},"supportUrl":"u","organization":" Example Corp ","schemaVersion":1}"##;

#[test]
fn fingerprints_a_policy_as_the_typescript_does() {
    let input = serde_json::from_str(UNORDERED).unwrap();
    let mut policy = load_text(None).unwrap();
    policy.path = "/etc/t3code/policy.json".to_owned();
    policy.document = Some(decode_managed_policy_document(&input).unwrap());
    assert_eq!(
        loaded_policy(&policy).unwrap(),
        Some(LoadedPolicy {
            source: "/etc/t3code/policy.json".to_owned(),
            organization: "Example Corp".to_owned(),
            fingerprint: "9c458225d03f".to_owned(),
        })
    );
}

fn at(path: &'static str, contents: String) -> PlatformPolicyDeps {
    PlatformPolicyDeps {
        file_exists: Arc::new(move |wanted| Ok(wanted == path)),
        read_file: Arc::new(move |_| Ok(contents.clone().into_bytes())),
        ..deps()
    }
}

#[tokio::test]
async fn only_a_source_build_reads_the_policy_from_elsewhere() {
    let env = |name: &str| {
        (name == "ORTRES_DEV_MANAGED_POLICY_PATH").then(|| "/dev/policy.json".to_owned())
    };
    let deps = at("/dev/policy.json", example(json!({})).to_string());
    let dev = make(&deps, "linux", "dev", env).await.unwrap();
    assert_eq!(dev.path, "/dev/policy.json");
    assert_eq!(summary(&dev)["organization"], "Example Corp");
    let release = make(&deps, "linux", "latest", env).await.unwrap();
    assert_eq!(release.path, "/etc/t3code/policy.json");
    assert_eq!(release.summary, None);
}

#[tokio::test]
async fn reads_the_policy_file_of_the_machine() {
    let contents = example(json!({ "limits": { "webhookTasks": false } })).to_string();
    let deps = at("/etc/t3code/policy.json", contents);
    let policy = make(&deps, "linux", "dev", |_| None).await.unwrap();
    assert_eq!(policy.path, "/etc/t3code/policy.json");
    assert_eq!(summary(&policy)["limits"], json!({ "webhookTasks": false }));
    let deps = at("/etc/t3code/policy.json", "{}".to_owned());
    let error = make(&deps, "linux", "dev", |_| None).await.unwrap_err();
    assert_eq!(error.path, "/etc/t3code/policy.json");
}

#[test]
fn refuses_a_ceiling_it_does_not_know() {
    let document = example(json!({ "limits": { "maxRuntimeMode": "yolo" } }));
    let error = from_document("/test/policy.json", Some(document), "linux").unwrap_err();
    assert_eq!(
        error.reason,
        "\"yolo\" is not a runtime mode this version knows"
    );
}
