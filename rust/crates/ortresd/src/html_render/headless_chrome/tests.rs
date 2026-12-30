#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, DuplexStream};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use super::devtools::{Page, connect, connect_capped};
use super::*;

const PAGE_URL: &str = "http://t3-page.localhost/page.html";

/// The browser's end of the DevTools pipe.
struct Peer {
    commands: BufReader<DuplexStream>,
    replies: DuplexStream,
}

impl Peer {
    async fn command(&mut self) -> Value {
        let mut bytes = Vec::new();
        self.commands.read_until(0, &mut bytes).await.unwrap();
        assert_eq!(bytes.pop(), Some(0), "the connection closed");
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn write(&mut self, message: Value) {
        let text = format!("{message}\0");
        self.replies.write_all(text.as_bytes()).await.unwrap();
    }

    async fn reply(&mut self, command: &Value, result: Value) {
        self.write(json!({ "id": command["id"], "result": result }))
            .await;
    }

    async fn event(&mut self, session: &str, method: &str, params: Value) {
        self.write(json!({ "sessionId": session, "method": method, "params": params }))
            .await;
    }

    async fn expect(&mut self, method: &str, result: Value) -> Value {
        let command = self.command().await;
        assert_eq!(command["method"], method, "{command}");
        self.reply(&command, result).await;
        command
    }

    /// Answers everything `open_page` sends.
    async fn open(&mut self, target: &str, session: &str) -> Vec<Value> {
        let mut commands = vec![
            self.expect("Target.createTarget", json!({ "targetId": target }))
                .await,
            self.expect("Target.attachToTarget", json!({ "sessionId": session }))
                .await,
        ];
        for _ in 0..7 {
            let command = self.command().await;
            self.reply(&command, json!({})).await;
            commands.push(command);
        }
        commands
    }
}

fn peer() -> (DevTools, JoinSet<()>, Peer) {
    let (ours_in, theirs_in) = tokio::io::duplex(1 << 16);
    let (theirs_out, ours_out) = tokio::io::duplex(1 << 16);
    let (devtools, tasks) = connect(ours_out, ours_in, async {
        HtmlRenderBrowserError::new("the browser exited unexpectedly")
    });
    let peer = Peer {
        commands: BufReader::new(theirs_in),
        replies: theirs_out,
    };
    (devtools, tasks, peer)
}

async fn open(devtools: &DevTools, peer: &mut Peer) -> Page {
    let (page, _) = tokio::join!(
        devtools.open_page("context", 640, ThemeAppearance::Light),
        peer.open("target", "session")
    );
    page.unwrap()
}

#[tokio::test]
async fn opens_a_page_with_interception_and_without_webrtc() {
    let (devtools, _tasks, mut peer) = peer();
    let (page, commands) = tokio::join!(
        devtools.open_page("context", 640, ThemeAppearance::Light),
        peer.open("target", "session")
    );
    page.unwrap();
    assert_eq!(
        commands[0],
        json!({ "id": 1, "method": "Target.createTarget",
            "params": { "url": "about:blank", "browserContextId": "context" } })
    );
    assert_eq!(
        commands[1]["params"],
        json!({ "targetId": "target", "flatten": true })
    );
    let sent: Vec<(&str, &Value)> = commands[2..]
        .iter()
        .map(|command| {
            assert_eq!(command["sessionId"], "session");
            (command["method"].as_str().unwrap(), &command["params"])
        })
        .collect();
    let expected = [
        ("Page.enable", json!({})),
        ("Runtime.enable", json!({})),
        ("Log.enable", json!({})),
        (
            "Emulation.setEmulatedMedia",
            json!({ "features": [{ "name": "prefers-color-scheme", "value": "light" }] }),
        ),
        (
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": "delete window.RTCPeerConnection; delete window.webkitRTCPeerConnection;",
                "runImmediately": true }),
        ),
        (
            "Fetch.enable",
            json!({ "patterns": [
                { "urlPattern": "http://t3-page.localhost/*" },
                { "urlPattern": "*", "resourceType": "Document" },
            ] }),
        ),
        (
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": 640, "height": 800, "deviceScaleFactor": 1, "mobile": false }),
        ),
    ];
    for ((method, params), (expected_method, expected_params)) in sent.iter().zip(&expected) {
        assert_eq!(method, expected_method);
        assert_eq!(*params, expected_params);
    }
}

