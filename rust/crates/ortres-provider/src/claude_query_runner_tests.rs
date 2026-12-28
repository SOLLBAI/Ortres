use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::claude_session::{ClaudeExitReport, ClaudeInbound, TransportFuture};

// ---------------------------------------------------------------------------------------------
// Goldens: Node's real readers on rust/fixtures/claude_query_runner/scenarios.json
// ---------------------------------------------------------------------------------------------

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/claude_query_runner")
}

fn read_json(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(fixture_dir().join(name)).unwrap()).unwrap()
}

fn node_lines(kind: &str) -> Vec<Value> {
    std::fs::read_to_string(fixture_dir().join("node.ndjson"))
        .unwrap()
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["kind"] == kind)
        .collect()
}

/// The scenario files under a fresh root (`home/` and `project/`).
fn scenario_root() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    for (file, text) in read_json("scenarios.json")["files"].as_object().unwrap() {
        let path = root.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text.as_str().unwrap()).unwrap();
    }
    root
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[test]
fn reads_launch_arg_settings_like_node() {
    let root = scenario_root();
    let slash_root = text(root.path()).replace('\\', "/");
    let portable = |message: String| message.replace('\\', "/").replace(&slash_root, "<root>");
    let scenarios = read_json("scenarios.json");
    let node = node_lines("settings");
    assert_eq!(node.len(), scenarios["settings"].as_array().unwrap().len());
    for scenario in scenarios["settings"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let expected = node.iter().find(|line| line["name"] == name).unwrap();
        let launch_args = scenario["launchArgs"]
            .as_str()
            .map(|args| args.replace("{root}", &slash_root));
        let result = read_claude_launch_arg_settings(
            launch_args.as_deref(),
            Some(&text(&root.path().join("project"))),
            &text(&root.path().join("home")),
        );
        let (value, error) = match result {
            Ok(value) => (value.map_or(Value::Null, Value::Object), Value::Null),
            Err(error) => (Value::Null, Value::String(portable(error.to_string()))),
        };
        assert_eq!(value, expected["value"], "{name}");
        assert_eq!(error, expected["error"], "{name}");
    }
}

