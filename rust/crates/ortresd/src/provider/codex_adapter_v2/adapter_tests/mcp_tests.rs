use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2McpApps as _, ProviderAdapterV2McpReadResourceInput,
    ProviderAdapterV2McpSignIn as _, ProviderAdapterV2McpSignInCompleteInput,
    ProviderAdapterV2McpSignInStartInput,
};
use ortres_store::tool_output_attachments::MCP_APP_OUTPUT_KEY;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::harness::{
    Entry, Harness, Setup, answer, expect, held, lock, notify, preamble, refuse, thread_config,
    turn_completed, turn_items,
};
use crate::assets::attachment_upload::resolve_attachment_path_by_id;

const THREAD: &str = "mcp-thread";
const TURN: &str = "mcp-turn";
const PROMPT: &str = "Show the weather in Oslo.";
const APP: &str = "ui://weather/dashboard";

fn app_contents() -> Value {
    json!({
        "contents": [{
            "uri": APP,
            "mimeType": "text/html;profile=mcp-app",
            "text": "<!doctype html><html><body><p>Weather</p><script>1</script></body></html>",
            "_meta": { "ui": { "csp": { "connectDomains": ["https://api.weather.test"] } } },
        }],
    })
}

fn read_app(id: u64) -> Entry {
    expect(
        id,
        "mcpServer/resource/read",
        json!({ "threadId": THREAD, "server": "weather", "uri": APP }),
    )
}

fn tool_call(phase: &str, status: &str, result: Option<&Value>) -> Entry {
    let mut item = json!({
        "type": "mcpToolCall",
        "id": "weather-call",
        "server": "weather",
        "tool": "get_weather",
        "status": status,
        "arguments": { "city": "Oslo" },
        "mcpAppResourceUri": APP,
    });
    if let Some(result) = result {
        item["result"] = result.clone();
    }
    notify(
        &format!("item/{phase}"),
        json!({ "threadId": THREAD, "turnId": TURN, "item": item }),
    )
}

/// Runs a turn whose tool call ends with `status`, and answers its item once it has.
async fn capture(status: &'static str, result: &Value) -> (Harness, Value) {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.extend([
        tool_call("started", "inProgress", None),
        tool_call("completed", status, Some(result)),
        turn_completed(THREAD, TURN, "completed"),
        read_app(4),
        answer(4, "mcpServer/resource/read", app_contents()),
    ]);
    let harness = Setup::new("mcp-app-capture", entries).start().await;
    harness.run_turn("mcp-app-attempt", PROMPT).await;
    let ended = |events: &[Value]| -> Vec<Value> {
        let mut items = turn_items(events, "dynamic_tool");
        items.retain(|item| item["status"] == status);
        items
    };
    harness
        .until(|seen| !ended(&lock(&seen.events)).is_empty())
        .await;
    let items = ended(&harness.events());
    assert_eq!(items.len(), 1);
    assert_eq!(harness.terminal_statuses(), ["completed"]);
    assert!(!harness.session.has_pending_background_work());
    (harness, items[0].clone())
}

// CodexAdapterV2.test.ts:10149
#[tokio::test]
async fn resumes_an_unloaded_thread_and_retries_a_resource_read() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.truncate(5);
    entries.extend([
        read_app(3),
        refuse(
            3,
            "mcpServer/resource/read",
            -32600,
            &format!("thread not found: {THREAD}"),
        ),
        expect(
            4,
            "thread/resume",
            json!({ "threadId": THREAD, "excludeTurns": true, "config": thread_config() }),
        ),
        answer(
            4,
            "thread/resume",
            json!({ "thread": { "id": THREAD, "updatedAt": 1_782_622_450 } }),
        ),
        read_app(5),
        answer(5, "mcpServer/resource/read", app_contents()),
    ]);
    let harness = Setup::new("mcp-resource-recovery", entries).start().await;
    let read = harness
        .session
        .mcp()
        .read_resource(ProviderAdapterV2McpReadResourceInput {
            provider_thread: harness.provider_thread.clone(),
            server: "weather".to_owned(),
            uri: APP.to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(json!(read), app_contents());
    // The shared app-server's cwd and model belong to whichever thread opened it.
    let resumed = harness.seen.params_of("thread/resume");
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].get("cwd"), None);
    assert_eq!(resumed[0].get("model"), None);
}

