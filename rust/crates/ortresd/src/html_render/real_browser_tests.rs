//! The cases of `HtmlRender.test.ts` that need a browser:
//! `ORTRES_TEST_HEADLESS_SHELL=<chrome-headless-shell> cargo test -p ortresd real_browser -- --ignored`

use std::sync::{Arc, Mutex};

use ortres_shared::theme_palettes::ThemeAppearance;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::io::AsyncReadExt as _;
use tokio::net::{TcpListener, UdpSocket};

use super::*;

fn render(directory: &TempDir) -> HtmlRender {
    let executable = std::env::var("ORTRES_TEST_HEADLESS_SHELL")
        .expect("ORTRES_TEST_HEADLESS_SHELL names no browser");
    let path = |name: &str| directory.path().join(name);
    let own = executable.clone();
    HtmlRender::new(HtmlRenderInput {
        attachments_dir: path("attachments"),
        server_dirs: ServerDirs {
            state_dir: path("state"),
            secrets_dir: path("secrets"),
            mtls_dir: path("mtls"),
        },
        no_sandbox: false,
        installed: Arc::new(move || {
            let executable = executable.clone();
            async move { Some(executable) }.boxed()
        }),
        own_browser: Some(OwnBrowser {
            executable: Arc::new(move || {
                let executable = own.clone();
                async move { Ok(executable) }.boxed()
            }),
            diagnose: Arc::new(|_| async { None }.boxed()),
        }),
        chrome: Arc::new(Chrome),
        proxy_host: Arc::new(public_proxy::SystemProxyHost),
    })
}

/// What the page wrote to its console.
async fn logged(html: String, appearance: Option<ThemeAppearance>) -> Vec<String> {
    let directory = TempDir::new().unwrap();
    let preview = render(&directory)
        .preview(HtmlRenderSource::Html(html), None, appearance)
        .await;
    let preview = match preview {
        Ok(preview) => preview,
        Err(PreviewError::Browser(error)) => panic!("{} {:?}", error.message(), error.output),
        Err(_) => panic!("the page was refused"),
    };
    assert!(preview.screenshot.png.starts_with("iVBORw0KGgo"));
    let messages = preview.screenshot.console_messages.into_iter();
    messages.map(|message| message.text).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a browser"]
async fn matches_preview_media_queries_and_text_colors_to_the_requested_appearance() {
    let page = "<style>h1{color:#18181b}@media(prefers-color-scheme:dark){h1{color:#fafafa}}</style>\
        <h1>The moon garden opens at dusk</h1>\
        <script>console.log(matchMedia(\"(prefers-color-scheme:dark)\").matches,\
        getComputedStyle(document.querySelector(\"h1\")).color);</script>";
    let dark = "true rgb(250, 250, 250)";
    for (appearance, expected) in [
        (None, dark),
        (Some(ThemeAppearance::Dark), dark),
        (Some(ThemeAppearance::Light), "false rgb(24, 24, 27)"),
    ] {
        assert_eq!(logged(page.to_owned(), appearance).await, [expected]);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a browser"]
async fn keeps_every_local_file_but_the_page_itself_out_of_the_browser() {
    let directory = TempDir::new().unwrap();
    let secret = directory.path().join("secret.js");
    std::fs::write(&secret, "window.secret = \"abc123\";").unwrap();
    let url = reqwest::Url::from_file_path(&secret).unwrap();
    let texts = logged(
        format!(
            "<script src=\"{url}\"></script>\
             <iframe src=\"{url}\" onload=\"console.log('frame loaded')\"></iframe>\
             <script>addEventListener(\"load\", () => console.log(\"secret:\", window.secret ?? \"none\"));</script>"
        ),
        None,
    )
    .await;
    assert!(texts.iter().any(|text| text == "secret: none"), "{texts:?}");
    assert!(!texts.join(" ").contains("abc123"), "{texts:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a browser"]
async fn keeps_the_page_off_this_machines_local_network() {
    let reached = Arc::new(Mutex::new(Vec::new()));
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = http.local_addr().unwrap().port();
    let seen = Arc::clone(&reached);
    let serving = tokio::spawn(async move {
        while let Ok((mut socket, _)) = http.accept().await {
            let mut request = [0; 256];
            let length = socket.read(&mut request).await.unwrap_or_default();
            let request = String::from_utf8_lossy(&request[..length]).into_owned();
            seen.lock().unwrap().push(request);
        }
    });
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let stun = udp.local_addr().unwrap();
    let seen = Arc::clone(&reached);
    let listening = tokio::spawn(async move {
        let mut datagram = [0; 256];
        while let Ok((length, _)) = udp.recv_from(&mut datagram).await {
            seen.lock().unwrap().push(format!("{length} bytes of UDP"));
        }
    });

    let mut page = String::from("<script>console.log('ran');</script>");
    for host in ["127.0.0.1", "localhost", "2130706433", "[::ffff:127.0.0.1]"] {
        let origin = format!("http://{host}:{port}");
        page += &format!(
            "<img src=\"{origin}/x.png\"><iframe src=\"{origin}/\"></iframe>\
             <script type=\"speculationrules\">{{\"prefetch\":[{{\"source\":\"list\",\"urls\":[\"{origin}/prefetch\"]}}]}}</script>\
             <script>fetch(\"{origin}/\").catch(() => {{}}); new WebSocket(\"ws{}/socket\");</script>",
            &origin[4..]
        );
    }
    page += &format!(
        "<script>try {{ const peer = new RTCPeerConnection({{ iceServers: [{{ urls: \"stun:{stun}\" }}] }});\
         peer.createDataChannel(\"x\"); peer.createOffer().then((offer) => peer.setLocalDescription(offer));\
         }} catch {{}}\
         window.open(\"http://127.0.0.1:{port}/popup\"); location.href = \"http://127.0.0.1:{port}/navigate\";</script>"
    );
    let texts = logged(page, None).await;
    assert!(texts.iter().any(|text| text == "ran"), "{texts:?}");
    assert_eq!(*reached.lock().unwrap(), Vec::<String>::new());

    // The listener does see what reaches it.
    drop(reqwest::get(format!("http://127.0.0.1:{port}/control")).await);
    assert_eq!(reached.lock().unwrap().len(), 1);
    serving.abort();
    listening.abort();
}
