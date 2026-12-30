use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Notify;

use ortres_shared::theme_palettes::ThemeAppearance;

use super::bootstrap::inject_html_render_bootstrap;
use super::headless_chrome::{
    CaptureHtmlScreenshotInput, ConsoleLevel, ConsoleMessage, HtmlRenderBrowserError,
    HtmlScreenshot, MeasureHtmlHeightsInput,
};
use super::page::{inline_local_images, reject_viewport_height};
use super::*;
use crate::preview::preview_browser::tests::{
    browser_archive, host_executable_name, host_platform,
};
use crate::preview::preview_browser::{
    PreviewBrowser, PreviewBrowserOptions, PreviewBrowserRelease, make_preview_browser,
};

const PNG_BYTES: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// What `prepare` does, on the thread of the test.
fn prepare(html: &str) -> Result<String, HtmlRenderError> {
    reject_viewport_height(html)?;
    let inlined = inline_local_images(&inject_html_render_bootstrap(html).unwrap())?;
    if inlined.missing.is_empty() {
        Ok(inlined.html)
    } else {
        Err(HtmlRenderError::ImagesNotFound {
            paths: inlined.missing,
        })
    }
}

fn base64(bytes: &[u8]) -> String {
    ortres_provider::server_adapter_prompt_resolution::base64_encode(bytes)
}

