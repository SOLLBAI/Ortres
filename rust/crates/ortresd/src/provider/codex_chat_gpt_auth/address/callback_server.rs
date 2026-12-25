//! The loopback listener that the browser returns to, `NodeHttp.createServer` in the TS source.
//! It answers one redirect; the sign-in that waits for it decides what the page says.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ortres_provider::provider_core::server_provider_auth_flow::ProviderAuthScope;
use ortres_shared::codex_auth_handoff::codex_callback_url;
use reqwest::Url;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;

use super::super::lock;

const CALLBACK_BASE: &str = "http://127.0.0.1/auth/callback";
/// Node's `maxHeaderSize`.
const MAX_HEAD_BYTES: usize = 16 * 1024;
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(50);

/// The page shown when the sign-in ends.
pub struct Page {
    pub body: String,
    pub nonce: String,
}

/// The browser's request, kept open until the sign-in ends. Dropping it destroys the connection.
pub struct BrowserRequest {
    page: oneshot::Sender<Page>,
    written: oneshot::Receiver<()>,
}

impl BrowserRequest {
    /// The server writes the page even when the returned future is dropped.
    pub fn answer(self, page: Page) -> impl Future<Output = ()> {
        // Fails when the browser is gone already.
        let _ = self.page.send(page);
        async move {
            let _ = self.written.await;
        }
    }
}

/// The redirect of a sign-in. It holds the authorization code, so it has no `Debug`.
pub struct ReceivedCallback {
    pub url: Url,
    pub browser: Option<BrowserRequest>,
}

/// Lets one redirect through, from the browser or pasted by the user. `None` is the TS `used`.
pub struct CallbackGate {
    state: String,
    callback: Mutex<Option<oneshot::Sender<ReceivedCallback>>>,
}

impl CallbackGate {
    pub fn new(state: String) -> (Arc<Self>, oneshot::Receiver<ReceivedCallback>) {
        let (sender, received) = oneshot::channel();
        let gate = Self {
            state,
            callback: Mutex::new(Some(sender)),
        };
        (Arc::new(gate), received)
    }

    fn is_used(&self) -> bool {
        lock(&self.callback).is_none()
    }

    /// Whether this redirect was the first.
    pub fn resolve(&self, callback: ReceivedCallback) -> bool {
        let Some(sender) = lock(&self.callback).take() else {
            return false;
        };
        let _ = sender.send(callback);
        true
    }
}

enum Reply {
    Now(Vec<u8>),
    WhenSignInEnds {
        page: oneshot::Receiver<Page>,
        written: oneshot::Sender<()>,
    },
}

fn response(status: &str, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let length = body.len();
    head.push_str(&format!(
        "content-length: {length}\r\nconnection: close\r\n\r\n{body}"
    ));
    head.into_bytes()
}

fn page_response(page: &Page) -> Vec<u8> {
    let policy = format!(
        "default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-{}'; base-uri 'none'; frame-ancestors 'none'",
        page.nonce
    );
    let headers = [
        ("content-type", "text/html; charset=utf-8"),
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("content-security-policy", policy.as_str()),
        ("x-content-type-options", "nosniff"),
    ];
    response("200 OK", &headers, &page.body)
}

fn route(gate: &CallbackGate, method: &str, target: &str) -> Reply {
    let url = Url::parse(CALLBACK_BASE)
        .and_then(|base| base.join(target))
        .ok()
        .filter(|url| method == "GET" && url.path() == "/auth/callback");
    let Some(url) = url else {
        return Reply::Now(response("404 Not Found", &[], ""));
    };
    let inactive = || Reply::Now(response("410 Gone", &[], "Sign-in is no longer active."));
    if gate.is_used() {
        return inactive();
    }
    // Refuse a stray request without ending the sign-in, so the real redirect still lands.
    let Ok(returned) = codex_callback_url(url.as_str(), CALLBACK_BASE, &gate.state) else {
        return Reply::Now(response(
            "400 Bad Request",
            &[],
            "This response does not belong to the active sign-in.",
        ));
    };
    let (page_sender, page) = oneshot::channel();
    let (written, written_receiver) = oneshot::channel();
    let callback = ReceivedCallback {
        url: returned,
        browser: Some(BrowserRequest {
            page: page_sender,
            written: written_receiver,
        }),
    };
    if !gate.resolve(callback) {
        return inactive();
    }
    Reply::WhenSignInEnds { page, written }
}

/// The method and target of a request; `None` when the client sent something else or went away.
async fn read_request(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut head = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
        let length = stream.read(&mut chunk).await.ok()?;
        if length == 0 || head.len() + length > MAX_HEAD_BYTES {
            return None;
        }
        head.extend_from_slice(&chunk[..length]);
    }
    let line = head.split(|byte| *byte == b'\r').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split(' ');
    let (method, target) = (parts.next()?, parts.next()?);
    parts.next()?.starts_with("HTTP/1.").then_some(())?;
    Some((method.to_owned(), target.to_owned()))
}

async fn write(stream: &mut TcpStream, response: &[u8]) {
    if stream.write_all(response).await.is_ok() {
        let _ = stream.shutdown().await;
    }
}

/// Resolves when the listener must close, also when nobody is left to say so.
async fn signalled(closing: &mut watch::Receiver<bool>) {
    let _ = closing.wait_for(|closing| *closing).await;
}

async fn connection(
    mut stream: TcpStream,
    gate: Arc<CallbackGate>,
    mut closing: watch::Receiver<bool>,
) {
    let short_reply = async {
        let (method, target) = read_request(&mut stream).await?;
        match route(&gate, &method, &target) {
            Reply::Now(response) => {
                write(&mut stream, &response).await;
                None
            }
            Reply::WhenSignInEnds { page, written } => Some((page, written)),
        }
    };
    let waiting = tokio::select! {
        biased;
        () = signalled(&mut closing) => None,
        waiting = short_reply => waiting,
    };
    // Not cut short by `closing`: a sign-in that is cancelled now still tells the browser.
    if let Some((page, written)) = waiting
        && let Ok(page) = page.await
    {
        write(&mut stream, &page_response(&page)).await;
        let _ = written.send(());
    }
}

async fn serve(listener: TcpListener, gate: Arc<CallbackGate>, mut closing: watch::Receiver<bool>) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            () = signalled(&mut closing) => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    connections.spawn(connection(stream, Arc::clone(&gate), closing.clone()));
                }
                Err(_) => tokio::time::sleep(ACCEPT_RETRY_DELAY).await,
            },
            Some(_) = connections.join_next() => {}
        }
    }
    drop(listener);
    while connections.join_next().await.is_some() {}
}

/// Listens on a free loopback port until `scope` closes, and answers that port.
pub async fn listen(gate: Arc<CallbackGate>, scope: &ProviderAuthScope) -> std::io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let (close, closing) = watch::channel(false);
    let server = tokio::spawn(serve(listener, gate, closing));
    scope.add_finalizer(async move {
        close.send_replace(true);
        let _ = server.await;
    });
    Ok(port)
}
