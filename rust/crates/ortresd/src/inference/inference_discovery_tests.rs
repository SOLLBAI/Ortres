//! `apps/server/src/inference/InferenceDiscovery.test.ts`: every case.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::time::Duration;

use futures::future::ready;
use pretty_assertions::assert_eq;

use super::super::inference_server_registry::test_support::{Requests, Seen, TestClock, fake_http};
use super::*;
use crate::process_runner::ProcessSpawnError;

/// Listeners on 8030 (any address), 22 (below 1024), and 5432 (loopback).
const PROC_NET_TCP: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:1F5E 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5001 1 0000000000000000 100 0 0 10 0
   1: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 5002 1 0000000000000000 100 0 0 10 0
   2: 0100007F:1538 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5003 1 0000000000000000 100 0 0 10 0
";

/// macOS `lsof -iTCP -sTCP:LISTEN -P -n -F n`: listeners on 1337 (any address), 8321 (loopback),
/// 22 (below 1024), 8793 (IPv6 loopback), and 5000 (AirPlay, which refuses with an empty 403),
/// plus 9999 bound to a LAN address only.
const LSOF_LISTENERS: &str = "p500\nf5\nn*:5000\np501\nf7\nn*:1337\np502\nf9\nn127.0.0.1:8321\np503\nf3\nn*:22\np504\nf11\nn[::1]:8793\np505\nf12\nn192.168.1.20:9999\n";

fn glm() -> Value {
    json!({
        "object": "list",
        "data": [{ "id": "GLM-5.3-Flash", "owned_by": "tensorfold", "context_length": 702464 }],
    })
}

fn status(code: u16) -> Value {
    json!({ "statusCode": code })
}

struct Host {
    /// `None` is Linux with a readable `/proc/net/tcp`.
    platform: Option<&'static str>,
    lsof: Option<&'static str>,
}

const LINUX: Host = Host {
    platform: None,
    lsof: None,
};

struct Discovered {
    result: Value,
    seen: Vec<Seen>,
    commands: Vec<String>,
}

struct Built {
    discovery: InferenceDiscovery,
    seen: Requests,
    commands: Arc<Mutex<Vec<String>>>,
    clock: TestClock,
}

fn build<const N: usize>(routes: [(&str, Value); N], servers: Value, host: &Host) -> Built {
    let routes: HashMap<String, Value> = routes
        .map(|(url, route)| (url.to_owned(), route))
        .into_iter()
        .collect();
    let seen = Requests::default();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let ran = commands.clone();
    let clock = TestClock::new();
    let (platform, lsof) = (host.platform, host.lsof);
    let discovery = make(InferenceDiscoveryServices {
        client: fake_http(
            Arc::new(Mutex::new(routes)),
            seen.clone(),
            json!("unreachable"),
        ),
        read_file_string: Arc::new(move |path| {
            (path == "/proc/net/tcp" && platform.is_none()).then(|| PROC_NET_TCP.to_owned())
        }),
        get_settings: Arc::new(move || ready(Some(json!({ "inferenceServers": servers }))).boxed()),
        run_process: Arc::new(move |input| {
            let command = [vec![input.command.clone()], input.args.clone()].concat();
            ran.lock().unwrap().push(command.join(" "));
            let output = match lsof {
                Some(stdout) => Ok(ProcessRunOutput {
                    stdout: stdout.to_owned(),
                    stderr: String::new(),
                    code: None,
                    timed_out: false,
                    stdout_truncated: false,
                    stderr_truncated: false,
                    stdout_invalid_utf8: false,
                    stderr_invalid_utf8: false,
                }),
                None => Err(ProcessRunError::ProcessSpawnError(ProcessSpawnError {
                    command: input.command,
                    argument_count: input.args.len(),
                    cwd: None,
                    spawn_cwd: None,
                    resolved_command: None,
                    resolved_argument_count: None,
                    shell: None,
                    cause: json!("spawn lsof ENOENT"),
                })),
            };
            ready(output).boxed()
        }),
        platform: platform.unwrap_or("linux").to_owned(),
        hostname: "this-machine".to_owned(),
        sleep: clock.sleep(),
    });
    Built {
        discovery,
        seen,
        commands,
        clock,
    }
}

async fn discover<const N: usize>(
    routes: [(&str, Value); N],
    servers: Value,
    host: &Host,
) -> Discovered {
    let built = build(routes, servers, host);
    let input = InferenceDiscoveryInput::default();
    let result = built.discovery.discover(&input).await;
    let seen = built.seen.lock().unwrap().clone();
    let commands = built.commands.lock().unwrap().clone();
    Discovered {
        result,
        seen,
        commands,
    }
}