#[test]
fn takes_the_resume_boundary_like_node() {
    let scenarios = read_json("scenarios.json");
    let node = node_lines("history");
    assert_eq!(node.len(), scenarios["history"].as_array().unwrap().len());
    for scenario in scenarios["history"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let expected = node.iter().find(|line| line["name"] == name).unwrap();
        let resumed = claude_resume_history(
            scenario["messages"].as_array().unwrap(),
            scenario["resumeSessionAt"].as_str(),
        );
        assert_eq!(
            Value::Bool(resumed.ends_on_failed_request),
            expected["endsOnFailedRequest"],
            "{name}"
        );
        assert_eq!(
            resumed.resume_session_at.map_or(Value::Null, Value::String),
            expected["resumeSessionAt"],
            "{name}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// The append file reader (not exported by the TS module; checked against its source)
// ---------------------------------------------------------------------------------------------

#[test]
fn reads_the_append_system_prompt_file_and_rejects_missing_values() {
    let root = scenario_root();
    let project = text(&root.path().join("project"));
    let home = text(&root.path().join("home"));
    std::fs::write(
        root.path().join("project/append.md"),
        b"\xef\xbb\xbfFake instructions\r\n",
    )
    .unwrap();
    let read =
        |args: Option<&str>| read_claude_append_system_prompt_file(args, Some(&project), &home);
    assert_eq!(read(None), Ok(None));
    assert_eq!(read(Some("--model x")), Ok(None));
    // The BOM is dropped; the trailing newline is make_claude_query_options' to cut.
    assert_eq!(
        read(Some("--append-system-prompt-file append.md")),
        Ok(Some("Fake instructions\r\n".to_owned()))
    );
    // An explicit empty text is a value the CLI accepts.
    assert_eq!(read(Some("--append-system-prompt \"\"")), Ok(None));
    let missing_text = ClaudeLaunchArgFileError::AppendSystemPromptMissingValue {
        flag: "--append-system-prompt",
    };
    assert_eq!(
        read(Some("--append-system-prompt")),
        Err(missing_text.clone())
    );
    assert_eq!(
        missing_text.to_string(),
        "The --append-system-prompt launch argument has no text. Add it after the flag in the Claude launch arguments, then send the message again."
    );
    let missing_file = ClaudeLaunchArgFileError::AppendSystemPromptMissingValue {
        flag: "--append-system-prompt-file",
    };
    for args in [
        "--append-system-prompt-file",
        "--append-system-prompt-file=",
        // The text check comes first.
        "--append-system-prompt-file= --append-system-prompt x",
    ] {
        assert_eq!(read(Some(args)), Err(missing_file.clone()), "{args}");
    }
    assert_eq!(
        read(Some("--append-system-prompt-file --append-system-prompt")),
        Err(missing_text)
    );
    assert_eq!(
        missing_file.to_string(),
        "The --append-system-prompt-file launch argument has no file path. Add it after the flag in the Claude launch arguments, then send the message again."
    );
    let Err(error) = read(Some("--append-system-prompt-file ./missing.md")) else {
        panic!("a missing file reads");
    };
    let expected = text(&root.path().join("project").join("missing.md"));
    assert_eq!(
        error,
        ClaudeLaunchArgFileError::AppendSystemPromptFile {
            path: expected.clone()
        }
    );
    assert_eq!(
        error.to_string(),
        format!(
            "Claude could not read the --append-system-prompt-file launch argument at {expected}. Fix the path in the Claude launch arguments, then send the message again."
        )
    );
}

#[test]
fn strips_comments_and_trailing_commas_outside_strings_only() {
    let parse = |text: &str| parse_lenient_json_object(text).map(Value::Object);
    assert_eq!(
        parse("{\"a\": \"x // y /* z */\", // c\n \"b\": [1,],}"),
        Some(json!({ "a": "x // y /* z */", "b": [1] }))
    );
    // An unterminated block comment is not a comment.
    assert_eq!(parse("{\"a\": 1} /* open"), None);
    // `\s` drops the comma before U+00A0, which `JSON.parse` then rejects.
    assert_eq!(parse("{\"a\": 1,\u{a0}}"), None);
    assert_eq!(parse("{\"a\": 1,\n}"), Some(json!({ "a": 1 })));
    assert_eq!(parse("[1]"), None);
    assert_eq!(parse("null"), None);
    // `JSON.parse` keeps the last value of a repeated key in the first one's place.
    assert_eq!(
        serde_json::to_string(&parse("{\"a\":1,\"b\":2,\"a\":3}").unwrap()).unwrap(),
        r#"{"a":3,"b":2}"#
    );
}

// ---------------------------------------------------------------------------------------------
// Environment and launch
// ---------------------------------------------------------------------------------------------

#[test]
fn spreads_the_resume_and_thread_env_over_the_base() {
    let base = vec![
        ("PATH".to_owned(), "/bin".to_owned()),
        (AGENT_THREAD_ENV.to_owned(), "old".to_owned()),
    ];
    assert_eq!(
        claude_query_env(&base, true, "thread-1"),
        vec![
            ("PATH".to_owned(), "/bin".to_owned()),
            (AGENT_THREAD_ENV.to_owned(), "thread-1".to_owned()),
            (
                "CLAUDE_CODE_RESUME_INTERRUPTED_TURN".to_owned(),
                "1".to_owned()
            ),
            (
                "CLAUDE_CODE_RESUME_REASON".to_owned(),
                "user_resume".to_owned()
            ),
        ]
    );
    assert_eq!(
        claude_query_env(&base[..1], false, "t"),
        vec![
            ("PATH".to_owned(), "/bin".to_owned()),
            (AGENT_THREAD_ENV.to_owned(), "t".to_owned()),
        ]
    );
}

fn options(extra: Value) -> Map<String, Value> {
    let mut options = json!({
        "pathToClaudeCodeExecutable": "/opt/claude/claude",
        "cwd": "/work",
        "env": { "PATH": "/bin" },
    })
    .as_object()
    .unwrap()
    .clone();
    options.extend(extra.as_object().unwrap().clone());
    options
}

fn env_of(launch: &ClaudeLaunch, key: &str) -> Option<String> {
    launch
        .env
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
}

#[test]
fn builds_the_launch_with_the_resume_boundary_and_scope_wrap() {
    let history = vec![
        json!({ "type": "user", "uuid": "u1", "message": { "content": "hi" } }),
        json!({ "type": "assistant", "uuid": "a1", "message": { "content": [], "model": "claude" } }),
        json!({ "type": "user", "uuid": "u2", "message": { "content": "[Request interrupted by user]" } }),
    ];
    let input = ClaudeQueryOpenInput {
        options: options(
            json!({ "resume": "session-1", "mcpServers": { "t3-code": { "type": "http", "url": "http://x" } } }),
        ),
        thread_id: "thread-1".to_owned(),
        resume: true,
        resume_history: Some(history.clone()),
        scope_wrap: Some(ClaudeScopeWrap {
            command: "/usr/bin/systemd-run".to_owned(),
            // The wrap's argv ends with the binary it wraps.
            args: vec![
                "--scope".to_owned(),
                "--".to_owned(),
                "/opt/claude/claude".to_owned(),
            ],
            unit: true,
        }),
        ..Default::default()
    };
    let ClaudeQueryLaunch {
        launch,
        mcp_servers: servers,
        agent_scope: unit,
        ..
    } = claude_query_launch(&input).unwrap();
    assert!(unit);
    assert_eq!(launch.command, "/usr/bin/systemd-run");
    assert_eq!(
        launch.args[..4],
        ["--scope", "--", "/opt/claude/claude", "--output-format"]
    );
    // The MCP servers never reach argv or the environment.
    assert!(!launch.args.iter().any(|arg| arg.contains("t3-code")));
    assert_eq!(servers.unwrap().keys().collect::<Vec<_>>(), ["t3-code"]);
    // The trailing abort moves the resume point back to the last real message.
    assert!(
        launch
            .args
            .iter()
            .any(|arg| arg == "--resume-session-at=a1")
    );
    assert_eq!(
        env_of(&launch, "CLAUDE_CODE_RESUME_INTERRUPTED_TURN").as_deref(),
        Some("1")
    );
    assert_eq!(
        env_of(&launch, AGENT_THREAD_ENV).as_deref(),
        Some("thread-1")
    );

    // A history that ends on a failed request leaves the interrupted-turn env out.
    let mut failed = history;
    failed.push(json!({ "type": "assistant", "uuid": "a2", "message": { "content": [], "model": "<synthetic>" } }));
    let input = ClaudeQueryOpenInput {
        resume_history: Some(failed),
        scope_wrap: None,
        ..input
    };
    let ClaudeQueryLaunch {
        launch,
        agent_scope: unit,
        ..
    } = claude_query_launch(&input).unwrap();
    assert!(!unit);
    assert_eq!(launch.command, "/opt/claude/claude");
    assert_eq!(env_of(&launch, "CLAUDE_CODE_RESUME_INTERRUPTED_TURN"), None);

    // Script entries are never wrapped; no `env` takes the host's.
    assert!(!claude_needs_scope_wrap(Some("/x/cli.mjs")));
    assert!(!claude_needs_scope_wrap(None));
    assert!(claude_needs_scope_wrap(Some("/x/claude")));
    let mut bare = options(json!({}));
    bare.shift_remove("env");
    let ClaudeQueryLaunch {
        launch,
        mcp_servers: servers,
        ..
    } = claude_query_launch(&ClaudeQueryOpenInput {
        options: bare,
        host_env: vec![("HOME".to_owned(), "/home/fake".to_owned())],
        thread_id: "t".to_owned(),
        ..Default::default()
    })
    .unwrap();
    assert!(servers.is_none());
    assert_eq!(env_of(&launch, "HOME").as_deref(), Some("/home/fake"));
    assert_eq!(env_of(&launch, "CLAUDE_CODE_RESUME_INTERRUPTED_TURN"), None);
}

// ---------------------------------------------------------------------------------------------
// Open over a scripted CLI
// ---------------------------------------------------------------------------------------------

type Script = Box<dyn FnMut(&Value) -> Vec<Value> + Send>;

struct FakeCli {
    stdout: VecDeque<String>,
    written: Arc<Mutex<Vec<Value>>>,
    script: Script,
    /// Stdout stays open (a CLI that never answers) instead of ending.
    hangs: bool,
    killed: Arc<AtomicBool>,
}

impl ClaudeTransport for FakeCli {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            let frame: Value = serde_json::from_str(line).unwrap();
            self.written.lock().unwrap().push(frame.clone());
            let lines = (self.script)(&frame);
            self.stdout.extend(lines.iter().map(Value::to_string));
            Ok(())
        })
    }

    fn next_line(&mut self) -> TransportFuture<'_, Option<String>> {
        Box::pin(async move {
            match self.stdout.pop_front() {
                Some(line) => Ok(Some(line)),
                None if self.hangs => std::future::pending().await,
                None => Ok(None),
            }
        })
    }

    fn exit_report(&mut self) -> TransportFuture<'_, ClaudeExitReport> {
        Box::pin(async move {
            Ok(ClaudeExitReport {
                code: Some(1),
                signal: None,
                stderr_tail: String::new(),
            })
        })
    }
}