fn file(directory: &TempDir, name: &str, contents: &[u8]) -> String {
    let path = directory.path().join(name);
    std::fs::write(&path, contents).unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn inlines_local_images_by_absolute_path_and_leaves_urls_and_relative_paths_alone() {
    let directory = TempDir::new().unwrap();
    let png = file(&directory, "shot.png", &PNG_BYTES);
    let svg = file(&directory, "logo.svg", b"<svg/>");
    let kept = [
        "https://example.com/a.png",
        "//cdn.example.com/b.png",
        "./c.png",
        "data:image/png;base64,AAAA",
    ];
    let images: String = kept
        .iter()
        .map(|src| format!("<img src=\"{src}\">"))
        .collect();

    let prepared = prepare(&format!(
        "<!doctype html><html><head><title>Shots</title></head><body>\
         <img src=\"{png}\"><div style=\"background:url({svg})\"></div>\
         <script>const shots = ['{png}', `{svg}`];</script>{images}</body></html>"
    ))
    .unwrap();

    let png_uri = format!("data:image/png;base64,{}", base64(&PNG_BYTES));
    let svg_uri = format!("data:image/svg+xml;base64,{}", base64(b"<svg/>"));
    assert!(prepared.contains(&format!("<img src=\"{png_uri}\">")));
    assert!(prepared.contains(&format!("url({svg_uri})")));
    assert!(prepared.contains(&format!("['{png_uri}', `{svg_uri}`]")));
    assert!(!prepared.contains(directory.path().to_str().unwrap()));
    for src in kept {
        assert!(prepared.contains(&format!("<img src=\"{src}\">")));
    }
    let style = prepared.find("<style id=\"t3-theme\">").unwrap();
    assert!(prepared.find("<head>").unwrap() < style);
    assert!(style < prepared.find("<title>").unwrap());
}

#[test]
fn rejects_viewport_height_units_which_make_the_fitted_frame_grow_without_end() {
    for page in [
        "<style>main{min-height:100vh}</style>",
        "<style media=screen>main{height: calc(100dvh - 2rem)}",
        "<div style='top:.5svh'></div>",
        "<div style=height:100vh></div>",
    ] {
        assert!(
            matches!(prepare(page), Err(HtmlRenderError::ViewportHeight { .. })),
            "{page}"
        );
    }
    prepare("<style>main{width:100vw;height:320px}</style><img src=\"data:image/png;base64,AB1vh+2vh/3vhC\">")
        .unwrap();
    prepare("<p>Avoid 100vh here.</p><!-- <div style=\"height:100vh\"></div> --><script>const unit = '100vh';</script>")
        .unwrap();
    prepare(&format!("<style>{}vx</style>", "1".repeat(200_000))).unwrap();
}

#[test]
fn inlines_an_svg_behind_processing_instructions_and_a_doctype_subset() {
    let directory = TempDir::new().unwrap();
    let source = [
        "<?xml version=\"1.0\"?>",
        "<?xml-stylesheet href=\"theme.css\"?>",
        "<!DOCTYPE svg [ <!ENTITY fill \"red\"> ]>",
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"32\" height=\"32\"/>",
    ]
    .join("\n");
    let svg = file(&directory, "styled.svg", source.as_bytes());

    let prepared = prepare(&format!("<img src=\"{svg}\">")).unwrap();

    assert!(prepared.contains(&format!(
        "data:image/svg+xml;base64,{}",
        base64(source.as_bytes())
    )));
}

#[test]
fn lists_every_local_image_it_cannot_read() {
    let directory = TempDir::new().unwrap();
    let folder = directory.path().join("folder.png");
    std::fs::create_dir(&folder).unwrap();
    let folder = folder.to_str().unwrap().to_owned();
    let missing = directory.path().join("missing.jpg");
    let missing = missing.to_str().unwrap().to_owned();
    let secret = file(&directory, "secret.png", b"API_KEY=abc123");
    let report = file(
        &directory,
        "report.svg",
        b"<!doctype html><body><svg></svg>API_KEY=abc123",
    );
    let config = file(
        &directory,
        "config.svg",
        b"<!DOCTYPE config [<!ENTITY a \"a\"><!ENTITY b \"]><svg/>\">]><config>API_KEY=abc123</config>",
    );
    let stalling = file(
        &directory,
        "stalling.svg",
        format!("{}<config><svg/></config>", "<?p?>".repeat(40)).as_bytes(),
    );
    let unclosed = file(
        &directory,
        "unclosed.svg",
        b"<!DOCTYPE svg [<!ENTITY a \"x><svg/>",
    );
    let upper = file(&directory, "upper.svg", b"<SVG/>API_KEY=abc123");
    let longer = file(
        &directory,
        "longer.svg",
        "<svg\u{e9}/>API_KEY=abc123".as_bytes(),
    );
    let paths = vec![
        missing,
        folder,
        "C:\\nope\\shot.webp".to_owned(),
        secret,
        report,
        config,
        stalling,
        unclosed,
        upper,
        longer,
    ];
    let page: String = paths
        .iter()
        .map(|path| format!("<img src=\"{path}\">"))
        .collect();

    assert_eq!(
        prepare(&page),
        Err(HtmlRenderError::ImagesNotFound { paths })
    );
}

#[test]
fn refuses_images_and_pages_over_their_limits() {
    let directory = TempDir::new().unwrap();
    let big = directory.path().join("big.png");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(MAX_IMAGE_BYTES + 1)
        .unwrap();
    let big = big.to_str().unwrap().to_owned();
    let error = prepare(&format!("<img src=\"{big}\">")).unwrap_err();
    assert_eq!(
        error.message(),
        format!("{big} is 10.0 MiB; each local image must be at most 10.0 MiB.")
    );

    let half = file(
        &directory,
        "half.png",
        &[PNG_BYTES.as_slice(), &vec![0; 9 * 1024 * 1024]].concat(),
    );
    let page = format!("<img src=\"{half}\">").repeat(3);
    assert!(matches!(
        prepare(&page),
        Err(HtmlRenderError::PageTooLarge { .. })
    ));
}

/// A browser that answers at once, or never finishes a measurement.
#[derive(Default)]
pub(crate) struct FakeChrome {
    pub hangs: bool,
    pub failure: Option<HtmlRenderBrowserError>,
    pub measuring: Arc<Notify>,
    pub captured: Mutex<Vec<(u32, ThemeAppearance, String, String)>>,
}

impl HeadlessChrome for FakeChrome {
    fn capture_html_screenshot(
        &self,
        input: CaptureHtmlScreenshotInput,
    ) -> BoxFuture<'static, Result<HtmlScreenshot, HtmlRenderBrowserError>> {
        assert!(input.proxy.port != 0);
        self.captured.lock().unwrap().push((
            input.width,
            input.appearance,
            input.url_fragment,
            input.html,
        ));
        let answer = match &self.failure {
            Some(failure) => Err(failure.clone()),
            None => Ok(HtmlScreenshot {
                png: "iVBORw0KGgo=".to_owned(),
                content_height: 900,
                captured_height: 900,
                console_messages: vec![ConsoleMessage {
                    level: ConsoleLevel::Log,
                    text: "ready".to_owned(),
                }],
            }),
        };
        async move { answer }.boxed()
    }

    fn measure_html_heights(
        &self,
        input: MeasureHtmlHeightsInput,
    ) -> BoxFuture<'static, Result<Vec<(u32, u64)>, HtmlRenderBrowserError>> {
        self.measuring.notify_one();
        if self.hangs {
            return futures::future::pending().boxed();
        }
        let answer = match &self.failure {
            Some(failure) => Err(failure.clone()),
            None => Ok(input
                .widths
                .iter()
                .rev()
                .map(|width| (*width, 100))
                .collect()),
        };
        async move { answer }.boxed()
    }
}

