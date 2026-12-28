//! MCP sign-ins: the cases of `ClaudeAdapterV2.test.ts` named in each comment.

use std::sync::{Arc, Mutex};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::lock;
use super::super::test_harness::*;
use super::*;

fn servers(statuses: impl Fn() -> Value + Send + Sync + 'static) -> Options {
    Options {
        answer: Arc::new(move |request| match request["subtype"].as_str() {
            Some("mcp_status") => Reply::Success(json!({ "mcpServers": statuses() })),
            Some("mcp_authenticate") if request["serverName"] == "linear" => {
                Reply::Success(json!({
                    "authUrl": "https://linear.test/authorize",
                    "requiresUserAction": true,
                }))
            }
            Some("mcp_authenticate") => Reply::Failure("unknown server"),
            _ => Reply::Success(json!({})),
        }),
        ..Options::default()
    }
}

fn announced(harness: &Harness) -> Vec<Value> {
    harness
        .items("system_notice")
        .iter()
        .filter_map(|item| item.get("mcpSignIn"))
        .map(|sign_in| sign_in["server"].clone())
        .collect()
}

// "asks to sign in to a configured MCP server, but not to a claude.ai connector"
#[tokio::test(start_paused = true)]
async fn asks_to_sign_in_to_a_configured_server_only() {
    let options = servers(|| {
        json!([
            { "name": "linear", "status": "needs-auth" },
            { "name": "claude.ai Gmail", "status": "needs-auth", "scope": "claudeai" },
            { "name": "docs", "status": "connected" },
        ])
    });
    let harness = start_with(options, "Plan the sprint").await;
    harness
        .offer(system_frame(
            "init",
            "mcp-sign-in-init",
            json!({ "mcp_servers": [
                { "name": "linear", "status": "pending" },
                { "name": "claude.ai Gmail", "status": "needs-auth" },
                { "name": "docs", "status": "connected" },
            ] }),
        ))
        .await;
    assert_eq!(harness.finish("mcp-sign-in-result").await, "completed");
    assert_eq!(announced(&harness), ["linear"]);
    let notice = harness.items("system_notice").pop().unwrap();
    assert_eq!(notice["title"], "MCP server linear needs a sign-in");
    assert_eq!(
        notice["message"],
        "The linear MCP server needs a sign-in before Claude can use it."
    );
}

// "asks to sign in to an MCP server once per lost sign-in, even after an idle release reopens
// Claude"
#[tokio::test(start_paused = true)]
async fn asks_once_per_lost_sign_in() {
    let status = Arc::new(Mutex::new("needs-auth"));
    let reported = Arc::clone(&status);
    let options = servers(move || json!([{ "name": "linear", "status": *lock(&reported) }]));
    let mut harness = Harness::with(options).await;
    let mut notices = Vec::new();
    for (ordinal, now) in ["needs-auth", "needs-auth", "connected", "needs-auth"]
        .into_iter()
        .enumerate()
    {
        *lock(&status) = now;
        if ordinal == 1 {
            let thread = harness.latest_thread();
            let (session, _) =
                open_session(&harness.adapter, &harness.seen, "provider-session-2").await;
            harness.session = session;
            harness.thread = harness
                .session
                .resume_thread(decode(json!({ "providerThread": thread })))
                .await
                .unwrap();
        }
        let attempt = format!("mcp-sign-in-once-{ordinal}");
        let turn = with(
            harness.turn(&attempt, ordinal as u64 + 1, "Plan the sprint"),
            json!({ "nativeThreadHasTurns": ordinal > 0 }),
        );
        harness.start(turn).await.unwrap();
        let servers = json!({ "mcp_servers": [{ "name": "linear", "status": now }] });
        harness
            .offer(system_frame("init", &format!("init-{ordinal}"), servers))
            .await;
        harness.finish(&format!("result-{ordinal}")).await;
        notices.push(announced(&harness).len());
    }
    assert_eq!(notices, [1, 1, 1, 2]);
}

/// Not a Node case: Node's tests never sign in.
#[tokio::test(start_paused = true)]
async fn a_pasted_address_finishes_the_sign_in() {
    let status = Arc::new(Mutex::new("needs-auth"));
    let reported = Arc::clone(&status);
    let options = servers(move || json!([{ "name": "linear", "status": *lock(&reported) }]));
    let harness = start_with(options, "Plan the sprint").await;
    let sign_in = harness.session.mcp_sign_in().unwrap();
    let start = |server: &str| {
        sign_in.start(ProviderAdapterV2McpSignInStartInput {
            provider_thread: harness.thread.clone(),
            server: server.to_owned(),
        })
    };
    let complete = |callback_url: &str| {
        sign_in.complete(ProviderAdapterV2McpSignInCompleteInput {
            provider_thread: harness.thread.clone(),
            server: "linear".to_owned(),
            callback_url: callback_url.to_owned(),
        })
    };
    assert_eq!(
        start("linear").await.unwrap().authorization_url.as_deref(),
        Some("https://linear.test/authorize")
    );
    assert_eq!(
        start("docs").await.unwrap_err().to_string(),
        "Claude couldn't start the sign-in to docs."
    );
    assert_eq!(
        complete("http://").await.unwrap_err().to_string(),
        "That isn't an address. Paste the whole address from your browser."
    );
    complete(" localhost:4567/callback?code=a&state=b ")
        .await
        .unwrap();
    let submitted = harness.requested("mcp_oauth_callback_url");
    assert_eq!(submitted.len(), 1);
    assert_eq!(
        submitted[0]["callbackUrl"],
        "http://localhost:4567/callback?code=a&state=b"
    );
    assert_eq!(harness.requested("mcp_reconnect").len(), 1);
    // A browser on this machine may already have finished it.
    *lock(&status) = "connected";
    complete("http://").await.unwrap();
    assert_eq!(harness.requested("mcp_oauth_callback_url").len(), 1);
}