#[tokio::test]
async fn keeps_the_main_frame_on_the_page() {
    let (devtools, _tasks, mut peer) = peer();
    let page = open(&devtools, &mut peer).await;
    let serving = async {
        let navigate = peer.command().await;
        assert_eq!(navigate["params"]["url"], format!("{PAGE_URL}#theme"));
        let paused = |id: &str, url: &str, frame: &str, kind: &str| {
            json!({ "requestId": id, "request": { "url": url }, "frameId": frame,
                "resourceType": kind })
        };
        let requests = [
            (
                paused("page", &format!("{PAGE_URL}#theme"), "target", "Document"),
                "Fetch.fulfillRequest",
            ),
            (
                paused("frame", "https://example.com/", "child", "Document"),
                "Fetch.continueRequest",
            ),
            (
                paused("main", "https://example.com/", "target", "Document"),
                "Fetch.failRequest",
            ),
            (
                paused("own", "http://t3-page.localhost/other", "child", "Document"),
                "Fetch.failRequest",
            ),
            (
                paused("asset", "http://t3-page.localhost/a.png", "target", "Image"),
                "Fetch.failRequest",
            ),
            (
                paused(
                    "alike",
                    "http://t3-page.localhost.example/",
                    "child",
                    "Document",
                ),
                "Fetch.continueRequest",
            ),
        ];
        for (params, method) in requests {
            let id = params["requestId"].clone();
            peer.event("session", "Fetch.requestPaused", params).await;
            let command = peer.command().await;
            assert_eq!(command["method"], method, "{id}");
            assert_eq!(command["sessionId"], "session");
            let expected = match method {
                "Fetch.fulfillRequest" => json!({ "requestId": id, "responseCode": 200,
                    "responseHeaders": [{ "name": "Content-Type", "value": "text/html; charset=utf-8" }],
                    "body": "PHA+eDwvcD4=" }),
                "Fetch.failRequest" => json!({ "requestId": id, "errorReason": "AccessDenied" }),
                _ => json!({ "requestId": id }),
            };
            assert_eq!(command["params"], expected);
        }
        peer.event("session", "Page.loadEventFired", json!({}))
            .await;
        peer.reply(&navigate, json!({})).await;
        let settle = peer.expect("Runtime.evaluate", json!({})).await;
        assert_eq!(settle["params"]["awaitPromise"], true);
        let measure = peer
            .expect("Runtime.evaluate", json!({ "result": { "value": 100.2 } }))
            .await;
        assert_eq!(measure["params"]["returnByValue"], true);
    };
    let body = page_body("<p>x</p>".to_owned()).await.unwrap();
    let (height, ()) = tokio::join!(page.load(body, "#theme"), serving);
    assert_eq!(height, Ok(101));
}

#[tokio::test]
async fn keeps_twenty_console_messages_of_500_units() {
    let (devtools, _tasks, mut peer) = peer();
    let page = open(&devtools, &mut peer).await;
    let long = format!("x{}", "\u{1F600}".repeat(300));
    let log = |kind: &str, args: Value| json!({ "type": kind, "args": args });
    let events = [
        (
            "Runtime.consoleAPICalled",
            log("log", json!([{ "type": "string", "value": long }])),
        ),
        ("Runtime.consoleAPICalled", log("startGroup", json!([]))),
        (
            "Runtime.consoleAPICalled",
            log(
                "assert",
                json!([
                    { "type": "object", "value": null },
                    { "type": "undefined" },
                    { "type": "object", "description": "Object" },
                    { "type": "number", "value": 3 },
                    { "type": "string", "value": format!("{PAGE_URL}:1 {PAGE_URL}") },
                ]),
            ),
        ),
        (
            "Runtime.exceptionThrown",
            json!({ "exceptionDetails": { "text": "Uncaught",
            "exception": { "type": "object", "description": "Error: boom" } } }),
        ),
        (
            "Log.entryAdded",
            json!({ "entry": { "level": "info", "text": "ignored" } }),
        ),
        (
            "Log.entryAdded",
            json!({ "entry": { "level": "warning", "text": "blocked",
            "url": "http://a/" } }),
        ),
    ];
    for (method, params) in events {
        peer.event("session", method, params).await;
    }
    for _ in 0..19 {
        let params = log("info", json!([{ "type": "string", "value": "more" }]));
        peer.event("session", "Runtime.consoleAPICalled", params)
            .await;
    }
    // A reply comes after the events, so they have all been read once it arrives.
    let (_, ()) = tokio::join!(devtools.send::<Value>("Sync", json!({}), None), async {
        peer.expect("Sync", json!({})).await;
    });
    let messages = page.console_messages();
    assert_eq!(messages.len(), 21);
    assert_eq!(messages[0].text, format!("x{}…", "\u{1F600}".repeat(249)));
    assert_eq!(messages[0].text.encode_utf16().count(), 500);
    let seen: Vec<(ConsoleLevel, &str)> = messages[1..4]
        .iter()
        .map(|message| (message.level, message.text.as_str()))
        .collect();
    assert_eq!(
        seen,
        [
            (
                ConsoleLevel::Error,
                "null undefined Object 3 page.html:1 page.html"
            ),
            (ConsoleLevel::Error, "Error: boom"),
            (ConsoleLevel::Warning, "blocked http://a/"),
        ]
    );
    assert_eq!(
        messages[20],
        ConsoleMessage {
            level: ConsoleLevel::Warning,
            text: "3 more console messages were omitted.".to_owned(),
        }
    );
}

