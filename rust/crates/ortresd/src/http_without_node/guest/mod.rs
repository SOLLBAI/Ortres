//! `apps/server/src/guest/http.ts`: what the page of a shared thread asks. A guest has no account
//! here. Its cookie opens one share, which `GuestShareService` checks before anything else is read.

mod events;
pub(super) mod form;

use std::sync::{Arc, LazyLock, OnceLock};
use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use futures::{FutureExt as _, StreamExt as _};
use ortres_orchestration::command_output_hub::CommandOutputHub;
use ortres_orchestration::orchestrator::OrchestratorV2;
use ortres_orchestration::provider_session_manager::ProviderSessionClock;
use ortres_provider::provider_failure::encode_uri_component;
use ortres_provider::tool_output::is_provider_send_turn_supported_image_mime_type;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use reqwest::Url;
use serde_json::{Value, json};

use super::json_answer;
use crate::assets::asset_access::resolve_asset::ResolvedFile;
use crate::assets::asset_response::{
    AssetBody, AssetResponse, asset_file_response, download_content_disposition, file_response,
};
use crate::assets::asset_route::{request_header, send};
use crate::auth::environment_auth::bootstrap_exchange_result::request_cookie;
use crate::auth::owner;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::git_without_node::ReadSettings;
use crate::guest_attachments::GuestUpload;
use crate::guest_share_service::submit::GuestSubmitRequest;
use crate::guest_share_service::{
    GetProviders, GuestShareAccessError, GuestShareInputs, GuestShareService, guest_share_signer,
};
use crate::orchestrator_runtime::run::{self, RunningThreads};
use crate::provider::document_text;
use crate::proxy::status;
use events::event_stream;
use form::{Form, Held};

const PREFIX: &str = "/api/guest";
/// `GUEST_SHARE_TTL_MS`, in seconds.
const SESSION_SECONDS: u32 = 24 * 60 * 60;
const MAX_NAME_LENGTH: usize = 40;
const MAX_MESSAGE_LENGTH: usize = 4_000;
/// Anyone who can reach the tunnel can post a body.
const MAX_JSON_BYTES: usize = 64 * 1024;
const NO_STORE: (&str, &str) = ("cache-control", "no-store");

/// Node reads the rest of a body that it answered early, so that its sender gets to the answer.
/// This much more than the largest message is as far as that goes here.
const MAX_LEFT_BYTES: usize = 32 * 1024 * 1024;
const MAX_LEFT_TIME: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestRoute {
    Redeem,
    Messages,
    Stream,
    Session,
    Render,
    Item,
    History,
    CommandOutput,
    Attachment,
    Media,
}

/// What the service is made of, besides the threads.
pub struct Sources {
    pub settings: ReadSettings,
    pub providers: GetProviders,
    pub secrets: Arc<ServerSecretStore>,
    pub attachments_dir: String,
}

static SOURCES: OnceLock<Sources> = OnceLock::new();
/// One per process: it holds which replies each guest was sent.
static SERVICE: OnceLock<GuestShareService> = OnceLock::new();

/// Lets the routes answer once this process runs the threads.
pub fn open(sources: Sources) {
    let _ = SOURCES.set(sources);
}

const SHARING: &str = "guestSharingEnabled";

impl Sources {
    fn service(&self, threads: &RunningThreads) -> GuestShareService {
        let stores = &threads.runtime.stores;
        GuestShareService::new(self.inputs(
            Arc::clone(&threads.runtime.orchestrator),
            stores.command_output.as_ref().clone(),
            Arc::clone(&stores.clock),
        ))
    }

    fn inputs(
        &self,
        orchestrator: Arc<OrchestratorV2>,
        command_outputs: CommandOutputHub,
        clock: Arc<dyn ProviderSessionClock>,
    ) -> GuestShareInputs {
        let settings = Arc::clone(&self.settings);
        let secrets = Arc::clone(&self.secrets);
        GuestShareInputs {
            orchestrator,
            command_outputs,
            get_providers: Arc::clone(&self.providers),
            get_settings: Arc::new(move || {
                let settings = settings();
                let sharing = |settings: Arc<Value>| json!({ SHARING: settings[SHARING].clone() });
                async move { settings.await.map(sharing) }.boxed()
            }),
            connect_hostname: Arc::new(|| {
                async {
                    let connect = owner::connect()?;
                    connect.inspect_connector().await?.hostname
                }
                .boxed()
            }),
            documents: document_text::without_node(),
            signer: guest_share_signer(move |name, bytes| {
                secrets.get_or_create_random(name, bytes)
            }),
            clock,
            attachments_dir: self.attachments_dir.clone(),
        }
    }
}

