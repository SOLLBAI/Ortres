#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err)]

//! `makeAntigravityAcpRuntime`: the options it makes, and the runtime over a scripted agent.

use std::sync::Mutex as StdMutex;
use std::time::Duration;

use futures::{FutureExt, StreamExt};
use ortres_provider::provider_acp::server_adapter::AcpSessionRequestStatus;
use ortres_provider::provider_acp::server_adapter::acp_runtime::AcpPromptOptions;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use ortres_provider::server_acp_session_runtime::acp_session_runtime_layer;
use ortres_provider::server_acp_session_runtime::spawn::{AcpNewSessionLauncher, AcpProcessHost};
use ortres_shared::agent_scope::AgentScope;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::*;
use crate::antigravity_auth_support::{
    ANTIGRAVITY_AUTH_STDOUT_PREFIX, ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE,
};

const AUTHORIZATION_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&redirect_uri=http%3A%2F%2F127.0.0.1%3A51234%2F&state=test-state";
const SESSION: &str = "session-1";

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), future)
        .await
        .expect("the runtime did not get there in time")
}

fn spawn(command: &str, args: &[&str]) -> AcpSpawnInput {
    AcpSpawnInput {
        command: command.to_owned(),
        args: args.iter().map(|&arg| arg.to_owned()).collect(),
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        env: None,
        extend_env: None,
        shell: Some(false),
    }
}

fn input(spawn: AcpSpawnInput) -> AntigravityAcpRuntimeInput {
    let replaced = AcpClientInfo {
        name: "replaced".to_owned(),
        title: None,
        version: "replaced".to_owned(),
    };
    AntigravityAcpRuntimeInput {
        options: AcpSessionRuntimeOptions {
            client_capabilities: Some(json!({ "elicitation": { "form": {} }, "terminal": true })),
            ..AcpSessionRuntimeOptions::new(spawn, replaced)
        },
        on_authorization_url: None,
        client_file_reads: true,
        runtime_version: Some("1.5.7".to_owned()),
        session_system_prompt_append: Some("append".to_owned()),
        auth_method: None,
    }
}

fn url_recorder() -> (OnAuthorizationUrlFn, mpsc::UnboundedReceiver<String>) {
    let (sender, urls) = mpsc::unbounded_channel();
    let on_authorization_url: OnAuthorizationUrlFn = Arc::new(move |url| {
        sender.send(url).unwrap();
        async { Ok(()) }.boxed()
    });
    (on_authorization_url, urls)
}

/// The options the runtime would start with.
async fn options_of(input: AntigravityAcpRuntimeInput) -> AcpSessionRuntimeOptions {
    let made = Arc::new(StdMutex::new(None));
    let layer: AcpSessionRuntimeLayer = {
        let made = Arc::clone(&made);
        Arc::new(move |options| {
            *made.lock().unwrap() = Some(options);
            async { Err(AcpError::input_stream_ended()) }.boxed()
        })
    };
    let refused = make_antigravity_acp_runtime(&layer, input).await;
    assert_eq!(refused.err(), Some(AcpError::input_stream_ended()));
    made.lock().unwrap().take().unwrap()
}

#[tokio::test]
async fn makes_the_runtime_options() {
    let (on_authorization_url, mut urls) = url_recorder();
    let mut input = input(spawn("agy", &["acp"]));
    input.options.resume_session_id = Some(SESSION.to_owned());
    input.on_authorization_url = Some(on_authorization_url);
    let options = options_of(input).await;
    assert_eq!(options.spawn, spawn("agy", &["acp"]));
    assert_eq!(options.resume_session_id.as_deref(), Some(SESSION));
    assert_eq!(options.auth_method_id.as_deref(), Some("oauth-personal"));
    assert_eq!(options.authenticate_eagerly, Some(true));
    assert_eq!(options.resume_method, Some(AcpResumeMethod::Resume));
    assert_eq!(
        options.cancel_behavior,
        Some(AcpCancelBehavior::WaitForPrompt)
    );
    assert_eq!(
        serde_json::to_value(&options.client_info).unwrap(),
        json!({ "name": "t3-code", "title": "Ortres", "version": package_version() })
    );
    assert_eq!(
        options.client_capabilities,
        Some(json!({
            "elicitation": { "form": {} },
            "terminal": false,
            "fs": { "readTextFile": true, "writeTextFile": false },
        }))
    );

    let prefix = ANTIGRAVITY_AUTH_STDOUT_PREFIX;
    let chunk = format!("{prefix}{AUTHORIZATION_URL}\n{{}}\n").into_bytes();
    let broken = AcpError::transport_operation(Some("read-input-stream"), None, None, None, "gone");
    let stdout = futures::stream::iter([Ok(chunk), Err(broken.clone())]).boxed();
    let transform = options.transform_stdout.unwrap();
    let lines: Vec<_> = transform(stdout).collect().await;
    assert_eq!(lines, [Ok(b"{}\n".to_vec()), Err(broken)]);
    assert_eq!(urls.try_recv().unwrap(), AUTHORIZATION_URL);
    // One link split over two chunks reaches the same handler.
    let on_stderr = options.on_stderr.unwrap();
    let (first, second) = AUTHORIZATION_URL.split_at(20);
    on_stderr(format!("{prefix}{first}")).await.unwrap();
    on_stderr(format!("{second}\n")).await.unwrap();
    assert_eq!(urls.try_recv().unwrap(), AUTHORIZATION_URL);
}

