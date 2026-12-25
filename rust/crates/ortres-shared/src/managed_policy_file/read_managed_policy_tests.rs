#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

const POLICY: &str = r#"{"schemaVersion":1,"organization":"Example Corp"}"#;

/// Keys below the policy key ("" for the key itself), or the error every read fails with.
type RegistryAnswer = Result<Vec<(String, RegistryKey)>, String>;

/// Files that exist, what `plutil` prints and exits with, and the registry.
fn machine(
    files: &[(&str, &str)],
    plutil: Option<(String, i64)>,
    registry: RegistryAnswer,
) -> PlatformPolicyDeps {
    let files: HashMap<String, String> = files
        .iter()
        .map(|(path, text)| ((*path).to_string(), (*text).to_string()))
        .collect();
    let read = files.clone();
    PlatformPolicyDeps {
        spawn: Arc::new(move |command, _| {
            assert_eq!(command, "/usr/bin/plutil");
            let (stdout, exit_code) = plutil.clone().unwrap_or((String::new(), 127));
            Box::pin(std::future::ready(Ok(CommandOutput { stdout, exit_code })))
        }),
        read_machine_key: Arc::new(move |subkey| {
            let name = subkey
                .strip_prefix(WINDOWS_POLICY_SUBKEY)
                .unwrap()
                .trim_start_matches('\\')
                .to_string();
            let answer = registry.clone().map(|keys| {
                keys.into_iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, key)| key)
            });
            Box::pin(std::future::ready(answer))
        }),
        file_exists: Arc::new(move |path| Ok(files.contains_key(path))),
        read_file: Arc::new(move |path| {
            Ok(read.get(path).cloned().unwrap_or_default().into_bytes())
        }),
    }
}

/// A policy key holding `values`, with checkbox subkeys of `name=0|1` entries.
fn policy_key(
    values: Vec<RegistryValue>,
    subkeys: &[(&str, &[(&str, i64)])],
) -> Vec<(String, RegistryKey)> {
    let root = RegistryKey {
        values,
        subkeys: subkeys
            .iter()
            .map(|(name, _)| (*name).to_string())
            .collect(),
    };
    let mut keys = vec![(String::new(), root)];
    keys.extend(subkeys.iter().map(|(name, boxes)| {
        let values = boxes
            .iter()
            .map(|(name, data)| dword(name, *data))
            .collect();
        let key = RegistryKey {
            values,
            subkeys: Vec::new(),
        };
        ((*name).to_string(), key)
    }));
    keys
}

fn text(name: &str, data: &str) -> RegistryValue {
    RegistryValue::RegSz {
        name: name.to_string(),
        data: data.to_string(),
    }
}

fn dword(name: &str, data: i64) -> RegistryValue {
    RegistryValue::RegDword {
        name: name.to_string(),
        data,
    }
}

fn other(name: &str) -> RegistryValue {
    RegistryValue::Other {
        name: name.to_string(),
    }
}

/// The source of the policy, or `error: <reason>`.
async fn read(platform: &str, deps: PlatformPolicyDeps) -> Option<String> {
    match read_managed_policy(&deps, platform, &[]).await {
        Ok(found) => found.map(|policy| policy.source),
        Err(error) => Some(format!("error: {}", error.reason)),
    }
}

#[track_caller]
fn assert_includes(answer: Option<String>, part: &str) {
    let answer = answer.unwrap_or_default();
    assert!(
        answer.contains(part),
        "{answer:?} does not include {part:?}"
    );
}

