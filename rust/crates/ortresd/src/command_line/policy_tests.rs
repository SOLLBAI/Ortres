//! Against what the Node commands printed and wrote
//! (rust/fixtures/golden/command_line/policy.json).

use ortres_shared::managed_policy_file::run::{
    WINDOWS_POLICY_SUBKEY, windows_policy_lists, windows_policy_values,
};
use pretty_assertions::assert_eq;
use serde_json::{Map, Value};

use super::super::tests::{Machine, invocation, plain, refuses_as_node_does};
use super::*;
use crate::policy::managed_policy::from_document;

const NODE: &str = include_str!("../../../../fixtures/golden/command_line/policy.json");
const FILES: [&str; 3] = [
    "windows/t3code.admx",
    "windows/en-US/t3code.adml",
    "macos/t3code.mobileconfig",
];

fn golden() -> Value {
    serde_json::from_str(NODE).unwrap()
}

fn policy_of(document: Option<Value>) -> ManagedPolicy {
    from_document("/etc/t3code/policy.json", document, "linux").unwrap()
}

/// What the command prints where no policy is installed.
fn answer(invocation: &Invocation, machine: &Machine) -> Result<String, Failure> {
    let host = &machine.host;
    let text = match invocation.path[1] {
        "check" => check(invocation, host)?,
        "settings" => settings()?,
        "show" => show(&policy_of(None), &machine.home)?,
        _ => {
            let mut said = Vec::new();
            templates(invocation, host, &mut |file| {
                said.push(file.display().to_string());
            })?;
            said.join("\n")
        }
    };
    Ok(format!("{text}\n"))
}

#[test]
fn reads_and_refuses_command_lines_as_node_does() {
    refuses_as_node_does(&golden()["parsed"]);
}

#[tokio::test]
async fn prints_and_writes_what_node_does() {
    let pid = std::process::id().to_string();
    for case in golden()["cases"].as_array().unwrap() {
        let machine = Machine::new().await;
        let root = &machine.root;
        if let Some(policy) = case.get("policy") {
            let text = policy
                .as_str()
                .map_or_else(|| policy.to_string(), str::to_owned);
            std::fs::write(Path::new(root).join("user/policy.json"), text).unwrap();
        }
        if let Some(server) = case.get("server") {
            let text = server.to_string().replace("\"{pid}\"", &pid);
            std::fs::write(machine.home.runtime_state(), text).unwrap();
        }
        let args: Vec<String> = serde_json::from_value(case["args"].clone()).unwrap();
        let args: Vec<_> = args.iter().map(|arg| arg.replacen('$', root, 1)).collect();
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        let shown = |text: &str| plain(text, root).replace(&format!("pid {pid}"), "pid {pid}");
        let printed = match answer(&invocation(&args), &machine) {
            Ok(stdout) => json!([shown(&stdout), null]),
            Err(Failure(message)) => json!([null, shown(&message)]),
        };
        let name = &case["args"];
        assert_eq!(printed, json!([case["stdout"], case["message"]]), "{name}");
        let mut made = Map::new();
        for file in FILES {
            if let Ok(text) = std::fs::read_to_string(Path::new(root).join("app/made").join(file)) {
                made.insert(file.to_owned(), plain(&text, root).into());
            }
        }
        assert_eq!(Value::Object(made), case["made"], "{name}");
    }
}

#[tokio::test]
async fn tells_whether_the_server_loaded_the_installed_policy() {
    let machine = Machine::new().await;
    let policy = |organization: &str| {
        policy_of(Some(
            json!({ "schemaVersion": 1, "organization": organization }),
        ))
    };
    let installed = policy("Example Corp");
    let running = |loaded: Option<&ManagedPolicy>| {
        let loaded = loaded.map(|loaded| loaded_policy(loaded).unwrap().unwrap());
        let loaded = loaded.map(|loaded| {
            json!({
                "source": loaded.source,
                "organization": loaded.organization,
                "fingerprint": loaded.fingerprint,
            })
        });
        let state = json!({
            "version": 1,
            "pid": std::process::id(),
            "port": 3773,
            "origin": "http://127.0.0.1:3773",
            "startedAt": "2026-01-01T00:00:00.000Z",
            "managedPolicy": loaded,
        });
        std::fs::write(machine.home.runtime_state(), state.to_string()).unwrap();
        show(&installed, &machine.home).unwrap()
    };
    let same = running(Some(&installed));
    assert!(
        same.starts_with("Managed by Example Corp (/etc/t3code/policy.json, "),
        "{same}"
    );
    assert!(same.ends_with(" loaded this policy."), "{same}");
    let other = running(Some(&policy("Other Corp")));
    let expected = "loaded Other Corp's policy from /etc/t3code/policy.json (fingerprint ";
    assert!(other.contains(expected), "{other}");
    let none = running(None);
    assert!(
        none.contains(" loaded no policy. Restart Ortres "),
        "{none}"
    );
}

/// Otherwise an administrator could not set it by Group Policy.
#[test]
fn has_a_control_for_every_value_that_the_registry_reader_takes() {
    let admx = windows_admx();
    for (name, _, _) in windows_policy_values() {
        assert!(admx.contains(&format!("valueName=\"{name}\"")), "{name}");
    }
    for (list, _) in windows_policy_lists() {
        let key = format!("key=\"{WINDOWS_POLICY_SUBKEY}\\{list}\"");
        assert!(admx.contains(&key), "{list}");
    }
}