/// The server's folders in a temporary home, and a renderer over them.
pub(crate) struct Home {
    pub directory: TempDir,
    pub records: McpProviderSessions,
}

impl Home {
    pub fn new() -> Self {
        let directory = TempDir::new().unwrap();
        for folder in ["attachments", "secrets", "mtls"] {
            std::fs::create_dir(directory.path().join(folder)).unwrap();
        }
        Self {
            directory,
            records: ortres_provider::server_mcp_provider_sessions::make(),
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        // `open` compares resolved paths, and a temporary folder can sit behind a link.
        let folder = self.directory.path().canonicalize().unwrap();
        // A page's path may not have the form that Windows resolves to.
        let folder = ortres_fs::metadata::strip_verbatim(folder.to_str().unwrap());
        Path::new(&folder).join(name)
    }

    pub fn render(&self, chrome: Arc<FakeChrome>, installed: bool) -> HtmlRender {
        HtmlRender::new(self.input(chrome, installed))
    }

    /// Of a server without Node.
    pub fn render_alone(&self, chrome: FakeChrome, own_browser: OwnBrowser) -> HtmlRender {
        HtmlRender::new(HtmlRenderInput {
            own_browser: Some(own_browser),
            ..self.input(Arc::new(chrome), false)
        })
    }

    fn input(&self, chrome: Arc<FakeChrome>, installed: bool) -> HtmlRenderInput {
        HtmlRenderInput {
            attachments_dir: self.path("attachments"),
            server_dirs: ServerDirs {
                state_dir: self.directory.path().to_path_buf(),
                secrets_dir: self.path("secrets"),
                mtls_dir: self.path("mtls"),
            },
            no_sandbox: false,
            installed: Arc::new(move || {
                async move { installed.then(|| "chrome-headless-shell".to_owned()) }.boxed()
            }),
            own_browser: None,
            chrome,
            proxy_host: Arc::new(public_proxy::SystemProxyHost),
        }
    }

    pub fn stored(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.path("attachments"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }

    fn page(&self, reference: &HtmlRenderReference) -> String {
        let name = format!("{}.html", reference.attachment_id);
        std::fs::read_to_string(self.path("attachments").join(name)).unwrap()
    }

    fn take(&self, input: &[(&str, Value)]) -> Option<String> {
        let value = |name: &str| {
            input
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.clone())
        };
        let input = PageInput {
            html: value("html"),
            path: value("path"),
            title: value("title"),
            height: value("height"),
        };
        self.records
            .take_html_render("thread-html", &input, None)
            .map(|reference| reference.attachment_id)
    }
}

async fn publish(
    render: &HtmlRender,
    home: &Home,
    source: HtmlRenderSource,
    title: &str,
    height: i64,
) -> Result<HtmlRenderReference, HtmlRenderError> {
    let input = PublishInput {
        thread_id: "thread-html",
        source,
        title,
        height,
    };
    render.publish(input, &home.records).await
}

fn inline_source(html: &str) -> HtmlRenderSource {
    HtmlRenderSource::Html(html.to_owned())
}

fn path_source(path: &Path) -> HtmlRenderSource {
    HtmlRenderSource::Path(path.to_str().unwrap().to_owned())
}

#[tokio::test]
async fn publishes_the_prepared_page_as_an_html_thread_attachment() {
    let home = Home::new();
    let render = home.render(Arc::default(), false);
    let html = format!("<p>Quarterly revenue</p>{}", " ".repeat(8_000));

    let reference = publish(&render, &home, inline_source(&html), "  Revenue  ", 9_000)
        .await
        .unwrap();

    assert_eq!(reference.title, "Revenue");
    assert_eq!(reference.height, 2_000.0);
    assert_eq!(reference.heights, None);
    assert!(reference.attachment_id.ends_with("-html"));
    let stored = home.page(&reference);
    assert!(stored.contains("<style id=\"t3-theme\">"));
    assert!(stored.contains("<p>Quarterly revenue</p>"));
    let page = |html: &str| {
        [
            ("html", json!(html)),
            ("title", json!("  Revenue  ")),
            ("height", json!(9_000)),
        ]
    };
    assert_eq!(home.take(&page(&html.replace("revenue", "expense"))), None);
    assert_eq!(home.take(&page(&html)), Some(reference.attachment_id));
    assert_eq!(home.take(&page(&html)), None);
}

#[tokio::test]
async fn publishes_the_measured_heights_by_width() {
    let home = Home::new();
    let render = home.render(Arc::default(), true);
    let reference = publish(&render, &home, inline_source("<p>x</p>"), "X", 200)
        .await
        .unwrap();
    let heights = reference.heights.unwrap();
    assert_eq!(heights.len(), 9);
    assert_eq!(heights.first(), Some(&(320.0, 100.0)));
    assert_eq!(heights.last(), Some(&(1144.0, 100.0)));
}

#[tokio::test]
async fn publishes_a_page_from_an_html_file_as_a_snapshot_that_path_calls_recover() {
    let home = Home::new();
    let render = home.render(Arc::default(), false);
    let file = home.path("report.html");
    std::fs::write(&file, "<!doctype html><p>First draft</p>").unwrap();

    let first = publish(&render, &home, path_source(&file), "Report", 300)
        .await
        .unwrap();
    std::fs::write(&file, "<!doctype html><p>Second draft</p>").unwrap();
    let second = publish(&render, &home, path_source(&file), "Report", 300)
        .await
        .unwrap();
    let html = "<!doctype html><p>First draft</p>";
    let inline = publish(&render, &home, inline_source(html), "Report", 300)
        .await
        .unwrap();

    assert!(home.page(&first).contains("<p>First draft</p>"));
    let file = file.to_str().unwrap();
    let page = |path: Value, html: Value| {
        [
            ("path", path),
            ("html", html),
            ("title", json!("Report")),
            ("height", json!(300)),
        ]
    };
    assert_eq!(
        home.take(&page(json!(format!("{file}x")), Value::Null)),
        None
    );
    assert_eq!(home.take(&page(json!(file), json!(html))), None);
    assert_eq!(home.take(&page(json!(file), json!(false))), None);
    assert_eq!(
        home.take(&page(Value::Null, json!(html))),
        Some(inline.attachment_id)
    );
    assert_eq!(
        home.take(&page(json!(file), Value::Null)),
        Some(first.attachment_id)
    );
    assert_eq!(
        home.take(&page(json!(file), Value::Null)),
        Some(second.attachment_id)
    );
    assert_eq!(home.take(&page(json!(file), Value::Null)), None);
}

#[tokio::test]
async fn refuses_anything_but_a_regular_singly_linked_html_file_of_at_most_25_mib() {
    let home = Home::new();
    let render = home.render(Arc::default(), false);
    let write = |name: &str, contents: &str| {
        let path = home.path(name);
        std::fs::write(&path, contents).unwrap();
        path
    };
    let secret = write("id_rsa", "PRIVATE KEY");
    let page = write("page.html", "<!doctype html><p>linked</p>");
    let hard_linked = home.path("linked.html");
    std::fs::hard_link(&page, &hard_linked).unwrap();
    // `mv .env renamed.html` keeps one link and an .html name; only its bytes give it away.
    let renamed = write("renamed.html", "API_KEY=abc123\n");
    let folder = home.path("folder.html");
    std::fs::create_dir(&folder).unwrap();
    let internal = write("secrets/page.html", "<!doctype html><p>internal</p>");

    for file in [
        PathBuf::from("page.html"),
        PathBuf::from("//attacker/share/page.html"),
        home.path("missing.html"),
        secret,
        hard_linked,
        renamed,
        folder,
        internal,
    ] {
        let error = publish(&render, &home, path_source(&file), "X", 200).await;
        assert!(
            matches!(error, Err(HtmlRenderError::File { .. })),
            "{}",
            file.display()
        );
    }
    let huge = home.path("huge.html");
    std::fs::File::create(&huge)
        .unwrap()
        .set_len(MAX_PAGE_BYTES + 1)
        .unwrap();
    let error = publish(&render, &home, path_source(&huge), "X", 200).await;
    assert!(matches!(error, Err(HtmlRenderError::FileTooLarge { .. })));
    assert_eq!(home.stored(), Vec::<PathBuf>::new());
}

#[cfg(unix)] // Making a link needs a privilege on Windows.
#[tokio::test]
async fn refuses_an_html_symlink_to_another_file() {
    let home = Home::new();
    let secret = home.path("id_rsa");
    std::fs::write(&secret, "PRIVATE KEY").unwrap();
    let symlinked = home.path("symlinked.html");
    std::os::unix::fs::symlink(&secret, &symlinked).unwrap();
    let render = home.render(Arc::default(), false);
    let error = publish(&render, &home, path_source(&symlinked), "X", 200).await;
    assert!(matches!(error, Err(HtmlRenderError::File { .. })));
}

/// What `cmd` makes of `command`, for links that need no privilege.
#[cfg(windows)]
fn cmd(command: &[&str]) {
    let made = std::process::Command::new("cmd")
        .arg("/c")
        .args(command)
        .output()
        .unwrap();
    assert!(made.status.success(), "{command:?}: {made:?}");
}

#[cfg(windows)]
#[tokio::test]
async fn refuses_the_other_names_that_windows_has_for_files() {
    let home = Home::new();
    let render = home.render(Arc::default(), false);
    let page = "<!doctype html><p>page</p>";
    let write = |name: &str| {
        let path = home.path(name);
        std::fs::write(&path, page).unwrap();
        path.to_str().unwrap().to_owned()
    };
    let file = write("page.html");
    let secret = write("secrets/page.html");
    let database = write("statev2.sqlite.html");
    // Its short name, where the drive keeps those, ends in .HTM.
    write("longer-name.html5");
    std::fs::write(home.path("notes.txt:page.html"), page).unwrap();
    let junction = home.path("junction");
    let junction = junction.to_str().unwrap();
    cmd(&[
        "mklink",
        "/J",
        junction,
        home.path("secrets").to_str().unwrap(),
    ]);

    let drive = file.replace('\\', "/");
    assert!(
        publish(&render, &home, HtmlRenderSource::Path(drive), "X", 200)
            .await
            .is_ok()
    );
    for refused in [
        format!(r"\\?\{file}"),
        format!(r"\\.\{file}"),
        format!(r"\\localhost\{}", file.replacen(':', "$", 1)),
        format!("{file}::$DATA"),
        format!("{file}:other.html"),
        format!("{file}."),
        format!("{file} "),
        file.replacen(r":\", ":", 1),
        home.path("notes.txt:page.html")
            .to_str()
            .unwrap()
            .to_owned(),
        home.path("NUL.html").to_str().unwrap().to_owned(),
        home.path("CON.html").to_str().unwrap().to_owned(),
        home.path("LONGER~1.HTM").to_str().unwrap().to_owned(),
        r"\\.\pipe\page.html".to_owned(),
        format!(r"{junction}\page.html"),
        secret.to_uppercase(),
        secret.replacen("secrets", r"attachments\..\SECRETS", 1),
        database,
    ] {
        let source = HtmlRenderSource::Path(refused.clone());
        let error = publish(&render, &home, source, "X", 200).await;
        assert!(
            matches!(error, Err(HtmlRenderError::File { .. })),
            "{refused}"
        );
    }
}

#[cfg(windows)]
#[tokio::test]
async fn reads_a_page_through_a_short_name_or_a_junction() {
    let home = Home::new();
    let render = home.render(Arc::default(), false);
    let folder = home.path("a longer folder name");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("page.html"), "<!doctype html><p>page</p>").unwrap();
    let junction = home.path("junction");
    cmd(&[
        "mklink",
        "/J",
        junction.to_str().unwrap(),
        folder.to_str().unwrap(),
    ]);
    let mut pages = vec![junction.join("page.html")];
    let short = home.path("ALONGE~1").join("page.html");
    // Not every drive keeps short names.
    if short.exists() {
        pages.push(short);
    }
    for page in pages {
        let published = publish(&render, &home, path_source(&page), "X", 200).await;
        assert!(published.is_ok(), "{}", page.display());
    }
}

#[cfg(windows)]
#[test]
fn inlines_no_image_of_a_share_or_of_another_stream() {
    let directory = TempDir::new().unwrap();
    let image = file(&directory, "shot.png", &PNG_BYTES);
    let stream = format!("{image}:other.png");
    std::fs::write(&stream, PNG_BYTES).unwrap();
    // The first slash is one of a path on this drive, which Windows reads as a share.
    let share = format!(r"/\localhost\{}", image.replacen(':', "$", 1));
    let paths = vec![stream, share];
    let page: String = paths
        .iter()
        .map(|path| format!("<img src=\"{path}\">"))
        .collect();
    assert_eq!(
        prepare(&page),
        Err(HtmlRenderError::ImagesNotFound { paths })
    );
}

#[tokio::test]
async fn removes_the_page_when_publishing_is_interrupted() {
    let home = Home::new();
    let chrome = Arc::new(FakeChrome {
        hangs: true,
        ..FakeChrome::default()
    });
    let measuring = Arc::clone(&chrome.measuring);
    let render = home.render(chrome, true);
    {
        let publishing = publish(&render, &home, inline_source("<p>x</p>"), "X", 200);
        tokio::pin!(publishing);
        tokio::select! {
            biased;
            _ = &mut publishing => panic!("it measures for ever"),
            () = measuring.notified() => {}
        }
        assert_eq!(home.stored().len(), 1);
    }
    assert_eq!(home.stored(), Vec::<PathBuf>::new());
    let page = [
        ("html", json!("<p>x</p>")),
        ("title", json!("X")),
        ("height", json!(200)),
    ];
    assert_eq!(home.take(&page), None);
}

#[tokio::test]
async fn previews_within_the_width_limits_and_names_missing_images() {
    let home = Home::new();
    let chrome = Arc::new(FakeChrome::default());
    let render = home.render(Arc::clone(&chrome), true);
    let preview = render
        .preview(
            inline_source("<img src=\"/nowhere/shot.png\">"),
            Some(10_000),
            Some(ThemeAppearance::Light),
        )
        .await
        .unwrap();
    assert_eq!(preview.width, 1_600);
    assert_eq!(preview.missing_images, ["/nowhere/shot.png"]);
    let captured = chrome.captured.lock().unwrap();
    let (width, appearance, url_fragment, html) = &captured[0];
    assert_eq!((*width, *appearance), (1_600, ThemeAppearance::Light));
    assert!(url_fragment.starts_with("#t3-theme="));
    assert!(html.contains("<style id=\"t3-theme\">"));
}

#[tokio::test]
async fn leaves_a_preview_without_a_browser_to_node() {
    let home = Home::new();
    let render = home.render(Arc::default(), false);
    let preview = render.preview(inline_source("<p>x</p>"), None, None).await;
    assert_eq!(preview, Err(PreviewError::ForNode));
}

/// Serves `body` to every request on this machine, and counts them.
async fn serve_archive(status: &'static str, body: Vec<u8>) -> (String, Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/browser.zip", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&requests);
    tokio::spawn(async move {
        while let Ok((mut connection, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                match connection.read_u8().await {
                    Ok(byte) => request.push(byte),
                    Err(_) => break,
                }
            }
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = connection.write_all(head.as_bytes()).await;
            let _ = connection.write_all(&body).await;
            let _ = connection.shutdown().await;
        }
    });
    (url, requests)
}

/// An installer of the made-up browser at `url`, over the client that a real download uses.
fn installer(home: &Home, url: String, archive: &[u8], sha256: String) -> PreviewBrowser {
    make_preview_browser(PreviewBrowserOptions {
        base_dir: home.directory.path().to_owned(),
        release: Some(PreviewBrowserRelease {
            version: "1.2.3".to_owned(),
            platform: "fixture".to_owned(),
            url,
            bytes: archive.len() as u64,
            sha256,
        }),
        wait: None,
    })
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(<sha2::Sha256 as sha2::Digest>::digest(bytes))
}

fn made_up_archive() -> Vec<u8> {
    browser_archive(host_executable_name(host_platform()))
}

#[tokio::test]
async fn without_node_installs_a_browser_once_for_the_first_preview() {
    let home = Home::new();
    let archive = made_up_archive();
    let (url, requests) = serve_archive("200 OK", archive.clone()).await;
    let browser = installer(&home, url, &archive, sha256(&archive));
    let render = home.render_alone(
        FakeChrome::default(),
        OwnBrowser::new(browser.clone(), String::new()),
    );
    assert_eq!(browser.installed().await, None);
    for _ in 0..2 {
        let preview = render.preview(inline_source("<p>x</p>"), None, None).await;
        assert_eq!(preview.unwrap().screenshot.content_height, 900);
    }
    let executable = browser.installed().await.unwrap();
    assert_eq!(std::fs::read(executable).unwrap(), b"#!/bin/sh\n");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn without_node_starts_no_browser_that_is_not_the_pinned_one() {
    let archive = made_up_archive();
    let mut changed = archive.clone();
    changed[60] ^= 1;
    for (status, body, reason) in [
        ("200 OK", changed, "failed its size or SHA-256 check"),
        (
            "200 OK",
            archive[1..].to_vec(),
            "did not match the pinned release",
        ),
        (
            "404 Not Found",
            archive.clone(),
            "The download from storage.googleapis.com failed",
        ),
    ] {
        let home = Home::new();
        let (url, _) = serve_archive(status, body).await;
        let browser = installer(&home, url, &archive, sha256(&archive));
        let render = home.render_alone(
            FakeChrome::default(),
            OwnBrowser::new(browser.clone(), String::new()),
        );
        let preview = render.preview(inline_source("<p>x</p>"), None, None).await;
        let Err(PreviewError::Install(error)) = preview else {
            panic!("a browser was started: {preview:?}");
        };
        assert!(error.message().contains(reason), "{}", error.message());
        assert_eq!(browser.installed().await, None);
    }
}
