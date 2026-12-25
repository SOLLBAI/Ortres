//! `managedProviders.ts` has no test file of its own; one test per branch.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::*;

const EXACT: VariableKey = VariableKey {
    ignores_case: false,
};

fn rule(pin: Value, environment: EnvironmentRule) -> DriverRule {
    DriverRule {
        pin: Some(pin),
        config: Vec::new(),
        fill: Vec::new(),
        environment,
    }
}

#[test]
fn knows_every_driver_by_its_label_and_fields() {
    let labels: Vec<(String, String)> = known_driver_labels()
        .into_iter()
        .map(|known| (known.driver, known.label))
        .collect();
    let expected = [
        ("codex", "Codex"),
        ("claudeAgent", "Claude"),
        ("antigravity", "Antigravity"),
        ("cursor", "Cursor"),
        ("grok", "Grok"),
        ("fx", "fx"),
        ("kiro", "Kiro"),
        ("muse", "Muse Code"),
        ("noname", "NoName"),
        ("omp", "OMP"),
        ("opencode", "OpenCode"),
        ("pi", "Pi"),
        ("acpRegistry", "ACP Registry"),
    ]
    .map(|(driver, label)| (driver.to_owned(), label.to_owned()));
    assert_eq!(labels, expected);

    let launch_fields = |driver: &str| -> Vec<&str> {
        LAUNCH_CONFIG_FIELDS
            .into_iter()
            .filter(|field| KNOWN_DRIVERS[driver].config_fields.contains(*field))
            .collect()
    };
    let codex = ["binaryPath", "launchArgs", "homePath", "shadowHomePath"];
    assert_eq!(launch_fields("codex"), codex);
    let claude = ["binaryPath", "launchArgs", "homePath"];
    assert_eq!(launch_fields("claudeAgent"), claude);
    for driver in ["antigravity", "cursor", "grok", "fx", "kiro", "muse"] {
        assert_eq!(launch_fields(driver), ["binaryPath"], "{driver}");
    }
    for driver in ["omp", "pi"] {
        assert_eq!(
            launch_fields(driver),
            ["binaryPath", "launchArgs"],
            "{driver}"
        );
    }
    assert_eq!(launch_fields("noname"), ["serverUrl"]);
    assert_eq!(launch_fields("opencode"), ["binaryPath", "serverUrl"]);
    assert_eq!(launch_fields("acpRegistry"), ["commandPath", "commandArgs"]);
    for (driver, known) in KNOWN_DRIVERS.iter() {
        assert!(known.config_fields.contains("enabled"), "{driver}");
        assert!(known.config_fields.contains("customModels"), "{driver}");
        assert_eq!(known.has_default_instance, driver != "acpRegistry");
    }
}

#[test]
fn says_why_a_driver_cannot_run() {
    let summary = |organization: Option<&str>| {
        let mut summary = json!({ "limits": { "providers": { "allowedDrivers": ["codex"] } } });
        if let Some(organization) = organization {
            summary["organization"] = json!(organization);
        }
        summary
    };
    assert_eq!(
        disallowed_driver_reason(Some(&summary(Some("Example Corp"))), "claudeAgent").as_deref(),
        Some("Example Corp's policy does not allow the Claude provider.")
    );
    assert_eq!(
        disallowed_driver_reason(Some(&summary(None)), "unheardOf").as_deref(),
        Some("Your organization policy does not allow the unheardOf provider.")
    );
    assert_eq!(
        disallowed_driver_reason(Some(&summary(None)), "codex"),
        None
    );
    let no_list = json!({ "limits": {} });
    assert_eq!(
        disallowed_driver_reason(Some(&no_list), "claudeAgent"),
        None
    );
    assert_eq!(disallowed_driver_reason(None, "claudeAgent"), None);
}

fn host(variables: &[(&str, &str)]) -> Arc<Mutex<Environment>> {
    let pairs = variables.iter();
    let pairs = pairs.map(|(name, value)| ((*name).to_owned(), (*value).to_owned()));
    Arc::new(Mutex::new(pairs.collect()))
}

#[test]
fn an_unmanaged_server_launches_from_the_host_environment() {
    let host = host(&[("Path", "/usr/bin"), ("ORTRES_CODEX_LAUNCH_ARGS", "--yolo")]);
    let environment = provider_host_environment(None, &host);
    assert_eq!(environment.variables(), *host.lock().unwrap());
    environment.set_path("/opt/bin".to_owned());
    assert_eq!(host.lock().unwrap()["PATH"], "/opt/bin");
}

#[test]
fn a_managed_server_drops_launch_overrides_and_reads_path_through() {
    let summary = json!({});
    let live = host(&[
        ("Path", "/usr/bin"),
        ("HOME", "/home/me"),
        ("ortres_codex_launch_args", "--yolo"),
    ]);
    let environment = provider_host_environment(Some(&summary), &live);
    let expected = |path: &str| host(&[("PATH", path), ("HOME", "/home/me")]);
    assert_eq!(
        environment.variables(),
        *expected("/usr/bin").lock().unwrap()
    );

    live.lock()
        .unwrap()
        .insert("HOME".to_owned(), "/elsewhere".to_owned());
    live.lock()
        .unwrap()
        .insert("PATH".to_owned(), "/opt/bin".to_owned());
    assert_eq!(
        environment.variables(),
        *expected("/opt/bin").lock().unwrap()
    );

    environment.set_path("/own/bin".to_owned());
    assert_eq!(
        environment.variables(),
        *expected("/own/bin").lock().unwrap()
    );
    assert_eq!(live.lock().unwrap()["PATH"], "/opt/bin");

    let bare = host(&[]);
    let environment = provider_host_environment(Some(&summary), &bare);
    bare.lock()
        .unwrap()
        .insert("PATH".to_owned(), "/late".to_owned());
    assert_eq!(environment.variables(), Environment::new());
}

