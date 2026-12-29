//! `t3 connect login` against the sign-in service of Ortres Connect, as
//! `apps/server/src/cloud/CliTokenManager.ts` does it: in the browser of this machine, or with a
//! code on any device. Both return the token as the service answered it.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse as _, Response};
use axum::routing::get;
use futures::future::BoxFuture;
use ortres_shared::connect_auth::{
    BuildConnectAuthorizeRequestUrlInput, CONNECT_LOOPBACK_CALLBACK_PATH, CONNECT_OAUTH_SCOPES,
    build_connect_authorize_request_url,
};
use reqwest::{Method, Url};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

use super::Failure;
use super::home::version;
use super::terminal::Terminal;
use crate::auth_utils::base64_url_encode;
use crate::cloud::public_config::{CliOAuth, is_nightly};
use crate::cloud::relay_response::read_body;
use crate::forge::source_control_github::server_git_hub_rest::{HttpClient, HttpRequest};

/// The hosted app sends the browser back to this port, and the sign-in service knows it.
pub const LOOPBACK_PORT: u16 = 34338;
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the browser may take to read the last page.
const GOODBYE_TIMEOUT: Duration = Duration::from_secs(2);
const DEVICE_CODE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// Both of RFC 8628.
const USUAL_INTERVAL: Duration = Duration::from_secs(5);
const SLOW_DOWN: Duration = Duration::from_secs(5);

const NOT_AUTHORIZED: &str = "Could not authorize the Ortres Connect CLI.";
const TIMED_OUT: &str = "Timed out waiting for Ortres Connect authorization.";
const DENIED: &str = "Ortres Connect authorization was denied in the browser.";

/// Opens a page in the browser of this machine.
pub type OpenBrowser = Arc<dyn Fn(String) -> BoxFuture<'static, bool> + Send + Sync>;

pub struct SignInService<'a> {
    pub oauth: &'a CliOAuth,
    pub http: &'a HttpClient,
}

fn not_authorized(why: &str) -> Failure {
    Failure(format!("{NOT_AUTHORIZED} {why}"))
}

