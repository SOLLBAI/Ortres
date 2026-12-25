#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

use std::sync::{Arc, Mutex};

use futures::StreamExt as _;
use ortres_shared::agent_scope::AgentScope;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::{
    AcpActivePrompt, AcpConnectionHooks, AcpPromptFiber, AcpRuntimeConnection, await_prompt_queued,
    spawn_acp_connection,
};
use crate::acp_connection::tests::{logging, within};
use crate::provider_acp::server_adapter::AcpClientInfo;
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeOptions, AcpStdout,
};
use crate::provider_acp::server_adapter::acp_session_scope::AcpScope;
use crate::provider_acp::server_adapter::node_status::AcpDeferred;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::server_acp_session_router::AcpError;
use crate::server_acp_session_runtime::spawn::{AcpNewSessionLauncher, AcpProcessHost};

fn host() -> AcpProcessHost {
    AcpProcessHost {
        process_watch: None,
        platform: ortres_shared::host_process::platform().to_owned(),
        home_directory: "/home/agent-owner".to_owned(),
        // The supervisor that may run this test must not wrap the test's children.
        environment: std::env::vars()
            .filter(|(name, _)| name != "T3_RESOURCE_MONITOR_PATH")
            .collect(),
        new_session: AcpNewSessionLauncher {
            program: "setsid".to_owned(),
            args: Vec::new(),
        },
        agent_scope: Arc::new(AgentScope),
        linux_cgroup_controller: None,
        posix_process_tree_controller: None,
        windows_process_tree_terminator: None,
    }
}

/// Runs `node` with Node on Windows and `sh` with sh elsewhere.
fn options(node: &str, sh: &str) -> AcpSessionRuntimeOptions {
    let (command, flag, script) = if cfg!(windows) {
        ("node", "-e", node)
    } else {
        ("sh", "-c", sh)
    };
    AcpSessionRuntimeOptions::new(
        AcpSpawnInput {
            command: command.to_owned(),
            args: vec![flag.to_owned(), script.to_owned()],
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            env: None,
            extend_env: None,
            shell: Some(false),
        },
        AcpClientInfo {
            name: "t3-test".to_owned(),
            title: None,
            version: "0.0.0".to_owned(),
        },
    )
}

/// An agent that prints `greeting`, answers one reply per line it reads and then ends with 19.
fn scripted_agent(greeting: &str, replies: &[Value]) -> AcpSessionRuntimeOptions {
    let node = format!(
        "process.stdout.write({}); const replies = {}; require('readline').createInterface({{ input: process.stdin }}).on('line', () => {{ if (replies.length > 0) console.log(JSON.stringify(replies.shift())); else process.exit(19); }});",
        json!(greeting),
        json!(replies),
    );
    let answers: String = replies
        .iter()
        .map(|reply| format!("read -r line; printf '%s\\n' '{reply}'; "))
        .collect();
    let sh = format!("printf '%s' '{greeting}'; {answers}read -r line; exit 19");
    options(&node, &sh)
}

fn initialized() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1_u64 << 30,
        "result": {
            "protocolVersion": 2,
            "info": { "name": "mock", "version": "0" },
            "capabilities": {},
        },
    })
}

struct Observed {
    connection: AcpRuntimeConnection,
    scope: AcpScope,
    terminations: mpsc::UnboundedReceiver<AcpError>,
    stderr_failures: mpsc::UnboundedReceiver<AcpError>,
}

async fn spawn(options: &AcpSessionRuntimeOptions) -> Observed {
    let scope = AcpScope::make();
    let (terminated, terminations) = mpsc::unbounded_channel();
    let (refused, stderr_failures) = mpsc::unbounded_channel();
    let hooks = AcpConnectionHooks {
        scope: scope.clone(),
        on_stderr_failure: Arc::new(move |error| {
            let _ = refused.send(error);
            Box::pin(async {})
        }),
        on_termination: Arc::new(move |error| {
            let _ = terminated.send(error);
            Box::pin(async {})
        }),
        on_incoming_request: None,
        on_outgoing_response_failure: None,
        on_outgoing_response: None,
    };
    let connection = spawn_acp_connection(options, &host(), hooks).await.unwrap();
    Observed {
        connection,
        scope,
        terminations,
        stderr_failures,
    }
}

async fn initialize(connection: &AcpRuntimeConnection) -> Result<Value, AcpError> {
    let request = json!({ "protocolVersion": 1 });
    within(connection.acp.agent().initialize(request)).await
}

