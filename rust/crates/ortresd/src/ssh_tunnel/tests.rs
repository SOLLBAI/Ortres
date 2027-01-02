use std::sync::Mutex;

use super::*;

const DENIED: &str = "ada@box: Permission denied (publickey,password).";

/// What ssh was called with: its arguments, its input and the password it could have read.
type Calls = Arc<Mutex<Vec<(Vec<String>, String, Option<String>)>>>;

/// An ssh that lets `password` in, or everyone, and then prints `output`.
fn fake(password: Option<&'static str>, output: &'static str) -> (SpawnCommandFn, Calls) {
    let calls = Calls::default();
    let seen = Arc::clone(&calls);
    let spawn: SpawnCommandFn = Arc::new(move |_, arguments, options| {
        let secret = options.env.get(SECRET_VARIABLE).cloned().flatten();
        let input = match options.stdin {
            Some(SpawnStdin::Text(text)) => text,
            _ => String::new(),
        };
        let is_in = password.is_none() || secret.as_deref() == password;
        seen.lock().unwrap().push((arguments, input, secret));
        Box::pin(async move {
            Ok(SpawnedOutput {
                stdout: if is_in { output } else { "" }.to_owned(),
                stderr: if is_in { "" } else { DENIED }.to_owned(),
                exit_code: if is_in { 0 } else { 255 },
            })
        })
    });
    (spawn, calls)
}

fn connection_with(
    spawn: SpawnCommandFn,
    answers: Vec<Option<&str>>,
) -> (Connection, mpsc::UnboundedSender<Answer>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    for secret in answers {
        let secret = secret.map(str::to_owned);
        assert!(sender.send(Answer { secret }).is_ok());
    }
    let target = DesktopSshEnvironmentTarget {
        alias: "box".to_owned(),
        hostname: "box.example.com".to_owned(),
        username: Some("ada".to_owned()),
        port: Some(22),
    };
    let connection = Connection {
        spawn,
        client: reqwest::Client::new(),
        wanted: target.clone(),
        target,
        launcher_id: valid_launcher_id("0123456789abcdef0123456789abcdef".to_owned()),
        runner: scripts::runner("1.2.3-beta.4", "https://example.com/it's").unwrap(),
        answers: receiver,
        secret: None,
        local_port: Cell::new(None),
        master_forward: RefCell::new(None),
        was_ready: false,
    };
    (connection, sender)
}

#[test]
fn the_scripts_have_no_open_places_and_run_only_a_released_version() {
    let runner = scripts::runner("1.2.3-beta.4", "https://example.com/it's").unwrap();
    assert!(runner.contains("T3_ARCHIVE_VERSION='1.2.3-beta.4'\n"));
    assert!(runner.contains(r"T3_RELEASE_BASE_URL='https://example.com/it'\''s'"));
    for script in [
        scripts::launch(&runner),
        scripts::pairing("abc", &runner),
        scripts::stop("abc", None),
    ] {
        assert!(!script.contains("@@"), "{script}");
        assert!(!script.contains('\r'));
    }
    for version in ["", "1.2", "../1.2.3", "1.2.3+build", "1.2.3; rm"] {
        assert_eq!(scripts::runner(version, "https://example.com"), None);
    }
}

#[cfg(unix)]
#[test]
fn a_shell_can_read_the_scripts() {
    let runner = scripts::runner("1.2.3", "https://example.com").unwrap();
    for script in [
        scripts::launch(&runner),
        scripts::pairing("abc", &runner),
        scripts::stop("abc", None),
        runner,
    ] {
        let checked = std::process::Command::new("sh")
            .args(["-n", "-c", &script])
            .output()
            .unwrap();
        assert!(checked.status.success(), "{checked:?}");
    }
}

const FAKE_LAUNCH_RUNNER: &str = r#"#!/bin/sh
set -eu
case "$1" in
  --version) printf 't3 v1.2.3\n' ;;
  __ssh-helper)
    case "$2" in
      pick-port) printf '40123\n' ;;
      home-owned) exit 1 ;;
      runtime-port) cat "$HOME/runtime-info" 2>/dev/null || true ;;
      update-remaining) ;;
      keep-server) exit 1 ;;
      wait-ready)
        if [ -f "$HOME/serve-exits" ]; then exit 2; fi
        if [ -s "$HOME/ready-failures" ]; then
          left="$(cat "$HOME/ready-failures")"
          if [ "$left" -gt 0 ]; then
            printf '%s\n' "$((left - 1))" >"$HOME/ready-failures"
            exit 2
          fi
        fi
        exit 0
        ;;
    esac
    ;;
  serve)
    printf 'server log line\n'
    if [ -f "$HOME/serve-exits" ]; then exit 3; fi
    printf '%s 40123\n' "$$" >"$HOME/runtime-info"
    sleep 5
    ;;
esac
"#;