impl ClaudeQueryTransport for FakeCli {
    fn kill_and_wait(self) -> CloseFuture {
        self.killed.store(true, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn close(self) -> CloseFuture {
        Box::pin(async {})
    }
}

fn answer(frame: &Value, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": frame["request_id"],
            "response": response,
        },
    })
}

fn refuse(frame: &Value) -> Value {
    json!({
        "type": "control_response",
        "response": { "subtype": "error", "request_id": frame["request_id"], "error": "nope" },
    })
}

struct Opened {
    result: Result<ClaudeQueryOpened<FakeCli>, ClaudeQueryOpenError>,
    written: Vec<Value>,
    spawned: ClaudeSpawnOptions,
    killed: bool,
}

async fn open(
    input: ClaudeQueryOpenInput,
    hangs: bool,
    script: impl FnMut(&Value) -> Vec<Value> + Send + 'static,
) -> Opened {
    let written = Arc::new(Mutex::new(Vec::new()));
    let killed = Arc::new(AtomicBool::new(false));
    let spawned = Arc::new(Mutex::new(None));
    let cli = FakeCli {
        stdout: VecDeque::new(),
        written: written.clone(),
        script: Box::new(script),
        hangs,
        killed: killed.clone(),
    };
    let timeouts = ClaudeQueryTimeouts {
        boot: Duration::from_millis(200),
        mcp_registration: Duration::from_millis(200),
        close: Duration::from_millis(200),
    };
    let record = spawned.clone();
    let result = open_claude_query_with(&input, timeouts, None, |options| {
        *record.lock().unwrap() = Some(options);
        async move { Ok(cli) }
    })
    .await;
    let spawned = spawned.lock().unwrap().take().unwrap();
    let written = written.lock().unwrap().clone();
    Opened {
        result,
        written,
        spawned,
        killed: killed.load(Ordering::SeqCst),
    }
}