#[tokio::test]
async fn reports_refused_and_unexpected_replies() {
    let (devtools, _tasks, mut peer) = peer();
    let (context, ()) = tokio::join!(devtools.create_browser_context(), async {
        let command = peer.command().await;
        let reply = json!({ "id": command["id"], "error": { "message": "no" } });
        // A message may arrive in pieces.
        let text = format!("{reply}\0");
        let (head, rest) = text.split_at(5);
        peer.replies.write_all(head.as_bytes()).await.unwrap();
        peer.replies.write_all(rest.as_bytes()).await.unwrap();
    });
    let error = context.unwrap_err();
    assert_eq!(error.reason, "Target.createBrowserContext failed");
    assert_eq!(error.cause.as_deref(), Some("no"));
    let (context, _) = tokio::join!(
        devtools.create_browser_context(),
        peer.expect("Target.createBrowserContext", json!({}))
    );
    assert_eq!(
        context.unwrap_err().reason,
        "Target.createBrowserContext returned an unexpected result"
    );
}

#[tokio::test]
async fn a_lost_connection_fails_the_waiting_load_and_every_later_call() {
    let (devtools, _tasks, mut peer) = peer();
    let page = open(&devtools, &mut peer).await;
    let (height, ()) = tokio::join!(page.load(Arc::from(""), ""), async {
        peer.expect("Page.navigate", json!({})).await;
        drop(peer);
    });
    let gone = HtmlRenderBrowserError::new("the browser exited unexpectedly");
    assert_eq!(height, Err(gone.clone()));
    assert!(devtools.disconnected());
    assert_eq!(devtools.create_browser_context().await, Err(gone));
}

#[tokio::test]
async fn a_message_over_the_limit_loses_the_connection() {
    let (ours_in, mut theirs_in) = tokio::io::duplex(1 << 16);
    let (mut theirs_out, ours_out) = tokio::io::duplex(1 << 16);
    let (devtools, _tasks) = connect_capped(64, ours_out, ours_in, async {
        HtmlRenderBrowserError::new("the browser exited unexpectedly")
    });
    let answer = async {
        let mut command = [0; 1];
        tokio::io::AsyncReadExt::read_exact(&mut theirs_in, &mut command)
            .await
            .unwrap();
        // Never ends in a NUL, as far as the reader goes.
        theirs_out.write_all(&[b' '; 200]).await.unwrap();
    };
    let (reply, ()) = tokio::join!(timeout(DEADLINE, devtools.create_browser_context()), answer);
    assert_eq!(
        reply.unwrap().unwrap_err().reason,
        "the browser exited unexpectedly"
    );
    assert!(devtools.disconnected());
}