fn service() -> Option<&'static GuestShareService> {
    if let Some(service) = SERVICE.get() {
        return Some(service);
    }
    let (sources, threads) = (SOURCES.get()?, run::running().ok()?);
    Some(SERVICE.get_or_init(|| sources.service(&threads)))
}

enum Answer {
    Whole(AssetResponse),
    /// Ready to be sent.
    Events(Response<Body>),
}

type Answered = Result<Answer, GuestShareAccessError>;

impl From<AssetResponse> for Answer {
    fn from(response: AssetResponse) -> Self {
        Self::Whole(response)
    }
}

fn refusal(status: u16, reason: &str, message: &str) -> AssetResponse {
    let body = json!({ "reason": reason, "message": message });
    let mut answer = json_answer(status, body.to_string().into_bytes());
    answer.set(NO_STORE.0, NO_STORE.1);
    answer
}

fn error_response(error: GuestShareAccessError) -> AssetResponse {
    let status = match error {
        GuestShareAccessError::Invalid
        | GuestShareAccessError::Inactive
        | GuestShareAccessError::Unavailable => 403,
        GuestShareAccessError::Empty
        | GuestShareAccessError::TooManyFiles
        | GuestShareAccessError::TooLarge
        | GuestShareAccessError::UnsupportedFile => 400,
        GuestShareAccessError::Used
        | GuestShareAccessError::Busy
        | GuestShareAccessError::StalePage
        | GuestShareAccessError::Rejected
        | GuestShareAccessError::FilesBusy => 409,
    };
    refusal(status, error.reason(), &error.to_string())
}

fn bad_request() -> Answer {
    refusal(400, "invalid", "The request was not valid.").into()
}

fn empty(status: u16) -> AssetResponse {
    AssetResponse {
        status,
        headers: vec![(NO_STORE.0, NO_STORE.1.to_owned())],
        body: AssetBody::Empty,
    }
}

fn json_body(value: &Value) -> Answer {
    let mut answer = json_answer(200, value.to_string().into_bytes());
    answer.set(NO_STORE.0, NO_STORE.1);
    answer.into()
}

/// The first of that name, as `URLSearchParams.get` has it, before any second `?`. `None` also when
/// it is empty, which no route takes.
fn parameter(uri: &Uri, name: &str) -> Option<String> {
    let query = uri.query()?.split('?').next()?;
    let url = Url::parse(&format!("http://guest/?{query}")).ok()?;
    let (_, value) = url.query_pairs().find(|(key, _)| key == name)?;
    (!value.is_empty()).then(|| value.into_owned())
}

/// The session for the share that the request names, empty without one.
fn session_for(headers: &HeaderMap, share_id: Option<&str>) -> String {
    let cookies = headers.get_all("cookie").iter();
    let cookies: Vec<_> = cookies
        .map(|cookies| String::from_utf8_lossy(cookies.as_bytes()))
        .collect();
    let cookies = json!({ "headers": { "cookie": cookies.join("; ") } });
    let session = share_id.and_then(|id| request_cookie(&cookies, &format!("t3_guest_{id}")));
    session.unwrap_or_default()
}