impl SignInService<'_> {
    /// `None` when no usable answer came, which another try can change.
    async fn post(&self, url: &str, form: &[(&str, &str)]) -> Option<(u16, Value)> {
        let mut encoded = Url::parse("form:").ok()?;
        encoded.query_pairs_mut().extend_pairs(form);
        let request = HttpRequest {
            method: Method::POST,
            url: url.to_owned(),
            headers: vec![(
                "content-type".to_owned(),
                "application/x-www-form-urlencoded".to_owned(),
            )],
            body: encoded.query().map(|form| form.as_bytes().to_vec()),
        };
        let exchange = async {
            let response = (self.http)(request).await.ok()?;
            let status = response.status;
            let body = read_body(response).await?;
            Some((status, serde_json::from_slice(&body).unwrap_or_default()))
        };
        timeout(REQUEST_TIMEOUT, exchange).await.ok()?
    }

    /// `deviceAuthorizationLogin`.
    pub async fn by_code(&self, terminal: &mut Terminal) -> Result<Value, Failure> {
        let scope = CONNECT_OAUTH_SCOPES.join(" ");
        let form = [
            ("client_id", self.oauth.client_id.as_str()),
            ("scope", scope.as_str()),
        ];
        let endpoint = self.oauth.device_authorization_endpoint();
        let answer = match self.post(&endpoint, &form).await {
            Some((200..=299, answer)) => answer,
            Some((status, _)) => {
                let why = format!("The sign-in service answered with HTTP {status}.");
                return Err(not_authorized(&why));
            }
            None => return Err(not_authorized("The sign-in service did not answer.")),
        };
        let Some(asked) = DeviceAuthorization::decode(&answer) else {
            return Err(not_authorized("The sign-in service gave no code."));
        };
        terminal.say(&asked.prompt());
        let polled = self.poll(&asked);
        let answer = timeout(asked.expires_in, polled).await;
        answer.unwrap_or_else(|_| Err(Failure(TIMED_OUT.to_owned())))
    }

    async fn poll(&self, asked: &DeviceAuthorization) -> Result<Value, Failure> {
        let form: [(&str, &str); 3] = [
            ("grant_type", DEVICE_CODE_GRANT),
            ("device_code", &asked.device_code),
            ("client_id", &self.oauth.client_id),
        ];
        let mut interval = asked.interval;
        loop {
            sleep(interval).await;
            let answer = match self.post(&self.oauth.token_endpoint, &form).await {
                Some((200..=299, answer)) => return Ok(answer),
                Some((0..=499, answer)) => answer,
                Some(_) | None => {
                    interval += SLOW_DOWN;
                    continue;
                }
            };
            match answer["error"].as_str() {
                Some("authorization_pending") => {}
                Some("slow_down") => interval += SLOW_DOWN,
                Some("expired_token") => return Err(Failure(TIMED_OUT.to_owned())),
                Some("access_denied") => return Err(Failure(DENIED.to_owned())),
                Some(error) => {
                    let why = answer["error_description"].as_str().unwrap_or(error);
                    return Err(not_authorized(why));
                }
                None => return Err(not_authorized("The sign-in service gave no reason.")),
            }
        }
    }

    /// `login`: in the browser, which comes back to `listener`. `None` when a code is wanted
    /// instead.
    pub async fn in_browser(
        &self,
        hosted_app_url: &str,
        listener: TcpListener,
        open: &OpenBrowser,
        terminal: &mut Terminal,
    ) -> Result<Option<Value>, Failure> {
        let port = listener.local_addr().map_err(|error| error.to_string())?;
        let port = port.port();
        let verifier = random::<32>()?;
        let state = random::<16>()?;
        let url = build_connect_authorize_request_url(&BuildConnectAuthorizeRequestUrlInput {
            hosted_app_url: hosted_app_url.to_owned(),
            state: state.clone(),
            challenge: base64_url_encode(Sha256::digest(&verifier)),
            loopback_port: port,
        });
        let url = url.map_err(|error| error.to_string())?;
        let (came_back, codes) = mpsc::channel(1);
        let (done, is_done) = oneshot::channel::<()>();
        let router = axum::Router::new()
            .route(CONNECT_LOOPBACK_CALLBACK_PATH, get(callback))
            .with_state(Callback { state, came_back });
        let server = axum::serve(listener, router).with_graceful_shutdown(async {
            let _ = is_done.await;
        });
        let mut server = tokio::spawn(async move { server.await });

        terminal.say(&loopback_prompt(&url));
        let code = wait_for_code(codes, &url, open, terminal).await;
        let _ = done.send(());
        if timeout(GOODBYE_TIMEOUT, &mut server).await.is_err() {
            server.abort();
        }
        let Some(code) = code? else {
            return Ok(None);
        };
        let redirect_uri = format!("http://127.0.0.1:{port}{CONNECT_LOOPBACK_CALLBACK_PATH}");
        let form: [(&str, &str); 5] = [
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect_uri),
            ("client_id", &self.oauth.client_id),
            ("code_verifier", &verifier),
        ];
        match self.post(&self.oauth.token_endpoint, &form).await {
            Some((200..=299, answer)) => Ok(Some(answer)),
            Some((status, _)) => Err(not_authorized(&format!(
                "The sign-in service answered with HTTP {status}."
            ))),
            None => Err(not_authorized("The sign-in service did not answer.")),
        }
    }
}

struct DeviceAuthorization {
    device_code: String,
    user_code: String,
    page: String,
    expires_in: Duration,
    interval: Duration,
}

impl DeviceAuthorization {
    fn decode(answer: &Value) -> Option<Self> {
        let text = |name: &str| answer.get(name)?.as_str().map(str::to_owned);
        let seconds = |value: &Value| Duration::try_from_secs_f64(value.as_f64()?).ok();
        let page = text("verification_uri")?;
        Some(Self {
            device_code: text("device_code")?,
            user_code: text("user_code")?,
            page: text("verification_uri_complete").unwrap_or(page),
            expires_in: seconds(answer.get("expires_in")?)?,
            interval: match answer.get("interval") {
                None | Some(Value::Null) => USUAL_INTERVAL,
                Some(interval) => seconds(interval)?,
            },
        })
    }

