//! With a made-up relay, sign-in service, and relay client. What needs none of them is compared
//! with what Node printed (rust/fixtures/golden/command_line/connect.json).

use axum::http::StatusCode;
use pretty_assertions::assert_eq;

use super::super::connect_sign_in::tests::{Asked, answering, device_code, oauth, token};
use super::super::tests::{Machine, Stub, invocation, plain, refuses_as_node_does};
use super::*;

const NODE: &str = include_str!("../../../../fixtures/golden/command_line/connect.json");

fn golden() -> Value {
    serde_json::from_str(NODE).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Installed,
    Missing,
    /// One that cannot be downloaded.
    Broken,
}

impl RelayTool for Tool {
    fn status(&self) -> BoxFuture<'_, Value> {
        let status = match self {
            Self::Installed => json!({
                "status": "available",
                "executablePath": "/opt/cloudflared",
                "source": "path",
                "version": "2026.1.0",
            }),
            Self::Missing | Self::Broken => json!({ "status": "missing", "version": "2026.1.0" }),
        };
        std::future::ready(status).boxed()
    }

    fn install<'a>(
        &'a self,
        report: &'a (dyn Fn(&'static str) + Send + Sync),
    ) -> BoxFuture<'a, Result<String, String>> {
        async move {
            report("checking");
            report("downloading");
            if *self == Self::Broken {
                return Err("It could not be downloaded.".to_owned());
            }
            Ok("2026.1.0".to_owned())
        }
        .boxed()
    }
}

/// `answers` are those of the sign-in service and the relay, one after the other.
pub fn outside(answers: Vec<Option<(u16, Value)>>, tool: Tool) -> (Outside, Asked) {
    let (http, asked) = answering(answers);
    let outside = Outside {
        config: PublicConfig {
            relay_url: Some("https://relay.example.test".to_owned()),
            cli_oauth: Some(oauth()),
            is_complete: true,
        },
        hosted_app: "https://app.example.test".to_owned(),
        http,
        relay_tool: Arc::new(tool),
        open_browser: Arc::new(|url: String| panic!("opened {url}")),
        is_remote: true,
    };
    (outside, asked)
}

/// A build without Ortres Connect.
pub fn unavailable() -> Outside {
    let (mut outside, _) = outside(Vec::new(), Tool::Missing);
    outside.config = PublicConfig {
        relay_url: None,
        cli_oauth: None,
        is_complete: false,
    };
    outside
}

fn signs_in() -> Vec<Option<(u16, Value)>> {
    vec![Some((200, device_code())), Some((200, token()))]
}

async fn told(
    machine: &Machine,
    outside: &Outside,
    args: &[&str],
    answers: Option<&[&str]>,
) -> (Result<(), Failure>, String) {
    let connect = Connect::open(&machine.home, outside).unwrap();
    let mut terminal = Terminal::answering(answers);
    let result = answer(&invocation(args), &machine.host, &connect, &mut terminal).await;
    (result, terminal.said.unwrap_or_default().join("\n"))
}

#[test]
fn reads_its_command_lines_as_node_does() {
    refuses_as_node_does(&golden()["parsed"]);
}

fn sorted_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<_> = text.lines().filter(|line| !line.is_empty()).collect();
    lines.sort_unstable();
    lines
}

/// The column of the commands is as wide as the longest name, and not all are here.
#[test]
fn lists_its_commands_as_node_does() {
    fn rows(help: &str) -> (Vec<String>, Vec<String>) {
        let row = |line: &str| line.split_whitespace().collect::<Vec<_>>().join(" ");
        let (above, commands) = help.split_once("\nSUBCOMMANDS\n").unwrap();
        let left_out = ["  --wizard", "  --completions"];
        let above = above
            .lines()
            .filter(|line| !left_out.iter().any(|start| line.starts_with(start)));
        let is_here = |line: &&str| {
            let name = line.split_whitespace().next();
            name.is_some_and(|name| spec::ROOT.subcommand(name).is_some())
        };
        let mut commands: Vec<_> = commands.lines().filter(is_here).map(row).collect();
        commands.sort_unstable();
        (above.map(row).collect(), commands)
    }
    let golden = golden();
    let node = golden["rootHelp"].as_str().unwrap();
    assert_eq!(rows(&spec::help(&spec::ROOT, &["t3"])), rows(node));
}