#[tokio::test]
async fn defaults_follow_an_older_runtime_and_the_chosen_sign_in() {
    let mut input = input(spawn("agy", &["acp"]));
    input.options.client_capabilities = None;
    input.client_file_reads = false;
    input.runtime_version = None;
    input.auth_method = Some(AntigravityAuthMethod::GeminiApiKey);
    let options = options_of(input).await;
    assert_eq!(options.auth_method_id.as_deref(), Some("gemini-api-key"));
    assert_eq!(
        serde_json::to_value(&options.client_info).unwrap(),
        json!({ "name": "zed", "version": "0.0.0" })
    );
    assert_eq!(
        options.client_capabilities,
        Some(json!({
            "fs": { "readTextFile": false, "writeTextFile": false },
            "terminal": false,
        }))
    );
}

fn layer() -> AcpSessionRuntimeLayer {
    acp_session_runtime_layer(AcpProcessHost {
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
    })
}

/// What the agent writes for one line it reads.
#[derive(Default)]
struct Reply {
    stdout: String,
    stderr: String,
}

/// An agent process that writes the next reply for each line it reads, with Node on Windows and sh
/// elsewhere. It ends after one line more, or with its stdin.
fn scripted_agent(replies: &[Reply]) -> AcpSpawnInput {
    if cfg!(windows) {
        let replies: Vec<_> = replies
            .iter()
            .map(|reply| [&reply.stdout, &reply.stderr])
            .collect();
        let script = format!(
            "const replies = {}; require('readline').createInterface({{ input: process.stdin }}).on('line', () => {{ const reply = replies.shift(); if (!reply) process.exit(19); process.stdout.write(reply[0]); process.stderr.write(reply[1]); }});",
            json!(replies)
        );
        spawn("node", &["-e", &script])
    } else {
        let answers: String = replies
            .iter()
            .map(|Reply { stdout, stderr }| {
                format!("read -r line; printf '%s' '{stdout}'; printf '%s' '{stderr}' >&2; ")
            })
            .collect();
        spawn("sh", &["-c", &format!("{answers}read -r line; exit 19")])
    }
}

/// The answer to the ACP request number `index` of a connection, counted from 0.
fn answer(index: u64, result: Value) -> Reply {
    // `RPC_REQUEST_ID_START` of effect-acp.
    let id = (1_u64 << 30) + index;
    let frame = json!({ "jsonrpc": "2.0", "id": id, "result": result });
    Reply {
        stdout: format!("{frame}\n"),
        stderr: String::new(),
    }
}

fn initialized() -> Reply {
    answer(
        0,
        json!({
            "protocolVersion": 1,
            "agentInfo": { "name": "Antigravity ACP Server", "version": "1.5.7" },
            "agentCapabilities": {
                "loadSession": true,
                "sessionCapabilities": { "resume": {} },
                "_meta": { "antigravity": { "systemPrompt": { "append": true } } },
            },
        }),
    )
}

fn link(url: &str) -> String {
    format!("{ANTIGRAVITY_AUTH_STDOUT_PREFIX}{url}\n")
}