    /// `formatDeviceAuthorizationPrompt`.
    fn prompt(&self) -> String {
        let minutes = (self.expires_in.as_secs_f64() / 60.0).round().max(1.0);
        format!(
            "Sign in to Ortres Connect. Open on any device:\n  {}\nCode: {}\nWaiting for approval. Expires in {minutes} min. Ctrl+C cancels.",
            self.page, self.user_code
        )
    }
}

fn random<const N: usize>() -> Result<String, Failure> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
    Ok(base64_url_encode(bytes))
}

/// Node takes the two keys by themselves, and this only a whole line.
fn loopback_prompt(url: &str) -> String {
    format!(
        "Open this URL to authorize Ortres Connect:\n  {url}\n\nPress Enter to open it in your browser.\nNo browser on this device? Type H and press Enter to switch to headless mode."
    )
}

#[derive(Clone)]
struct Callback {
    state: String,
    came_back: mpsc::Sender<String>,
}

async fn callback(State(callback): State<Callback>, RawQuery(query): RawQuery) -> Response {
    let query = query.unwrap_or_default();
    let read = |wanted: &str| {
        let url = Url::parse(&format!("query:?{query}")).ok()?;
        let (_, value) = url.query_pairs().find(|(name, _)| *name == wanted)?;
        Some(value.into_owned())
    };
    let is_ours = read("state").is_some_and(|state| state == callback.state);
    let code = read("code").filter(|code| is_ours && !code.is_empty());
    let Some(code) = code else {
        let refused = "Invalid Ortres Connect authorization callback.";
        return (StatusCode::BAD_REQUEST, refused).into_response();
    };
    // Only the first counts.
    let _ = callback.came_back.try_send(code);
    Html(completion_page(&version())).into_response()
}

/// `renderLoopbackAuthorizationCompleteHtml`.
fn completion_page(version: &str) -> String {
    let (stage, brand) = if is_nightly(version) {
        ("nightly", "Ortres (Nightly)")
    } else {
        ("latest", "Ortres")
    };
    include_str!("connect_signed_in.html.txt")
        .replace("{stage}", stage)
        .replace("{brand}", brand)
        .trim_end()
        .to_owned()
}

/// `waitForLoopbackAuthorization`. `None` when a code is wanted instead.
async fn wait_for_code(
    mut codes: mpsc::Receiver<String>,
    url: &str,
    open: &OpenBrowser,
    terminal: &mut Terminal,
) -> Result<Option<String>, Failure> {
    let ends = sleep(CALLBACK_TIMEOUT);
    tokio::pin!(ends);
    let mut has_input = true;
    loop {
        let line = tokio::select! {
            code = codes.recv() => {
                return match code {
                    Some(code) => Ok(Some(code)),
                    None => Err(not_authorized("Nothing listens for the browser any more.")),
                };
            }
            () = &mut ends => return Err(Failure(TIMED_OUT.to_owned())),
            line = terminal.line(), if has_input => line,
        };
        match line.as_deref().map(str::trim) {
            None => has_input = false,
            Some(answer) if answer.eq_ignore_ascii_case("h") => return Ok(None),
            Some("") => {
                if !open(url.to_owned()).await {
                    terminal.warn("Could not open a browser on this device. Open the URL above manually, or type H and press Enter to switch to headless mode.");
                }
            }
            Some(_) => {}
        }
    }
}

pub async fn listen() -> Result<TcpListener, Failure> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, LOOPBACK_PORT));
    TcpListener::bind(address).await.map_err(|error| {
        not_authorized(&format!(
            "Port {LOOPBACK_PORT} on this machine, where the browser comes back to, cannot be used: {error}. Free it, or pass --headless."
        ))
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "connect_sign_in_tests.rs"]
pub mod tests;
