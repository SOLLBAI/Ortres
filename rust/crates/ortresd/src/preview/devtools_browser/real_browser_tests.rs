//! Drives a real Chrome:
//! `ORTRES_TEST_HEADLESS_SHELL=<chrome-headless-shell> cargo test -p ortresd real_browser -- --ignored`

use std::ffi::OsStr;
use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::json;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::*;
use crate::preview::server_browser::{
    BrowserContext, BrowserPage, ChooserFile, ChooserFiles, FileChooser, NavigationOptions,
    RenderScale, SnapshotDiagnostics, SnapshotRendering,
};
use crate::preview::server_browser_page::no_pointer;
use crate::server_browser_contexts::{ChromeIdentityInput, ServerBrowserContextsOptions};

const PAGE: &str = "<!doctype html><title>Garden</title>\
    <label>Name <input id=name></label><input type=password value=moonflower>\
    <button onclick=\"greeting.textContent = `Hello ${document.querySelector('#name').value}`\">Greet</button>\
    <p id=greeting></p><p id=agent></p><iframe src=/inner></iframe>\
    <script>agent.textContent = navigator.userAgent;\
    new Worker('/worker.js').onmessage = ({ data }) => { agent.textContent += ` / ${data}`; };</script>";

/// Answers every request, and gives the address.
async fn serve() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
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
                let request = String::from_utf8_lossy(&request).into_owned();
                let (kind, body) = match request.split(' ').nth(1) {
                    Some("/inner") => ("text/html", "<button>Inside</button>"),
                    Some("/worker.js") => ("text/javascript", "postMessage(navigator.userAgent)"),
                    _ => ("text/html", PAGE),
                };
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
    format!("http://{address}/")
}

fn contexts(directory: &TempDir, executable: String) -> Arc<dyn BrowserContexts> {
    make_contexts()(ServerBrowserContextsOptions {
        profiles_dir: directory.path().to_string_lossy().into_owned(),
        executable: Arc::new(move || {
            let executable = executable.clone();
            async move { Ok(executable) }.boxed()
        }),
        launcher: None,
        diagnose: None,
        env: None,
        chrome: ChromeIdentityInput {
            version: "140.0.0.0".to_owned(),
            platform: "linux".to_owned(),
        },
        idle_browser_ms: Some(1),
        on_context_close: None,
    })
}

fn headless_shell() -> String {
    std::env::var("ORTRES_TEST_HEADLESS_SHELL")
        .expect("ORTRES_TEST_HEADLESS_SHELL names no browser")
}

/// Processes whose command line names the directory, as every Chrome with a profile in it does.
fn browsers_of(directory: &TempDir) -> usize {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let directory = directory.path().to_string_lossy().into_owned();
    let names = |argument: &OsStr| argument.to_string_lossy().contains(&directory);
    let processes = system.processes().values();
    processes
        .filter(|process| process.cmd().iter().any(|argument| names(argument)))
        .count()
}

