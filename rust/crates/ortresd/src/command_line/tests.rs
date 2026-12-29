//! Against what the Node commands printed (rust/fixtures/golden/command_line/node.json), each list
//! of steps in a home of its own.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use ortres_fs::read_file::node_realpath;
use pretty_assertions::assert_eq;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::home::{Home, Host};
use super::parse::{Invocation, Parsed, parse};
use super::sign_in::SignIn;
use super::*;
use crate::auth::cli_channel::CliCall;
use crate::without_node::options::DEFAULT_PORT;

const NODE: &str = include_str!("../../../../fixtures/golden/command_line/node.json");

pub fn golden() -> Value {
    serde_json::from_str(NODE).unwrap()
}

fn words(value: &Value) -> Vec<String> {
    serde_json::from_value(value.clone()).unwrap()
}

/// Node's help has two global flags and two groups of `auth` that are not here.
fn help_of_node(stdout: &str) -> String {
    let left_out = [
        "  --wizard",
        "  --completions",
        "  connect-device ",
        "  mtls ",
    ];
    let lines = stdout
        .split_inclusive('\n')
        .filter(|line| !left_out.iter().any(|start| line.starts_with(start)));
    lines.collect()
}

#[test]
fn reads_and_refuses_command_lines_as_node_does() {
    let one_space = Regex::new(" +").unwrap();
    let golden = golden();
    for case in golden["parsed"].as_array().unwrap() {
        let args = words(&case["args"]);
        let (code, mut stdout, stderr) = unrun(parse(&args)).expect_err("runs nothing");
        stdout.push('\n');
        let mut expected = help_of_node(case["stdout"].as_str().unwrap());
        if expected.starts_with("t3 v") {
            expected = format!("t3 v{}\n", home::version());
        }
        // The column of the subcommands is as wide as the longest of them.
        if stdout.contains("t3 auth <subcommand>") {
            stdout = one_space.replace_all(&stdout, " ").into_owned();
            expected = one_space.replace_all(&expected, " ").into_owned();
        }
        assert_eq!(stdout, expected, "stdout of {args:?}");
        let stderr = stderr.map_or_else(String::new, |stderr| format!("{stderr}\n"));
        assert_eq!(json!(stderr), case["stderr"], "stderr of {args:?}");
        assert_eq!(json!(code), case["code"], "code of {args:?}");
    }
}

pub fn invocation(args: &[&str]) -> Invocation {
    let args: Vec<_> = args.iter().map(|arg| (*arg).to_owned()).collect();
    match parse(&args) {
        Parsed::Run(invocation) => invocation,
        other => panic!("{args:?} gave {other:?}"),
    }
}

/// As the recorder makes the texts of two runs alike.
pub fn plain(text: &str, folder: &str) -> String {
    let replace = |text: String, pattern: &str, by: &str| {
        let pattern = Regex::new(pattern).unwrap();
        pattern.replace_all(&text, by).into_owned()
    };
    let text = text.replace(folder, "$");
    let paths = Regex::new(r"\$[\\/][^\s'.)]*").unwrap();
    let text = paths.replace_all(&text, |path: &regex::Captures<'_>| {
        path[0].replace('\\', "/")
    });
    let text = replace(text.into_owned(), r"\d{4}-\d\d-\d\dT[\d:.]+Z", "<time>");
    let text = replace(text, r"[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}", "<id>");
    let secret = r##"(Token: |"token": "|"credential": "|#token=)[^\s"]+"##;
    let text = replace(text, secret, "${1}<token>");
    replace(text, r"(?m)^[\w.-]{60,}$", "<token>")
}

struct Machine {
    _folder: TempDir,
    root: String,
    host: Host,
    home: Home,
}