async fn read_json(headers: &HeaderMap, body: &mut BodyDataStream) -> Option<Value> {
    let stated = request_header(headers, "content-length");
    let stated = stated.and_then(|stated| stated.parse::<u64>().ok());
    if stated.is_some_and(|stated| stated > MAX_JSON_BYTES as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        let chunk = chunk.ok()?;
        if bytes.len() + chunk.len() > MAX_JSON_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str(text.strip_prefix('\u{FEFF}').unwrap_or(&text)).ok()
}

/// `TrimmedNonEmptyString`.
fn trimmed(value: &Value) -> Option<String> {
    let value = js_trim(value.as_str()?);
    (!value.is_empty()).then(|| value.to_owned())
}

/// `GuestRedeemRequest`: the invite and the guest's name.
fn read_redeem(body: &Value) -> Option<(String, String)> {
    // The name stands in one line of the agent's text, and the owner reads it.
    static BREAKING: LazyLock<Option<Regex>> = LazyLock::new(|| {
        let marks = r"\x{061C}\x{200E}\x{200F}\x{202A}-\x{202E}\x{2066}-\x{2069}";
        Regex::new(&format!(r"[\p{{Cc}}\p{{Zl}}\p{{Zp}}{marks}]")).ok()
    });
    let (credential, name) = (trimmed(&body["credential"])?, trimmed(&body["name"])?);
    let is_plain = !BREAKING.as_ref()?.is_match(&name);
    let fits = name.encode_utf16().count() <= MAX_NAME_LENGTH;
    (is_plain && fits).then_some((credential, name))
}

/// `GuestSubmitRequest`.
fn read_submit(share_id: &Value, text: &Value) -> Option<GuestSubmitRequest> {
    let (share_id, text) = (trimmed(share_id)?, js_trim(text.as_str()?));
    let fits = text.encode_utf16().count() <= MAX_MESSAGE_LENGTH;
    fits.then(|| GuestSubmitRequest {
        share_id,
        text: text.to_owned(),
    })
}

struct Submission {
    fields: GuestSubmitRequest,
    uploads: Vec<GuestUpload>,
    /// Keeps the uploads on the disk.
    _form: Option<Form>,
}

/// `readSubmission`: a message as JSON, without files, or as form data. `None` is one that does not
/// fit.
async fn read_submission(
    headers: &HeaderMap,
    body: &mut BodyDataStream,
) -> Result<Option<Submission>, GuestShareAccessError> {
    let content_type = request_header(headers, "content-type").unwrap_or_default();
    if !content_type.starts_with("multipart/form-data") {
        let body = read_json(headers, body).await.unwrap_or_default();
        let fields = read_submit(&body["shareId"], &body["text"]);
        return Ok(fields.map(|fields| Submission {
            fields,
            uploads: Vec::new(),
            _form: None,
        }));
    }
    let mut form = form::read(&content_type, body).await?;
    let text = match &form.text {
        Held::Nothing => Value::from(""),
        // Form data sends every line break as CRLF; the page gave the guest LF.
        Held::Text(text) => Value::from(text.replace("\r\n", "\n")),
        Held::Other => Value::Null,
    };
    let share_id = match &form.share_id {
        Held::Text(share_id) => Value::from(share_id.as_str()),
        Held::Nothing | Held::Other => Value::Null,
    };
    Ok(read_submit(&share_id, &text).map(|fields| Submission {
        fields,
        uploads: std::mem::take(&mut form.uploads),
        _form: Some(form),
    }))
}

/// `htmlRenderFileName` names a download only, which a render never is.
async fn render(guests: &GuestShareService, session: &str, item_id: &str, head: bool) -> Answered {
    let render = guests.render(session, item_id).await?;
    let file = ResolvedFile {
        path: render.path,
        mime_type: Some("text/html".to_owned()),
        ..ResolvedFile::default()
    };
    // The page gets an opaque origin from the response's policy, so its scripts are not the guest.
    let mut response = asset_file_response(file, head, None, None).await;
    // Each load asks for the share again, so that its end stops the page at once.
    response.set(NO_STORE.0, NO_STORE.1);
    Ok(response.into())
}

/// A file never runs as a page on this origin, whatever its bytes.
async fn file(path: &str, headers: Vec<(&'static str, String)>) -> Answer {
    let mut all = vec![
        (NO_STORE.0, NO_STORE.1.to_owned()),
        ("x-content-type-options", "nosniff".to_owned()),
        (
            "content-security-policy",
            "default-src 'none'; sandbox".to_owned(),
        ),
    ];
    all.extend(headers);
    let response = file_response(path, all).await;
    response.unwrap_or_else(|| empty(500)).into()
}

/// Images of the four checked types load inline; anything else downloads as bytes.
async fn attachment(guests: &GuestShareService, session: &str, id: &str) -> Answered {
    let found = guests.attachment(session, id).await?;
    let (kind, mime_type) = (&found.attachment["type"], &found.attachment["mimeType"]);
    let image = mime_type.as_str().filter(|mime_type| {
        kind == "image" && is_provider_send_turn_supported_image_mime_type(mime_type)
    });
    let headers = match image {
        Some(mime_type) => vec![("content-type", mime_type.to_owned())],
        None => vec![
            ("content-type", "application/octet-stream".to_owned()),
            (
                "content-disposition",
                download_content_disposition(found.attachment["name"].as_str()),
            ),
        ],
    };
    Ok(file(&found.path, headers).await)
}

async fn redeem(
    guests: &GuestShareService,
    headers: &HeaderMap,
    body: &mut BodyDataStream,
) -> Answered {
    let read = read_json(headers, body).await;
    let Some((credential, name)) = read.as_ref().and_then(read_redeem) else {
        return Ok(bad_request());
    };
    let joined = guests.redeem(&credential, &name).await?;
    let mut answer = empty(204);
    let (share_id, token) = (joined.share_id, encode_uri_component(&joined.token));
    let cookie = format!(
        "t3_guest_{share_id}={token}; Max-Age={SESSION_SECONDS}; Path={PREFIX}; HttpOnly; Secure; SameSite=Strict"
    );
    answer.set("set-cookie", cookie);
    Ok(answer.into())
}

async fn submit(
    guests: &GuestShareService,
    parts: &Parts,
    session: &str,
    share_id: Option<&str>,
    body: &mut BodyDataStream,
) -> Answered {
    // Before the body is read, so that only a guest can make this server store up to 10 MB.
    guests.check(session).await?;
    let submission = read_submission(&parts.headers, body).await?;
    let submission = submission.filter(|it| Some(it.fields.share_id.as_str()) == share_id);
    let Some(submission) = submission else {
        return Ok(bad_request());
    };
    let submitted = guests.submit(session, submission.fields, submission.uploads);
    submitted.await?;
    Ok(empty(204).into())
}

async fn pass_over(mut left: BodyDataStream) {
    let reading = async {
        let mut bytes = 0;
        while let Some(Ok(chunk)) = left.next().await {
            bytes += chunk.len();
            if bytes > MAX_LEFT_BYTES {
                return;
            }
        }
    };
    let _ = tokio::time::timeout(MAX_LEFT_TIME, reading).await;
}

impl GuestRoute {
    pub fn of(method: &Method, path: &str) -> Option<Self> {
        // Effect's router takes either case, and a slash at the end.
        let path = path.strip_suffix('/').unwrap_or(path).to_ascii_lowercase();
        let route = match path.strip_prefix(PREFIX)? {
            "/redeem" => Self::Redeem,
            "/messages" => Self::Messages,
            "/stream" => Self::Stream,
            "/session" => Self::Session,
            "/render" => Self::Render,
            "/item" => Self::Item,
            "/history" => Self::History,
            "/command-output" => Self::CommandOutput,
            "/attachment" => Self::Attachment,
            "/media" => Self::Media,
            _ => return None,
        };
        let takes = if matches!(route, Self::Redeem | Self::Messages) {
            *method == Method::POST
        } else {
            *method == Method::GET || *method == Method::HEAD
        };
        takes.then_some(route)
    }

    pub async fn serve(self, parts: Parts, body: Body) -> Response<Body> {
        match service() {
            Some(guests) => self.respond(guests, parts, body).await,
            None => status(StatusCode::SERVICE_UNAVAILABLE),
        }
    }

    async fn respond(self, guests: &GuestShareService, parts: Parts, body: Body) -> Response<Body> {
        let mut body = body.into_data_stream();
        let answer = self.answer(guests, &parts, &mut body).await;
        if parts.method == Method::POST {
            tokio::spawn(pass_over(body));
        }
        let answer = match answer.unwrap_or_else(|error| error_response(error).into()) {
            Answer::Whole(answer) => answer,
            Answer::Events(response) => return response,
        };
        let head = parts.method == Method::HEAD;
        let accept_encoding = request_header(&parts.headers, "accept-encoding");
        // Off the async threads, as an item can hold megabytes to compress.
        let send = move || send(answer, head, accept_encoding.as_deref());
        let sent = tokio::task::spawn_blocking(send).await;
        sent.unwrap_or_else(|_| status(StatusCode::INTERNAL_SERVER_ERROR))
    }

    /// The parameter that a route needs, which it looks for before the session.
    fn needed(self) -> Option<&'static str> {
        match self {
            Self::Render | Self::Item | Self::CommandOutput => Some("item"),
            Self::History => Some("cursor"),
            Self::Attachment => Some("id"),
            Self::Media => Some("path"),
            Self::Redeem | Self::Messages | Self::Stream | Self::Session => None,
        }
    }

    async fn answer(
        self,
        guests: &GuestShareService,
        parts: &Parts,
        body: &mut BodyDataStream,
    ) -> Answered {
        let needed = self.needed().map(|name| parameter(&parts.uri, name));
        if matches!(needed, Some(None)) {
            return Ok(bad_request());
        }
        let named = needed.flatten().unwrap_or_default();
        let share_id = parameter(&parts.uri, "share");
        let session = session_for(&parts.headers, share_id.as_deref());
        let head = parts.method == Method::HEAD;
        match self {
            Self::Redeem => redeem(guests, &parts.headers, body).await,
            Self::Messages => submit(guests, parts, &session, share_id.as_deref(), body).await,
            Self::Session => {
                guests.check(&session).await?;
                Ok(empty(204).into())
            }
            Self::Stream => {
                let events = guests.stream(&session).await?;
                let events = events.map(|event| event.to_string()).boxed();
                Ok(Answer::Events(event_stream(events, head)))
            }
            Self::CommandOutput => {
                let frames = guests.command_output(&session, &named).await?;
                let frames = frames.map(|frame| json!(frame).to_string()).boxed();
                Ok(Answer::Events(event_stream(frames, head)))
            }
            Self::Render => render(guests, &session, &named, head).await,
            Self::Item => Ok(json_body(&guests.item(&session, &named).await?)),
            Self::History => Ok(json_body(&guests.history(&session, &named).await?)),
            Self::Attachment => attachment(guests, &session, &named).await,
            Self::Media => {
                let media = guests.media(&session, &named).await?;
                let kind = vec![("content-type", media.mime_type.to_owned())];
                Ok(file(&media.path, kind).await)
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
