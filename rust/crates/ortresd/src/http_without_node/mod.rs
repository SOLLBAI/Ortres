//! The HTTP routes that clients use beside the socket, for a server without Node (#1454).
//! `proxy.rs` asks [`Route::of`] for what no other module answers; what it does not name goes on to
//! `without_node/web_app.rs`, which refuses it.

pub mod guest;
pub mod live;
mod opening;
mod plugins;
mod projects;
mod threads;
mod uploads;
pub mod voice;

use std::net::IpAddr;
use std::sync::LazyLock;

use axum::body::{Body, to_bytes};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, Response, StatusCode};
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Url;
use serde_json::Value;

use guest::GuestRoute;
use live::{Live, Rest};
pub use opening::prove_launch_with;
use voice::VoiceRoute;

use crate::assets::asset_response::{AssetBody, AssetResponse};
use crate::assets::asset_route::{request_header, send};
use crate::auth::environment_auth::http_routes::{Caller, internal_failure, tagged_failure};
use crate::auth::node_request::node_request;
use crate::auth::owner::{self, Answering};
use crate::proxy::{AppState, status};
use crate::request_url::request_url;

/// `API_MAX_BODY_BYTES` in http.ts.
const MAX_BODY_BYTES: usize = 1024 * 1024;
const READ: &str = "orchestration:read";

/// An early answer of any status.
type Refusal = Box<Response<Body>>;
type Answer = Result<AssetResponse, Refusal>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadRead {
    Snapshot,
    Transcript,
    Bounded,
    History,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Descriptor,
    DesktopReadiness,
    Shell,
    /// With the thread's id as the path has it.
    Thread(String, ThreadRead),
    Projects,
    MutateProject,
    PullRequestDiff,
    Upload,
    Plugins,
    Voice(VoiceRoute),
}

/// A request that this module answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Guest(GuestRoute),
    Live(Live),
    Plain(Kind),
}

impl Route {
    pub fn of(method: &Method, path: &str) -> Option<Self> {
        if let Some(live) = Live::of(method, path) {
            return Some(Self::Live(live));
        }
        if let Some(guest) = GuestRoute::of(method, path) {
            return Some(Self::Guest(guest));
        }
        if let Some(voice) = VoiceRoute::of(method, path) {
            return Some(Self::Plain(Kind::Voice(voice)));
        }
        let kind = if plugins::serves(method, path) {
            Kind::Plugins
        } else if *method == Method::POST {
            match path {
                "/api/projects/mutate" => Kind::MutateProject,
                "/api/pull-requests/diff" => Kind::PullRequestDiff,
                path if path.starts_with(uploads::PREFIX) => Kind::Upload,
                _ => return None,
            }
        } else if *method == Method::GET || *method == Method::HEAD {
            match path {
                "/.well-known/t3/environment" => Kind::Descriptor,
                "/.well-known/t3/desktop-readiness" => Kind::DesktopReadiness,
                "/api/orchestration/shell" => Kind::Shell,
                "/api/projects" => Kind::Projects,
                path => thread_read(path)?,
            }
        } else {
            return None;
        };
        Some(Self::Plain(kind))
    }

    /// `peer` is the connection's address.
    pub async fn serve(
        self,
        state: &AppState,
        peer: IpAddr,
        parts: Parts,
        body: Body,
    ) -> Response<Body> {
        let kind = match self {
            Self::Guest(guest) => return guest.serve(parts, body).await,
            Self::Live(live) => return live.serve(state, peer, parts, Rest::Body(body)).await,
            Self::Plain(kind) => kind,
        };
        let head = parts.method == Method::HEAD;
        let accept_encoding = request_header(&parts.headers, "accept-encoding");
        let answer = match Request::read(parts, peer) {
            Ok(request) => kind.answer(state, request, body).await,
            Err(refusal) => Err(refusal),
        };
        // Off the async threads: a thread can hold many megabytes to compress.
        let sent = match answer {
            Ok(answer) => {
                let send = move || send(answer, head, accept_encoding.as_deref());
                tokio::task::spawn_blocking(send)
                    .await
                    .map_err(|_| failed())
            }
            Err(refusal) => Err(refusal),
        };
        sent.unwrap_or_else(|mut refusal| {
            let any = HeaderValue::from_static("*");
            let headers = refusal.headers_mut();
            headers.entry("access-control-allow-origin").or_insert(any);
            *refusal
        })
    }
}

