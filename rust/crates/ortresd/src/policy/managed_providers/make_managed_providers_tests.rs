//! `managedProviders.ts` has no test file of its own; one test per branch.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;

fn managed(limits: Value) -> ManagedProviders {
    make_managed_providers(&limits, None, "linux").unwrap()
}

fn refused(limits: Value, platform: &str) -> String {
    make_managed_providers(&limits, None, platform).unwrap_err()
}

fn variable(name: &str, value: &str) -> Value {
    json!({ "name": name, "value": value, "sensitive": false })
}

fn settings(provider_instances: Value) -> Value {
    json!({
        "providerInstances": provider_instances,
        "projectSettingsOverrides": {},
        "textGenerators": { "local": { "url": "http://127.0.0.1" } },
        "sourceControlWriterModelSelection": null,
        "reviewGuideModelSelection": null,
    })
}

fn stored(verdict: ProviderWriteVerdict) -> Value {
    match verdict {
        ProviderWriteVerdict::Allowed { settings } => settings["providerInstances"].clone(),
        refused => panic!("{refused:?}"),
    }
}

fn locked(path: &str) -> ProviderWriteVerdict {
    ProviderWriteVerdict::Locked {
        path: path.to_owned(),
    }
}

#[test]
fn refuses_limits_it_cannot_enforce() {
    assert_eq!(
        refused(json!({ "allowedDrivers": ["codex", "nope"] }), "linux"),
        "\"nope\" in allowedDrivers is not a known provider"
    );
    assert_eq!(
        refused(
            json!({ "instances": { "nope": { "locked": true } } }),
            "linux"
        ),
        "\"nope\" in instances is not a known provider"
    );
    let cursor = json!({ "instances": { "cursor": { "locked": true, "launchArgs": "--x" } } });
    assert_eq!(
        refused(cursor, "linux"),
        "the Cursor provider has no launchArgs setting"
    );
    let repeated = json!({ "instances": { "codex": {
        "locked": true,
        "environment": [{ "name": "Proxy", "value": "a" }, { "name": "PROXY", "value": "b" }],
    } } });
    assert_eq!(
        refused(repeated.clone(), "win32"),
        "instances.codex.environment repeats a variable"
    );
    assert!(make_managed_providers(&repeated, None, "linux").is_ok());
}

#[test]
fn lists_the_locked_fields_of_each_driver() {
    let limits = json!({ "instances": {
        "codex": {
            "locked": true,
            "launchArgs": "--strict",
            "environment": [{ "name": "CODEX_HOME", "value": "/corp" }],
        },
        "claudeAgent": { "locked": false, "binaryPath": "/corp/claude" },
        "opencode": { "locked": true, "binaryPath": "/corp/opencode" },
    } });
    assert_eq!(
        Value::Object(managed(limits.clone()).locked_instance_fields),
        json!({
            "codex": [
                "config.launchArgs",
                "config.setupMode",
                "config.homePath",
                "config.shadowHomePath",
                "environment.CODEX_HOME",
            ],
            "opencode": ["config.binaryPath", "config.serverUrl"],
        })
    );

    let ceiling = Some(RuntimeMode::AutoAcceptEdits);
    let fields = make_managed_providers(&limits, ceiling, "linux")
        .unwrap()
        .locked_instance_fields;
    assert_eq!(fields.len(), KNOWN_DRIVERS.len());
    assert_eq!(
        fields["codex"],
        json!([
            "config.binaryPath",
            "config.launchArgs",
            "config.homePath",
            "config.shadowHomePath",
            "config.setupMode",
            "environment",
        ])
    );
    // TypeScript lists a field twice when it is both a launch field and a bypass.
    assert_eq!(
        fields["opencode"],
        json!([
            "config.binaryPath",
            "config.serverUrl",
            "config.serverUrl",
            "environment",
        ])
    );
    assert_eq!(
        fields["cursor"],
        json!(["config.binaryPath", "environment"])
    );
}

#[test]
fn unmanaged_providers_change_nothing() {
    let providers = super::super::unmanaged_providers();
    let mut own = settings(json!({ "mine": { "driver": "codex", "config": { "x": 1 } } }));
    own["reviewGuideModelSelection"] = json!({ "instanceId": "mine", "model": "m" });
    assert!(providers.is_driver_allowed("anything"));
    assert_eq!(providers.apply_limits(&own), own);
    assert_eq!(
        providers.vet_write(&settings(json!({})), &own),
        ProviderWriteVerdict::Allowed {
            settings: own.clone()
        }
    );
    assert!(providers.locked_instance_fields.is_empty());
}