const PRIVATE_NOTICE: &str = "Mock sign-in URL: https://example.test/login?token=mock-token";

/// Cuts stdout into single bytes, puts the lines together again and passes on those `keep` wants.
fn by_line(
    stdout: AcpStdout,
    keep: impl Fn(&str) -> Result<bool, AcpError> + Send + 'static,
) -> AcpStdout {
    stdout
        .flat_map(|chunk| {
            let bytes: Vec<_> = match chunk {
                Ok(chunk) => chunk.into_iter().map(Ok).collect(),
                Err(error) => vec![Err(error)],
            };
            futures::stream::iter(bytes)
        })
        .scan(Vec::new(), move |line: &mut Vec<u8>, byte| {
            let next = byte.and_then(|byte| {
                line.push(byte);
                if byte != b'\n' {
                    return Ok(None);
                }
                let complete = std::mem::take(line);
                let wanted = keep(String::from_utf8_lossy(&complete).trim_end())?;
                Ok(wanted.then_some(complete))
            });
            std::future::ready(Some(next.transpose()))
        })
        .filter_map(std::future::ready)
        .boxed()
}

// client.test.ts:117
#[tokio::test]
async fn transforms_fragmented_stdout_before_parsing_and_preserves_utf8() {
    let echoed = json!({ "echoedMethod": "x/echo", "echoedParams": { "message": "café" } });
    let mut options = scripted_agent(
        "Mock ACP startup notice\n",
        &[
            initialized(),
            json!({ "jsonrpc": "2.0", "id": 1, "result": echoed }),
        ],
    );
    options.transform_stdout = Some(Arc::new(|stdout| {
        by_line(stdout, |line| Ok(line != "Mock ACP startup notice"))
    }));
    let observed = spawn(&options).await;
    let answer = initialize(&observed.connection).await.unwrap();
    assert_eq!(answer["protocolVersion"], 2);
    let request = json!({ "message": "café" });
    let echo = within(observed.connection.acp.raw_request("x/echo", request)).await;
    assert_eq!(echo.unwrap(), echoed);
    observed.scope.close().await;
}

// client.test.ts:148
#[tokio::test]
async fn preserves_stdout_transform_errors_without_logging_rejected_input() {
    let expected = AcpError::transport_operation(
        Some("read-input-stream"),
        None,
        Some("Sign in to the mock agent."),
        None,
        "",
    );
    let refusal = expected.clone();
    let (logs, protocol_logging) = logging(true, false);
    let mut options = scripted_agent(&format!("{PRIVATE_NOTICE}\n"), &[initialized()]);
    options.protocol_logging = Some(protocol_logging);
    options.transform_stdout = Some(Arc::new(move |stdout| {
        let refusal = refusal.clone();
        by_line(stdout, move |line| {
            if line == PRIVATE_NOTICE {
                Err(refusal.clone())
            } else {
                Ok(true)
            }
        })
    }));
    let mut observed = spawn(&options).await;
    let error = initialize(&observed.connection).await.unwrap_err();
    assert_eq!(error, expected);
    assert_eq!(within(observed.terminations.recv()).await, Some(expected));
    assert!(logs.lock().unwrap().is_empty());
    observed.scope.close().await;
}

// AcpJsonRpcConnection.test.ts:342, and client.test.ts:293 with a real process
#[tokio::test]
async fn reports_an_idle_child_exit_once_and_rejects_later_calls() {
    let mut observed = spawn(&scripted_agent("", &[initialized()])).await;
    let acp = Arc::clone(&observed.connection.acp);
    initialize(&observed.connection).await.unwrap();
    within(acp.raw_notify("_test/exit", json!({})))
        .await
        .unwrap();
    let error = within(observed.terminations.recv()).await.unwrap();
    assert_eq!(error.tag(), "AcpProcessExitedError");
    assert_eq!(error.details.exit_code, Some(19));
    for result in [
        initialize(&observed.connection).await,
        within(acp.raw_request("_test/environment", json!({}))).await,
        within(acp.raw_notify("_test/exit", json!({})))
            .await
            .map(|()| Value::Null),
    ] {
        assert_eq!(result.unwrap_err(), error);
    }
    // The termination closes the scope, which lets go of the hooks and so of the sender.
    drop(acp);
    drop(observed.connection);
    assert_eq!(within(observed.terminations.recv()).await, None);
    assert!(observed.scope.is_closed());
}

