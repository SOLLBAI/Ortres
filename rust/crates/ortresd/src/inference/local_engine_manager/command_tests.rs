#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! There is no TypeScript test: the values come from LocalEngineManager.ts.

use pretty_assertions::assert_eq;

use super::*;

fn shell(windows: &str, unix: &str, timeout: Duration) -> Command {
    let (command, flag, line) = if cfg!(windows) {
        ("cmd", "/c", windows)
    } else {
        ("/bin/sh", "-c", unix)
    };
    Command {
        command: command.to_owned(),
        args: vec![flag.to_owned(), line.to_owned()],
        timeout,
        env: vec![("ORTRES_ENGINE_TEST".to_owned(), "set".to_owned())],
    }
}

#[tokio::test]
async fn a_command_gives_its_code_and_output() {
    let command = shell(
        "echo %ORTRES_ENGINE_TEST%& echo err>&2& exit 3",
        "echo $ORTRES_ENGINE_TEST; echo err >&2; exit 3",
        Duration::from_secs(60),
    );
    let output = run_command_async()(command).await;
    assert_eq!(
        (
            output.exit_code,
            output.stdout.trim_end(),
            output.stderr.trim_end()
        ),
        (3, "set", "err"),
    );
}

#[tokio::test]
async fn a_command_that_is_missing_fails_with_the_spawn_error() {
    let mut command = shell("", "", Duration::from_secs(60));
    command.command = "ortres-no-such-engine".to_owned();
    let output = run_command_async()(command).await;
    let expected = CommandOutput {
        exit_code: 1,
        stdout: String::new(),
        stderr: "spawn ortres-no-such-engine ENOENT".to_owned(),
    };
    assert_eq!(output, expected);
}

#[tokio::test]
async fn a_command_that_takes_too_long_is_ended() {
    let wait = shell(
        "ping -n 60 127.0.0.1 >nul",
        "exec sleep 60",
        Duration::from_millis(500),
    );
    let output = run_command_async()(wait).await;
    assert_eq!(output.exit_code, 124);
    assert_eq!(output.stderr, "\nTimed out after 1s.");
}

#[test]
fn logs_keep_the_last_200_lines() {
    let mut buffer = Vec::new();
    append_log_lines(&mut buffer, "one\r\n\n\ntwo\nthree\r");
    assert_eq!(buffer, ["one", "two", "three\r"]);
    let many: String = (0..250).map(|line| format!("{line}\n")).collect();
    append_log_lines(&mut buffer, &many);
    assert_eq!(buffer.len(), 200);
    assert_eq!((buffer[0].as_str(), buffer[199].as_str()), ("50", "249"));
}

#[test]
fn finds_the_first_binary_that_can_run() {
    let folder = tempfile::tempdir().unwrap();
    let folder = |name: &str| {
        let path = folder.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let (first, second, extra) = (folder("first"), folder("second"), folder("extra"));
    let add = |directory: &str, name: &str| {
        let path = node_join(directory, name);
        std::fs::write(&path, "").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        path
    };
    let separator = if cfg!(windows) { ';' } else { ':' };
    let path = format!("{first}{separator}{separator}{second}");
    let env = [("PATH".to_owned(), path)];
    let find = |names: &[&str]| {
        let names: Vec<_> = names.iter().map(|name| (*name).to_owned()).collect();
        find_binary(&names, &env, std::slice::from_ref(&extra))
    };
    assert_eq!(find(&["engine"]), None);
    let in_extra = add(&extra, "engine");
    assert_eq!(find(&["engine"]), Some(in_extra.clone()));
    let in_second = add(&second, "engine");
    assert_eq!(find(&["engine"]), Some(in_second.clone()));
    std::fs::create_dir(node_join(&first, "engine")).unwrap();
    assert_eq!(find(&["engine"]), Some(in_second.clone()));
    let other = add(&first, "other");
    assert_eq!(find(&["engine", "other"]), Some(in_second));
    assert_eq!(find(&["missing", "other"]), Some(other));
    assert_eq!(find(&[&in_extra]), Some(in_extra));
}

#[cfg(unix)]
#[test]
fn a_file_without_the_execute_bit_is_no_binary() {
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("engine"), "").unwrap();
    let extra = [folder.path().to_str().unwrap().to_owned()];
    let env = [("PATH".to_owned(), String::new())];
    assert_eq!(find_binary(&["engine".to_owned()], &env, &extra), None);
}

#[tokio::test]
async fn requests_an_engine() {
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    let echo = |headers: HeaderMap, body: String| async move {
        let sent = headers["content-type"] == "application/json" && body == "{}";
        if sent {
            StatusCode::ACCEPTED
        } else {
            StatusCode::BAD_REQUEST
        }
    };
    let router = axum::Router::new()
        .route("/v1/models", get(|| async { "models" }))
        .route(
            "/closed",
            get(|| async { (StatusCode::UNAUTHORIZED, "no") }),
        )
        .route("/api/generate", post(echo));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let send = http_send();
    let ask = |path: &str, body: Option<&str>| {
        send(HttpRequest {
            url: format!("{root}{path}"),
            body: body.map(str::to_owned),
        })
    };
    let reply = |status, body: &str| {
        Some(HttpReply {
            status,
            body: body.to_owned(),
        })
    };
    assert_eq!(ask("/v1/models", None).await, reply(200, "models"));
    assert_eq!(ask("/closed", None).await, reply(401, ""));
    assert_eq!(ask("/api/generate", Some("{}")).await, reply(202, ""));
    server.abort();
    let _ = server.await;
    let nothing = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/models", nothing.local_addr().unwrap());
    drop(nothing);
    assert_eq!(send(HttpRequest { url, body: None }).await, None);
}