#[tokio::test]
async fn measures_three_pages_at_once_and_answers_in_the_order_of_the_widths() {
    let (devtools, _tasks, mut peer) = peer();
    let widths = [320, 480, 640, 960, 1280];
    let serving = async {
        let mut targets = 0;
        let mut waiting = Vec::new();
        let mut most = 0;
        let mut open_pages = 0;
        let mut closed = 0;
        while closed < widths.len() {
            let command = peer.command().await;
            let session = command["sessionId"].as_str().unwrap_or_default().to_owned();
            let result = match command["method"].as_str().unwrap() {
                "Target.createTarget" => {
                    targets += 1;
                    open_pages += 1;
                    most = most.max(open_pages);
                    json!({ "targetId": format!("target-{targets}") })
                }
                "Target.attachToTarget" => {
                    let target = command["params"]["targetId"].as_str().unwrap();
                    json!({ "sessionId": target.replace("target", "session") })
                }
                "Page.navigate" => {
                    peer.reply(&command, json!({})).await;
                    waiting.push(session);
                    // Loads finish only once no further page can open, the last one first.
                    let left = widths.len() - closed;
                    if waiting.len() == left.min(MEASURE_CONCURRENCY) {
                        while let Some(session) = waiting.pop() {
                            peer.event(&session, "Page.loadEventFired", json!({})).await;
                        }
                    }
                    continue;
                }
                "Runtime.evaluate" => {
                    let number: u64 = session.trim_start_matches("session-").parse().unwrap();
                    json!({ "result": { "value": number * 10 } })
                }
                "Target.closeTarget" => {
                    open_pages -= 1;
                    closed += 1;
                    json!({})
                }
                _ => json!({}),
            };
            peer.reply(&command, result).await;
        }
        most
    };
    let body = Arc::from("");
    let (heights, most) = tokio::join!(measure(&devtools, "context", body, &widths, ""), serving);
    let heights = heights.unwrap();
    assert_eq!(most, 3);
    assert_eq!(
        heights.iter().map(|(width, _)| *width).collect::<Vec<_>>(),
        widths
    );
}

/// The MCP server spawns the calls, which therefore have to be `Send`.
#[allow(dead_code)]
fn the_public_calls_are_send(
    capture: CaptureHtmlScreenshotInput,
    heights: MeasureHtmlHeightsInput,
) {
    fn send(_: impl Send) {}
    send(capture_html_screenshot(capture));
    send(measure_html_heights(heights));
}

#[test]
fn the_error_names_how_the_browser_ended() {
    let mut error = HtmlRenderBrowserError::new("the browser exited unexpectedly");
    let said = "Headless Chrome could not render the page: the browser exited unexpectedly";
    assert_eq!(error.message(), format!("{said}."));
    error.signal = Some("SIGKILL".to_owned());
    assert_eq!(error.message(), format!("{said} (signal SIGKILL)."));
    error.exit_code = Some(1);
    assert_eq!(error.message(), format!("{said} (exit code 1)."));
}

/// A stand-in for Chrome, run by Node: it speaks DevTools on descriptors 3 and 4 and records its
/// arguments and how it was told to quit.
const FAKE_BROWSER: &str = r#"
const fs = require("node:fs");
const net = require("node:net");
const [record, mode, ...args] = process.argv.slice(2);
const note = (line) => fs.appendFileSync(record, line + "\n");
note(JSON.stringify(args));
const stubborn = mode === "stubborn";
if (stubborn) { process.on("SIGTERM", () => note("terminated")); setInterval(() => {}, 1000); }
// A helper of the browser, as a renderer is: it holds a connection while it lives. "helper" does
// not quit when asked; "orphan" does, and leaves it behind.
let ready = Promise.resolve();
if (mode === "helper" || mode === "orphan") {
  const to = args.find((arg) => arg.startsWith("--proxy-server=")).split(":").pop();
  const helper = require("node:child_process").spawn(process.execPath,
    ["-e", `require("node:net").connect(${to}, "127.0.0.1", () => console.log("up"))`],
    { stdio: ["ignore", "pipe", "ignore"] });
  ready = new Promise((resolve) => helper.stdout.once("data", resolve));
}
if (mode === "helper") {
  process.on("SIGTERM", () => process.reallyExit(0));
  setInterval(() => {}, 1000);
}
const quit = () => { if (!stubborn && mode !== "helper") process.reallyExit(0); };
const reply = (message) => fs.writeSync(4, JSON.stringify(message) + "\0");
const results = {
  "Target.createBrowserContext": { browserContextId: "context" },
  "Target.createTarget": { targetId: "page" },
  "Target.attachToTarget": { sessionId: "session" },
  "Runtime.evaluate": { result: { value: 9000 } },
  "Page.captureScreenshot": { data: "iVBORw0KGgo=" },
};
const port = Number(args.find((arg) => arg.startsWith("--proxy-server=")).split(":").pop());
let buffered = "";
ready.then(() => fs.createReadStream(null, { fd: 3 }).on("end", quit).on("error", quit).on("data", (chunk) => {
  const messages = (buffered + chunk).split("\0");
  buffered = messages.pop();
  for (const { id, method, sessionId } of messages.map((raw) => JSON.parse(raw))) {
    if (method === "Browser.close") { note("asked to close"); quit(); }
    if (method === "Page.navigate" && mode === "dies") {
      fs.writeSync(2, "y".repeat(5000) + "No usable sandbox");
      process.reallyExit(7);
    }
    reply({ id, sessionId, result: results[method] ?? {} });
    if (method === "Page.navigate") {
      if (mode === "silent") net.connect(port, "127.0.0.1").on("error", () => {});
      else reply({ sessionId, method: "Page.loadEventFired", params: {} });
    }
  }
}));
"#;