#[cfg(unix)]
#[test]
fn a_slow_starting_server_is_not_killed_by_the_launch_script() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("ready-failures"), "75\n").unwrap();
    let script = scripts::launch(FAKE_LAUNCH_RUNNER);
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .arg("sh")
        .arg("test-state")
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("still starting"),
        "{output:?}"
    );
    let pid: i32 = std::fs::read_to_string(home.path().join(".t3/ssh-launch/test-state/pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // The test's server is still alive after the launch answers.
    assert!(
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    );
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status();
}

#[cfg(unix)]
#[test]
fn a_server_that_exits_is_reported_with_its_log() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("serve-exits"), "1").unwrap();
    let script = scripts::launch(FAKE_LAUNCH_RUNNER);
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .arg("sh")
        .arg("test-state")
        .env("HOME", home.path())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("server log line"),
        "{output:?}"
    );
}

#[tokio::test]
async fn the_server_is_launched_from_the_login_shell() {
    let noisy = "Welcome {user}\n{\"remotePort\":3774,\"serverKind\":\"managed\"}\n";
    let (spawn, calls) = fake(None, noisy);
    let (mut connection, _app) = connection_with(spawn, Vec::new());
    assert_eq!(connection.signed_in(Connection::launch).await, Ok(3774));
    let calls = calls.lock().unwrap();
    let [(arguments, input, None)] = &calls[..] else {
        panic!("{calls:?}");
    };
    assert!(arguments.contains(&"BatchMode=yes".to_owned()));
    assert!(arguments.contains(&"ada@box".to_owned()));
    let shell = arguments.last().unwrap();
    assert!(shell.contains("0123456789abcdef0123456789abcdef"));
    assert!(input.contains("__ssh-helper pick-port"));
}

#[tokio::test]
async fn a_password_is_asked_for_twice_and_then_kept() {
    let (spawn, calls) = fake(Some("right"), r#"{"credential":"code"}"#);
    let (mut connection, _app) = connection_with(spawn, vec![Some("wrong"), Some("right")]);
    let code = Ok("code".to_owned());
    assert_eq!(connection.signed_in(Connection::pair).await, code);
    assert_eq!(connection.signed_in(Connection::pair).await, code);
    let secrets: Vec<_> = calls
        .lock()
        .unwrap()
        .iter()
        .map(|it| it.2.clone())
        .collect();
    let secret = |text: &str| Some(text.to_owned());
    assert_eq!(
        secrets,
        [None, secret("wrong"), secret("right"), secret("right")]
    );
}

#[tokio::test]
async fn wrong_passwords_and_a_refusal_end_the_connection() {
    let (spawn, calls) = fake(Some("right"), "");
    let (mut connection, _app) = connection_with(spawn, vec![Some("a"), Some("b"), Some("c")]);
    let problem = connection.keep(false).await;
    assert!(problem.is_final && problem.message.contains(DENIED));
    assert_eq!(calls.lock().unwrap().len(), 3);
    assert_eq!(connection.secret, None);

    let (spawn, _) = fake(Some("right"), "");
    let (mut connection, _app) = connection_with(spawn, vec![None]);
    let problem = connection.keep(false).await;
    assert_eq!(problem.message, "SSH authentication cancelled for ada@box.");
}

#[tokio::test]
async fn the_first_connection_is_not_tried_again() {
    let (spawn, calls) = fake(None, "no port");
    let (mut connection, _app) = connection_with(spawn, Vec::new());
    let problem = connection.keep(true).await;
    assert_eq!(problem.message, "SSH launch returned unparseable output.");
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn only_a_connection_that_was_there_stops_the_server() {
    let (spawn, calls) = fake(None, "");
    let (mut connection, _app) = connection_with(spawn, Vec::new());
    connection.close().await;
    assert!(calls.lock().unwrap().is_empty());
    connection.was_ready = true;
    connection.close().await;
    let calls = calls.lock().unwrap();
    assert!(
        calls[0]
            .1
            .contains("LAUNCHER_ID=\"0123456789abcdef0123456789abcdef\"")
    );
}

#[test]
fn the_lines_of_the_app_are_read_and_written() {
    let start = r#"{"target":{"alias":"box","hostname":"box","username":null,"port":null},"launcherId":"x","pair":true}"#;
    let start: Start = serde_json::from_str(start).unwrap();
    assert!(start.pair);
    assert_eq!(start.launcher_id.and_then(valid_launcher_id), None);
    let refused: Answer = serde_json::from_str(r#"{"secret":null}"#).unwrap();
    assert!(refused.secret.is_none());
    let ready = Event::Ready {
        address: "http://127.0.0.1:5000".to_owned(),
        pairing_token: None,
        target: start.target,
    };
    assert_eq!(
        serde_json::to_value(&ready).unwrap(),
        serde_json::json!({
            "event": "ready",
            "address": "http://127.0.0.1:5000",
            "pairingToken": null,
            "target": { "alias": "box", "hostname": "box", "username": null, "port": null },
        })
    );
}

#[test]
fn ssh_on_windows_asks_this_program_for_the_password() {
    assert!(is_askpass("/tmp/runtime/ssh-askpass.cjs"));
    assert!(!is_askpass("serve"));
}
