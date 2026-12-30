//! Against what the Node commands printed (rust/fixtures/golden/command_line/environment.json), with
//! the same made-up environments on this machine.

use std::path::Path;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use pretty_assertions::assert_eq;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::super::tests::{Machine, invocation, plain, refuses_as_node_does};
use super::*;

const NODE: &str = include_str!("../../../../fixtures/golden/command_line/environment.json");

fn golden() -> Value {
    serde_json::from_str(NODE).unwrap()
}

/// What is at one address. `descriptor` is null for a server that is not Ortres.
#[derive(Clone)]
struct Peer {
    descriptor: Value,
    code: String,
}

async fn answer_peer(State(peer): State<Peer>, uri: Uri, body: String) -> (StatusCode, String) {
    if peer.descriptor.is_null() {
        return (StatusCode::OK, "\"a page\"".to_owned());
    }
    let (status, answer) = match uri.path() {
        "/.well-known/t3/environment" => {
            let mut descriptor = peer.descriptor;
            descriptor["platform"] = json!({ "os": "linux", "arch": "x64" });
            descriptor["serverVersion"] = json!("0.0.0-test");
            (StatusCode::OK, descriptor)
        }
        "/oauth/mcp/register" => (
            StatusCode::CREATED,
            json!({
                "client_id": "client",
                "client_name": "A",
                "redirect_uris": [],
                "grant_types": ["authorization_code"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            }),
        ),
        "/oauth/mcp/decision" => {
            let asked: Value = serde_json::from_str(&body).unwrap();
            if asked["decision"]["code"] == peer.code.as_str() {
                let text = |name: &str| asked["authorization"][name].as_str().unwrap().to_owned();
                let redirect = format!("{}?code=c&state={}", text("redirect_uri"), text("state"));
                (StatusCode::OK, json!({ "redirectTo": redirect }))
            } else {
                let refusal = "That code is not valid.";
                (
                    StatusCode::BAD_REQUEST,
                    json!({ "_tag": "AuthMcpApprovalError", "message": refusal }),
                )
            }
        }
        "/oauth/mcp/token" => (
            StatusCode::OK,
            json!({
                "access_token": "t",
                "token_type": "Bearer",
                "expires_in": 2_592_000,
                "scope": "",
            }),
        ),
        "/oauth/mcp/revoke" => return (StatusCode::OK, String::new()),
        _ => return (StatusCode::NOT_FOUND, String::new()),
    };
    (status, answer.to_string())
}

/// Refuses, and is never given to a test that asks for any port, as a freed one can be.
const NOTHING_AT: &str = "http://127.0.0.1:2";

struct Address {
    name: String,
    origin: String,
    /// `None` where nothing answers.
    server: Option<JoinHandle<()>>,
}

impl Address {
    async fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
    }
}

struct Fleet(Vec<Address>);

impl Fleet {
    async fn start(golden: &Value) -> Self {
        let mut addresses = Vec::new();
        for (name, descriptor) in golden["machines"].as_object().unwrap() {
            if descriptor == "nothing" {
                addresses.push(Address {
                    name: name.clone(),
                    origin: NOTHING_AT.to_owned(),
                    server: None,
                });
                continue;
            }
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let peer = Peer {
                descriptor: descriptor.clone(),
                code: golden["code"].as_str().unwrap().to_owned(),
            };
            let router = Router::new().fallback(answer_peer).with_state(peer);
            addresses.push(Address {
                name: name.clone(),
                origin: format!("http://127.0.0.1:{port}"),
                server: Some(tokio::spawn(async move {
                    axum::serve(listener, router).await.unwrap()
                })),
            });
        }
        Self(addresses)
    }

    fn at(&self, text: &str) -> String {
        let addresses = self.0.iter();
        addresses.fold(text.to_owned(), |text, address| {
            text.replace(&format!("{{{}}}", address.name), &address.origin)
        })
    }

    fn shown(&self, text: &str) -> String {
        let addresses = self.0.iter();
        addresses.fold(text.to_owned(), |text, address| {
            text.replace(&address.origin, &format!("{{{}}}", address.name))
        })
    }
}

async fn run_in(machine: &Machine, args: &[String]) -> Result<Report, Failure> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let work = read_work(&invocation(&args), &machine.host, &mut std::io::empty())?;
    answer(work, &machine.host, &machine.home).await
}

async fn repeats(name: &str) {
    let golden = golden();
    let machine = Machine::new().await;
    let mut fleet = Fleet::start(&golden).await;
    for step in golden["flows"][name].as_array().unwrap() {
        for (path, text) in step["files"].as_object().unwrap() {
            let path = Path::new(&machine.root).join(path);
            std::fs::write(path, fleet.at(text.as_str().unwrap())).unwrap();
        }
        for address in &mut fleet.0 {
            let stopped = step["stop"].as_array().unwrap();
            if stopped.iter().any(|name| *name == address.name.as_str()) {
                address.stop().await;
            }
        }
        let args = step["args"].as_array().unwrap().iter();
        let args = args.map(|arg| {
            let arg = fleet.at(arg.as_str().unwrap());
            arg.replacen('$', &machine.root, 1)
        });
        let args: Vec<_> = args.collect();
        let report = run_in(&machine, &args).await;
        let (stdout, failure) = match report {
            Ok(report) => (Some(format!("{}\n", report.stdout)), report.failure),
            Err(failure) => (None, Some(failure)),
        };
        let shown = |text: String| {
            let text = fleet.shown(&plain(&text, &machine.root));
            // Windows takes two seconds to refuse a connection, so the two tries take too long.
            if cfg!(windows) {
                text.replace(
                    "{gone} did not answer within 3 seconds.",
                    "{gone} did not answer (ECONNREFUSED).",
                )
            } else {
                text
            }
        };
        let printed = json!([
            stdout.map(shown),
            failure.map(|Failure(message)| shown(message)),
        ]);
        assert_eq!(
            printed,
            json!([step["stdout"], step["message"]]),
            "{}",
            step["args"]
        );
    }
}

#[test]
fn reads_and_refuses_command_lines_as_node_does() {
    refuses_as_node_does(&golden()["parsed"]);
}

#[tokio::test]
async fn links_nothing_while_linked_environments_are_off() {
    repeats("off").await;
}

#[tokio::test]
async fn says_which_options_do_not_go_together() {
    repeats("usage").await;
}

#[tokio::test]
async fn links_lists_and_forgets_as_node_does() {
    repeats("one").await;
}

#[tokio::test]
async fn an_address_alone_does_not_move_a_link() {
    repeats("moved").await;
}

#[tokio::test]
async fn links_a_file_of_environments_as_node_does() {
    repeats("batch").await;
}

#[tokio::test]
async fn works_while_a_server_has_the_home() {
    let machine = Machine::new().await;
    machine.home.prepare_database().await.unwrap();
    let _server = machine.home.own().await.unwrap();
    let list = ["environment", "list"].map(str::to_owned);
    let listed = run_in(&machine, &list)
        .await
        .unwrap_or_else(|_| panic!("failed"));
    assert_eq!(listed.stdout, "No linked environments.\n");
}

#[tokio::test]
async fn reads_a_batch_from_stdin() {
    let machine = Machine::new().await;
    let link = invocation(&["environment", "link", "--from", "-"]);
    let mut stdin = "\u{feff}https://a.test one\n".as_bytes();
    let Ok(Work::LinkBatch { text, access }) = read_work(&link, &machine.host, &mut stdin) else {
        panic!("not a batch");
    };
    assert_eq!(text, "https://a.test one\n");
    assert_eq!(access, "approval-required");
}
