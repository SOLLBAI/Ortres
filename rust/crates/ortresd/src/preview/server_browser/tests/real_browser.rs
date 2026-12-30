//! The whole server browser with a real Chrome, as `devtools_browser/real_browser_tests.rs` says.

use pretty_assertions::assert_eq;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::*;
use crate::preview::devtools_browser::{make_contexts, page_operations, present_pages_as_chrome};
use ortres_shared::host_process;

const PAGE: &str = "<!doctype html><title>Pond</title>\
    <style>body { margin: 0 } button { width: 600px; height: 400px } input { width: 600px }</style>\
    <button onclick=\"document.title = 'clicked'; field.focus()\">Splash</button><br>\
    <input id=field><p id=ticks></p>\
    <script>let count = 0; setInterval(() => { ticks.textContent = count++ }, 50)</script>";

/// Answers every request with the page, and gives the address.
async fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let address = listener.local_addr().expect("an address");
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    match stream.read_u8().await {
                        Ok(byte) => request.push(byte),
                        Err(_) => return,
                    }
                }
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{PAGE}",
                    PAGE.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
    format!("http://{address}/")
}

async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    let done = tokio::time::timeout(Duration::from_secs(60), work).await;
    done.unwrap_or_else(|_| panic!("{what} took too long"))
}

async fn becomes(page: &Arc<dyn BrowserPage>, script: &str, expected: &str) {
    within(expected, async {
        while page.evaluate(script, None).await.ok() != Some(json!(expected)) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a browser"]
async fn shows_a_tab_takes_input_and_records_with_a_real_chrome() {
    let dir = tempfile::tempdir().expect("a folder");
    let state_dir = dir.path().join("userdata");
    let executable = std::env::var("ORTRES_TEST_HEADLESS_SHELL").expect("a browser");
    let manager = Arc::new(crate::preview::manager::make());
    let broker = crate::mcp::preview_automation_broker::make::make();
    let activity = crate::preview_agent_activity::make();
    let channel = crate::preview::desktop_browser_channel::layer(None, None);
    let browser = viewer_state::make(ServerBrowserInputs {
        base_dir: dir.path().to_string_lossy().into_owned(),
        attachments_dir: state_dir.join("attachments"),
        state_dir,
        environment_id: ENVIRONMENT.to_owned(),
        host: crate::html_render::own_browser::this_process(),
        sandbox_blocked: false,
        manager: Arc::clone(&manager),
        broker: Arc::clone(&broker),
        desktop_channel: Arc::new(SharedDesktopChannel(Arc::new(channel))),
        agent_turns: activity.changes(),
        agent_scope: Arc::new(ortres_shared::agent_scope::AgentScope),
        executable: Arc::new(move || {
            let executable = executable.clone();
            async move { Ok(executable) }.boxed()
        }),
        diagnose: Arc::new(|_| async { None }.boxed()),
        profiles: None,
        contexts: make_contexts(),
        present_as_chrome: present_pages_as_chrome(
            host_process::platform().to_owned(),
            host_process::architecture().to_owned(),
            host_process::kernel_release(),
        ),
        page_operations: page_operations(),
        clock: Arc::new(SystemClock::new()),
    })
    .await;
    within("the broker", async {
        while lock(&browser.inner.state).host_connection_id.is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let url = serve().await;

    let opened = manager.open(PreviewOpenInput {
        url: Some(url.clone()),
        runtime: Some(PreviewRuntime::Server),
        ..blank_open()
    });
    let tab_id = opened.expect("the tab opens").tab_id;
    let attaching = browser.attach_viewer(viewer_input(&tab_id, true));
    let viewer = within("attaching", attaching).await;
    let viewer = viewer.expect("the viewer attaches");
    let tab = browser.inner.tab(THREAD, &tab_id).expect("the server tab");
    becomes(&tab.page, "document.title", "Pond").await;
    // The page never stands still, so more frames follow only once the earlier ones are acked.
    for _ in 0..12 {
        let output = within("a frame", next_output(&viewer, "frame")).await;
        let ServerBrowserViewerOutput::Frame { data, ack } = output else {
            panic!("no frame");
        };
        assert!(data.starts_with(&[0xff, 0xd8, 0xff]), "no JPEG");
        ack().await;
    }
    for (action, buttons) in [("move", 0), ("down", 1), ("up", 0)] {
        let input = viewer.input(json!({
            "type": "mouse", "action": action, "x": 100, "y": 100, "button": "left",
            "buttons": buttons, "clickCount": 1, "modifiers": 0,
        }));
        within("a click", input).await;
    }
    becomes(&tab.page, "document.title", "clicked").await;
    let typing = viewer.input(json!({ "type": "text", "text": "héron" }));
    within("typing", typing).await;
    becomes(&tab.page, "document.querySelector('#field').value", "héron").await;
    drop(viewer);

    let call = |operation, input| Call {
        broker: Arc::clone(&broker),
        session: "agent-a".to_owned(),
        operation,
        input,
        tab_id: None,
        timeout_ms: Some(30_000),
    };
    let opened = call(Operation::Open, opening(json!({ "url": url })));
    let status = within("opening", opened.ok()).await;
    let tab_id = status["tabId"].as_str().expect("a tab id");
    let started = call(Operation::RecordingStart, json!({})).tab(tab_id);
    within("starting to record", started.ok()).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let stopped = call(Operation::RecordingStop, json!({})).tab(tab_id);
    let artifact = within("the recording", stopped.ok()).await;
    let path = artifact["path"].as_str().expect("a path");
    let saved = std::fs::read(path).expect("the recording");
    assert_eq!(artifact["sizeBytes"], saved.len());
    // WebM or MP4, whichever this Chrome encodes.
    let is_video = saved.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) || saved.get(4..8) == Some(b"ftyp");
    assert!(is_video && saved.len() > 1_000, "{} bytes", saved.len());
    within("closing", browser.close()).await;
}