fn found_glm(base_url: &str) -> Value {
    json!({
        "servers": [{
            "baseUrl": base_url,
            "status": "ready",
            "engine": "TensorFold",
            "models": [{ "id": "GLM-5.3-Flash", "servedContextWindow": 702464 }],
            "apiProtocols": ["chat-completions"],
        }],
        "searchedListeningPorts": true,
    })
}

// InferenceDiscovery.test.ts:133
#[tokio::test]
async fn finds_a_server_that_moved_to_an_unlisted_port_without_sending_the_saved_key() {
    let discovered = discover(
        [
            ("http://localhost:8030/v1/models", glm()),
            ("http://localhost:8030/v1/chat/completions", status(400)),
            ("http://localhost:8030/v1/responses", status(404)),
        ],
        json!({ "rtx": {
            "baseUrl": "http://localhost:8888/v1", "apiKey": "secret", "enabled": true,
        } }),
        &LINUX,
    )
    .await;
    assert_eq!(
        discovered.result["servers"],
        found_glm("http://localhost:8030/v1")["servers"]
    );
    assert_eq!(discovered.result["searchedListeningPorts"], true);
    assert_eq!(
        discovered.result["failures"],
        json!([{ "baseUrl": "http://localhost:8888/v1", "reason": "connection refused" }])
    );
    let seen = discovered.seen;
    assert!(seen.iter().all(|seen| !seen.url.contains(":22/")));
    assert!(
        seen.iter()
            .any(|seen| seen.url == "http://localhost:5432/v1/models")
    );
    assert!(seen.iter().all(|seen| seen.auth.is_none()));
}

// InferenceDiscovery.test.ts:162
#[tokio::test]
async fn reads_listeners_from_lsof_on_macos_which_has_no_proc() {
    let discovered = discover(
        [
            ("http://localhost:1337/v1/models", glm()),
            ("http://localhost:1337/v1/chat/completions", status(400)),
            ("http://localhost:1337/v1/responses", status(404)),
            ("http://localhost:5000/v1/models", status(403)),
        ],
        json!({}),
        &Host {
            platform: Some("darwin"),
            lsof: Some(LSOF_LISTENERS),
        },
    )
    .await;
    assert_eq!(discovered.commands, ["lsof -iTCP -sTCP:LISTEN -P -n -F n"]);
    assert_eq!(discovered.result, found_glm("http://localhost:1337/v1"));
    for (port, probed) in [
        (5000, true),
        (8321, true),
        (8793, true),
        (22, false),
        (9999, false),
    ] {
        let url = format!("http://localhost:{port}/v1/models");
        let seen = discovered.seen.iter().any(|seen| seen.url == url);
        assert_eq!(seen, probed, "{port}");
    }
}

// InferenceDiscovery.test.ts:198
#[tokio::test]
async fn falls_back_to_the_well_known_ports_when_lsof_is_missing() {
    let discovered = discover(
        [("http://localhost:11434/v1/models", status(401))],
        json!({}),
        &Host {
            platform: Some("darwin"),
            lsof: None,
        },
    )
    .await;
    assert_eq!(
        discovered.result,
        json!({
            "servers": [{
                "baseUrl": "http://localhost:11434/v1", "status": "needs-key", "models": [],
            }],
            "searchedListeningPorts": false,
        })
    );
    let mut seen: Vec<String> = discovered.seen.into_iter().map(|seen| seen.url).collect();
    let mut expected = WELL_KNOWN_PORTS.map(|port| format!("http://localhost:{port}/v1/models"));
    seen.sort();
    expected.sort();
    assert_eq!(seen, expected);
}

// InferenceDiscovery.test.ts:218
#[tokio::test]
async fn does_not_run_lsof_where_proc_lists_the_listeners() {
    let host = Host {
        platform: None,
        lsof: Some(LSOF_LISTENERS),
    };
    let discovered = discover([], json!({}), &host).await;
    assert_eq!(discovered.commands, Vec::<String>::new());
}

// Not in the TypeScript tests: Windows has neither listing.
#[tokio::test]
async fn does_not_run_lsof_on_windows() {
    let host = Host {
        platform: Some("win32"),
        lsof: Some(LSOF_LISTENERS),
    };
    let discovered = discover([], json!({}), &host).await;
    assert_eq!(discovered.commands, Vec::<String>::new());
    assert_eq!(discovered.result["searchedListeningPorts"], false);
}