// CodexAdapterV2.test.ts:10278
#[tokio::test]
async fn captures_an_apps_resource_and_holds_the_turn_open_until_it_lands() {
    let result = json!({
        "content": [{ "type": "text", "text": "Sunny" }],
        "structuredContent": { "temp": 21 },
    });
    let (harness, item) = capture("completed", &result).await;
    let mut reference = item["output"][MCP_APP_OUTPUT_KEY].clone();
    let attachment_id = reference["attachmentId"].take();
    assert_eq!(
        reference,
        json!({
            "attachmentId": null,
            "server": "weather",
            "tool": "get_weather",
            "resourceUri": APP,
            "csp": { "connectDomains": ["https://api.weather.test"] },
        })
    );
    assert_eq!(item["output"]["result"], result);
    let path =
        resolve_attachment_path_by_id(&harness.attachments_dir(), attachment_id.as_str().unwrap());
    let stored = std::fs::read_to_string(path.unwrap()).unwrap();
    assert!(stored.contains("connect-src https://api.weather.test"));
    assert!(stored.find("Content-Security-Policy").unwrap() < stored.find("<script>").unwrap());
}

// CodexAdapterV2.test.ts:10378
#[tokio::test]
async fn captures_the_app_of_a_tool_call_that_defers_to_its_form() {
    let mut result = json!({
        "content": [{ "type": "text", "text": "An interactive form is being shown to the user." }],
        "structuredContent": { "status": "awaiting_user_submission" },
    });
    let (_harness, item) = capture("failed", &result).await;
    assert_eq!(item["output"][MCP_APP_OUTPUT_KEY]["resourceUri"], APP);
    result["isError"] = json!(true);
    assert_eq!(item["output"]["result"], result);
}

/// No Node case: a turn that fails settles the tool calls whose apps are still being read.
#[tokio::test]
async fn does_not_wait_for_an_app_when_the_turn_fails() {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.extend([
        tool_call("started", "inProgress", None),
        tool_call("completed", "completed", Some(&json!({ "content": [] }))),
        read_app(4),
        turn_completed(THREAD, TURN, "failed"),
    ]);
    let harness = Setup::new("mcp-app-abandoned", entries).start().await;
    harness.run_turn("mcp-app-abandoned-attempt", PROMPT).await;
    harness.await_terminals(1).await;
    let items = turn_items(&harness.events(), "dynamic_tool");
    let last = items.last().unwrap();
    assert_eq!(last["status"], "completed");
    assert_eq!(last["output"].get(MCP_APP_OUTPUT_KEY), None);
    assert!(!harness.session.has_pending_background_work());
}

fn status(id: u64, runtime_status: &str) -> [Entry; 2] {
    let method = "mcpServerStatus/list";
    [
        expect(
            id,
            method,
            json!({ "serverName": "linear", "threadId": THREAD, "detail": "toolsAndAuthOnly" }),
        ),
        answer(
            id,
            method,
            json!({
                "data": [{ "name": "linear", "runtimeStatus": runtime_status, "tools": {} }],
            }),
        ),
    ]
}

fn sign_in_script(authorization_url: &str, success: bool) -> Vec<Entry> {
    let mut entries = preamble(THREAD, TURN, PROMPT);
    entries.truncate(5);
    entries.extend(status(3, "connected"));
    entries.extend(status(4, "authenticationRequired"));
    entries.extend([
        expect(
            5,
            "mcpServer/oauth/login",
            json!({ "name": "linear", "threadId": THREAD }),
        ),
        answer(
            5,
            "mcpServer/oauth/login",
            json!({ "authorizationUrl": authorization_url }),
        ),
        notify(
            "mcpServer/oauthLogin/completed",
            json!({ "name": "linear", "threadId": THREAD, "success": success }),
        ),
    ]);
    entries
}

/// Starts the sign-in twice: the server is connected the first time.
async fn start_sign_in(harness: &Harness) -> Option<String> {
    let input = ProviderAdapterV2McpSignInStartInput {
        provider_thread: harness.provider_thread.clone(),
        server: "linear".to_owned(),
    };
    let sign_in = harness.session.mcp();
    let connected = sign_in.start(input.clone()).await.unwrap();
    assert_eq!(connected.authorization_url, None);
    sign_in.start(input).await.unwrap().authorization_url
}