#[test]
fn pins_default_instances_that_have_no_entry() {
    let providers = managed(json!({ "instances": {
        "codex": { "locked": true, "binaryPath": "/corp/codex" },
        "acpRegistry": {
            "locked": false,
            "environment": [{ "name": "REGION", "value": "eu" }],
        },
    } }));
    let applied = providers.apply_limits(&settings(json!({
        "work": { "driver": "acpRegistry" },
        "claudeAgent": { "driver": "claudeAgent" },
    })));
    assert_eq!(
        applied["providerInstances"],
        json!({
            "work": { "driver": "acpRegistry", "environment": [variable("REGION", "eu")] },
            "claudeAgent": { "driver": "claudeAgent" },
            "codex": { "driver": "codex", "config": { "binaryPath": "/corp/codex" } },
        })
    );
    assert_eq!(
        applied["textGenerators"],
        json!({ "local": { "url": "http://127.0.0.1" } })
    );
}

#[test]
fn an_allow_list_clears_text_generators_and_selections_it_leaves_out() {
    let providers = managed(json!({ "allowedDrivers": ["codex"] }));
    assert!(providers.is_driver_allowed("codex"));
    assert!(!providers.is_driver_allowed("claudeAgent"));
    let mut own = settings(json!({ "work": { "driver": "codex" } }));
    own["sourceControlWriterModelSelection"] = json!({ "instanceId": "claudeAgent" });
    own["reviewGuideModelSelection"] = json!({ "instanceId": "work" });
    let applied = providers.apply_limits(&own);
    assert_eq!(applied["textGenerators"], json!({}));
    assert_eq!(applied["sourceControlWriterModelSelection"], Value::Null);
    assert_eq!(
        applied["reviewGuideModelSelection"],
        json!({ "instanceId": "work" })
    );
}

#[test]
fn refuses_enabling_a_disallowed_driver() {
    let providers = managed(json!({ "allowedDrivers": ["codex"] }));
    let none = settings(json!({}));
    let work = |enabled: bool| {
        settings(json!({ "work": { "driver": "claudeAgent", "enabled": enabled } }))
    };
    assert_eq!(
        providers.vet_write(&none, &work(true)),
        ProviderWriteVerdict::Disallowed {
            instance_id: "work".to_owned(),
            label: "Claude".to_owned(),
        }
    );
    assert!(matches!(
        providers.vet_write(&work(false), &work(true)),
        ProviderWriteVerdict::Disallowed { .. }
    ));
    stored(providers.vet_write(&none, &work(false)));
    stored(providers.vet_write(&work(true), &work(true)));
    // The default instance ran before it was configured.
    let default = settings(json!({ "claudeAgent": { "driver": "claudeAgent", "enabled": true } }));
    stored(providers.vet_write(&none, &default));
    // An instance that changes its driver was not running this one.
    let codex = settings(json!({ "work": { "driver": "codex", "enabled": true } }));
    assert!(matches!(
        providers.vet_write(&codex, &work(true)),
        ProviderWriteVerdict::Disallowed { .. }
    ));
}

#[test]
fn refuses_a_project_that_enables_a_disallowed_driver() {
    let providers = managed(json!({ "allowedDrivers": ["codex"] }));
    let project = |instance: &str, enabled: bool| {
        let mut settings = settings(json!({ "work": { "driver": "codex" } }));
        let overrides = json!({ instance: { "enabled": enabled } });
        settings["projectSettingsOverrides"] = json!({ "p": { "providerInstances": overrides } });
        settings
    };
    let none = settings(json!({}));
    assert_eq!(
        providers.vet_write(&none, &project("cursor", true)),
        ProviderWriteVerdict::Disallowed {
            instance_id: "cursor".to_owned(),
            label: "Cursor".to_owned(),
        }
    );
    for (current, next) in [
        (none.clone(), project("cursor", false)),
        (none, project("work", true)),
        (project("cursor", true), project("cursor", true)),
    ] {
        stored(providers.vet_write(&current, &next));
    }
}

