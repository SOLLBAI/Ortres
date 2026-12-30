//! `ssh-helper.json` is what Node's helper answers. The servers here are made up.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::super::tests::invocation;
use super::*;
use crate::server_ownership::hold_server_ownership_lock;

/// Long enough for Windows to report a refused connection.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

async fn answer_to(args: &[&str]) -> Answer {
    let args = [&["__ssh-helper"] as &[&str], args].concat();
    answer(&invocation(&args)).await.unwrap()
}

#[tokio::test]
async fn answers_as_node_does() {
    let golden: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/golden/command_line/ssh-helper.json"
    ))
    .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("runtime.json");
    let own = std::process::id().to_string();
    for case in golden["cases"].as_array().unwrap() {
        let runtime = case["file"].as_str().unwrap();
        std::fs::write(&file, runtime.replace("\"<self>\"", &own)).unwrap();
        let file = file.to_string_lossy();
        let args = case["args"].as_array().unwrap().iter();
        let args: Vec<_> = args
            .map(|arg| match arg.as_str().unwrap() {
                "<file>" => &*file,
                arg => arg,
            })
            .collect();
        let Answer { code, stdout } = answer_to(&args).await;
        let stdout = stdout.replace(&format!("{own} "), "<self> ");
        assert_eq!(
            json!([code, stdout]),
            json!([case["code"], case["stdout"]]),
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_missing_file_is_no_server() {
    for args in [
        &["runtime-port", "missing.json"] as &[_],
        &["keep-server", "missing.json", "1"],
    ] {
        assert_eq!(answer_to(args).await, Answer::code(1));
    }
    let remaining = answer_to(&["update-remaining", "missing"]).await;
    assert_eq!(remaining, Answer::code(0));
}

#[tokio::test]
async fn says_how_long_an_update_may_take() {
    let folder = tempfile::tempdir().unwrap();
    let marker = folder.path().join("marker");
    let marker = marker.to_str().unwrap();
    crate::desktop_update::desktop_update_marker::publish(marker).unwrap();
    let Answer { code, stdout } = answer_to(&["update-remaining", marker]).await;
    assert_eq!(code, 0);
    let remaining: u32 = stdout.parse().unwrap();
    assert!((1..=60_000).contains(&remaining), "{remaining}");
}

#[tokio::test]
async fn keeps_only_a_server_of_this_version_or_newer() {
    let runs =
        |pid: i64, version: &str| json!({ "pid": pid, "serverVersion": version }).to_string();
    let nightly = "0.1.7-nightly.20261102.4080";
    for (runtime, own, is_kept) in [
        (runs(4242, "0.1.6"), "0.1.6", true),
        (runs(4242, nightly), "0.1.6", true),
        (runs(4242, nightly), "0.1.7", false),
        (runs(4242, "0.1.5"), "0.1.6", false),
        (runs(4243, "0.1.6"), "0.1.6", false),
        (runs(4242, "latest"), "0.1.6", false),
        (String::new(), "0.1.6", false),
    ] {
        assert_eq!(
            keeps_running_server(&runtime, 4242, own),
            is_kept,
            "{runtime}"
        );
    }
}

#[test]
fn reads_the_port_as_node_does() {
    for (text, port) in [
        ("3774\n", Some(3774)),
        (" 3774 left", Some(3774)),
        ("-1", Some(-1)),
        ("", None),
        ("none", None),
    ] {
        assert_eq!(leading_integer(text), port, "{text:?}");
    }
}

#[test]
fn passes_a_port_that_is_taken() {
    let folder = tempfile::tempdir().unwrap();
    let port_file = folder.path().join("port");
    // Below the ports that a system gives out by itself: Windows gives those in turn, so other
    // tests would take the ones after it.
    let taken = (21_000..22_000)
        .find_map(|port| TcpListener::bind(loopback(port)).ok())
        .unwrap();
    let port = i64::from(taken.local_addr().unwrap().port());
    assert_eq!(pick_port(&port_file, port, 1), None);
    // Any of those after it will do.
    let picked = pick_port(&port_file, port, 20).unwrap();
    assert_ne!(picked, port.to_string());

    std::fs::write(&port_file, format!("{port}\n")).unwrap();
    assert_eq!(pick_port(&port_file, 0, 1), None);
    assert_eq!(pick_port(Path::new("missing"), 65_536, 5), None);
}

/// Answers each request with the next of these statuses, and then with the last again.
async fn serve(statuses: &'static [&'static str]) -> (u16, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind(loopback(0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let status = statuses[count.fetch_add(1, Ordering::SeqCst).min(statuses.len() - 1)];
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).await;
            let response =
                format!("HTTP/1.1 {status}\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok");
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (port, asked)
}

#[tokio::test]
async fn waits_until_the_server_is_ready() {
    let (port, asked) = serve(&["503 Service Unavailable", "302 Found", "200 OK"]).await;
    let code = wait_ready(port, Duration::from_secs(60), PROBE_TIMEOUT).await;
    assert_eq!(code, Ok(0));
    assert_eq!(asked.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn tells_a_closed_port_from_a_server_that_is_not_ready() {
    let shortly = Duration::from_millis(200);
    let (port, _) = serve(&["503 Service Unavailable"]).await;
    assert_eq!(wait_ready(port, shortly, PROBE_TIMEOUT).await, Ok(1));

    let closed = TcpListener::bind(loopback(0)).unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    assert_eq!(
        wait_ready(port, shortly, PROBE_TIMEOUT).await,
        Ok(NOTHING_LISTENS)
    );
    let never = Duration::ZERO;
    assert_eq!(
        wait_ready(port, never, PROBE_TIMEOUT).await,
        Ok(NOTHING_LISTENS)
    );
}

#[tokio::test]
async fn a_home_is_owned_while_a_server_has_it() {
    let folder = tempfile::tempdir().unwrap();
    let base_dir = folder.path().to_str().unwrap();
    assert_eq!(answer_to(&["home-owned", base_dir]).await, Answer::code(1));
    assert_eq!(std::fs::read_dir(base_dir).unwrap().count(), 0);

    let state_dir = folder.path().join("userdata");
    std::fs::create_dir(&state_dir).unwrap();
    let held = hold_server_ownership_lock(&state_dir.join("server-runtime.json")).unwrap();
    assert_eq!(answer_to(&["home-owned", base_dir]).await, Answer::code(0));
    drop(held);
    assert_eq!(answer_to(&["home-owned", base_dir]).await, Answer::code(1));
}

#[tokio::test]
async fn refuses_what_is_no_number() {
    let args = ["__ssh-helper", "wait-ready", "x", "1", "1"];
    let refused = answer(&invocation(&args)).await.unwrap_err();
    assert_eq!(
        refused,
        Failure("Expected an integer, got \"x\"".to_owned())
    );
}
