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

/// Node's help has two global flags that are not here.
fn help_of_node(stdout: &str) -> String {
    let left_out = ["  --wizard", "  --completions"];
    let lines = stdout
        .split_inclusive('\n')
        .filter(|line| !left_out.iter().any(|start| line.starts_with(start)));
    lines.collect()
}

#[test]
fn reads_and_refuses_command_lines_as_node_does() {
    refuses_as_node_does(&golden()["parsed"]);
}

/// `parsed` is what `recordParsed` gave the recorder of a command.
pub fn refuses_as_node_does(parsed: &Value) {
    for case in parsed.as_array().unwrap() {
        let args = words(&case["args"]);
        let (code, mut stdout, stderr) = unrun(parse(&args)).expect_err("runs nothing");
        stdout.push('\n');
        let mut expected = help_of_node(case["stdout"].as_str().unwrap());
        if expected.starts_with("t3 v") {
            expected = format!("t3 v{}\n", home::version());
        }
        if stdout.contains("t3 service <subcommand>") {
            // Node has not these two.
            let lines = stdout.split_inclusive('\n');
            let of_node =
                lines.filter(|line| !line.starts_with("  stop ") && !line.starts_with("  start "));
            stdout = of_node.collect();
        }
        let lines = stdout.split_inclusive('\n');
        let of_node = lines.filter(|line| !line.starts_with("  usage "));
        stdout = of_node.collect();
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
    let in_json = Value::from(folder).to_string();
    let text = text
        .replace(folder, "$")
        .replace(in_json.trim_matches('"'), "$");
    let separators = Regex::new(r"\\+").unwrap();
    let paths = Regex::new(r"\$[\\/][^\s'.)]*").unwrap();
    let text = paths.replace_all(&text, |path: &regex::Captures<'_>| {
        separators.replace_all(&path[0], "/").into_owned()
    });
    let text = replace(
        text.into_owned(),
        r"(?:[\dA-F]{2}:){31}[\dA-F]{2}",
        "<sha256>",
    );
    let text = replace(text, r"mtls-[\da-f]{12}", "<client>");
    let serial = r#"(Serial: +|"serialNumber":")[\dA-F]+"#;
    let text = replace(text, serial, "${1}<serial>");
    let names = r#"(Server SANs: +|"sans":\[)[^\n\]]+"#;
    let text = replace(text, names, "${1}<sans>");
    let text = replace(text, r"\d{4}-\d\d-\d\dT[\d:.]+Z", "<time>");
    let text = replace(text, r"[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}", "<id>");
    let secret = r##"(Token: |"token": "|"credential": "|#token=)[^\s"]+"##;
    let text = replace(text, secret, "${1}<token>");
    replace(text, r"(?m)^[\w.-]{60,}$", "<token>")
}

pub struct Machine {
    _folder: TempDir,
    pub root: String,
    pub host: Host,
    pub home: Home,
}