impl Machine {
    async fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = node_realpath(&folder.path().to_string_lossy()).unwrap();
        for made in ["home", "app", "lib", "docs", "user"] {
            std::fs::create_dir(Path::new(&root).join(made)).unwrap();
        }
        let text = |name: &str| Path::new(&root).join(name).to_string_lossy().into_owned();
        let environment = vec![("ORTRES_HOME".to_owned(), Some(text("home")))];
        let host = Host::new(environment, text("user"), root.clone().into());
        let home = Home::find(&host, None).unwrap();
        home.make_folders().await.unwrap();
        Self {
            _folder: folder,
            root,
            host,
            home,
        }
    }

    async fn run(&self, invocation: &Invocation) -> Result<String, Failure> {
        let sign_in = SignIn::open(&self.home, DEFAULT_PORT).await?;
        if invocation.path[0] == "auth" {
            auth::answer(invocation, &self.home, &sign_in).await
        } else {
            project::answer(invocation, &self.host, &self.home, &sign_in).await
        }
    }

    async fn sessions(&self) -> Value {
        let list = invocation(&["auth", "session", "list", "--json"]);
        let listed = self.run(&list);
        serde_json::from_str(&listed.await.unwrap()).unwrap()
    }

    /// As a server at `origin` that this process runs would record itself.
    fn record_server(&self, origin: &str) {
        let state = json!({
            "version": 1,
            "pid": std::process::id(),
            "port": 1,
            "origin": origin,
            "startedAt": "2026-01-01T00:00:00.000Z",
        });
        std::fs::write(self.home.runtime_state(), state.to_string()).unwrap();
    }
}

async fn repeats(name: &str) {
    let machine = Machine::new().await;
    let id = Regex::new(r"[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}").unwrap();
    let mut kept: HashMap<String, String> = HashMap::new();
    for step in golden()["steps"][name].as_array().unwrap() {
        let mut args = words(&step["args"]);
        for arg in &mut args {
            for (name, id) in &kept {
                *arg = arg.replace(&format!("{{{name}}}"), id);
            }
            *arg = arg.replacen('$', &machine.root, 1);
        }
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        match machine.run(&invocation(&args)).await {
            Ok(stdout) => {
                if let (Some(name), Some(id)) = (step["keep"].as_str(), id.find(&stdout)) {
                    kept.insert(name.to_owned(), id.as_str().to_owned());
                }
                let stdout = plain(&format!("{stdout}\n"), &machine.root);
                assert_eq!(json!(stdout), step["stdout"], "{}", step["args"]);
            }
            Err(Failure(message)) => {
                let message = plain(&message, &machine.root);
                assert_eq!(json!(message), step["message"], "{}", step["args"]);
            }
        }
    }
}

#[tokio::test]
async fn pairing_commands_print_what_node_does() {
    repeats("pairing").await;
}

#[tokio::test]
async fn session_commands_print_what_node_does() {
    repeats("session").await;
}

#[tokio::test]
async fn project_commands_print_what_node_does() {
    repeats("project").await;
}

#[derive(Clone)]
struct Stub {
    status: StatusCode,
    body: &'static str,
    /// The path, the two headers that carry a secret, and the body.
    asked: Arc<Mutex<Vec<(String, String, String)>>>,
}

async fn answer(
    State(stub): State<Stub>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, &'static str) {
    let header = |name: &str| headers.get(name).map(|value| value.to_str().unwrap());
    let secret = header("authorization").or(header("x-ortres-cli"));
    stub.asked.lock().unwrap().push((
        format!("{method} {uri}"),
        secret.unwrap_or_default().to_owned(),
        String::from_utf8(body.to_vec()).unwrap(),
    ));
    (stub.status, stub.body)
}