fn with_servers() -> ClaudeQueryOpenInput {
    ClaudeQueryOpenInput {
        options: options(json!({
            "mcpServers": {
                "t3-code": { "type": "http", "url": "http://127.0.0.1:1/mcp", "headers": { "authorization": "Bearer fake-mcp-token-0001" } },
                "2": { "type": "stdio", "command": "fake" },
            },
        })),
        thread_id: "thread-1".to_owned(),
        ..Default::default()
    }
}

#[tokio::test]
async fn initializes_then_registers_mcp_servers_over_stdin() {
    let opened = open(
        with_servers(),
        false,
        |frame| match frame["request"]["subtype"].as_str() {
            Some("initialize") => vec![answer(frame, json!({ "commands": [] }))],
            Some("mcp_set_servers") => vec![answer(
                frame,
                json!({ "added": ["t3-code"], "removed": [], "errors": { "2": "spawn failed" } }),
            )],
            _ => Vec::new(),
        },
    )
    .await;
    let opened_query = opened.result.unwrap();
    assert_eq!(opened_query.unavailable_mcp_servers, ["2"]);
    assert_eq!(opened.spawned.cwd, Some(PathBuf::from("/work")));
    assert!(!opened.spawned.agent_scope);
    assert!(
        !opened
            .spawned
            .args
            .iter()
            .chain(opened.spawned.env.iter().map(|(_, value)| value))
            .any(|text| text.contains("fake-mcp-token"))
    );
    let subtypes: Vec<&str> = opened
        .written
        .iter()
        .map(|frame| frame["request"]["subtype"].as_str().unwrap())
        .collect();
    assert_eq!(subtypes, ["initialize", "mcp_set_servers"]);
    // `{ ...servers }` puts an array-index name first, as JavaScript does.
    let servers = &opened.written[1]["request"]["servers"];
    assert_eq!(
        servers.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["2", "t3-code"]
    );
    assert_eq!(
        servers["t3-code"]["headers"]["authorization"],
        "Bearer fake-mcp-token-0001"
    );
    assert!(!opened.killed);
}