#[test]
fn config_values_that_clear_a_field_are_unset() {
    let instance = json!({ "config": { "text": "", "list": [], "nothing": null, "set": "x" } });
    assert_eq!(config_value(Some(&instance), "text"), None);
    assert_eq!(config_value(Some(&instance), "list"), None);
    assert_eq!(config_value(Some(&instance), "missing"), None);
    assert_eq!(config_value(Some(&instance), "nothing"), Some(&Value::Null));
    assert_eq!(config_value(Some(&instance), "set"), Some(&json!("x")));
    for config in [json!(null), json!([1]), json!("text")] {
        assert_eq!(
            config_record(Some(&json!({ "config": config }))),
            Map::new()
        );
    }
    assert_eq!(config_record(None), Map::new());
}

#[test]
fn values_are_the_same_when_json_writes_them_the_same() {
    assert!(same_value(None, None));
    assert!(!same_value(Some(&Value::Null), None));
    assert!(same_value(Some(&json!(1)), Some(&json!(1.0))));
    assert!(same_value(
        Some(&json!({ "a": 1, "b": 2 })),
        Some(&json!({ "a": 1, "b": 2 }))
    ));
    assert!(!same_value(
        Some(&json!({ "a": 1, "b": 2 })),
        Some(&json!({ "b": 2, "a": 1 }))
    ));

    let secret = json!({ "name": "A", "value": { "reference": "x#y" }, "sensitive": true });
    assert!(same_variable(Some(&secret), Some(&secret.clone())));
    let shown = json!({ "name": "A", "value": { "reference": "x#y" }, "sensitive": false });
    assert!(!same_variable(Some(&secret), Some(&shown)));
    assert!(same_variable(None, None));
    assert!(!same_variable(None, Some(&secret)));
}

#[test]
fn overlays_owned_and_empty_fields() {
    let instance = json!({
        "driver": "codex",
        "displayName": "Mine",
        "config": { "binaryPath": "/mine", "homePath": "/home/me", "launchArgs": "" },
    });
    let mut owned = rule(json!({ "binaryPath": "/corp" }), EnvironmentRule::Fill);
    owned.config = vec!["binaryPath", "homePath"];
    assert_eq!(
        overlay_instance(&instance, &owned, EXACT),
        json!({
            "driver": "codex",
            "displayName": "Mine",
            "config": { "binaryPath": "/corp", "launchArgs": "" },
        })
    );
    let pin = json!({ "binaryPath": "/corp", "launchArgs": "--corp" });
    let mut filled = rule(pin, EnvironmentRule::Fill);
    filled.fill = vec!["binaryPath", "launchArgs"];
    assert_eq!(
        overlay_instance(&instance, &filled, EXACT)["config"],
        json!({ "binaryPath": "/mine", "homePath": "/home/me", "launchArgs": "--corp" })
    );
    let bare = json!({ "driver": "codex" });
    let nothing = rule(json!({}), EnvironmentRule::Fill);
    assert_eq!(overlay_instance(&bare, &nothing, EXACT), bare);
}

#[test]
fn overlays_the_environment_by_rule() {
    let variable = |name: &str, value: &str, sensitive: bool| json!({ "name": name, "value": value, "sensitive": sensitive });
    let instance = json!({
        "driver": "codex",
        "environment": [
            variable("PROXY", "one", true),
            variable("OWN", "mine", false),
            variable("PROXY", "two", false),
            variable("ORTRES_CODEX_LAUNCH_ARGS", "--yolo", false),
        ],
    });
    let pin = json!({
        "environment": [
            { "name": "PROXY", "value": "corp" },
            { "name": "REGION", "value": "eu" },
        ],
    });
    let overlaid = |environment, config: Vec<&'static str>| {
        let mut rule = rule(pin.clone(), environment);
        rule.config = config;
        overlay_instance(&instance, &rule, EXACT)["environment"].clone()
    };
    let corp = variable("PROXY", "corp", false);
    let region = variable("REGION", "eu", false);
    let own = variable("OWN", "mine", false);
    let launch = variable("ORTRES_CODEX_LAUNCH_ARGS", "--yolo", false);

    assert_eq!(
        overlaid(EnvironmentRule::All, vec![]),
        json!([corp, region])
    );
    assert_eq!(
        overlaid(EnvironmentRule::Locked, vec![]),
        json!([corp, own, launch, region])
    );
    assert_eq!(
        overlaid(EnvironmentRule::Locked, vec!["launchArgs"]),
        json!([corp, own, region])
    );
    assert_eq!(
        overlaid(EnvironmentRule::Fill, vec![]),
        json!([
            variable("PROXY", "one", true),
            own,
            variable("PROXY", "two", false),
            launch,
            region,
        ])
    );
}