async fn no_browser_left(directory: &TempDir) {
    for _ in 0..100 {
        if browsers_of(directory) == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("a Chrome is still running");
}

async fn open(context: &Arc<dyn BrowserContext>, url: &str) -> Arc<dyn BrowserPage> {
    let page = context.new_page().await.unwrap();
    let options = NavigationOptions {
        wait_until: "load",
        timeout: 15_000.0,
    };
    page.goto(url, options).await.unwrap();
    page
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a browser"]
async fn clicks_types_reads_and_captures_a_page_and_leaves_no_chrome() {
    let directory = TempDir::new().unwrap();
    let url = serve().await;
    let contexts = contexts(&directory, headless_shell());
    let context = contexts.context_for("work", None).await.unwrap();
    let page = open(&context, &url).await;
    let operations = page_operations();
    assert_eq!(page.title().await.unwrap(), "Garden");

    let typed = json!({ "selector": "#name", "text": "Mai é", "clear": true });
    operations
        .type_text(Arc::clone(&page), typed)
        .await
        .unwrap();
    let click = json!({ "locator": "role=button[name=\"Greet\"]" });
    operations
        .click(Arc::clone(&page), click, no_pointer())
        .await
        .unwrap();
    let greeted = json!({ "text": "Hello Mai é", "timeoutMs": 5_000 });
    operations
        .wait_for(Arc::clone(&page), greeted)
        .await
        .unwrap();

    let cdp = context.new_cdp_session(page.as_ref()).await.unwrap();
    let sum = json!({ "expression": "await Promise.resolve(1 + 2)" });
    let sum = operations
        .evaluate(Arc::clone(&page), Arc::clone(&cdp), sum, 5_000)
        .await;
    assert_eq!(sum.unwrap(), Some(json!(3)));

    let snapshot = operations
        .snapshot(SnapshotRendering {
            page: Arc::clone(&page),
            cdp: Arc::clone(&cdp),
            render_scale: RenderScale::Fixed(2.0),
            full_screenshot: None,
            diagnostics: Arc::new(|| SnapshotDiagnostics {
                console_entries: Vec::new(),
                network_entries: Vec::new(),
                action_timeline: Vec::new(),
            }),
        })
        .await
        .unwrap();
    assert_eq!(snapshot["screenshot"]["width"], 1280);
    assert_eq!(snapshot["screenshot"]["height"], 800);
    let picture = snapshot["screenshot"]["data"].as_str().unwrap();
    assert!(picture.starts_with("iVBORw0KGgo"));
    let text = snapshot["visibleText"].as_str().unwrap();
    assert!(text.contains("Hello Mai é"), "{text}");
    // The browser's own user agent, which the worker reports too.
    assert!(!text.contains("Headless"), "{text}");
    let tree = snapshot["accessibilityTree"].as_str().unwrap();
    assert!(!tree.contains("moonflower"), "{tree}");
    let inside = tree.lines().find(|line| line.contains("Inside")).unwrap();
    let (_, reference) = inside.split_once("[ref=").unwrap();
    let (reference, _) = reference.split_once(']').unwrap();
    let hover = json!({ "locator": format!("aria-ref={reference}") });
    operations
        .hover(Arc::clone(&page), hover, no_pointer())
        .await
        .unwrap();

    assert!(browsers_of(&directory) > 0);
    page.close(false).await.unwrap();
    context.close().await.unwrap();
    no_browser_left(&directory).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a browser"]
async fn a_missing_target_times_out_with_playwrights_words() {
    let directory = TempDir::new().unwrap();
    let url = serve().await;
    let contexts = contexts(&directory, headless_shell());
    let context = contexts.context_for("work", None).await.unwrap();
    let page = open(&context, &url).await;
    let click = json!({ "selector": "#nothing", "timeoutMs": 300 });
    let missed = page_operations().click(page, click, no_pointer()).await;
    assert_eq!(
        missed.unwrap_err().to_string(),
        "The click may have happened and removed its target or navigated; check the page before retrying. No element matches \"#nothing\" after the timeout; take a fresh snapshot and use its locator."
    );
    // As the server does when it ends.
    contexts.close().await;
    assert_eq!(browsers_of(&directory), 0);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a browser"]
async fn saves_a_download_and_answers_a_file_chooser() {
    let directory = TempDir::new().unwrap();
    let url = serve().await;
    let contexts = contexts(&directory, headless_shell());
    let context = contexts.context_for("work", None).await.unwrap();
    let page = open(&context, &url).await;
    let evaluate = |script: &'static str| page.evaluate(script, None);

    let download = page.wait_for_download(10_000.0);
    let start = "() => { const link = document.createElement('a'); link.download = 'notes.txt';\
        link.href = URL.createObjectURL(new Blob(['moss'])); link.click(); }";
    let (download, started) = tokio::join!(download, evaluate(start));
    started.unwrap();
    let download = download.unwrap();
    assert_eq!(download.suggested_filename(), "notes.txt");
    assert_eq!(download.failure().await.unwrap(), None);
    let saved = directory.path().join("saved.txt");
    download.save_as(saved.clone()).await.unwrap();
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "moss");

    let (offer, mut offered) = tokio::sync::mpsc::unbounded_channel::<Arc<dyn FileChooser>>();
    page.set_file_chooser_listener(Some(Arc::new(move |chooser| {
        let _ = offer.send(chooser);
    })));
    // Applied before the picker opens.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let ask = "() => { const input = document.createElement('input'); input.type = 'file';\
        input.accept = '.txt'; input.id = 'files'; document.body.append(input); input.click(); }";
    evaluate(ask).await.unwrap();
    let chooser = tokio::time::timeout(Duration::from_secs(10), offered.recv()).await;
    let chooser = chooser.unwrap().unwrap();
    assert!(!chooser.is_multiple());
    let accept = chooser.accept_attribute().await.unwrap();
    assert_eq!(accept.as_deref(), Some(".txt"));
    assert!(chooser.owns_current_document().await.unwrap());
    let read = "() => document.querySelector('#files').files[0].text()";
    let files = ChooserFiles::Buffers(vec![ChooserFile {
        name: "a.txt".to_owned(),
        mime_type: "text/plain".to_owned(),
        buffer: b"fern".to_vec(),
    }]);
    chooser.set_files(files).await.unwrap();
    assert_eq!(evaluate(read).await.unwrap(), json!("fern"));
    let paths = vec![saved.to_string_lossy().into_owned()];
    let files = ChooserFiles::Paths {
        paths,
        timeout: 5_000,
    };
    chooser.set_files(files).await.unwrap();
    assert_eq!(evaluate(read).await.unwrap(), json!("moss"));
    contexts.close().await;
    assert_eq!(browsers_of(&directory), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_browser_fails_as_playwright_does() {
    let directory = TempDir::new().unwrap();
    let missing = directory.path().join("no-chrome");
    let missing = missing.to_string_lossy().into_owned();
    let contexts = contexts(&directory, missing.clone());
    let failed = contexts.context_for("work", None).await.err().unwrap();
    assert_eq!(
        failed.to_string(),
        format!(
            "browserType.launchPersistentContext: Failed to launch chromium because executable doesn't exist at {missing}"
        )
    );
}
