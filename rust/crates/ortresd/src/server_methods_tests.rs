#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use ortres_protocol::{CauseReason, Exit, FromServer, Session};
use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_clone_node::test_node;
use crate::source_control::server_source_control_host::process::VcsProcess;
use crate::source_control::source_control_services::{self, SourceControlInputs};

/// Names the fixture folder in a process that [`with_tools`] started.
const TOOLS: &str = "ORTRESD_TEST_TOOLS";

fn golden(method: &str, file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/golden")
        .join(method)
        .join(file);
    std::fs::read_to_string(path).unwrap()
}

fn recorded(method: &str) -> Vec<Value> {
    golden(method, "node.ndjson")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// `Option` prints an `_id` the wire leaves out.
fn on_the_wire(value: &Value) -> Value {
    match value {
        Value::Object(fields) => fields
            .iter()
            .filter(|(name, value)| *name != "_id" || *value != "Option")
            .map(|(name, value)| (name.clone(), on_the_wire(value)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        Value::Array(items) => items.iter().map(on_the_wire).collect(),
        other => other.clone(),
    }
}

fn expected(case: &Value) -> Result<Value, Failure> {
    match case["exit"].get("ok") {
        Some(value) => Ok(on_the_wire(value)),
        None => Err(Failure::Fail(
            case["exit"]["err"]["reasons"][0]["error"].clone(),
        )),
    }
}

fn methods(refuses_updates: bool) -> ServerMethods {
    ServerMethods::new(ServerMethodsInput {
        node: Arc::default(),
        source_control: None,
        node_cwd: None,
        refuses_updates,
    })
}

/// Installs the fake command-line tools of a `tools.json`: each answers by one of its arguments.
fn install(tools: &Value, folder: &Path) {
    for (tool, spec) in tools.as_object().unwrap() {
        let argument = &spec["argument"];
        let mut script = if cfg!(windows) {
            "@echo off\r\n".to_owned()
        } else {
            "#!/bin/sh\nhere=\"${0%/*}\"\nprint() { while IFS= read -r line; do printf '%s\\n' \"$line\"; done < \"$here/$1\"; }\n"
                .to_owned()
        };
        for (index, answer) in spec["answers"].as_array().unwrap().iter().enumerate() {
            for (stream, extension) in [("stdout", "out"), ("stderr", "err")] {
                let text = answer[stream].as_str().unwrap_or_default();
                std::fs::write(folder.join(format!("{tool}.{index}.{extension}")), text).unwrap();
            }
            let when = answer["when"].as_str().unwrap();
            let exit = answer["exit"].as_i64().unwrap_or(0);
            let file = format!("{tool}.{index}");
            script += &if cfg!(windows) {
                format!(
                    "if \"%~{argument}\"==\"{when}\" (type \"%~dp0{file}.out\" & type \"%~dp0{file}.err\" 1>&2 & exit /b {exit})\r\n"
                )
            } else {
                format!(
                    "if [ \"${argument}\" = '{when}' ]; then print {file}.out; print {file}.err >&2; exit {exit}; fi\n"
                )
            };
        }
        script += if cfg!(windows) {
            "exit /b 1\r\n"
        } else {
            "exit 1\n"
        };
        let path = folder.join(if cfg!(windows) {
            format!("{tool}.cmd")
        } else {
            tool.clone()
        });
        std::fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}

/// Runs the test `name` again in a process that finds `tools` on its `PATH` and nothing else, as
/// the recorded Node server did. `case` tells that process what to do.
fn with_tools(name: &str, case: &str, tools: &Value) {
    let folder = tempfile::tempdir().unwrap();
    let bin = folder.path().join("bin");
    let home = folder.path().join("home");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    install(tools, &bin);
    let (_, module) = module_path!().split_once("::").unwrap();
    let mut path = vec![bin];
    if let Some(root) = std::env::var_os("SystemRoot") {
        path.push(PathBuf::from(root).join("System32"));
    }
    let mut again = std::process::Command::new(std::env::current_exe().unwrap());
    again
        .args(["--exact", &format!("{module}::{name}"), "--nocapture"])
        .env_clear()
        .env(TOOLS, case)
        .env("PATH", std::env::join_paths(path).unwrap());
    for variable in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        again.env(variable, &home);
    }
    for variable in ["SystemRoot", "ComSpec", "LD_LIBRARY_PATH"] {
        if let Some(value) = std::env::var_os(variable) {
            again.env(variable, value);
        }
    }
    let done = again
        .env("PATHEXT", ".COM;.EXE;.BAT;.CMD")
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&done.stdout);
    // A filter that matches nothing also succeeds.
    assert!(
        done.status.success() && output.contains("1 passed"),
        "{case}: {output}{}",
        String::from_utf8_lossy(&done.stderr)
    );
}

#[tokio::test]
async fn looks_releases_up_through_npm_as_node_did() {
    if std::env::var_os(TOOLS).is_none() {
        let tools = serde_json::from_str(&golden(NPM_RELEASE, "tools.json")).unwrap();
        with_tools("looks_releases_up_through_npm_as_node_did", "npm", &tools);
        return;
    }
    let methods = methods(false);
    let cases = recorded(NPM_RELEASE);
    assert_eq!(cases.len(), 6);
    for case in cases {
        let payload = case["payload"].clone();
        assert!(is_local(NPM_RELEASE, &payload), "{payload}");
        assert_eq!(
            methods.answer(NPM_RELEASE, payload).await,
            expected(&case),
            "{}",
            case["name"]
        );
    }
}

/// Every service discovery reads, over this process's own environment.
async fn source_control(folder: &Path, settings: Value) -> Arc<SourceControlServices> {
    let environment = HostServices::process().environment;
    let inputs = SourceControlInputs {
        read_settings: Arc::new(move || Some(settings.clone())),
        processes: Arc::new(VcsProcess::new(
            host_process::platform(),
            environment.clone(),
        )),
        environment,
        working_directory: host_process::working_directory(),
        ..source_control_services::tests::inputs(folder, false)
    };
    Arc::new(
        Box::pin(source_control_services::make(inputs))
            .await
            .expect("services"),
    )
}

#[tokio::test]
async fn discovers_source_control_as_node_did() {
    let Some(name) = std::env::var_os(TOOLS) else {
        let tools: Value =
            serde_json::from_str(&golden(DISCOVER_SOURCE_CONTROL, "tools.json")).unwrap();
        for (case, tools) in tools.as_object().unwrap() {
            with_tools("discovers_source_control_as_node_did", case, tools);
        }
        return;
    };
    let folder = tempfile::tempdir().unwrap();
    let node =
        test_node::start(|_, _| Exit::Success(json!({ "PATH": std::env::var("PATH").unwrap() })));
    let cwd = host_process::working_directory();
    let methods = ServerMethods::new(ServerMethodsInput {
        node: Arc::clone(&node.node),
        source_control: Some(source_control(folder.path(), json!({})).await),
        node_cwd: Some(cwd.clone()),
        refuses_updates: false,
    });
    let case = recorded(DISCOVER_SOURCE_CONTROL)
        .into_iter()
        .find(|case| case["name"].as_str() == name.to_str())
        .unwrap();
    let node_said = expected(&case).unwrap().to_string();
    let cwd = json!(cwd).to_string();
    let node_said: Value =
        serde_json::from_str(&node_said.replace("<cwd>", cwd.trim_matches('"'))).unwrap();
    let found = Box::pin(methods.answer(DISCOVER_SOURCE_CONTROL, json!({})))
        .await
        .unwrap();
    assert_eq!(found, node_said);
    // Within the window the shell is not read again, and nothing changed to tell Node of.
    Box::pin(methods.answer(DISCOVER_SOURCE_CONTROL, json!({})))
        .await
        .unwrap();
    let expected: &[&str] = if cfg!(windows) {
        &[]
    } else {
        &["sourceControlRefreshPath"]
    };
    let asked = node.asked();
    let asked: Vec<_> = asked.iter().map(|(tag, _)| tag.as_str()).collect();
    assert_eq!(asked, expected);
}

#[tokio::test]
async fn leaves_discovery_with_node_when_it_cannot_answer_like_it() {
    let folder = tempfile::tempdir().unwrap();
    let cwd = host_process::working_directory();
    let secret = json!({ "sourceControlHosts": { "github": {
        "tokens": { "github.com": { "provider": "vault", "reference": "item" } },
    } } });
    for (name, settings, node_cwd) in [
        ("another folder", json!({}), Some("/elsewhere".to_owned())),
        ("a silent server", json!({}), None),
        ("a secret reference", secret, Some(cwd)),
    ] {
        let services = source_control(folder.path(), settings).await;
        if name == "a secret reference" && services.require_settings().is_ok() {
            panic!("the settings of this case name no secret");
        }
        let methods = ServerMethods::new(ServerMethodsInput {
            node: Arc::default(),
            source_control: Some(services),
            node_cwd,
            refuses_updates: false,
        });
        assert_eq!(
            methods.answer(DISCOVER_SOURCE_CONTROL, json!({})).await,
            Err(hand_back()),
            "{name}"
        );
    }
}

#[tokio::test]
async fn reports_the_host_in_the_shape_node_did() {
    let methods = methods(false);
    let ours = methods.answer(HOST_RESOURCES, json!({})).await.unwrap();
    let case = &recorded(HOST_RESOURCES)[0];
    let node = expected(case).unwrap();
    let names = |value: &Value| {
        value
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    let sorted = |mut names: Vec<String>| {
        names.sort();
        names
    };
    assert_eq!(sorted(names(&ours)), sorted(names(&node)));
    for value in [&ours, &node] {
        for name in [
            "sampledAt",
            "cpuCount",
            "availableMemoryBytes",
            "totalMemoryBytes",
        ] {
            assert!(
                value[name].as_u64().is_some_and(|value| value > 0),
                "{name}"
            );
        }
        assert!(value["availableMemoryBytes"].as_u64() <= value["totalMemoryBytes"].as_u64());
        let cpu = &value["cpuUtilization"];
        assert!(cpu.is_null() || cpu.as_f64().is_some_and(|cpu| (0.0..=1.0).contains(&cpu)));
    }
    // Two connections share one sample.
    assert_eq!(methods.answer(HOST_RESOURCES, json!({})).await, Ok(ours));
}

#[tokio::test]
async fn refuses_updates_as_node_did_only_where_none_can_start() {
    let (refusing, able) = (methods(true), methods(false));
    let cases = recorded(UPDATE);
    assert_eq!(cases.len(), 5);
    for case in cases {
        let tag = case["method"].as_str().unwrap();
        let payload = case["payload"].clone();
        assert!(is_local(tag, &payload), "{payload}");
        let answer = async |methods: &ServerMethods| {
            if tag == UPDATE_WITH_PROGRESS {
                methods.update(payload.clone()).await.map(|_| Value::Null)
            } else {
                methods.answer(tag, payload.clone()).await
            }
        };
        assert_eq!(answer(&refusing).await, expected(&case), "{}", case["name"]);
        // A launcher or a desktop app may carry it out, but Node does not say what it has.
        assert_eq!(
            answer(&able).await,
            Err(hand_back_because(HandBack::NodeCall)),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn takes_only_the_inputs_node_reads_the_same_way() {
    let update = json!({
        "targetVersion": "1.2.3", "channel": "latest",
        "targetDatabaseMigration": 4, "stageOnly": false,
    });
    for (tag, payload) in [
        (HOST_RESOURCES, json!({})),
        (DISCOVER_SOURCE_CONTROL, json!({})),
        (NPM_RELEASE, json!({ "spec": "nightly" })),
        (UPDATE, json!({ "targetVersion": "1.2.3" })),
        (UPDATE_WITH_PROGRESS, update),
        (COMMIT_DESKTOP_UPDATE, json!({ "requestId": "r" })),
    ] {
        assert!(handles(tag), "{tag}");
        assert!(is_local(tag, &payload), "{tag} {payload}");
        assert!(!is_local(tag, &Value::Null), "{tag}");
        let mut extra = payload;
        extra["other"] = json!(1);
        assert!(!is_local(tag, &extra), "{tag}");
    }
    let mut refused = vec![
        (NPM_RELEASE, json!({})),
        (NPM_RELEASE, json!({ "spec": "^1.0.0" })),
        (NPM_RELEASE, json!({ "spec": 1 })),
        (COMMIT_DESKTOP_UPDATE, json!({})),
        (COMMIT_DESKTOP_UPDATE, json!({ "requestId": " r" })),
    ];
    for tag in [UPDATE, UPDATE_WITH_PROGRESS] {
        for (name, value) in [
            ("targetVersion", json!("")),
            ("targetVersion", json!("1.2.3 ")),
            ("channel", json!("beta")),
            ("channel", Value::Null),
            ("targetDatabaseMigration", json!(1.5)),
            ("stageOnly", json!("yes")),
        ] {
            let mut payload = json!({ "targetVersion": "1.2.3" });
            payload[name] = value;
            refused.push((tag, payload));
        }
        refused.push((tag, json!({ "stageOnly": true })));
    }
    for (tag, payload) in refused {
        assert!(!is_local(tag, &payload), "{tag} {payload}");
    }
}

#[tokio::test]
async fn asks_for_the_scope_node_does() {
    let update = json!({ "targetVersion": "1.2.3" });
    let methods = Arc::new(methods(true));
    for (tag, payload, needed) in [
        (HOST_RESOURCES, json!({}), "orchestration:read"),
        (
            NPM_RELEASE,
            json!({ "spec": "latest" }),
            "orchestration:read",
        ),
        (DISCOVER_SOURCE_CONTROL, json!({}), "orchestration:read"),
        (UPDATE, update.clone(), "environment:maintain"),
        (UPDATE_WITH_PROGRESS, update, "environment:maintain"),
        (
            COMMIT_DESKTOP_UPDATE,
            json!({ "requestId": "r" }),
            "environment:maintain",
        ),
    ] {
        let refuse: RequireScope = Arc::new(|scope| Err(Failure::Fail(json!(scope))));
        let router = routes(Router::new(), refuse, &methods);
        let mut session = Session::new(Arc::new(router), Vec::new());
        let request = json!({
            "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [],
        });
        assert_eq!(session.handle_value(&request), Vec::new(), "{tag}");
        let FromServer::Exit { exit, .. } = session.next().await else {
            panic!("{tag} did not end");
        };
        assert_eq!(
            exit,
            Exit::Failure(vec![CauseReason::Fail(json!(needed))]),
            "{tag}"
        );
    }
}

#[tokio::test]
async fn leaves_provider_updates_it_cannot_do_with_node() {
    let codex = json!({ "provider": "codex" });
    let handed_back = |because| Err(hand_back_because(because));
    // Installers run in the folder of the server.
    assert_eq!(
        methods(false).answer(UPDATE_PROVIDER, codex.clone()).await,
        handed_back(HandBack::Unsupported)
    );
    let methods = ServerMethods::new(ServerMethodsInput {
        node: Arc::default(),
        source_control: None,
        node_cwd: Some(host_process::working_directory()),
        refuses_updates: false,
    });
    assert_eq!(
        methods.answer(UPDATE_PROVIDER, codex).await,
        handed_back(HandBack::NodeCall)
    );
    // Node installs its runtime while no installs are owned here.
    assert_eq!(
        methods
            .answer(UPDATE_PROVIDER, json!({ "provider": "antigravity" }))
            .await,
        handed_back(HandBack::Unsupported)
    );
}

#[test]
fn reads_only_provider_updates_that_node_would_keep_as_they_are() {
    let local = |payload: Value| is_local(UPDATE_PROVIDER, &payload);
    assert!(local(json!({ "provider": "codex" })));
    assert!(local(
        json!({ "provider": "codex", "instanceId": "codex_work", "targetVersion": "1.2.3" })
    ));
    assert!(!local(json!({ "instanceId": "codex" })));
    assert!(!local(json!({ "provider": " codex" })));
    assert!(!local(
        json!({ "provider": "codex", "targetVersion": " 1.2.3" })
    ));
    assert!(!local(json!({ "provider": "codex", "instanceId": null })));
    assert!(!local(json!({ "provider": "codex", "more": 1 })));
    assert_eq!(scope(UPDATE_PROVIDER), "providers:manage");
}
