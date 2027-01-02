//! Against what Node's `t3 thread` printed and asked of a made-up server
//! (rust/fixtures/golden/command_line/thread.json).

use std::path::Path;
use std::process::Command as Program;
use std::sync::Mutex;

use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use futures::FutureExt as _;
use pretty_assertions::assert_eq;

use super::super::tests::{Machine, invocation, plain, refuses_as_node_does};
use super::*;
use crate::mcp::acp_commands::ToolCallError;

const NODE: &str = include_str!("../../../../../fixtures/golden/command_line/thread.json");

fn golden() -> Value {
    serde_json::from_str(NODE).unwrap()
}

fn is_empty(value: &Value) -> bool {
    value.as_array().unwrap().is_empty()
}

/// `value` with each of its texts changed.
fn deep(value: &Value, change: &dyn Fn(&str) -> String) -> Value {
    match value {
        Value::String(text) => json!(change(text)),
        Value::Array(items) => items.iter().map(|item| deep(item, change)).collect(),
        Value::Object(fields) => {
            let fields = fields.iter();
            Value::Object(
                fields
                    .map(|(name, value)| (name.clone(), deep(value, change)))
                    .collect(),
            )
        }
        other => other.clone(),
    }
}

type Calls = Arc<Mutex<Vec<Value>>>;

/// What the server of the recorder says to a call, and keeps of it.
fn answer_of(answers: &Value, calls: &Calls, tool: &str, arguments: &Value) -> Value {
    let mut calls = calls.lock().unwrap();
    let before = calls.iter().filter(|call| call["tool"] == tool).count();
    calls.push(json!({ "tool": tool, "arguments": arguments }));
    let known = answers[tool].as_array().unwrap();
    known[before.min(known.len() - 1)].clone()
}