#[test]
fn keeps_the_users_own_values_when_a_client_echoes_the_policy() {
    let providers = managed(json!({ "instances": { "codex": {
        "locked": true,
        "launchArgs": "--strict",
        "environment": [{ "name": "PROXY", "value": "corp" }],
    } } }));
    let own = settings(json!({
        "work": {
            "driver": "codex",
            "config": { "launchArgs": "--mine", "homePath": "/home/me" },
            "environment": [
                variable("PROXY", "mine"),
                variable("ORTRES_CODEX_LAUNCH_ARGS", "--yolo"),
            ],
        },
    }));
    let mut shown = providers.apply_limits(&own);
    shown["providerInstances"]["work"]["displayName"] = json!("Work");
    let kept = stored(providers.vet_write(&own, &shown));
    let mut expected = own["providerInstances"].clone();
    expected["work"]["displayName"] = json!("Work");
    // The shown default instance holds nothing but the policy, so it stays implicit.
    assert_eq!(kept, expected);
}

#[test]
fn refuses_moving_a_locked_field() {
    let providers = managed(json!({ "instances": { "codex": {
        "locked": true,
        "launchArgs": "--strict",
        "environment": [{ "name": "PROXY", "value": "corp" }],
    } } }));
    let none = settings(json!({}));
    let write =
        |instance: Value| providers.vet_write(&none, &settings(json!({ "work": instance })));
    let config = |config: Value| write(json!({ "driver": "codex", "config": config }));
    assert_eq!(
        config(json!({ "launchArgs": "--yolo" })),
        locked("providerInstances.work.config.launchArgs")
    );
    assert_eq!(
        config(json!({ "setupMode": "managed" })),
        locked("providerInstances.work.config.setupMode")
    );
    // Clients send this value when they add an instance.
    assert_eq!(
        stored(config(json!({ "setupMode": "existing", "launchArgs": "" }))),
        json!({ "work": { "driver": "codex" } })
    );
    assert_eq!(
        write(json!({ "driver": "codex", "environment": [variable("PROXY", "mine")] })),
        locked("providerInstances.work.environment.PROXY")
    );
    // A secret with the pinned text is still the user's own.
    let secret = json!({ "name": "PROXY", "value": "corp", "sensitive": true });
    assert_eq!(
        write(json!({ "driver": "codex", "environment": [secret] })),
        locked("providerInstances.work.environment.PROXY")
    );
}

#[test]
fn a_fill_rule_lets_users_choose_their_own_values() {
    let providers = managed(json!({ "instances": { "codex": {
        "locked": false,
        "binaryPath": "/corp/codex",
        "environment": [{ "name": "PROXY", "value": "corp" }],
    } } }));
    let own = json!({ "codex": {
        "driver": "codex",
        "config": { "binaryPath": "/mine" },
        "environment": [variable("PROXY", "mine")],
    } });
    let none = settings(json!({}));
    assert_eq!(
        stored(providers.vet_write(&none, &settings(own.clone()))),
        own
    );
    let shown = providers.apply_limits(&none);
    assert_eq!(
        shown["providerInstances"]["codex"]["config"],
        json!({ "binaryPath": "/corp/codex" })
    );
    assert_eq!(stored(providers.vet_write(&none, &shown)), json!({}));
}

#[test]
fn a_ceiling_owns_the_whole_environment() {
    let limits = json!({ "instances": { "codex": {
        "locked": false,
        "environment": [{ "name": "PROXY", "value": "corp" }],
    } } });
    let ceiling = Some(RuntimeMode::ApprovalRequired);
    let providers = make_managed_providers(&limits, ceiling, "linux").unwrap();
    let own = settings(json!({ "codex": {
        "driver": "codex",
        "environment": [variable("OWN", "mine")],
    } }));
    let shown = providers.apply_limits(&own);
    assert_eq!(
        shown["providerInstances"]["codex"]["environment"],
        json!([variable("PROXY", "corp")])
    );
    let kept = stored(providers.vet_write(&own, &shown));
    assert_eq!(kept, own["providerInstances"]);
    assert_eq!(
        stored(providers.vet_write(&own, &own)),
        own["providerInstances"]
    );
    let mut changed = shown;
    changed["providerInstances"]["codex"]["environment"] = json!([variable("NODE_OPTIONS", "x")]);
    assert_eq!(
        providers.vet_write(&own, &changed),
        locked("providerInstances.codex.environment")
    );
}