async fn complete_sign_in(harness: &Harness, callback_url: &str) -> Result<(), String> {
    harness
        .session
        .mcp()
        .complete(ProviderAdapterV2McpSignInCompleteInput {
            provider_thread: harness.provider_thread.clone(),
            server: "linear".to_owned(),
            callback_url: callback_url.to_owned(),
        })
        .await
        .map_err(|error| error.to_string())
}

// CodexAdapterV2.test.ts:4140. Here the pasted address is the one that reaches Codex.
#[tokio::test]
async fn signs_a_server_in_only_while_it_is_not_connected_in_the_thread() {
    for success in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!(
            "https://linear.example/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fcallback%2Fabc&state=s1"
        );
        let (reached, gate) = held("mcpServer/oauthLogin/completed");
        let harness = Setup::new("mcp-sign-in", sign_in_script(&url, success))
            .gate(gate)
            .start()
            .await;
        assert!(
            complete_sign_in(&harness, "")
                .await
                .unwrap_err()
                .starts_with("Start the sign-in")
        );
        assert_eq!(start_sign_in(&harness).await, Some(url));
        let foreign = complete_sign_in(&harness, "https://example.test/?code=c1&state=s1").await;
        assert!(foreign.unwrap_err().contains("isn't from this sign-in"));

        let browser = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 1024];
            let read = stream.read(&mut request).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .await
                .unwrap();
            reached.send_replace(true);
            // Dropping the sender would open nothing, but keep it until the script went on.
            (
                String::from_utf8_lossy(&request[..read]).into_owned(),
                reached,
            )
        });
        let callback = format!("127.0.0.1:{port}/callback/abc?code=c1&state=s1");
        let completed = complete_sign_in(&harness, &callback).await;
        let (request, _reached) = browser.await.unwrap();
        assert!(request.starts_with("GET /callback/abc?code=c1&state=s1 "));
        if success {
            assert_eq!(completed, Ok(()));
        } else {
            assert!(completed.unwrap_err().contains("didn't accept the sign-in"));
        }
    }
}

/// No Node case: a callback that only another machine's browser can reach.
#[tokio::test]
async fn does_not_open_a_callback_of_another_machine() {
    let url = "https://linear.example/authorize?redirect_uri=http%3A%2F%2Fcodex.test%3A50123%2Fcallback&state=s1";
    let (_never, gate) = held("mcpServer/oauthLogin/completed");
    let harness = Setup::new("mcp-sign-in-elsewhere", sign_in_script(url, true))
        .gate(gate)
        .start()
        .await;
    start_sign_in(&harness).await;
    let refused = complete_sign_in(
        &harness,
        "http://codex.test:50123/callback?code=c1&state=s1",
    )
    .await;
    assert_eq!(
        refused.unwrap_err(),
        "Codex takes this sign-in at codex.test:50123. Finish it in a browser that can reach that address."
    );
}

// CodexAdapterV2.test.ts:4229
#[tokio::test]
async fn surfaces_a_user_mcp_server_that_fails_to_start() {
    let startup = |name: &str, status: &str, error: Option<&str>| {
        notify(
            "mcpServer/startupStatus/updated",
            json!({
                "threadId": THREAD,
                "name": name,
                "status": status,
                "error": error,
                "failureReason": null,
            }),
        )
    };
    for before in [true, false] {
        let mut entries = preamble(THREAD, TURN, PROMPT);
        let at = if before { 5 } else { entries.len() };
        entries.splice(
            at..at,
            [
                startup("example_mcp", "starting", None),
                startup(
                    "example_mcp",
                    "failed",
                    Some("MCP startup failed: handshaking with MCP server failed"),
                ),
                startup(
                    "login_mcp",
                    "failed",
                    Some(
                        "The login_mcp MCP server is not logged in. Run `codex mcp login login_mcp`.",
                    ),
                ),
            ],
        );
        entries.push(turn_completed(THREAD, TURN, "completed"));
        let harness = Setup::new("mcp-startup-failed", entries).start().await;
        harness.run_turn("mcp-startup-failed-attempt", PROMPT).await;
        harness.await_terminals(1).await;
        let notices: Vec<Value> = turn_items(&harness.events(), "system_notice")
            .iter()
            .map(|item| json!([item["title"], item["mcpSignIn"]["server"]]))
            .collect();
        assert_eq!(
            notices,
            [
                json!(["MCP server example_mcp failed to start", null]),
                json!(["MCP server login_mcp failed to start", "login_mcp"]),
            ]
        );
    }
}