// InferenceDiscovery.test.ts:225
#[tokio::test]
async fn reports_a_server_that_wants_a_key_and_marks_one_already_registered() {
    let discovered = discover(
        [
            ("http://localhost:11434/v1/models", status(401)),
            ("http://127.0.0.1:1234/v1/models", glm()),
        ],
        json!({ "rtx": { "baseUrl": "http://127.0.0.1:1234/v1", "apiKey": "", "enabled": true } }),
        &LINUX,
    )
    .await;
    let servers = discovered.result["servers"].as_array().unwrap();
    let servers: Vec<(&Value, &Value, Option<&Value>)> = servers
        .iter()
        .map(|server| {
            let registered = server.get("registeredServerId");
            (&server["baseUrl"], &server["status"], registered)
        })
        .collect();
    assert_eq!(
        servers,
        [
            (
                &json!("http://127.0.0.1:1234/v1"),
                &json!("ready"),
                Some(&json!("rtx"))
            ),
            (
                &json!("http://localhost:11434/v1"),
                &json!("needs-key"),
                None
            ),
        ]
    );
}

// Not in the TypeScript tests: a host that never answers, and a body past the cap.
#[tokio::test]
async fn reports_configured_and_typed_addresses_that_refuse_or_time_out() {
    let built = build(
        [
            ("http://localhost:8888/v1/models", json!("unreachable")),
            ("http://localhost:9999/v1/models", json!("hang")),
            ("http://localhost:9997/v1/models", json!("hang")),
        ],
        json!({
            "rtx": { "baseUrl": "http://localhost:8888/v1", "enabled": true },
            "slow": { "baseUrl": "http://localhost:9999/v1", "enabled": true },
        }),
        &LINUX,
    );
    let input = InferenceDiscoveryInput {
        host: None,
        base_url: Some("http://localhost:9997/v1".to_owned()),
    };
    let (result, ()) = futures::join!(
        built.discovery.discover(&input),
        built.clock.adjust(Duration::from_secs(10)),
    );
    let failures = result["failures"].as_array().unwrap();
    let reasons: Vec<(&str, &str)> = failures
        .iter()
        .map(|failure| {
            (
                failure["baseUrl"].as_str().unwrap(),
                failure["reason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        reasons,
        [
            ("http://localhost:8888/v1", "connection refused"),
            ("http://localhost:9997/v1", "timed out"),
            ("http://localhost:9999/v1", "timed out"),
        ]
    );
    // Listeners found by listing ports are not configured addresses and stay unreported.
    assert!(failures.iter().all(|failure| {
        failure["baseUrl"]
            .as_str()
            .is_some_and(|url| !url.contains(":8030/"))
    }));
}

#[tokio::test]
async fn gives_up_on_a_silent_host_and_on_an_endless_body() {
    let huge = " ".repeat(MAX_BODY_BYTES + 1);
    let built = build(
        [
            ("http://localhost:1234/v1/models", json!("hang")),
            ("http://localhost:8080/v1/models", json!(huge)),
            ("http://localhost:11434/v1/models", glm()),
        ],
        json!({}),
        &LINUX,
    );
    let input = InferenceDiscoveryInput::default();
    let (result, ()) = futures::join!(
        built.discovery.discover(&input),
        built.clock.adjust(Duration::from_secs(10)),
    );
    let servers = result["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["baseUrl"], "http://localhost:11434/v1");
}

fn candidates(host: &str) -> Vec<Candidate> {
    let registered = [
        ("rtx".to_owned(), "http://rtx:8888/v1".to_owned()),
        ("spark1".to_owned(), "http://spark1:8888/v1".to_owned()),
    ];
    discovery_candidates(&DiscoveryCandidatesInput {
        host: Some(host),
        base_url: None,
        registered: &registered,
        listening_ports: &[8030],
        hostname: "rtx",
    })
}

// InferenceDiscovery.test.ts:259
#[test]
fn searches_a_remote_host_by_its_saved_and_well_known_ports_only() {
    let bases: Vec<String> = candidates("spark1")
        .into_iter()
        .map(|candidate| candidate.base)
        .collect();
    let mut expected = vec!["http://spark1:8888/v1".to_owned()];
    expected.extend(WELL_KNOWN_PORTS.map(|port| format!("http://spark1:{port}/v1")));
    assert_eq!(bases, expected);
}

// InferenceDiscovery.test.ts:273
#[test]
fn treats_every_name_of_this_machine_as_one_keeping_the_name_a_repair_used() {
    let bases = candidates("rtx");
    assert!(bases.contains(&Candidate {
        base: "http://rtx:8888/v1".to_owned(),
        registered_server_id: Some("rtx".to_owned()),
        from_listener: false,
    }));
    assert!(bases.contains(&Candidate {
        base: "http://rtx:8030/v1".to_owned(),
        registered_server_id: None,
        from_listener: true,
    }));
    assert!(
        bases
            .iter()
            .all(|candidate| !candidate.base.contains("spark1"))
    );
}