struct Fake {
    folder: tempfile::TempDir,
    /// Stands in for the proxy; a silent browser connects to it once it is loading the page.
    proxy: TcpListener,
    released: oneshot::Receiver<()>,
    input: Option<CaptureHtmlScreenshotInput>,
}

struct Released(Option<oneshot::Sender<()>>);

impl Drop for Released {
    fn drop(&mut self) {
        if let Some(released) = self.0.take() {
            let _ = released.send(());
        }
    }
}

impl Fake {
    async fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("fake.js"), FAKE_BROWSER).unwrap();
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (release, released) = oneshot::channel();
        let input = CaptureHtmlScreenshotInput {
            executable: PathBuf::from("node"),
            no_sandbox: true,
            html: "<p>x</p>".to_owned(),
            width: 640,
            url_fragment: String::new(),
            appearance: ThemeAppearance::Dark,
            proxy: PublicProxy {
                port: proxy.local_addr().unwrap().port(),
                fake_ip_hosts: Arc::default(),
                server: Box::new(Released(Some(release))),
            },
        };
        Self {
            folder,
            proxy,
            released,
            input: Some(input),
        }
    }

    fn capture(
        &mut self,
        mode: &str,
    ) -> impl Future<Output = Result<HtmlScreenshot, HtmlRenderBrowserError>> + use<> {
        let path = |name: &str| self.folder.path().join(name).to_string_lossy().into_owned();
        let program = Program {
            executable: "node".to_owned(),
            leading_args: vec![path("fake.js"), path("record"), mode.to_owned()],
        };
        capture_with(program, self.input.take().unwrap())
    }

    /// The arguments the browser got, and what it recorded after them.
    fn record(&self) -> (Vec<String>, Vec<String>) {
        let record = std::fs::read_to_string(self.folder.path().join("record")).unwrap();
        let mut lines = record.lines().map(str::to_owned);
        let args = serde_json::from_str(&lines.next().unwrap()).unwrap();
        (args, lines.collect())
    }

    fn assert_profile_removed(&self) {
        let (args, _) = self.record();
        let profile = args
            .iter()
            .find_map(|arg| arg.strip_prefix("--user-data-dir="))
            .unwrap();
        let folder = std::path::Path::new(profile).parent().unwrap();
        let name = folder.file_name().unwrap().to_string_lossy();
        assert!(name.starts_with("t3-html-preview-"), "{name}");
        assert!(!folder.exists(), "{}", folder.display());
    }
}

/// How long a test waits for something that must happen.
const DEADLINE: Duration = Duration::from_secs(60);

