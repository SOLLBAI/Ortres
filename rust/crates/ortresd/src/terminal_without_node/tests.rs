//! Repeats the environments of `rust/fixtures/golden/forge_without_node`, and asks for the rest as
//! the terminals, previews and devices of this process do.

use std::sync::Mutex;
use std::time::Duration;

use ortres_shared::host_process;
use pretty_assertions::assert_eq;

use super::*;

const LIMIT: Duration = Duration::from_secs(30);

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden/forge_without_node/node.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

/// A server with these settings, which a patch replaces, and one secret.
fn server(settings: Option<Value>, state_dir: &Path) -> NodeCalls {
    let settings = Arc::new(Mutex::new(settings));
    let written = Arc::clone(&settings);
    let read: ReadSettings = Arc::new(move || {
        let settings = settings.lock().unwrap().clone().map(Arc::new);
        std::future::ready(settings).boxed()
    });
    let devices = Devices::new(
        Arc::clone(&read),
        Arc::new(move |patch| {
            let mut settings = written.lock().unwrap();
            for (key, value) in patch.as_object().unwrap() {
                settings.as_mut().unwrap()[key] = value.clone();
            }
            std::future::ready(Ok(())).boxed()
        }),
        Arc::new(|references| {
            let values = references.iter().map(|reference| {
                (reference.reference == "op://made/up").then(|| "made-up-value".to_owned())
            });
            std::future::ready(values.collect()).boxed()
        }),
    );
    let node = NodeCalls::default();
    node.answer_here(answer_here(Inputs {
        settings: read,
        devices,
        state_dir: state_dir.to_owned(),
    }));
    node
}

#[tokio::test]
async fn resolves_the_environment_of_a_provider_as_node_does() {
    let golden = golden();
    let home = host_process::home_directory().replace('\\', "/");
    let node = server(
        Some(golden["terminalSettings"].clone()),
        Path::new("unused"),
    );
    for case in golden["environments"].as_array().unwrap() {
        let input = &case["input"];
        let answer = node.call(PROVIDER_ENVIRONMENT, input.clone(), LIMIT).await;
        let answer = answer.unwrap().to_string().replace("\\\\", "/");
        let answer: Value = serde_json::from_str(&answer.replace(&home, "$")).unwrap();
        assert_eq!(answer, case["answer"], "{input}");
    }
}

#[tokio::test]
async fn says_that_the_settings_cannot_be_read() {
    let node = server(None, Path::new("unused"));
    let input = json!({ "providerInstanceId": "codex", "env": {} });
    let answer = node.call(PROVIDER_ENVIRONMENT, input, LIMIT).await.unwrap();
    assert_eq!(answer["error"]["_tag"], "TerminalProviderEnvironmentError");
}

#[tokio::test]
async fn a_launch_restores_nothing_without_running_threads() {
    let node = server(None, Path::new("unused"));
    let input = json!({ "threadId": "made-up", "cwd": "/made/up" });
    let prepared = node.call(PREPARE_LAUNCH, input.clone(), LIMIT).await;
    assert_eq!(prepared, Ok(Value::Null));
    let restored = node.call(RESTORE_WORKTREE, input, LIMIT).await;
    assert_eq!(restored, Ok(json!(false)));
}

#[tokio::test]
async fn clears_only_the_profile_that_is_named() {
    let home = tempfile::tempdir().unwrap();
    let node = server(None, home.path());
    let profiles = home.path().join("server-browser").join("profiles");
    let folders = ["work", "a%2Fb", "%2E%2E", "incognito", "kept"].map(|name| profiles.join(name));
    for folder in &folders {
        std::fs::create_dir_all(folder.join("Default")).unwrap();
    }
    for profile in ["work", "a/b", "..", "incognito", "unknown"] {
        let cleared = node.call(
            "previewClearProfile",
            json!({ "profileId": profile }),
            LIMIT,
        );
        assert_eq!(cleared.await, Ok(json!({})), "{profile}");
    }
    let left = folders.map(|folder| folder.exists());
    assert_eq!(left, [false, false, false, true, true]);
    let refused = node.call("previewClearProfile", json!({ "profileId": "" }), LIMIT);
    assert!(refused.await.is_err());
    assert!(profiles.is_dir());
}

#[tokio::test]
async fn hands_the_devices_their_settings_and_secrets() {
    let settings = json!({
        "enableDeviceSupport": false,
        "enableAgentDeviceAccess": true,
        "deviceOnboardingCompleted": false,
        "deviceHosts": [],
        "easDeviceHosts": [],
        "simlockDeviceHosts": [],
        "simlockDeviceHostsEnabled": false,
        "secretProviders": { "vault": { "kind": "onepassword", "label": "Team", "config": 1 } },
        "defaultAutoPull": true,
    });
    let mut expected = settings.clone();
    expected["enableDeviceSupport"] = json!(true);
    expected["secretProviders"] = json!({ "vault": { "label": "Team" } });
    expected
        .as_object_mut()
        .unwrap()
        .shift_remove("defaultAutoPull");
    let node = server(Some(settings), Path::new("unused"));
    for revision in 1..3 {
        let patch = json!({ "enableDeviceSupport": true });
        let saved = node.call(UPDATE_SETTINGS, patch, LIMIT).await;
        assert_eq!(
            saved,
            Ok(json!({ "revision": revision, "settings": expected }))
        );
    }

    let references = json!([
        { "provider": "vault", "reference": "op://made/up" },
        { "provider": "vault", "reference": "op://made/unknown" },
    ]);
    let secrets = node.call(READ_SECRETS, references, LIMIT).await;
    assert_eq!(secrets, Ok(json!(["made-up-value", null])));
    assert!(node.call(READ_SECRETS, json!([1]), LIMIT).await.is_err());
}

#[tokio::test]
async fn knows_no_browser_and_no_other_tag() {
    let node = server(None, Path::new("unused"));
    let state = node.call("previewServerState", Value::Null, LIMIT).await;
    let expected = json!({ "pids": [std::process::id()], "commandVariables": [] });
    assert_eq!(state, Ok(expected));
    for tag in ["previewBeforeClose", "previewCommandStop"] {
        assert_eq!(node.call(tag, json!({}), LIMIT).await, Ok(Value::Null));
    }
    assert!(node.call("anotherTag", json!({}), LIMIT).await.is_err());
}
