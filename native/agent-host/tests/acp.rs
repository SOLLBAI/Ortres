//! End-to-end tests: the real binary over stdio against a fake OpenAI SSE server.

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::*;
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn prompt_streams_coalesced_text_and_sends_bearer_key() {
    let llm = fake_llm(FakeLlmOptions {
        chunks: 40,
        chunk_delay: Duration::from_millis(10),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let host = Host::spawn(HostEnv {
        llm_url: &llm.base_url,
        db: &dir.path().join("s.sqlite"),
        extra: vec![],
    })
    .await;
    let init = host.initialize().await;
    assert_eq!(init["agentCapabilities"]["loadSession"], true);
    assert_eq!(init["_meta"]["m3"]["multiSession"], true);

    let sid = host.new_session(dir.path(), json!([])).await;
    let started = Instant::now();
    let r = host.prompt(&sid, "hello").await;
    let elapsed = started.elapsed();
    assert_eq!(r["result"]["stopReason"], "end_turn", "{r}");

    let (text, chunks) = host.agent_text(&sid);
    assert_eq!(text, CHUNK.repeat(40));
    // 40 deltas over ~400 ms must collapse to at most one update per 50 ms.
    let max = (elapsed.as_millis() / 50) as usize + 2;
    assert!(
        chunks <= max && chunks < 40,
        "{chunks} updates in {elapsed:?} (max {max})"
    );
    assert_eq!(llm.stats.auth.lock().unwrap()[0], "Bearer test-key");
    let body = llm.stats.bodies.lock().unwrap()[0].clone();
    assert_eq!(body["model"], "fake-model");
    assert_eq!(body["stream"], true);
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "grep")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_calls_run_in_the_session_cwd() {
    let llm = fake_llm(FakeLlmOptions::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let host = Host::spawn(HostEnv {
        llm_url: &llm.base_url,
        db: &dir.path().join("s.sqlite"),
        extra: vec![],
    })
    .await;
    host.initialize().await;
    let sid = host.new_session(&work, json!([])).await;
    let r = host.prompt(&sid, "please USE_TOOL").await;
    assert_eq!(r["result"]["stopReason"], "end_turn", "{r}");
    assert_eq!(
        std::fs::read_to_string(work.join("out/made.txt")).unwrap(),
        "tool-made"
    );

    let ups = host.updates_for(&sid);
    let kinds: Vec<&str> = ups
        .iter()
        .map(|u| u["update"]["sessionUpdate"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"tool_call"), "{kinds:?}");
    let done = ups
        .iter()
        .find(|u| u["update"]["sessionUpdate"] == "tool_call_update")
        .expect("tool_call_update");
    assert_eq!(done["update"]["status"], "completed");
    let (text, _) = host.agent_text(&sid);
    assert!(text.starts_with("after tool: wrote 9 bytes"), "{text}");
    // Second request carries the assistant tool call and the tool result.
    let second = llm.stats.bodies.lock().unwrap()[1].clone();
    let msgs = second["messages"].as_array().unwrap();
    assert_eq!(
        msgs[msgs.len() - 2]["tool_calls"][0]["function"]["name"],
        "write"
    );
    assert_eq!(msgs[msgs.len() - 1]["role"], "tool");
}

#[tokio::test(flavor = "multi_thread")]
async fn session_load_resumes_history_from_sqlite() {
    let llm = fake_llm(FakeLlmOptions {
        chunks: 3,
        chunk_delay: Duration::from_millis(1),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("s.sqlite");
    let sid = {
        let host = Host::spawn(HostEnv {
            llm_url: &llm.base_url,
            db: &db,
            extra: vec![],
        })
        .await;
        host.initialize().await;
        let sid = host.new_session(dir.path(), json!([])).await;
        host.prompt(&sid, "remember the word kumquat").await;
        let mut child = host.child;
        child.kill().await.unwrap();
        sid
    };
    let host = Host::spawn(HostEnv {
        llm_url: &llm.base_url,
        db: &db,
        extra: vec![],
    })
    .await;
    host.initialize().await;
    let r = host
        .request(
            "session/load",
            json!({"sessionId": sid, "cwd": dir.path(), "mcpServers": []}),
        )
        .await;
    assert!(r.get("result").is_some(), "{r}");
    let replayed = host.updates_for(&sid);
    assert_eq!(replayed[0]["update"]["sessionUpdate"], "user_message_chunk");
    assert_eq!(
        replayed[0]["update"]["content"]["text"],
        "remember the word kumquat"
    );

    host.prompt(&sid, "what was the word?").await;
    let last = llm.stats.bodies.lock().unwrap().last().cloned().unwrap();
    let msgs = last["messages"].as_array().unwrap();
    // system + user + assistant + user
    assert_eq!(msgs.len(), 4, "{last}");
    assert_eq!(msgs[1]["content"], "remember the word kumquat");

    let missing = host
        .request(
            "session/load",
            json!({"sessionId": "nope", "cwd": dir.path(), "mcpServers": []}),
        )
        .await;
    assert!(missing.get("error").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn close_frees_the_session_and_load_restores_it() {
    let llm = fake_llm(FakeLlmOptions {
        chunks: 3,
        chunk_delay: Duration::from_millis(1),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let host = Host::spawn(HostEnv {
        llm_url: &llm.base_url,
        db: &dir.path().join("s.sqlite"),
        extra: vec![],
    })
    .await;
    let init = host.initialize().await;
    assert_eq!(
        init["agentCapabilities"]["sessionCapabilities"]["close"],
        json!({})
    );

    let sid = host.new_session(dir.path(), json!([])).await;
    host.prompt(&sid, "remember the word kumquat").await;

    let closed = host
        .request("session/close", json!({"sessionId": sid}))
        .await;
    assert!(closed.get("result").is_some(), "{closed}");
    let after_close = host.prompt(&sid, "still there?").await;
    assert!(
        after_close.get("error").is_some(),
        "closed session still accepts prompts: {after_close}"
    );

    let restored = host
        .request(
            "session/load",
            json!({"sessionId": sid, "cwd": dir.path(), "mcpServers": []}),
        )
        .await;
    assert!(restored.get("result").is_some(), "{restored}");
    host.prompt(&sid, "what was the word?").await;

    let last = llm.stats.bodies.lock().unwrap().last().cloned().unwrap();
    let msgs = last["messages"].as_array().unwrap();
    // system + user + assistant + user
    assert_eq!(msgs.len(), 4, "{last}");
    assert_eq!(msgs[1]["content"], "remember the word kumquat");
}

#[tokio::test(flavor = "multi_thread")]
async fn many_sessions_share_one_connection() {
    let llm = fake_llm(FakeLlmOptions {
        chunks: 10,
        chunk_delay: Duration::from_millis(20),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let host = Host::spawn(HostEnv {
        llm_url: &llm.base_url,
        db: &dir.path().join("s.sqlite"),
        extra: vec![],
    })
    .await;
    host.initialize().await;
    let mut sids = Vec::new();
    for _ in 0..50 {
        sids.push(host.new_session(dir.path(), json!([])).await);
    }
    let mut waits = Vec::new();
    for sid in &sids {
        waits.push(
            host.send_request(
                "session/prompt",
                json!({"sessionId": sid, "prompt": [{"type":"text","text":"go"}]}),
            )
            .await,
        );
    }
    for w in waits {
        let r = w.await.unwrap();
        assert_eq!(r["result"]["stopReason"], "end_turn", "{r}");
    }
    assert!(
        llm.stats.peak_active.load(Ordering::SeqCst) >= 25,
        "prompts did not overlap"
    );
    for sid in &sids {
        assert_eq!(host.agent_text(sid).0, CHUNK.repeat(10));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn history_is_compacted_past_the_threshold() {
    let llm = fake_llm(FakeLlmOptions {
        chunks: 2,
        chunk_delay: Duration::from_millis(1),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("s.sqlite");
    let host = Host::spawn(HostEnv {
        llm_url: &llm.base_url,
        db: &db,
        extra: vec![
            ("M3_AGENT_COMPACT_TOKENS", "200".into()),
            ("M3_AGENT_COMPACT_KEEP", "2".into()),
        ],
    })
    .await;
    host.initialize().await;
    let sid = host.new_session(dir.path(), json!([])).await;
    let long = "x".repeat(400);
    for i in 0..4 {
        let r = host.prompt(&sid, &format!("{i} {long}")).await;
        assert_eq!(r["result"]["stopReason"], "end_turn", "{r}");
    }
    let bodies = llm.stats.bodies.lock().unwrap().clone();
    assert!(
        bodies.iter().any(|b| b["messages"][1]["content"]
            .as_str()
            .unwrap_or("")
            .contains("Summarize this conversation")),
        "no summary request"
    );
    let last = bodies.last().unwrap();
    assert!(
        last["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("SUMMARY-TEXT"),
        "{last}"
    );
    assert!(last["messages"].as_array().unwrap().len() <= 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn per_session_http_mcp_server_with_bearer_token() {
    let llm = fake_llm(FakeLlmOptions::default()).await;
    let mcp = fake_mcp("mcp-token").await;
    let dir = tempfile::tempdir().unwrap();
    let host = Host::spawn(HostEnv {
        llm_url: &llm.base_url,
        db: &dir.path().join("s.sqlite"),
        extra: vec![],
    })
    .await;
    host.initialize().await;
    let servers = json!([{
        "type": "http", "name": "fake", "url": mcp.url,
        "headers": [{"name": "Authorization", "value": "Bearer mcp-token"}]
    }]);
    let sid = host.new_session(dir.path(), servers.clone()).await;
    let r = host.prompt(&sid, "USE_MCP").await;
    assert_eq!(r["result"]["stopReason"], "end_turn", "{r}");
    assert_eq!(mcp.calls.load(Ordering::SeqCst), 1);
    let first = llm.stats.bodies.lock().unwrap()[0].clone();
    assert!(
        first["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "mcp__fake__echo")
    );
    let (text, _) = host.agent_text(&sid);
    assert_eq!(text, "after tool: mcp-echo:hi");

    // Idle release: the next prompt reconnects the MCP client from the shared toolset and
    // reloads the transcript from SQLite instead of keeping either in memory.
    let inits_after_first = mcp.inits.load(Ordering::SeqCst);
    let r = host.prompt(&sid, "USE_MCP").await;
    assert_eq!(r["result"]["stopReason"], "end_turn", "{r}");
    assert_eq!(mcp.calls.load(Ordering::SeqCst), 2);
    assert!(
        mcp.inits.load(Ordering::SeqCst) > inits_after_first,
        "the idle session kept its MCP connection instead of reconnecting"
    );
    let bodies = llm.stats.bodies.lock().unwrap().clone();
    let second = bodies.last().unwrap();
    assert!(second["messages"].as_array().unwrap().len() > 2, "{second}");
    assert!(
        second["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "mcp__fake__echo"),
        "{second}"
    );

    // A second session with the same MCP configuration reuses the cached tool schemas instead
    // of listing every tool again.
    let sid2 = host.new_session(dir.path(), servers).await;
    let r2 = host.prompt(&sid2, "USE_MCP").await;
    assert_eq!(r2["result"]["stopReason"], "end_turn", "{r2}");
    assert_eq!(mcp.lists.load(Ordering::SeqCst), 1);
    assert_eq!(mcp.inits.load(Ordering::SeqCst), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn cancel_stops_a_streaming_prompt() {
    let llm = fake_llm(FakeLlmOptions {
        chunks: 500,
        chunk_delay: Duration::from_millis(10),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let host = Host::spawn(HostEnv {
        llm_url: &llm.base_url,
        db: &dir.path().join("s.sqlite"),
        extra: vec![],
    })
    .await;
    host.initialize().await;
    let sid = host.new_session(dir.path(), json!([])).await;
    let wait = host
        .send_request(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type":"text","text":"go"}]}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    host.notify("session/cancel", json!({"sessionId": sid}))
        .await;
    let r = tokio::time::timeout(Duration::from_secs(3), wait)
        .await
        .expect("cancel took too long")
        .unwrap();
    assert_eq!(r["result"]["stopReason"], "cancelled", "{r}");
    // The session still works afterwards.
    let llm_len = llm.stats.requests.load(Ordering::SeqCst);
    let wait = host
        .send_request(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type":"text","text":"again"}]}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    host.notify("session/cancel", json!({"sessionId": sid}))
        .await;
    let r = wait.await.unwrap();
    assert_eq!(r["result"]["stopReason"], "cancelled", "{r}");
    assert_eq!(llm.stats.requests.load(Ordering::SeqCst), llm_len + 1);
}