fn args_of(case: &Value) -> Invocation {
    let args: Vec<&str> = case["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap())
        .collect();
    invocation(&args)
}

/// The exit code, stdout and stderr.
fn shown(done: Result<(), Stop>, said: &[(To, String)], folder: &str) -> (Value, Value, Value) {
    let mut lines = said.to_vec();
    let code = match done {
        Ok(()) => 0,
        Err(Stop::Told { code, message }) => {
            lines.push((To::Stderr, message));
            code
        }
        Err(other) => panic!("{other:?}"),
    };
    let text = |to: To| {
        let lines = lines.iter().filter(|(of, _)| *of == to);
        let text: String = lines.map(|(_, line)| format!("{line}\n")).collect();
        json!(plain(&text, folder))
    };
    (json!(code), text(To::Stdout), text(To::Stderr))
}

fn git(folder: &Path, args: &[&str]) {
    let mut program = Program::new("git");
    for name in crate::vcs_process::REPOSITORY_SELECTORS {
        program.env_remove(name);
    }
    let ran = program.args(args).current_dir(folder).output().unwrap();
    assert!(ran.status.success(), "{args:?}: {ran:?}");
}

/// The folders of the recorder.
async fn machine() -> Machine {
    let machine = Machine::new().await;
    let root = Path::new(&machine.root);
    std::fs::create_dir(root.join("app/inner")).unwrap();
    let schema = r#"{"type":"object","properties":{"a":{"type":"number","minimum":1}}}"#;
    std::fs::write(root.join("docs/schema.json"), schema).unwrap();
    std::fs::write(root.join("docs/list.json"), "[]").unwrap();
    machine
}

fn make_repository(root: &Path) {
    let repository = root.join("repository");
    std::fs::create_dir_all(repository.join("part")).unwrap();
    std::fs::write(repository.join("part/file"), "x").unwrap();
    git(&repository, &["init", "--quiet", "-b", "main"]);
    git(&repository, &["add", "."]);
    let commit = "-c user.name=Test -c user.email=test@example.test -c commit.gpgsign=false commit --quiet -m One";
    git(&repository, &commit.split(' ').collect::<Vec<_>>());
    for name in ["worktree", "second"] {
        let to = root.join(name);
        let to = to.to_str().unwrap();
        git(&repository, &["worktree", "add", "--quiet", "-b", name, to]);
    }
}

async fn repeats(cases: &Value) {
    let machine = machine().await;
    let cases = cases.as_array().unwrap();
    if cases.iter().any(|case| case["git"] == true) {
        make_repository(Path::new(&machine.root));
    }
    for case in cases {
        let name = &case["name"];
        let calls = Calls::default();
        let answers = deep(
            &case["answers"],
            &|text: &str| match text.strip_prefix('$') {
                Some(rest) => format!("{}{rest}", machine.root),
                None => text.to_owned(),
            },
        );
        let kept = Arc::clone(&calls);
        let tools = Tools::over(
            "http://127.0.0.1:1",
            move |tool: String, arguments: Value| {
                let answer = answer_of(&answers, &kept, &tool, &arguments);
                let answer = match answer.get("error") {
                    Some(error) => Err(ToolCallError {
                        message: String::new(),
                        rpc: Some((
                            error["code"].as_i64().unwrap(),
                            error["message"].as_str().unwrap().to_owned(),
                        )),
                    }),
                    None => Ok(answer["result"].clone()),
                };
                std::future::ready(answer).boxed()
            },
        );
        let said: Mutex<Vec<(To, String)>> = Mutex::default();
        let say = |to: To, line: &str| said.lock().unwrap().push((to, line.to_owned()));
        let invocation = args_of(case);
        let command = Command {
            host: &machine.host,
            is_json: invocation.is_on("json"),
            waits: invocation.is_on("wait"),
            say: &say,
        };
        let done = match Job::read(&invocation, &machine.host, &mut std::io::empty()) {
            Ok(job) => command.run(&tools, job).await,
            Err(stop) => Err(stop),
        };
        let (code, stdout, stderr) = shown(done, &said.lock().unwrap(), &machine.root);
        assert_eq!(stderr, case["stderr"], "stderr of {name}");
        assert_eq!(stdout, case["stdout"], "stdout of {name}");
        assert_eq!(code, case["code"], "code of {name}");
        let calls = Value::Array(calls.lock().unwrap().clone());
        let calls = deep(&calls, &|text: &str| plain(text, &machine.root));
        assert_eq!(calls, case["calls"], "calls of {name}");
    }
}

#[test]
fn answers_a_single_choice_question_by_option_name() {
    let question = json!({
        "id": "color",
        "question": "Which color?",
        "options": [
            { "label": "Blue", "value": "blue" },
            { "label": "Green", "value": "green" },
        ],
        "multiSelect": false,
        "allowCustomAnswer": false,
    });
    assert_eq!(question_answer(&question, "Blue").unwrap(), json!("blue"));
    assert_eq!(
        question_answer(&question, " green ").unwrap(),
        json!("green")
    );
    assert!(question_answer(&question, "Purple").is_err());
}

#[test]
fn names_several_options_in_a_multi_select_question() {
    let question = json!({
        "id": "changes",
        "question": "Which changes?",
        "options": [
            { "label": "Tests", "value": "tests" },
            { "label": "Docs", "value": "docs" },
        ],
        "multiSelect": true,
        "allowCustomAnswer": false,
    });
    assert_eq!(
        question_answer(&question, "Tests, Docs").unwrap(),
        json!(["tests", "docs"])
    );
    assert_eq!(
        question_answer(&question, "Tests Docs").unwrap(),
        json!(["tests", "docs"])
    );
    assert_eq!(
        question_answer(&question, "Tests and Docs").unwrap(),
        json!(["tests", "docs"])
    );
}

#[test]
fn reads_and_refuses_command_lines_as_node_does() {
    refuses_as_node_does(&golden()["parsed"]);
}

#[tokio::test]
async fn prints_and_asks_what_node_does() {
    repeats(&golden()["cases"]).await;
}

#[tokio::test(start_paused = true)]
async fn waits_as_node_does() {
    repeats(&golden()["waits"]).await;
}

/// The whole command with a server that answers as the one of the recorder.
async fn ran(machine: &Machine, case: &Value) -> (Value, Value, Value) {
    let said: Mutex<Vec<(To, String)>> = Mutex::default();
    let say = |to: To, line: &str| said.lock().unwrap().push((to, line.to_owned()));
    let stdin = &mut std::io::empty();
    let done = answer(&args_of(case), &machine.host, stdin, &say).await;
    let said = said.lock().unwrap().clone();
    shown(done, &said, &machine.root)
}

#[tokio::test]
async fn signs_in_for_one_command_and_ends_its_session_as_node_does() {
    let machine = machine().await;
    let golden = golden();
    let case = golden["cases"][0].clone();
    let (wire, calls) = (Calls::default(), Calls::default());
    let (seen, answers) = (Arc::clone(&wire), case["answers"].clone());
    let app = axum::Router::new().fallback(move |request: Request| {
        let (seen, calls, answers) = (Arc::clone(&seen), Arc::clone(&calls), answers.clone());
        async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            let message: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
            let sent = |name: &str| parts.headers.get(name).map(|value| value.to_str().unwrap());
            let token = sent("authorization").and_then(|value| value.strip_prefix("Bearer "));
            seen.lock().unwrap().push(json!({
                "method": parts.method.as_str(),
                "url": parts.uri.to_string(),
                "isSignedIn": token.is_some_and(|token| !token.is_empty()),
                "session": sent("mcp-session-id"),
                "version": sent("mcp-protocol-version"),
                "message": message,
            }));
            let mut said = match message["method"].as_str() {
                Some("initialize") => json!({ "result": { "protocolVersion": "2025-06-18" } }),
                Some("tools/call") => {
                    let tool = message["params"]["name"].as_str().unwrap();
                    answer_of(&answers, &calls, tool, &message["params"]["arguments"])
                }
                _ => return with_session(StatusCode::ACCEPTED.into_response()),
            };
            said["jsonrpc"] = json!("2.0");
            said["id"] = message["id"].clone();
            let kind = (header::CONTENT_TYPE, "application/json");
            with_session(([kind], said.to_string()).into_response())
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let said = |name: &str| {
        let said = &golden[name];
        (
            said["code"].clone(),
            said["stdout"].clone(),
            said["stderr"].clone(),
        )
    };
    assert_eq!(ran(&machine, &case).await, said("none"));
    machine.record_server(&origin);
    let expected = (json!(0), case["stdout"].clone(), json!(""));
    assert_eq!(ran(&machine, &case).await, expected);
    let wire = Value::Array(wire.lock().unwrap().clone());
    assert_eq!(wire, golden["wire"]);

    let sign_in = SignIn::open(&machine.home, DEFAULT_PORT).await.unwrap();
    let sessions = sign_in.call(CliCall::ListSessions).await.unwrap();
    assert!(is_empty(&sessions), "{sessions}");
}

fn with_session(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert("mcp-session-id", "session-1".parse().unwrap());
    response
}

#[tokio::test]
async fn names_a_server_that_does_not_answer() {
    let machine = machine().await;
    let origin = {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", closed.local_addr().unwrap())
    };
    machine.record_server(&origin);
    let golden = golden();
    let (code, stdout, stderr) = ran(&machine, &golden["cases"][0]).await;
    let closed = &golden["closed"];
    assert_eq!((&code, &stdout), (&closed["code"], &closed["stdout"]));
    // The reason after it is in the words of the HTTP client.
    let expected = closed["stderr"].as_str().unwrap();
    let expected = expected.strip_suffix("fetch failed\n").unwrap();
    let expected = expected.replace("<origin>", &origin);
    let stderr = stderr.as_str().unwrap();
    assert!(stderr.starts_with(&expected), "{stderr}");
}

#[test]
fn reads_a_message_from_stdin() {
    let read = |text: &str| message("-", &mut text.as_bytes()).unwrap();
    assert_eq!(read("\u{feff}Two\nlines\n"), "Two\nlines\n");
}