impl Stub {
    async fn start(status: StatusCode, body: &'static str) -> (Self, u16) {
        let stub = Self {
            status,
            body,
            asked: Arc::default(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = Router::new().fallback(answer).with_state(stub.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        (stub, port)
    }
}

#[tokio::test]
async fn revokes_through_the_server_that_runs() {
    let machine = Machine::new().await;
    let (stub, port) = Stub::start(StatusCode::OK, r#"{"revoked":true}"#).await;
    machine.record_server(&format!("http://127.0.0.1:{port}"));

    let revoke = invocation(&["auth", "pairing", "revoke", "one"]);
    let revoked = machine.run(&revoke);
    assert_eq!(revoked.await.unwrap(), "Revoked pairing credential one.\n");
    let asked = stub.asked.lock().unwrap().clone();
    let [(route, secret, body)] = &asked[..] else {
        panic!("asked {} times", asked.len());
    };
    assert_eq!(route, "POST /api/auth/pairing-links/revoke");
    assert!(secret.starts_with("Bearer "));
    assert_eq!(body, r#"{"id":"one"}"#);
    // The session of the command ended with it.
    assert_eq!(machine.sessions().await, json!([]));
}

#[tokio::test]
async fn says_what_a_server_answered() {
    let machine = Machine::new().await;
    let refused = r#"{"code":"insufficient_scope","traceId":"t-1"}"#;
    let cases = [
        (
            StatusCode::FORBIDDEN,
            refused,
            "Server request failed (insufficient_scope, trace t-1).".to_owned(),
        ),
        (
            StatusCode::IM_A_TEAPOT,
            "",
            "Server request failed with undeclared status 418.".to_owned(),
        ),
        (StatusCode::OK, "not JSON", String::new()),
    ];
    for (status, body, expected) in cases {
        let (_, port) = Stub::start(status, body).await;
        let origin = format!("http://127.0.0.1:{port}");
        machine.record_server(&origin);
        let expected = if expected.is_empty() {
            format!(
                "The Ortres server at {origin} did not reply, so the change may or may not have been made. Check the current state before you retry."
            )
        } else {
            expected
        };
        let remove = invocation(&["project", "remove", "app"]);
        let failed = machine.run(&remove);
        assert_eq!(failed.await, Err(Failure(expected)));
    }
}

#[tokio::test]
async fn changes_the_home_itself_only_when_no_server_owns_it() {
    let machine = Machine::new().await;
    // The database is made before anything owns the home.
    assert_eq!(machine.sessions().await, json!([]));
    let origin = {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", closed.local_addr().unwrap())
    };
    machine.record_server(&origin);
    let revoke = invocation(&["auth", "session", "revoke", "one"]);

    let owned = machine.home.own().await.unwrap();
    let expected = format!(
        "The Ortres server at {origin} is running but refused the connection, so nothing was changed. Retry, or restart the server and retry."
    );
    assert_eq!(machine.run(&revoke).await, Err(Failure(expected)));
    assert!(machine.home.runtime_state().exists());

    drop(owned);
    let revoked = machine.run(&revoke).await;
    assert_eq!(revoked.unwrap(), "No active session found for one.\n");
    assert!(!machine.home.runtime_state().exists());
}

#[tokio::test]
async fn asks_the_ortresd_that_signs_clients_in() {
    let machine = Machine::new().await;
    assert_eq!(machine.sessions().await, json!([]));
    let (stub, port) = Stub::start(StatusCode::OK, r#"{"value":true}"#).await;
    let channel = json!({
        "version": 1,
        "pid": std::process::id(),
        "port": port,
        "secret": "made-up",
    });
    std::fs::create_dir_all(machine.home.secrets_dir()).unwrap();
    let path = machine.home.secrets_dir().join("ortresd-cli.bin");
    std::fs::write(path, channel.to_string()).unwrap();
    let lock = Connection::open(machine.home.state_dir.join("auth-owner.sqlite")).unwrap();
    lock.execute_batch("BEGIN EXCLUSIVE").unwrap();

    let sign_in = SignIn::open(&machine.home, DEFAULT_PORT).await.unwrap();
    let session_id = "one".to_owned();
    let revoked = sign_in.call(CliCall::RevokeClient { session_id }).await;
    assert_eq!(revoked.unwrap(), json!(true));
    let asked = stub.asked.lock().unwrap().clone();
    let expected = (
        "POST /internal/cli".to_owned(),
        "made-up".to_owned(),
        r#"{"call":"revokeClient","input":{"sessionId":"one"}}"#.to_owned(),
    );
    assert_eq!(asked, [expected]);
}

#[test]
fn hands_a_server_its_options_without_a_second_word() {
    let given = [
        "start",
        "--port",
        "80",
        "--no-lan",
        "--log-ws-events",
        "--auto-bootstrap-project-from-cwd",
        "--log-level=debug",
        "--host=",
        "-1",
    ];
    let expected = [
        "--without-node",
        "--host=",
        "--lan=false",
        "--log-level=debug",
        "--log-websocket-events=true",
        "--port=80",
        "--",
        "-1",
    ];
    assert_eq!(server_arguments(&invocation(&given)), expected);
}

#[test]
fn names_a_command_the_way_this_program_takes_it() {
    let host = Host::new(Vec::new(), "/home/user".to_owned(), "/".into());
    let program = ortres_shared::host_process::executable_path();
    let own = host.command("pair", &["--json"]);
    assert!(own.contains(&program), "{own}");
    assert!(own.ends_with(" --without-node pair --json"), "{own}");
    assert!(host.command("up", &[]).ends_with(" up"));
    assert!(!host.command("up", &[]).contains("--without-node"));
}

fn line(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

const ORTRESD: &str = "/opt/ortres/ortresd";
const T3: &str = "/home/user/.ortres/runtime/versions/1.2.3/t3";

#[test]
fn takes_every_command_only_behind_its_option() {
    let commands = spec::ROOT.subcommands;
    assert!(commands.iter().any(|command| command.name == "serve"));
    assert!(commands.iter().any(|command| command.name == "start"));
    for command in commands {
        let bare = line(&[command.name, "--base-dir", "/home/other"]);
        for program in [ORTRESD, T3] {
            assert_eq!(taken(&bare, program), None, "{}", command.name);
        }
        let mut behind = line(&["--without-node"]);
        behind.extend(bare.clone());
        assert_eq!(taken(&behind, ORTRESD), Some(&bare[..]), "{}", command.name);
    }
}

#[test]
fn leaves_every_other_line_to_whoever_had_it() {
    for args in [
        &[][..],
        &["up"],
        &["connect"],
        &["--attach"],
        &["--node", "node", "serve"],
        &["--log-level", "debug", "serve"],
        &["--without-node"],
        &["--without-node", "doctor"],
        &["--without-node", "--port", "80"],
        &["--without-node", "--", "serve"],
        &["--version"],
    ] {
        assert_eq!(taken(&line(args), ORTRESD), None, "{args:?}");
    }
}

#[test]
fn says_its_version_when_it_is_installed_as_t3() {
    let args = line(&["--version"]);
    assert_eq!(taken(&args, T3), Some(&args[..]));
    let expected = format!("t3 v{}", home::version());
    assert_eq!(unrun(parse(&args)), Err((0, expected, None)));
}

#[test]
fn does_not_hide_a_home_that_was_not_moved() {
    let folder = tempfile::tempdir().unwrap();
    let user = folder.path().to_string_lossy().into_owned();
    let host = Host::new(Vec::new(), user, folder.path().to_owned());
    std::fs::create_dir(folder.path().join(".t3")).unwrap();
    assert!(Home::find(&host, None).is_err());
    let given = Home::find(&host, Some("~/other")).unwrap();
    assert_eq!(given.base_dir, folder.path().join("other"));
    std::fs::create_dir(folder.path().join(".ortres")).unwrap();
    let usual = Home::find(&host, Some(" ")).unwrap();
    assert_eq!(usual.base_dir, folder.path().join(".ortres"));
}