impl Machine {
    pub async fn new() -> Self {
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
        if invocation.path[..2] == ["auth", "mtls"] {
            return mtls::answer(invocation, &self.host, &self.home).await;
        }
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
    pub fn record_server(&self, origin: &str) {
        let state = json!({
            "version": 1,
            "pid": std::process::id(),
            "port": 1,
            "origin": origin,
            "startedAt": "2026-01-01T00:00:00.000Z",
        });
        std::fs::write(self.home.runtime_state(), state.to_string()).unwrap();
    }

    /// As an ortresd that signs clients in and answers at `port`, while the lock lives. The
    /// database has to be there.
    fn sign_in_at(&self, port: u16) -> Connection {
        let channel = json!({
            "version": 1,
            "pid": std::process::id(),
            "port": port,
            "secret": "made-up",
        });
        std::fs::create_dir_all(self.home.secrets_dir()).unwrap();
        let path = self.home.secrets_dir().join("ortresd-cli.bin");
        std::fs::write(path, channel.to_string()).unwrap();
        let lock = Connection::open(self.home.state_dir.join("auth-owner.sqlite")).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
        lock
    }
}

async fn repeats(name: &str) {
    let machine = Machine::new().await;
    let id = Regex::new(r"mtls-[\da-f]{12}|[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}").unwrap();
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

#[tokio::test]
async fn connect_device_commands_print_what_node_does() {
    repeats("connectDevice").await;
}

#[tokio::test]
async fn mtls_commands_print_what_node_does() {
    repeats("mtls").await;
}

#[test]
fn lists_connect_devices_as_node_does() {
    let golden = golden();
    let devices = &golden["connectDevices"];
    for (is_json, name) in [(false, "text"), (true, "json")] {
        let waiting = devices["waiting"].as_array().unwrap().clone();
        let shown = auth::connect_devices(waiting, devices["trusted"].clone(), is_json);
        assert_eq!(json!(shown), devices[name], "{name}");
    }
}

#[tokio::test]
async fn a_server_certificate_has_every_name_of_the_san_option() {
    let machine = Machine::new().await;
    let init = invocation(&["auth", "mtls", "init", "--json", "--san= a.test ,,10.1.2.3"]);
    let made = machine.run(&init).await.unwrap();
    let made: Value = serde_json::from_str(&made).unwrap();
    let names = words(&made["sans"]);
    for name in ["a.test", "10.1.2.3"] {
        assert!(names.iter().any(|known| known == name), "{names:?}");
    }
    let again = machine.run(&init).await.unwrap();
    let again: Value = serde_json::from_str(&again).unwrap();
    assert_eq!(again, made);
}

#[derive(Clone)]
pub struct Stub {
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
    pub async fn start(status: StatusCode, body: &'static str) -> (Self, u16) {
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

    pub fn routes(&self) -> Vec<String> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|(route, ..)| route.clone()).collect()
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
    let _lock = machine.sign_in_at(port);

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

/// What a command prints and which requests the server gets, when sign-in answers `found`.
async fn decides(command: &str, found: &'static str) -> (String, Vec<(String, String)>) {
    let machine = Machine::new().await;
    assert_eq!(machine.sessions().await, json!([]));
    let (_, port) = Stub::start(StatusCode::OK, found).await;
    let _lock = machine.sign_in_at(port);
    let done = r#"{"approved":true,"revoked":true}"#;
    let (server, port) = Stub::start(StatusCode::OK, done).await;
    machine.record_server(&format!("http://127.0.0.1:{port}"));

    let decide = invocation(&["auth", "connect-device", command, "K7QM-2XFD"]);
    let said = machine.run(&decide).await.unwrap();
    let asked = server.asked.lock().unwrap().clone();
    let asked = asked.into_iter().map(|(route, _, body)| (route, body));
    (said, asked.collect())
}

#[tokio::test]
async fn approves_only_a_device_whose_code_no_other_shows() {
    let (said, asked) = decides("approve", r#"{"value":["link-1"]}"#).await;
    assert_eq!(
        said,
        "Approved K7QM-2XFD. The device connects on its next try.\n"
    );
    let expected = (
        "POST /api/auth/connect-devices/approve".to_owned(),
        r#"{"pairingLinkId":"link-1"}"#.to_owned(),
    );
    assert_eq!(asked, [expected]);

    let (said, asked) = decides("approve", r#"{"value":["link-1","link-2"]}"#).await;
    assert_eq!(said, "No device waiting for approval shows K7QM-2XFD.\n");
    assert!(asked.is_empty());
}

#[tokio::test]
async fn revokes_only_a_device_whose_code_no_other_shows() {
    let one = r#"{"value":[{"proofKeyThumbprint":"key-1"}]}"#;
    let (said, asked) = decides("revoke", one).await;
    assert_eq!(
        said,
        "Revoked K7QM-2XFD. If approval for new devices is off, it can connect again on its own.\n"
    );
    let expected = (
        "POST /api/auth/connect-devices/revoke".to_owned(),
        r#"{"proofKeyThumbprint":"key-1"}"#.to_owned(),
    );
    assert_eq!(asked, [expected]);

    let two = r#"{"value":[{"proofKeyThumbprint":"key-1"},{"proofKeyThumbprint":"key-2"}]}"#;
    let (said, asked) = decides("revoke", two).await;
    assert_eq!(
        said,
        "More than one trusted device shows K7QM-2XFD; revoke it from a client.\n"
    );
    assert!(asked.is_empty());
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
        "--auto-bootstrap-project-from-cwd=true",
        "--host=",
        "--lan=false",
        "--log-level=debug",
        "--log-websocket-events=true",
        "--port=80",
        "--no-browser=false",
        "--",
        "-1",
    ];
    let host_with = |variables: &[(&str, &str)]| {
        let variables = variables.iter();
        let variables =
            variables.map(|(name, value)| ((*name).to_owned(), Some((*value).to_owned())));
        Host::new(variables.collect(), "/home/user".to_owned(), "/".into())
    };
    let host = host_with(&[]);
    assert_eq!(server_arguments(&invocation(&given), &host), expected);

    let given_by =
        |args: &[&str], host: &Host| server_arguments(&invocation(args), host)[1..].to_vec();
    let opens = [
        "--auto-bootstrap-project-from-cwd=true",
        "--no-browser=false",
    ];
    assert_eq!(given_by(&["start"], &host), opens);
    let told = host_with(&[
        ("ORTRES_AUTO_BOOTSTRAP_PROJECT_FROM_CWD", "false"),
        ("ORTRES_NO_BROWSER", "1"),
    ]);
    assert!(given_by(&["start"], &told).is_empty());
    let desktop = host_with(&[("ORTRES_MODE", "desktop")]);
    assert!(given_by(&["start"], &desktop).is_empty());
    let opens_nothing = [
        "--headless=true",
        "--auto-bootstrap-project-from-cwd=false",
        "--no-browser=true",
    ];
    assert_eq!(given_by(&["serve"], &host), opens_nothing);
    let contrary = host_with(&[("ORTRES_NO_BROWSER", "false")]);
    let serve = given_by(&["serve", "--no-browser=false"], &contrary);
    assert_eq!(serve, opens_nothing);
}

#[test]
fn names_a_command_the_way_this_program_takes_it() {
    let host = Host::new(Vec::new(), "/home/user".to_owned(), "/".into());
    let program = ortres_shared::host_process::executable_path();
    let own = host.command("pair", &["--json"]);
    assert!(own.contains(&program), "{own}");
    // For PowerShell every argument is quoted, as `hostShellWord` of cli/invocation.ts does.
    let expected = if cfg!(windows) {
        " pair \"--json\""
    } else {
        " pair --json"
    };
    assert!(own.ends_with(expected), "{own}");
    let start = host.command("service start", &[]);
    assert!(start.ends_with(" service start"), "{start}");
    assert!(!start.contains("--without-node"), "{start}");
    let alone = host.command("", &[]);
    assert!(alone.ends_with(" --without-node start"), "{alone}");
    assert!(host.command("elsewhere", &[]).ends_with(" elsewhere"));
    assert!(!host.command("elsewhere", &[]).contains("--without-node"));
}

fn line(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

const ORTRESD: &str = "/opt/ortres/ortresd";
const T3: &str = "/home/user/.ortres/runtime/versions/1.2.3/t3";

#[test]
fn takes_every_command_behind_its_option_or_as_t3() {
    let commands = spec::ROOT.subcommands;
    assert!(commands.iter().any(|command| command.name == "serve"));
    assert!(commands.iter().any(|command| command.name == "start"));
    for command in commands {
        let bare = line(&[command.name, "--base-dir", "/home/other"]);
        assert_eq!(taken(&bare, ORTRESD), Some(&bare[..]), "{}", command.name);
        assert_eq!(taken(&bare, T3), Some(&bare[..]), "{}", command.name);
        let mut behind = line(&["--without-node"]);
        behind.extend(bare.clone());
        assert_eq!(taken(&behind, ORTRESD), Some(&bare[..]), "{}", command.name);
    }
}

#[test]
fn says_its_version_and_help_under_any_name() {
    for word in ["--version", "-v", "--help", "-h"] {
        let bare = line(&[word]);
        for program in [ORTRESD, T3] {
            assert_eq!(taken(&bare, program), Some(&bare[..]), "{word}");
            let behind = line(&["--without-node", word]);
            assert_eq!(taken(&behind, program), Some(&bare[..]), "{word}");
        }
    }
}

#[test]
fn leaves_every_other_line_to_the_server() {
    for args in [
        &[][..],
        &["--attach"],
        &["--node", "node", "serve"],
        &["--log-level", "debug", "serve"],
        &["--without-node"],
        &["--without-node", "--port", "80"],
        &["--without-node", "--", "serve"],
    ] {
        assert_eq!(taken(&line(args), ORTRESD), None, "{args:?}");
    }
}

#[test]
fn as_t3_it_takes_all_but_the_options_of_the_server_itself() {
    for args in [&[][..], &["--port", "80"], &["./app"], &["nothing-here"]] {
        assert_eq!(taken(&line(args), T3), Some(&line(args)[..]), "{args:?}");
    }
    for args in [&["--without-node"][..], &["--without-node", "--port", "80"]] {
        assert_eq!(taken(&line(args), T3), None, "{args:?}");
    }
}

#[test]
fn without_a_command_word_it_starts() {
    let machine = Host::new(Vec::new(), "/home/user".to_owned(), "/".into());
    let alone = invocation(&["--port=80", "./app"]);
    assert!(alone.path.is_empty());
    assert_eq!(
        server_arguments(&alone, &machine),
        server_arguments(&invocation(&["start", "--port=80", "./app"]), &machine)
    );
    // An option before the command word is not one of the command.
    let serve = invocation(&["--port=80", "serve"]);
    assert_eq!(serve.path, ["serve"]);
    assert_eq!(serve.flag("port"), None);
}

#[test]
fn a_word_that_is_no_folder_is_an_unknown_command() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir(folder.path().join("app")).unwrap();
    let host = Host::new(
        Vec::new(),
        "/home/user".to_owned(),
        folder.path().to_owned(),
    );
    let refused = |word: &str| refuse_unknown_command(&invocation(&[word]), &host);
    for word in ["app", " app ", "./new", "..", "~", "a/b"] {
        assert_eq!(refused(word), Ok(()), "{word}");
    }
    let Err(Failure(error)) = refused("updte") else {
        panic!("it was taken for a folder");
    };
    assert!(
        error.starts_with("Unknown command \"updte\". Use "),
        "{error}"
    );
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