#[tokio::test]
async fn signs_in_opens_a_session_and_repairs_its_updates() {
    for (resumed, setup_method) in [(None, "session/new"), (Some(SESSION), "session/resume")] {
        let browser_url = AUTHORIZATION_URL.replace("test-state", "browser-state");
        let mut signed_in = answer(1, json!({}));
        signed_in.stdout.insert_str(0, &link(AUTHORIZATION_URL));
        signed_in.stderr = link(&browser_url);
        let update = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": SESSION,
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call_t3_send",
                    "title": "Run mcp_t3-code_send_to_user",
                    "rawInput": { "message": "Hello", "toolSummary": "Send greeting" },
                },
            },
        });
        let mut prompted = answer(3, json!({ "stopReason": "end_turn" }));
        prompted.stdout.insert_str(0, &format!("{update}\n"));
        let agent = scripted_agent(&[
            initialized(),
            signed_in,
            answer(2, json!({ "sessionId": SESSION })),
            prompted,
        ]);

        let (on_authorization_url, mut urls) = url_recorder();
        let requests = Arc::new(StdMutex::new(Vec::new()));
        let mut input = input(agent);
        input.on_authorization_url = Some(on_authorization_url);
        input.options.resume_session_id = resumed.map(str::to_owned);
        input.options.request_logger = Some({
            let requests = Arc::clone(&requests);
            Arc::new(move |event| {
                if event.status == AcpSessionRequestStatus::Started {
                    requests.lock().unwrap().push((event.method, event.payload));
                }
                async {}.boxed()
            })
        });
        let runtime = within(make_antigravity_acp_runtime(&layer(), input))
            .await
            .unwrap();
        let (sender, mut updates) = mpsc::unbounded_channel();
        runtime
            .handle_session_update(Arc::new(move |notification| {
                sender.send(notification).unwrap();
                async { Ok(()) }.boxed()
            }))
            .await;

        let started = within(runtime.start()).await.unwrap();
        assert_eq!(started.session_id, SESSION);
        let mut links = [
            within(urls.recv()).await.unwrap(),
            within(urls.recv()).await.unwrap(),
        ];
        links.sort();
        assert_eq!(links, [browser_url, AUTHORIZATION_URL.to_owned()]);

        let prompt = json!({ "prompt": [{ "type": "text", "text": "hi" }] });
        let ended = within(runtime.prompt(prompt, AcpPromptOptions::default())).await;
        assert_eq!(ended.unwrap()["stopReason"], "end_turn");
        let repaired = within(updates.recv()).await.unwrap();
        assert_eq!(
            repaired["update"]["rawInput"],
            json!({ "message": "Hello" })
        );
        within(runtime.dispose()).await;

        let requests = requests.lock().unwrap();
        let methods: Vec<_> = requests.iter().map(|(method, _)| method.as_str()).collect();
        assert_eq!(
            methods,
            ["initialize", "authenticate", setup_method, "session/prompt"]
        );
        let initialize = &requests[0].1;
        assert_eq!(initialize["clientInfo"]["name"], "t3-code");
        assert_eq!(
            initialize["clientCapabilities"]["fs"],
            json!({ "readTextFile": true, "writeTextFile": false })
        );
        assert_eq!(requests[1].1, json!({ "methodId": "oauth-personal" }));
        assert_eq!(
            requests[2].1["_meta"],
            json!({ "antigravity": { "systemPrompt": { "append": "append" } } })
        );
    }
}

#[tokio::test]
async fn a_sign_in_link_without_a_sign_in_flow_ends_the_start() {
    let on_stdout = Reply {
        stdout: link(AUTHORIZATION_URL),
        ..Reply::default()
    };
    let on_stderr = Reply {
        stderr: link(AUTHORIZATION_URL),
        ..Reply::default()
    };
    for asked in [on_stdout, on_stderr] {
        let input = input(scripted_agent(&[initialized(), asked]));
        let runtime = within(make_antigravity_acp_runtime(&layer(), input))
            .await
            .unwrap();
        let error = within(runtime.start()).await.err().unwrap();
        assert_eq!(error.tag(), "AcpTransportError");
        assert_eq!(
            error.details.detail.as_deref(),
            Some(ANTIGRAVITY_SIGN_IN_REQUIRED_MESSAGE)
        );
        assert!(!format!("{error:?}").contains("test-state"));
        within(runtime.dispose()).await;
    }
}