const CLEANED: &str =
    "Invalid project config: Unrecognized key in cli.json\nAuthorization: Bearer [redacted]";

async fn exits_before_initialize(node: &str, sh: &str, headline: &str) {
    let mut observed = spawn(&options(
        &format!(
            "process.stderr.write('Invalid project config: Unrecognized key in cli.json\\nAuthorization: Bearer secret-token-value\\n', () => {{ {node}; }});"
        ),
        &format!(
            "printf 'Invalid project config: Unrecognized key in cli.json\\nAuthorization: Bearer secret-token-value\\n' >&2; {sh}"
        ),
    ))
    .await;
    let error = initialize(&observed.connection).await.unwrap_err();
    let error = observed.connection.process.enrich_exit_error(error).await;
    assert_eq!(error.tag(), "AcpProcessExitedError");
    assert_eq!(error.details.stderr.as_deref(), Some(CLEANED));
    assert_eq!(error.to_string(), format!("{headline}\n{CLEANED}"));
    assert_eq!(within(observed.terminations.recv()).await, Some(error));
}

// AcpJsonRpcConnection.test.ts:463 "exit code"
#[tokio::test]
async fn retains_the_exit_code_and_sanitized_stderr_of_an_exit_before_initialize() {
    exits_before_initialize(
        "process.exit(1)",
        "exit 1",
        "ACP process exited with code 1",
    )
    .await;
}

// AcpJsonRpcConnection.test.ts:463 "signal"
#[cfg(unix)]
#[tokio::test]
async fn retains_the_signal_and_sanitized_stderr_of_an_exit_before_initialize() {
    exits_before_initialize(
        "process.kill(process.pid, 'SIGTERM')",
        "kill -TERM $$",
        "ACP process exited after signal SIGTERM",
    )
    .await;
}

// AcpJsonRpcConnection.test.ts:440, the connection's part
#[tokio::test]
async fn settles_the_stderr_failure_after_its_hook() {
    let failure = AcpError::transport("Sign in before continuing.", "");
    let refusal = failure.clone();
    let mut options = options(
        "process.stderr.write('login'); setInterval(() => {}, 1000)",
        "printf login >&2; exec sleep 600",
    );
    options.on_stderr = Some(Arc::new(move |_| {
        let refusal = refusal.clone();
        Box::pin(async move { Err(refusal) })
    }));
    let mut observed = spawn(&options).await;
    let settled = within(observed.connection.stderr_failure.wait()).await;
    assert_eq!(settled, failure);
    assert_eq!(observed.stderr_failures.try_recv(), Ok(failure));
    // The refusal stops the process, which ends the connection.
    assert!(within(observed.terminations.recv()).await.is_some());
}

// AcpJsonRpcConnection.test.ts:536, the connection's part
#[tokio::test]
async fn closing_the_scope_is_not_reported_as_a_termination() {
    let mut observed = spawn(&scripted_agent("", &[initialized()])).await;
    initialize(&observed.connection).await.unwrap();
    within(observed.scope.close()).await;
    let error = initialize(&observed.connection).await.unwrap_err();
    assert_eq!(error.tag(), "AcpTransportError");
    drop(observed.connection);
    assert_eq!(within(observed.terminations.recv()).await, None);
}

#[tokio::test]
async fn killing_the_agent_ends_the_connection() {
    let mut observed = spawn(&scripted_agent("", &[initialized()])).await;
    initialize(&observed.connection).await.unwrap();
    within(observed.connection.process.kill()).await;
    let error = within(observed.terminations.recv()).await.unwrap();
    assert_eq!(initialize(&observed.connection).await, Err(error));
}

#[tokio::test]
async fn a_prompt_call_that_is_stopped_counts_as_queued() {
    let prompt = |fiber| AcpActivePrompt {
        fiber,
        completed: AcpDeferred::new(),
        queued: AcpDeferred::new(),
    };
    let answered = prompt(AcpPromptFiber::fork(async { Ok(json!({})) }));
    assert_eq!(within(answered.fiber.exit()).await, Some(Ok(json!({}))));
    let ran = Arc::new(Mutex::new(false));
    let runs = Arc::clone(&ran);
    let stopped = prompt(AcpPromptFiber::fork(async move {
        *runs.lock().unwrap() = true;
        std::future::pending().await
    }));
    within(stopped.fiber.interrupt()).await;
    within(await_prompt_queued(&stopped)).await;
    assert_eq!(stopped.fiber.exit().await, None);
    assert!(!*ran.lock().unwrap());
}
