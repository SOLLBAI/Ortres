//! Load test for the #491 budget: 1000 sessions on one stdio connection, all
//! streaming at once. Asserts peak RSS ≤ 3 GB and idle cost ≤ 3 MB/session.
//!
//! `M3_LOAD_SESSIONS` overrides the session count. Numbers are printed with
//! `--nocapture`.

mod common;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::*;
use serde_json::json;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

const MB: f64 = 1024.0 * 1024.0;

fn rss(sys: &mut System, pid: u32) -> u64 {
    let pid = Pid::from_u32(pid);
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    sys.process(pid).map(|p| p.memory()).unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn thousand_sessions_streaming_at_once_fit_the_budget() {
    let n: usize = std::env::var("M3_LOAD_SESSIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    // 40 deltas × 25 ms ≈ 1 s per stream, so every stream overlaps the others.
    let llm = fake_llm(FakeLlmOptions {
        chunks: 40,
        chunk_delay: Duration::from_millis(25),
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let host = Host::spawn(HostEnv {
        llm_url: &llm.base_url,
        db: &dir.path().join("load.sqlite"),
        extra: vec![],
    })
    .await;
    let mut sys = System::new();
    host.initialize().await;

    // Warm up: one full prompt so the HTTP client, SQLite and runtime are initialised.
    let warm = host.new_session(dir.path(), json!([])).await;
    host.prompt(&warm, "warm up").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let baseline = rss(&mut sys, host.pid());

    // --- idle cost --------------------------------------------------------
    let t = Instant::now();
    let mut waits = Vec::with_capacity(n);
    for _ in 0..n {
        waits.push(
            host.send_request("session/new", json!({"cwd": dir.path(), "mcpServers": []}))
                .await,
        );
    }
    let mut sids = Vec::with_capacity(n);
    for w in waits {
        let r = w.await.unwrap();
        sids.push(
            r["result"]["sessionId"]
                .as_str()
                .unwrap_or_else(|| panic!("{r}"))
                .to_string(),
        );
    }
    let create_time = t.elapsed();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let idle = rss(&mut sys, host.pid());
    let idle_per_session = idle.saturating_sub(baseline) as f64 / n as f64;

    // --- all sessions streaming at once -----------------------------------
    let t = Instant::now();
    let mut waits = Vec::with_capacity(n);
    for sid in &sids {
        waits.push(
            host.send_request(
                "session/prompt",
                json!({"sessionId": sid, "prompt": [{"type": "text", "text": "stream"}]}),
            )
            .await,
        );
    }
    let all = futures_join(waits);
    tokio::pin!(all);
    let mut peak = idle;
    let results = loop {
        tokio::select! {
            r = &mut all => break r,
            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                peak = peak.max(rss(&mut sys, host.pid()));
            }
        }
    };
    let stream_time = t.elapsed();
    peak = peak.max(rss(&mut sys, host.pid()));
    let after = rss(&mut sys, host.pid());

    let ok = results
        .iter()
        .filter(|r| r["result"]["stopReason"] == "end_turn")
        .count();
    let peak_streams = llm.stats.peak_active.load(Ordering::SeqCst);
    let updates = host.update_count.load(Ordering::Relaxed);
    let mut complete = 0;
    for sid in &sids {
        if host.agent_text(sid).0 == CHUNK.repeat(40) {
            complete += 1;
        }
    }

    println!("== m3-agent-host load test ({n} sessions) ==");
    println!(
        "baseline RSS (1 warm session):   {:8.1} MB",
        baseline as f64 / MB
    );
    println!(
        "RSS with {n} idle sessions:     {:8.1} MB",
        idle as f64 / MB
    );
    println!(
        "idle cost per session:           {:8.1} KB",
        idle_per_session / 1024.0
    );
    println!(
        "session/new × {n}:               {:8.0} ms",
        create_time.as_secs_f64() * 1000.0
    );
    println!(
        "peak RSS, {n} streaming at once: {:8.1} MB",
        peak as f64 / MB
    );
    println!(
        "RSS after streams finished:      {:8.1} MB",
        after as f64 / MB
    );
    println!("peak concurrent LLM streams:     {peak_streams:8}");
    println!("prompts ok / complete text:      {ok:8} / {complete}");
    println!("session/update notifications:    {updates:8} (40 deltas each, coalesced)");
    println!(
        "wall time for all prompts:       {:8.0} ms",
        stream_time.as_secs_f64() * 1000.0
    );

    assert_eq!(ok, n, "every prompt must end with end_turn");
    assert_eq!(complete, n, "every session must receive its full text");
    assert!(
        peak_streams >= n * 9 / 10,
        "streams did not run concurrently (peak {peak_streams})"
    );
    assert!(
        peak as f64 <= 3.0 * 1024.0 * MB,
        "peak RSS {:.1} MB exceeds 3 GB",
        peak as f64 / MB
    );
    assert!(
        idle_per_session <= 3.0 * MB,
        "idle cost {:.1} KB/session exceeds 3 MB",
        idle_per_session / 1024.0
    );
    // Coalescing: at most one update per 50 ms per session (bounded by the wall
    // time of the run), and clearly fewer updates than the 40 raw deltas.
    let per_session_bound = (stream_time.as_millis() / 50) as usize + 2;
    assert!(
        updates <= n * per_session_bound.min(32),
        "coalescing failed: {updates} updates for {n} sessions"
    );
}

async fn futures_join(
    waits: Vec<tokio::sync::oneshot::Receiver<serde_json::Value>>,
) -> Vec<serde_json::Value> {
    let mut out = Vec::with_capacity(waits.len());
    for w in waits {
        out.push(
            tokio::time::timeout(Duration::from_secs(120), w)
                .await
                .expect("prompt timed out")
                .expect("host closed"),
        );
    }
    out
}
