#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! rust/fixtures/golden/shell.openInEditor, replayed over the route clients call.

use std::sync::Mutex;

use futures::channel::mpsc;
use ortres_protocol::{CallError, Client, ClientOptions, Router, ServerOptions, serve_connection};
use pretty_assertions::assert_eq;

use super::super::is_usable_file_manager_command::tests::{services, succeed};
use super::*;
use crate::shell_open_in_editor::{SHELL_OPEN_IN_EDITOR, is_valid_input, route};

const POWERSHELL: &str = "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";

struct Recorded {
    answers: Value,
    spawned: Mutex<Vec<Value>>,
}

impl Recorded {
    fn answer(&self, command: &StandardCommand) -> std::io::Result<(String, i64)> {
        // `expand_home_path` joins with the host separator.
        let args = command.args.iter();
        let args: Vec<String> = args
            .map(|arg| arg.replace("\\Users\\server\\", "/Users/server/"))
            .collect();
        self.spawned.lock().unwrap().push(json!({
            "command": command.command,
            "args": args,
            "detached": command.options.detached,
            "env": command.env,
        }));
        let name = command.command.rsplit(['/', '\\']).next().unwrap();
        let answer = &self.answers[name.strip_suffix(".exe").unwrap_or(name)];
        if let Some(error) = answer["error"].as_str() {
            let kind = std::io::ErrorKind::PermissionDenied;
            return Err(std::io::Error::new(kind, error));
        }
        let stdout = answer["stdout"].as_str().unwrap_or_default().to_owned();
        Ok((stdout, answer["exitCode"].as_i64().unwrap_or(0)))
    }
}

impl ChildProcessSpawner for Recorded {
    fn output(&self, command: StandardCommand) -> BoxFuture<'_, std::io::Result<(String, i64)>> {
        Box::pin(std::future::ready(self.answer(&command)))
    }

    fn spawn_unref(&self, command: StandardCommand) -> BoxFuture<'_, std::io::Result<()>> {
        Box::pin(std::future::ready(self.answer(&command).map(drop)))
    }
}

fn texts(value: &Value) -> Vec<String> {
    let values = value.as_array().into_iter().flatten();
    values
        .map(|text| text.as_str().unwrap().to_owned())
        .collect()
}

fn client(scopes: &[&str], launcher: ExternalLauncher) -> Client {
    let scopes = scopes.iter().map(|scope| (*scope).to_owned()).collect();
    let launcher = Arc::new(launcher);
    let router = route(Router::new(), &Arc::new(scopes), move || launcher.clone());
    let (to_server, from_client) = mpsc::unbounded::<String>();
    let (to_client, from_server) = mpsc::unbounded::<String>();
    tokio::spawn(serve_connection(
        from_client,
        to_client,
        Arc::new(router),
        ServerOptions::default(),
    ));
    let (client, driver) = Client::connect(from_server, to_server, ClientOptions::default());
    tokio::spawn(driver);
    client
}

#[tokio::test]
async fn launches_what_node_launches() {
    let golden = include_str!("../../../../../fixtures/golden/shell.openInEditor/node.json");
    let golden: Vec<Value> = serde_json::from_str(golden).unwrap();
    assert_eq!(golden.len(), 25);
    for case in golden {
        let name = case["name"].as_str().unwrap();
        let platform = case["platform"].as_str().unwrap();
        let env: Vec<(String, String)> = serde_json::from_value::<Env>(case["env"].clone())
            .unwrap()
            .into_iter()
            .collect();
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let commands = texts(&case["commands"]);
        let commands: Vec<&str> = (commands.iter())
            .map(|command| match command.as_str() {
                "powershell" => POWERSHELL,
                command => command,
            })
            .collect();
        let (mut services, _) = services(platform, &env, &commands, succeed());
        let recorded = Arc::new(Recorded {
            answers: case["answers"].clone(),
            spawned: Mutex::default(),
        });
        services.spawner = recorded.clone();
        let folders = texts(&case["folders"]);
        let mut paths = texts(&case["files"]);
        paths.extend(folders.clone());
        services.exists = Box::new(move |path| Ok(paths.iter().any(|known| known == path)));
        services.is_directory = Box::new(move |path| folders.iter().any(|known| known == path));
        let verbatim = Arc::new(Mutex::new(Vec::new()));
        let log = verbatim.clone();
        services.windows_verbatim_spawn = Arc::new(move |command, args| {
            let spawned = json!({ "command": command, "args": args });
            log.lock().unwrap().push(spawned);
            Ok(())
        });

        let input = case["input"].clone();
        assert!(is_valid_input(&input), "{name}");
        let client = client(&["orchestration:operate"], make(Arc::new(services)));
        let expected = match case.get("error") {
            Some(error) => Err(CallError::Fail(error.clone())),
            None => Ok(case["ok"].clone()),
        };
        assert_eq!(
            client.call(SHELL_OPEN_IN_EDITOR, input).await,
            expected,
            "{name}"
        );
        assert_eq!(
            Value::Array(recorded.spawned.lock().unwrap().clone()),
            case["spawned"],
            "{name}"
        );
        assert_eq!(
            Value::Array(verbatim.lock().unwrap().clone()),
            case["verbatim"],
            "{name}"
        );
    }
}

#[tokio::test]
async fn needs_the_scope_ws_ts_asks_for() {
    let (services, spawner) = services("darwin", &[], &["open"], succeed());
    let client = client(&["orchestration:read"], make(Arc::new(services)));
    let input = json!({ "cwd": "/p", "editor": "file-manager" });
    let refused = client.call(SHELL_OPEN_IN_EDITOR, input).await;
    let Err(CallError::Fail(error)) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(error["_tag"], "EnvironmentAuthorizationError");
    assert_eq!(error["requiredPermission"], "orchestration:operate");
    assert!(spawner.spawned.lock().unwrap().is_empty());
}