impl Kind {
    async fn answer(self, state: &AppState, request: Request, body: Body) -> Answer {
        match self {
            Self::Descriptor => opening::descriptor().await,
            Self::DesktopReadiness => Ok(opening::readiness(&request.url)),
            Self::Shell => threads::shell(&request).await,
            Self::Thread(id, read) => threads::thread(&request, &id, read).await,
            Self::Projects => projects::snapshot(&request).await,
            Self::MutateProject => projects::mutate(&request, body).await,
            Self::PullRequestDiff => {
                projects::pull_request_diff(state.pull_requests.as_deref(), &request, body).await
            }
            Self::Upload => uploads::store(state.assets.as_deref(), &request, body).await,
            Self::Plugins => {
                let host = crate::plugins::host();
                plugins::answer(&owner::sign_in(), host, &request, body).await
            }
            Self::Voice(route) => {
                let voice = voice::opened();
                route.answer(voice, &owner::sign_in(), &request, body).await
            }
        }
    }
}

fn thread_read(path: &str) -> Option<Kind> {
    static THREAD: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new("^/api/orchestration/threads/([^/]+)(?:/(transcript|bounded|history))?$").ok()
    });
    let found = THREAD.as_ref()?.captures(path)?;
    let read = match found.get(2).map(|read| read.as_str()) {
        Some("transcript") => ThreadRead::Transcript,
        Some("bounded") => ThreadRead::Bounded,
        Some(_) => ThreadRead::History,
        None => ThreadRead::Snapshot,
    };
    Some(Kind::Thread(found[1].to_owned(), read))
}

/// `decodeURIComponent`.
fn decoded(text: &str) -> Option<String> {
    let mut pieces = text.split('%');
    let mut bytes = pieces.next()?.as_bytes().to_vec();
    for piece in pieces {
        bytes.extend(hex::decode(piece.get(..2)?).ok()?);
        bytes.extend(piece.get(2..)?.as_bytes());
    }
    String::from_utf8(bytes).ok()
}

/// `TrimmedNonEmptyString`.
fn trimmed(text: &str) -> Result<String, Refusal> {
    let text = js_trim(text);
    if text.is_empty() {
        return Err(undecodable());
    }
    Ok(text.to_owned())
}

/// No `Debug`: it holds the caller's credentials.
struct Request {
    parts: Parts,
    /// What the auth services read.
    read: Value,
    url: Url,
}

impl Request {
    fn read(parts: Parts, peer: IpAddr) -> Result<Self, Refusal> {
        // Where ortresd ended TLS itself, `x-forwarded-proto` says so (mtls_server.rs).
        let read = node_request(&parts, peer, false).ok();
        let url = read.as_ref().and_then(request_url);
        match (read, url) {
            (Some(read), Some(url)) => Ok(Self { parts, read, url }),
            _ => Err(undecodable()),
        }
    }

    /// `EnvironmentAuthenticatedAuth`, which comes before the rest of the request is read.
    async fn admit(&self) -> Result<Caller, Refusal> {
        self.admit_by(&owner::sign_in()).await
    }

    async fn admit_by(&self, sign_in: &Answering) -> Result<Caller, Refusal> {
        let Answering::Ortresd(routes) = sign_in else {
            return Err(Box::new(status(StatusCode::SERVICE_UNAVAILABLE)));
        };
        let headers = self.parts.headers.clone();
        let path = self.parts.uri.path();
        routes.admit(headers, path, self.read.clone()).await
    }

    /// Node's schemas refuse a parameter that is there twice.
    fn parameter(&self, name: &str) -> Result<Option<String>, Refusal> {
        let mut values = self.url.query_pairs().filter(|(key, _)| key == name);
        match (values.next(), values.next()) {
            (_, Some(_)) => Err(undecodable()),
            (value, None) => Ok(value.map(|(_, value)| value.into_owned())),
        }
    }

    fn is_on(&self, name: &str) -> Result<bool, Refusal> {
        Ok(self.parameter(name)?.as_deref() == Some("1"))
    }

    async fn json(&self, body: Body) -> Result<Value, Refusal> {
        let content_type = request_header(&self.parts.headers, "content-type");
        let content_type = content_type.as_deref().unwrap_or("application/json");
        let kind = content_type.split(';').next().unwrap_or_default();
        if !js_trim(kind).eq_ignore_ascii_case("application/json") {
            return Err(Box::new(status(StatusCode::UNSUPPORTED_MEDIA_TYPE)));
        }
        let body = to_bytes(body, MAX_BODY_BYTES).await;
        let body = body.map_err(|_| Box::new(status(StatusCode::PAYLOAD_TOO_LARGE)))?;
        serde_json::from_slice(&body).map_err(|_| undecodable())
    }
}