#[tokio::test]
async fn a_refused_initialize_still_registers_and_a_refused_registration_marks_every_server() {
    let opened = open(with_servers(), false, |frame| vec![refuse(frame)]).await;
    let opened_query = opened.result.unwrap();
    assert_eq!(opened_query.unavailable_mcp_servers, ["2", "t3-code"]);
    assert_eq!(opened.written.len(), 2);
}

#[tokio::test]
async fn without_mcp_servers_initialize_is_written_and_not_awaited() {
    let input = ClaudeQueryOpenInput {
        options: options(json!({})),
        thread_id: "t".to_owned(),
        ..Default::default()
    };
    let opened = open(input, true, |frame| {
        vec![
            answer(frame, json!({})),
            json!({ "type": "system", "subtype": "init", "session_id": "s" }),
        ]
    })
    .await;
    let mut session = opened.result.unwrap().session;
    assert_eq!(opened.written.len(), 1);
    assert_eq!(opened.written[0]["request"]["subtype"], "initialize");
    // The answer reaches the reader as a control response.
    assert!(matches!(
        session.next().await.unwrap(),
        Some(ClaudeInbound::ControlResponse { .. })
    ));
}

#[tokio::test]
async fn each_deadline_fails_the_open_and_kills_the_cli() {
    // Initialize never answered.
    let opened = open(with_servers(), true, |_| Vec::new()).await;
    let error = opened.result.err().unwrap();
    assert!(matches!(
        error,
        ClaudeQueryOpenError::McpRegistrationTimeout(ClaudeStartupPhase::Initialize)
    ));
    assert_eq!(
        error.to_string(),
        "Claude timed out while starting up. Retry the turn; if it keeps failing, check Claude and the server logs."
    );
    assert!(opened.killed);
    // Registration never answered.
    let opened = open(with_servers(), true, |frame| {
        if frame["request"]["subtype"] == "initialize" {
            vec![answer(frame, json!({}))]
        } else {
            Vec::new()
        }
    })
    .await;
    let error = opened.result.err().unwrap();
    assert_eq!(
        error.to_string(),
        "Claude timed out while registering its MCP tools. Retry the turn; if it keeps failing, check Claude and the server logs."
    );
    assert!(opened.killed);
}

#[tokio::test]
async fn a_cli_that_ends_while_starting_opens_and_keeps_its_exit() {
    let opened = open(with_servers(), false, |_| Vec::new()).await;
    let query = opened.result.unwrap();
    assert!(matches!(
        query.failure,
        Some(ClaudeSessionError::StartupExit { .. })
    ));
    assert_eq!(query.unavailable_mcp_servers, ["2", "t3-code"]);
    assert!(!opened.killed);
}

#[test]
fn launch_arg_file_messages_match_node() {
    assert_eq!(
        ClaudeLaunchArgFileError::SettingsLaunchArg {
            path: Some("/p/s.json".to_owned())
        }
        .to_string(),
        "Claude could not read the --settings launch argument at /p/s.json as a JSON object. Fix it in the Claude launch arguments, then send the message again."
    );
}