#[tokio::test]
async fn asks_the_browser_to_close_when_the_preview_finishes() {
    let mut fake = Fake::new().await;
    let hosts = Arc::clone(&fake.input.as_ref().unwrap().proxy.fake_ip_hosts);
    hosts
        .lock()
        .unwrap()
        .insert("cdn.example".to_owned(), "198.18.0.7".to_owned());
    let shot = timeout(DEADLINE, fake.capture("normal"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shot.png, "iVBORw0KGgo=");
    assert_eq!((shot.content_height, shot.captured_height), (9000, 4000));
    assert_eq!(shot.console_messages.len(), 1);
    assert!(
        shot.console_messages[0]
            .text
            .ends_with("Affected host: cdn.example (198.18.0.7)")
    );
    assert_eq!(fake.released.try_recv(), Ok(()));
    let (args, notes) = fake.record();
    assert_eq!(notes, ["asked to close"]);
    let port = fake.proxy.local_addr().unwrap().port();
    let profile = &args[12];
    assert_eq!(
        args,
        [
            "--headless=new",
            "--remote-debugging-pipe",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-gpu",
            "--hide-scrollbars",
            "--mute-audio",
            "--block-new-web-contents",
            &format!("--proxy-server=socks5://127.0.0.1:{port}"),
            "--proxy-bypass-list=<-loopback>",
            "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
            "--no-sandbox",
            profile,
            "about:blank",
        ]
    );
    fake.assert_profile_removed();
}

#[tokio::test]
async fn a_dropped_caller_still_ends_the_browser_and_removes_its_profile() {
    let mut fake = Fake::new().await;
    let capture = tokio::spawn(fake.capture("silent"));
    timeout(DEADLINE, fake.proxy.accept())
        .await
        .unwrap()
        .unwrap();
    capture.abort();
    timeout(DEADLINE, &mut fake.released)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fake.record().1, ["asked to close"]);
    fake.assert_profile_removed();
}

#[tokio::test]
async fn a_page_that_never_loads_runs_out_of_time_and_ends_the_browser() {
    let mut fake = Fake::new().await;
    let capture = tokio::spawn(fake.capture("silent"));
    timeout(DEADLINE, fake.proxy.accept())
        .await
        .unwrap()
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(CAPTURE_TIMEOUT).await;
    tokio::time::resume();
    let error = capture.await.unwrap().unwrap_err();
    assert_eq!(
        error.message(),
        "Headless Chrome could not render the page: the page did not finish loading within 20 seconds."
    );
    assert_eq!(fake.released.try_recv(), Ok(()));
    assert_eq!(fake.record().1, ["asked to close"]);
    fake.assert_profile_removed();
}

#[tokio::test]
async fn a_browser_that_dies_reports_its_exit_and_the_end_of_its_stderr() {
    let mut fake = Fake::new().await;
    let error = timeout(DEADLINE, fake.capture("dies"))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.reason, "the browser exited unexpectedly");
    assert_eq!(error.exit_code, Some(7));
    let output = error.output.unwrap();
    assert_eq!(output.len(), 2048);
    assert!(output.ends_with("yNo usable sandbox"));
    assert_eq!(fake.released.try_recv(), Ok(()));
    fake.assert_profile_removed();
}

/// It ignores `Browser.close` and SIGTERM, so only the kill ends it.
#[tokio::test]
async fn a_browser_that_will_not_quit_is_terminated_then_killed() {
    let mut fake = Fake::new().await;
    let shot = timeout(DEADLINE, fake.capture("stubborn")).await.unwrap();
    shot.unwrap();
    assert_eq!(fake.released.try_recv(), Ok(()));
    let terminated: &[&str] = if cfg!(unix) {
        &["asked to close", "terminated"]
    } else {
        &["asked to close"]
    };
    assert_eq!(fake.record().1, terminated);
    fake.assert_profile_removed();
}

#[cfg(unix)] // Windows has no process groups.
#[tokio::test]
async fn ending_the_browser_ends_its_helpers() {
    for mode in ["helper", "orphan"] {
        let mut fake = Fake::new().await;
        let capture = tokio::spawn(fake.capture(mode));
        let (mut helper, _) = timeout(DEADLINE, fake.proxy.accept())
            .await
            .unwrap()
            .unwrap();
        timeout(DEADLINE, capture).await.unwrap().unwrap().unwrap();
        let mut byte = [0];
        let read = timeout(
            DEADLINE,
            tokio::io::AsyncReadExt::read(&mut helper, &mut byte),
        )
        .await
        .unwrap();
        assert!(matches!(read, Ok(0) | Err(_)), "{mode}");
        fake.assert_profile_removed();
    }
}

#[tokio::test]
async fn a_browser_that_cannot_start_is_a_typed_error() {
    let mut fake = Fake::new().await;
    let mut input = fake.input.take().unwrap();
    input.executable = fake
        .folder
        .path()
        .join("missing")
        .join("chrome-headless-shell");
    let error = timeout(DEADLINE, capture_html_screenshot(input))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(
        error.message(),
        "Headless Chrome could not render the page: the browser could not be started."
    );
    assert!(error.cause.is_some());
    assert_eq!(fake.released.try_recv(), Ok(()));
}