/// Effect's answer to a request that its schema refuses.
fn undecodable() -> Refusal {
    Box::new(status(StatusCode::BAD_REQUEST))
}

/// Effect's answer to a defect.
fn failed() -> Refusal {
    Box::new(status(StatusCode::INTERNAL_SERVER_ERROR))
}

/// `failEnvironmentInvalidRequest`.
fn invalid(reason: &str) -> Refusal {
    Box::new(tagged_failure(
        StatusCode::BAD_REQUEST,
        "EnvironmentRequestInvalidError",
        "invalid_request",
        reason,
    ))
}

/// `failEnvironmentInternal`.
fn internal(reason: &str, error: &str) -> Refusal {
    tracing::error!(reason, error, "an environment request failed");
    Box::new(internal_failure(reason, None))
}

fn json_answer(status: u16, body: Vec<u8>) -> AssetResponse {
    AssetResponse {
        status,
        headers: vec![
            ("content-type", "application/json".to_owned()),
            ("content-length", body.len().to_string()),
        ],
        body: AssetBody::Bytes(body),
    }
}

/// `build` runs off the async threads, as what it makes can be large.
async fn answer_with(build: impl FnOnce() -> Value + Send + 'static) -> Answer {
    let encoded = tokio::task::spawn_blocking(move || serde_json::to_vec(&build())).await;
    match encoded {
        Ok(Ok(body)) => Ok(json_answer(200, body)),
        Ok(Err(_)) | Err(_) => Err(failed()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn names_only_the_requests_it_answers() {
        let of = |method: Method, path: &str| match Route::of(&method, path) {
            Some(Route::Plain(kind)) => Some(kind),
            Some(Route::Guest(_) | Route::Live(_)) | None => None,
        };
        assert_eq!(
            of(Method::HEAD, "/.well-known/t3/environment"),
            Some(Kind::Descriptor)
        );
        assert_eq!(of(Method::POST, "/.well-known/t3/environment"), None);
        assert_eq!(of(Method::GET, "/api/projects/mutate"), None);
        assert_eq!(
            of(Method::GET, "/api/orchestration/threads/thread%3Aa"),
            Some(Kind::Thread("thread%3Aa".to_owned(), ThreadRead::Snapshot))
        );
        assert_eq!(
            of(Method::GET, "/api/orchestration/threads/a/history"),
            Some(Kind::Thread("a".to_owned(), ThreadRead::History))
        );
        assert_eq!(of(Method::GET, "/api/orchestration/threads/a/other"), None);
        assert_eq!(of(Method::GET, "/api/orchestration/threads/"), None);
        assert_eq!(
            of(Method::POST, "/api/attachments/upload/a.b"),
            Some(Kind::Upload)
        );
        for (method, path) in [
            (Method::GET, "/api/m3-plugins"),
            (Method::POST, "/api/m3-plugins/install"),
            (Method::PUT, "/api/m3-plugins/sidecar/a/b"),
        ] {
            assert_eq!(of(method, path), Some(Kind::Plugins), "{path}");
        }
        assert_eq!(of(Method::POST, "/api/m3-plugins"), None);
        assert_eq!(of(Method::OPTIONS, "/api/m3-plugins/install"), None);
        assert_eq!(of(Method::GET, "/api/m3-pluginsx"), None);
        assert_eq!(
            of(Method::HEAD, "/api/voice/status"),
            Some(Kind::Voice(VoiceRoute::Status))
        );
    }

    #[test]
    fn decodes_a_path_segment_as_javascript_does() {
        assert_eq!(decoded("thread%3Aa%C3%A9").as_deref(), Some("thread:aé"));
        for refused in ["%", "%3", "%zz", "%ff", "%é"] {
            assert_eq!(decoded(refused), None, "{refused}");
        }
    }

    #[test]
    fn refuses_a_parameter_that_is_there_twice() {
        let request = axum::http::Request::builder()
            .uri("/api/orchestration/shell?a=1&b=1&b=2&c=0")
            .header("host", "localhost:3773");
        let (parts, ()) = request.body(()).unwrap().into_parts();
        let request = Request::read(parts, IpAddr::from([127, 0, 0, 1]));
        let request = request.map_err(|refusal| refusal.status()).unwrap();
        assert!(request.is_on("a").unwrap());
        assert!(!request.is_on("c").unwrap());
        assert_eq!(request.parameter("d").unwrap(), None);
        let refused = request.parameter("b").unwrap_err();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    }
}
