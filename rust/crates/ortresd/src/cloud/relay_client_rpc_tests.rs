#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::Path;

use pretty_assertions::assert_eq;

use super::*;

const RECORDING: &str = include_str!("../../../../fixtures/golden/cloud.relayClient/node.ndjson");

/// Recorded on Windows; an executable fake can only be written where a script runs.
fn runs_a_fake(case: &str) -> bool {
    !(case.ends_with(".override") || case.ends_with(".managed") || case.ends_with(".path"))
}

#[cfg(unix)]
fn fake(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
    std::fs::write(path, "#!/bin/sh\necho 'cloudflared version 2026.10.4'\n").expect("fake");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("mode");
}

#[cfg(not(unix))]
fn fake(_: &Path) {
    panic!("no fake executable here");
}

fn executable() -> &'static str {
    if cfg!(windows) {
        "cloudflared.exe"
    } else {
        "cloudflared"
    }
}

/// The recorded answer as this machine spells it.
fn localized(value: &Value, base: &str) -> Value {
    match value {
        Value::String(text) if text.starts_with("<base>") => {
            let platform = ortres_shared::host_process::platform();
            let arch = ortres_shared::host_process::architecture();
            let text = text
                .replace("win32-x64", &format!("{platform}-{arch}"))
                .replace("cloudflared.exe", executable())
                .replace('/', std::path::MAIN_SEPARATOR_STR)
                .replace("<base>", base);
            Value::String(text)
        }
        Value::Array(items) => items.iter().map(|item| localized(item, base)).collect(),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, item)| (name.clone(), localized(item, base)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The server each case was recorded on.
fn server(case: &str, base: &Path) -> RelayClientEnvironment {
    let mut environment = RelayClientEnvironment {
        executable_override: None,
        path: Some(base.join("onpath").to_string_lossy().into_owned()),
    };
    let kind = case.rsplit('.').next().expect("kind");
    match kind {
        "override_missing" => {
            let nothing = base.join("nothing").join(executable());
            environment.executable_override = Some(nothing.to_string_lossy().into_owned());
        }
        "override" => {
            let path = base.join("override").join(executable());
            fake(&path);
            environment.executable_override = Some(path.to_string_lossy().into_owned());
        }
        "managed" => fake(
            &base
                .join("tools")
                .join("cloudflared")
                .join("2026.10.4")
                .join(format!(
                    "{}-{}",
                    ortres_shared::host_process::platform(),
                    ortres_shared::host_process::architecture()
                ))
                .join(executable()),
        ),
        "path" => fake(&base.join("onpath").join(executable())),
        "missing" => {}
        other => panic!("unknown case: {other}"),
    }
    environment
}

fn no_download() -> InstallServices {
    InstallServices {
        download: Arc::new(|_| panic!("no case downloads")),
        process_is_alive: |_| true,
    }
}

#[tokio::test]
async fn answers_like_node_in_the_recorded_cases() {
    let mut compared = 0;
    for line in RECORDING.lines() {
        let case: Value = serde_json::from_str(line).expect("case");
        let name = case["name"].as_str().expect("name");
        if cfg!(windows) && !runs_a_fake(name) {
            continue;
        }
        let folder = tempfile::tempdir().expect("folder");
        let base = folder.path().to_string_lossy().into_owned();
        let environment = server(name, folder.path());
        let client = client(folder.path());
        let answer = if case["method"] == STATUS {
            json!({ "ok": status(&client, &environment).await })
        } else {
            let mut chunks = Vec::new();
            let mut failure = None;
            let mut events = install(client, environment, no_download());
            while let Some(event) = events.next().await {
                match event {
                    Ok(values) => chunks.extend(values),
                    Err(Failure::Fail(error)) => failure = Some(error),
                    Err(other) => panic!("{other:?}"),
                }
            }
            match failure {
                Some(error) => json!({ "err": { "_id": "Cause", "reasons": [
                    { "_tag": "Fail", "error": error }
                ] } }),
                None => json!({ "ok": { "chunks": chunks } }),
            }
        };
        assert_eq!(answer, localized(&case["exit"], &base), "{name}");
        compared += 1;
    }
    assert_eq!(compared, if cfg!(windows) { 3 } else { 8 });
}

#[test]
fn takes_an_object_and_requires_the_scope_node_does() {
    assert!(is_valid_input(&json!({})));
    assert!(!is_valid_input(&json!(null)));
    assert!(!is_valid_input(&json!("x")));
    for (method, scope) in [(STATUS, STATUS_SCOPE), (INSTALL, INSTALL_SCOPE)] {
        assert_eq!(crate::rpc_scopes::required_scope(method), Some(scope));
    }
}