/// The command as Node names it, whatever it was started as.
fn named_as_t3(text: &str) -> String {
    let name = regex::Regex::new(r"`[^`\n]*?(connect link|connect login|service status)`").unwrap();
    name.replace_all(text, "`t3 $1`").into_owned()
}

#[tokio::test]
async fn prints_what_node_does_where_nobody_is_asked() {
    for list in golden()["steps"].as_array().unwrap() {
        let machine = Machine::new().await;
        let (outside, asked) = outside(Vec::new(), Tool::Missing);
        for step in list.as_array().unwrap() {
            for (name, value) in step["secrets"].as_object().into_iter().flatten() {
                let connect = Connect::open(&machine.home, &outside).unwrap();
                connect.link.set(name, value.as_str().unwrap()).unwrap();
            }
            let args: Vec<&str> = step["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap())
                .collect();
            let (result, said) = told(&machine, &outside, &args, None).await;
            assert_eq!(result, Ok(()), "{step}");
            let said = named_as_t3(&plain(&said, &machine.root));
            // Node's two streams were recorded one after the other.
            let printed = step["printed"].as_str().unwrap();
            assert_eq!(sorted_lines(&said), sorted_lines(printed), "{args:?}");
        }
        assert!(asked.lock().unwrap().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn signs_in_once_and_links() {
    let machine = Machine::new().await;
    let (outside, asked) = outside(signs_in(), Tool::Missing);
    let (result, said) = told(&machine, &outside, &["connect", "login"], None).await;
    assert_eq!(result, Ok(()));
    assert!(said.starts_with("Ortres Connect\n\nSign in to Ortres Connect."));
    assert!(said.ends_with("\n✓ Signed in as me@example.test"), "{said}");

    let link = ["connect", "link"];
    let (result, said) = told(&machine, &outside, &link, Some(&["y"])).await;
    assert_eq!(result, Ok(()));
    let expected = "Ortres Connect\n\nThe T3 relay client is required for Ortres Connect. Download and install version 2026.1.0? [y/N]\nRelay client: Checking existing installation...\nRelay client: Downloading...\n✓ Relay client ready · cloudflared 2026.1.0\n✓ Authorized as me@example.test\n\nNext\n  Start the server with `";
    assert!(said.starts_with(expected), "{said}");
    // The second time nobody had to sign in.
    assert_eq!(asked.lock().unwrap().len(), 2);
    let connect = Connect::open(&machine.home, &outside).unwrap();
    assert_eq!(connect.link.desired().unwrap(), Some(DesiredLink::Managed));
}

#[tokio::test]
async fn a_link_while_a_server_runs_asks_for_a_restart() {
    let machine = Machine::new().await;
    machine.record_server("http://127.0.0.1:3773");
    let (outside, _) = outside(signs_in(), Tool::Installed);
    let args = ["connect", "link"];
    let (result, said) = told(&machine, &outside, &args, None).await;
    assert_eq!(result, Ok(()));
    assert!(said.contains("already running"), "{said}");
    assert!(said.contains("service restart"), "{said}");
    assert!(!said.contains("Start the server with"), "{said}");
}

#[tokio::test]
async fn asks_nothing_of_anybody_without_the_relay_client() {
    for (tool, answers, said_last) in [
        (
            Tool::Missing,
            Some(&["n"][..]),
            Some("setup cancelled. The relay client was not installed."),
        ),
        (
            Tool::Missing,
            None,
            Some("setup cancelled. The relay client was not installed."),
        ),
        (Tool::Broken, Some(&["y"][..]), None),
    ] {
        let machine = Machine::new().await;
        let (outside, asked) = outside(Vec::new(), tool);
        let (result, said) = told(&machine, &outside, &["connect", "link"], answers).await;
        match said_last {
            Some(text) => {
                assert_eq!(result, Ok(()));
                assert!(said.ends_with(text), "{said}");
            }
            None => assert_eq!(
                result,
                Err(Failure("It could not be downloaded.".to_owned()))
            ),
        }
        assert!(asked.lock().unwrap().is_empty());
        let connect = Connect::open(&machine.home, &outside).unwrap();
        assert_eq!(connect.link.desired().unwrap(), None);
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_link_takes_the_place_of_a_revoked_one() {
    let machine = Machine::new().await;
    let (outside, _) = outside(signs_in(), Tool::Broken);
    let connect = Connect::open(&machine.home, &outside).unwrap();
    connect.link.set(CLOUD_LINKED_USER_ID, "user-1").unwrap();
    connect.link.set(CLOUD_LINK_REVOKED, "true").unwrap();
    let args = ["connect", "link", "--publish-only"];
    let (result, said) = told(&machine, &outside, &args, None).await;
    assert_eq!(result, Ok(()));
    assert!(said.contains("\nReplacing the link Ortres Connect revoked.\n"));
    assert!(said.ends_with("Next\n  Start T3 to publish agent activity (no managed tunnel)."));
    let text = |name: &str| connect.link.text(name).unwrap();
    assert_eq!(text(CLOUD_LINK_REVOKED), None);
    assert_eq!(text(CLOUD_LINKED_USER_ID), None);
    assert_eq!(text(PUBLISH_AGENT_ACTIVITY_SECRET).as_deref(), Some("true"));
    assert_eq!(
        text(CLOUD_CLI_DESIRED_LINK_SECRET).as_deref(),
        Some("publish_only")
    );
}

#[tokio::test(start_paused = true)]
async fn takes_the_record_back_from_the_relay() {
    let refused = json!({ "nothing": true });
    for (command, status, body, expected) in [
        (
            "unlink",
            200,
            json!({ "ok": true }),
            "Revoked the relay-side environment record.",
        ),
        ("logout", 200, json!({ "ok": false }), "`t3 service`."),
        (
            "unlink",
            500,
            refused.clone(),
            "Could not revoke the relay-side environment record yet.",
        ),
        (
            "logout",
            500,
            refused,
            "The stored CLI authorization was still removed locally.",
        ),
    ] {
        let machine = Machine::new().await;
        let mut answers = signs_in();
        answers.push(Some((status, body)));
        let (outside, asked) = outside(answers, Tool::Installed);
        told(&machine, &outside, &["connect", "link"], None)
            .await
            .0
            .unwrap();
        let (result, said) = told(&machine, &outside, &["connect", command], None).await;
        assert_eq!(result, Ok(()));
        assert!(
            said.starts_with("Ortres Connect is disabled locally."),
            "{said}"
        );
        assert!(said.contains(expected), "{command} {status}: {said}");

        let id = std::fs::read_to_string(machine.home.state_dir.join("environment-id")).unwrap();
        let asked = asked.lock().unwrap().clone();
        let expected = [
            "DELETE".to_owned(),
            format!(
                "https://relay.example.test/v1/client/environment-links/{}",
                id.trim()
            ),
            "Bearer test-access-1".to_owned(),
            String::new(),
        ];
        assert_eq!(asked.last(), Some(&expected));
        let connect = Connect::open(&machine.home, &outside).unwrap();
        assert_eq!(connect.link.desired().unwrap(), None);
        assert_eq!(connect.is_signed_in().await, Ok(command == "unlink"));
    }
}

#[tokio::test(start_paused = true)]
async fn unlink_hints_keep_the_base_dir() {
    let machine = Machine::new().await;
    let mut answers = signs_in();
    answers.push(Some((500, json!({ "nothing": true }))));
    let (outside, _) = outside(answers, Tool::Installed);
    told(&machine, &outside, &["connect", "link"], None)
        .await
        .0
        .unwrap();
    let base = machine.home.base_dir.to_string_lossy().into_owned();
    let args = ["connect", "unlink", "--base-dir", &base];
    let (result, said) = told(&machine, &outside, &args, None).await;
    assert_eq!(result, Ok(()));
    let unlink =
        super::super::service::command(&invocation(&args), &machine.host, "connect unlink", &[]);
    assert!(unlink.contains("--base-dir"));
    assert!(said.contains(&format!("Run `{unlink}` again")), "{said}");
    let login =
        super::super::service::command(&invocation(&args), &machine.host, "connect login", &[]);
    assert!(said.contains(&format!("run `{login}` and retry")), "{said}");
}

#[tokio::test]
async fn asks_the_server_that_runs() {
    let reachable = r#"{"status":"reachable","checkedAt":"2026-01-01T00:00:00.000Z","readyConnections":4,"protocol":"quic"}"#;
    let cases = [
        (
            "status",
            StatusCode::OK,
            reachable,
            "POST /api/connect/reachability",
            "✓ Other devices can reach this machine · Tunnel connected · 4 connections · QUIC",
        ),
        (
            "status",
            StatusCode::FORBIDDEN,
            "{}",
            "POST /api/connect/reachability",
            "No running server answered, so reachability was not checked.",
        ),
        (
            "unlink",
            StatusCode::OK,
            r#"{"ok":true}"#,
            "POST /api/connect/unlink",
            "Ortres Connect is disabled locally.",
        ),
        (
            "unlink",
            StatusCode::FORBIDDEN,
            "{}",
            "POST /api/connect/unlink",
            "Restart that server to stop the connector.",
        ),
    ];
    for (command, status, body, route, text) in cases {
        let machine = Machine::new().await;
        let (server, port) = Stub::start(status, body).await;
        machine.record_server(&format!("http://127.0.0.1:{port}"));
        let (outside, _) = outside(Vec::new(), Tool::Installed);
        let connect = Connect::open(&machine.home, &outside).unwrap();
        connect.link.set_desired(DesiredLink::Managed).unwrap();
        let (result, said) = told(&machine, &outside, &["connect", command], None).await;
        assert_eq!(result, Ok(()));
        assert!(said.contains(text), "{command} {status}: {said}");
        assert_eq!(server.routes(), [route]);
    }
}

#[tokio::test]
async fn sends_nothing_to_whatever_has_the_port_of_a_server_that_is_gone() {
    let machine = Machine::new().await;
    let (server, port) = Stub::start(StatusCode::OK, "{}").await;
    machine.record_server(&format!("http://127.0.0.1:{port}"));
    let path = machine.home.runtime_state();
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    // No process can have this one, as Linux stops before it.
    state["pid"] = json!(4_194_305);
    std::fs::write(&path, state.to_string()).unwrap();
    let (outside, _) = outside(Vec::new(), Tool::Installed);
    let connect = Connect::open(&machine.home, &outside).unwrap();
    connect.link.set_desired(DesiredLink::Managed).unwrap();
    told(&machine, &outside, &["connect", "status"], None)
        .await
        .0
        .unwrap();
    let (_, said) = told(&machine, &outside, &["connect", "unlink"], None).await;
    assert!(
        said.contains("its cloudflared process may still be running."),
        "{said}"
    );
    assert!(server.routes().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_browser_is_for_a_terminal_of_this_machine_only() {
    let machine = Machine::new().await;
    let (outside, _) = outside(signs_in(), Tool::Installed);
    // `is_remote` is on, and opening a browser would panic.
    let (result, _) = told(&machine, &outside, &["connect", "login"], Some(&[""])).await;
    assert_eq!(result, Ok(()));
}

#[test]
fn draws_a_box_as_wide_as_its_text() {
    assert_eq!(
        alert_box("✕ No\n  why", false),
        "┌───────┐\n│ ✕ No  │\n│   why │\n└───────┘"
    );
    assert!(alert_box("a", true).starts_with("\x1b[1;31m┌───┐\x1b[0m\n"));
}