// managedPolicyFile.test.ts "reads a macOS configuration profile, and refuses one beside a policy file"
#[tokio::test]
async fn reads_a_macos_configuration_profile_and_refuses_one_beside_a_policy_file() {
    let source = Some(MACOS_MANAGED_PREFERENCES_PATH.to_string());
    let file_path = managed_policy_path("darwin");
    let profile = (MACOS_MANAGED_PREFERENCES_PATH, "<binary plist>");
    let file = (file_path.as_str(), POLICY);
    let darwin = |files: &[(&str, &str)], plutil: Option<(&str, i64)>| {
        let plutil = plutil.map(|(stdout, code)| (stdout.to_string(), code));
        machine(files, plutil, Ok(Vec::new()))
    };
    let settings: Value = serde_json::from_str(POLICY).unwrap();

    let answer = read("darwin", darwin(&[profile], Some((POLICY, 0)))).await;
    assert_eq!(answer, source);
    // What macOS 27 writes for a manually installed profile.
    let mut manual = settings.clone();
    manual["PayloadUUID"] = json!("e8c7f49b");
    manual["_manualProfile"] = json!(true);
    let wrapped = json!({ "Forced": [{ "mcx_preference_settings": settings }] });
    for plist in [manual, wrapped] {
        let answer = read("darwin", darwin(&[profile], Some((&plist.to_string(), 0)))).await;
        assert_eq!(answer, source);
    }
    // Keys beside the wrapper, or a second entry, are refused rather than dropped or merged.
    let entry = json!({ "mcx_preference_settings": settings });
    for ambiguous in [
        json!({ "Forced": [entry], "limits": { "webhookTasks": false } }),
        json!({ "Forced": [entry, entry] }),
    ] {
        let deps = darwin(&[profile], Some((&ambiguous.to_string(), 0)));
        assert_includes(
            read("darwin", deps).await,
            "does not match the policy schema",
        );
    }
    let answer = read("darwin", darwin(&[file], None)).await;
    assert_eq!(answer, Some(file_path.clone()));
    let mut typo = settings.clone();
    typo["limits"] = json!({ "maxRuntimeMod": "auto" });
    let answer = read("darwin", darwin(&[(&file_path, &typo.to_string())], None)).await;
    assert_includes(answer, r#"["limits"]["maxRuntimeMod"]"#);
    assert_eq!(read("darwin", darwin(&[], None)).await, None);
    assert_includes(
        read("darwin", darwin(&[profile, file], Some((POLICY, 0)))).await,
        "deploy the policy one way",
    );
    // A profile plutil cannot convert fails closed rather than reading as no policy.
    assert_includes(
        read("darwin", darwin(&[profile], Some(("", 1)))).await,
        "cannot be read",
    );
}

// managedPolicyFile.test.ts "reads a Policy value of JSON from the registry, and treats only an absent key as none"
#[tokio::test]
async fn reads_a_policy_value_from_the_registry_and_treats_only_an_absent_key_as_none() {
    let source = Some(WINDOWS_POLICY_KEY.to_string());
    let file_path = managed_policy_path("win32");
    let file = [(file_path.as_str(), POLICY)];
    let win32 = |files: &[(&str, &str)], registry| read("win32", machine(files, None, registry));
    let policy = || policy_key(vec![text("Policy", POLICY)], &[]);

    assert_eq!(win32(&[], Ok(policy())).await, source);
    assert_eq!(win32(&[], Ok(Vec::new())).await, None);
    assert_eq!(win32(&file, Ok(Vec::new())).await, Some(file_path.clone()));
    assert_includes(
        win32(&file, Ok(policy())).await,
        "deploy the policy one way",
    );
    // A read that fails, here access denied, is not read as no policy, file or not.
    for files in [&[][..], &file[..]] {
        assert_includes(
            win32(files, Err("Windows error 5".to_string())).await,
            "the registry cannot be read (Windows error 5)",
        );
    }
    assert_includes(
        win32(&[], Err("registry-api-unavailable".to_string())).await,
        "cannot load its registry reader; reinstall Ortres",
    );
    assert_includes(
        win32(&[], Ok(policy_key(vec![other("Policy")], &[]))).await,
        "its Policy value is not a string (REG_SZ)",
    );
    let broken = policy_key(vec![text("Policy", "{ not json")], &[]);
    assert_eq!(
        win32(&[], Ok(broken)).await.unwrap(),
        "error: it is not valid JSON or does not match the policy schema (Expected a valid JSON string)"
    );
    for both in [
        policy_key(
            vec![text("Policy", POLICY), text("Organization", "Example")],
            &[],
        ),
        policy_key(
            vec![text("Policy", POLICY)],
            &[("Clients", &[("desktop", 1)])],
        ),
    ] {
        assert_includes(
            win32(&[], Ok(both)).await,
            "both a Policy value and Group Policy settings",
        );
    }
    // Not Configured clears a list policy's values but can leave its empty subkey behind.
    let cleared = policy_key(vec![text("Policy", POLICY)], &[("Clients", &[])]);
    assert_eq!(win32(&[], Ok(cleared)).await, source);
}

/// The document, null for no policy, or `error: <reason>`.
async fn document(registry: Vec<(String, RegistryKey)>) -> Value {
    let deps = machine(&[], None, Ok(registry));
    match read_managed_policy(&deps, "win32", &["codex", "claudeAgent"]).await {
        Ok(found) => found.map_or(Value::Null, |policy| policy.document),
        Err(error) => Value::from(format!("error: {}", error.reason)),
    }
}

// managedPolicyFile.test.ts "builds the policy from the values the Group Policy template writes"
#[tokio::test]
async fn builds_the_policy_from_the_values_the_group_policy_template_writes() {
    let organization = || text("Organization", "Société 日本 ✓");
    let full = policy_key(
        vec![
            organization(),
            text("SupportUrl", ""),
            // Registry names ignore case.
            text("maxRuntimeMode", "auto-accept-edits"),
            text(
                "Settings",
                r#"{"enableAgentBrowserAccess": {"value": false, "locked": true}}"#,
            ),
            text("UpdatesMode", "off"),
            dword("AllowNightly", 1),
            dword("Updates", 1),
            dword("Clients", 1),
            dword("AllowedDrivers", 1),
        ],
        // Registry names ignore case, so a subkey written in other case still counts.
        &[
            (
                "clients",
                &[("Desktop", 1), ("LOCAL-BROWSER", 1), ("REMOTE", 1)],
            ),
            (
                "AllowedDrivers",
                &[("Codex", 1), ("CLAUDEAGENT", 1), ("UnknownDriver", 1)],
            ),
        ],
    );
    assert_eq!(
        document(full).await,
        json!({
            "schemaVersion": 1,
            "organization": "Société 日本 ✓",
            "settings": { "enableAgentBrowserAccess": { "value": false, "locked": true } },
            "limits": {
                "maxRuntimeMode": "auto-accept-edits",
                "updates": { "mode": "off", "allowNightly": true },
                "clients": ["desktop", "local-browser", "remote"],
                "providers": { "allowedDrivers": ["codex", "claudeAgent", "UnknownDriver"] },
            },
        })
    );

    // Disabling a policy leaves each checkbox's falseValue behind; it restricts nothing.
    let no_drivers: (&str, &[(&str, i64)]) =
        ("AllowedDrivers", &[("codex", 0), ("claudeAgent", 0)]);
    let disabled = policy_key(
        vec![
            organization(),
            dword("Clients", 0),
            dword("AllowedDrivers", 0),
            dword("Updates", 0),
            dword("AllowNightly", 0),
        ],
        &[
            (
                "Clients",
                &[("desktop", 0), ("local-browser", 0), ("remote", 0)],
            ),
            no_drivers,
        ],
    );
    assert_eq!(
        document(disabled).await,
        json!({ "schemaVersion": 1, "organization": "Société 日本 ✓" })
    );
    // With nothing else configured, that is no policy rather than one missing Organization.
    let only_disabled = policy_key(vec![dword("AllowedDrivers", 0)], &[no_drivers]);
    assert_eq!(document(only_disabled).await, Value::Null);
    assert_eq!(document(policy_key(Vec::new(), &[])).await, Value::Null);

    // Anything the template does not write fails closed rather than being ignored.
    let clients = |boxes| {
        policy_key(
            vec![organization(), dword("Clients", 1)],
            &[("Clients", boxes)],
        )
    };
    let mut nested = clients(&[("desktop", 1)]);
    nested[1].1.subkeys = vec!["Nested".to_string()];
    for (registry, reason) in [
        (
            policy_key(vec![organization(), dword("WebhookTasks", 2)], &[]),
            "DWORD of 0 or 1",
        ),
        (
            policy_key(vec![organization(), text("MaxMode", "auto")], &[]),
            "not an Ortres policy value",
        ),
        (
            policy_key(vec![organization()], &[("Other", &[("x", 1)])]),
            "Other is not an Ortres policy key",
        ),
        (nested, "Clients\\Nested is not an Ortres policy key"),
        (
            policy_key(vec![organization(), text("Settings", "{")], &[]),
            "not valid JSON",
        ),
        (
            policy_key(vec![organization(), dword("Clients", 2)], &[]),
            "DWORD of 0 or 1",
        ),
        (
            clients(&[("UnknownClient", 1)]),
            "does not match the policy schema",
        ),
        (
            clients(&[("desktop", 0)]),
            "does not match the policy schema",
        ),
        (
            policy_key(vec![dword("Organization", 1)], &[]),
            "Organization must be a string",
        ),
        // REG_EXPAND_SZ would fill in the reading user's variables.
        (
            policy_key(vec![other("Organization")], &[]),
            "Organization must be a string",
        ),
        (
            policy_key(vec![text("MaxRuntimeMode", "auto-accept-edits")], &[]),
            "set the Organization policy whenever another Ortres policy is set",
        ),
    ] {
        let answer = document(registry).await;
        assert_includes(answer.as_str().map(str::to_string), reason);
    }
}

/// The policy file as `fs.readFileString` decodes it (`TextDecoder`).
fn organization_of(bytes: &[u8]) -> Result<Value, String> {
    let bytes = bytes.to_vec();
    let deps = PlatformPolicyDeps {
        file_exists: Arc::new(|_| Ok(true)),
        read_file: Arc::new(move |_| Ok(bytes.clone())),
        ..machine(&[], None, Ok(Vec::new()))
    };
    read_managed_policy_file(&deps, "/policy.json")
        .map(|found| found.unwrap()["organization"].clone())
        .map_err(|error| error.reason)
}

#[test]
fn a_policy_file_may_start_with_one_byte_order_mark() {
    let marked = [b"\xef\xbb\xbf".as_slice(), POLICY.as_bytes()].concat();
    assert_eq!(organization_of(&marked), Ok(json!("Example Corp")));
    let twice = [b"\xef\xbb\xbf".as_slice(), marked.as_slice()].concat();
    assert_includes(organization_of(&twice).err(), "not valid JSON");
}

#[test]
fn invalid_utf8_in_a_policy_file_becomes_the_replacement_character() {
    let latin1 = POLICY.replace("Example", "Caf?").into_bytes();
    let latin1: Vec<u8> = latin1
        .into_iter()
        .map(|byte| if byte == b'?' { 0xe9 } else { byte })
        .collect();
    assert_eq!(organization_of(&latin1), Ok(json!("Caf\u{fffd} Corp")));
}
