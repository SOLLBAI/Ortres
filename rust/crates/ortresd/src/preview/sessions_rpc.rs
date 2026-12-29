//! The preview sessions as clients reach them (`preview.open` and its neighbours,
//! `subscribePreviewEvents`), and `internal.preview.*`, with which Node's `PreviewManager` reaches
//! them (apps/server/src/ortresd/OrtresdPreviews.ts).
//!
//! `preview.reportProfiles` and `preview.clearProfile` are in `profiles_rpc`.
//!
//! ortresd alone holds the sessions. The browser that draws the server's tabs still runs in Node:
//! it follows the events, reports its pages' status here, and unloads a page before its session goes.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_protocol::server::ChunkStream;
use ortres_protocol::{Failure, Router};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::manager::{
    self, BeforeCloseGuard, PreviewAdjustInput, PreviewCloseInput, PreviewError,
    PreviewFileDownload, PreviewListInput, PreviewManager, PreviewNavStatus, PreviewOpenInput,
    PreviewReportStatusInput, PreviewResizeInput, PreviewRuntime, PreviewSessionSnapshot,
    PreviewViewportSetting,
};
use super::profiles_rpc;
use crate::mcp::preview_automation_broker;
use crate::methods::{HandBack, hand_back_because, is_untrimmed, require_scope};
use crate::node_calls::NodeCalls;

const CLIENT: &str = "preview.";
const CLIENT_UNARY: [(&str, &str); 6] = [
    ("preview.open", "preview:operate"),
    ("preview.resize", "preview:operate"),
    ("preview.adjust", "preview:operate"),
    ("preview.close", "preview:operate"),
    ("preview.list", "orchestration:read"),
    ("preview.reportStatus", "preview:operate"),
];
/// The contract has no failure for it, so it is a defect, whose text clients show.
const NEEDS_NODE: &str =
    "Browser tabs on the server need Node, and this Ortres server runs without it.";
const SUBSCRIBE_EVENTS: &str = "subscribePreviewEvents";
const SUBSCRIBE_EVENTS_SCOPE: &str = "orchestration:read";

const NODE: &str = "internal.preview.";
const NODE_UNARY: [&str; 10] = [
    "internal.preview.prepareOpen",
    "internal.preview.publishOpen",
    "internal.preview.resize",
    "internal.preview.adjust",
    "internal.preview.close",
    "internal.preview.list",
    "internal.preview.reportStatus",
    "internal.preview.markHeadless",
    "internal.preview.announce",
    "internal.preview.requestReveal",
];
const NODE_EVENTS: &str = "internal.preview.events";

/// Node's handlers from `registerBeforeClose`.
const BEFORE_CLOSE: &str = "previewBeforeClose";
/// Past the time a page has to unload (`PAGE_CLOSE_GRACE_MS` in ServerBrowser.ts).
const BEFORE_CLOSE_TIMEOUT: Duration = Duration::from_secs(10);

/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const URL_MAX_LENGTH: usize = 2_048;
const TAB_ID_MAX_LENGTH: usize = 128;
const TITLE_MAX_LENGTH: usize = 512;
const PROFILE_ID_MAX_LENGTH: usize = 64;
pub const VIEWPORT_DIMENSION: std::ops::RangeInclusive<i64> = 240..=3840;
pub const VIEWPORT_MAX_AREA: i64 = 3840 * 2160;
const ZOOM_LEVELS: [f64; 17] = [
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];
/// `PreviewViewportPresetId`.
pub const VIEWPORT_PRESET_IDS: [&str; 17] = [
    "iphone-se",
    "iphone-xr",
    "iphone-12-pro",
    "iphone-14-pro-max",
    "pixel-7",
    "samsung-galaxy-s8-plus",
    "samsung-galaxy-s20-ultra",
    "ipad-mini",
    "ipad-air",
    "ipad-pro",
    "surface-pro-7",
    "surface-duo",
    "galaxy-z-fold-5",
    "asus-zenbook-fold",
    "samsung-galaxy-a51-71",
    "nest-hub",
    "nest-hub-max",
];
/// What `StoredPreviewViewportPresetId` has besides.
const LEGACY_VIEWPORT_PRESET_IDS: [&str; 8] = [
    "desktop-1920x1080",
    "desktop-1440x900",
    "laptop-1366x768",
    "laptop-1280x800",
    "ipad-pro-11",
    "iphone-15-pro",
    "pixel-8",
    "galaxy-s24",
];

struct Sessions {
    manager: PreviewManager,
    _before_close: BeforeCloseGuard,
}

static SESSIONS: OnceLock<Sessions> = OnceLock::new();

/// Starts holding the sessions. `node` must be the calls of the internal listener.
pub fn start(node: &Arc<NodeCalls>) {
    SESSIONS.get_or_init(|| {
        let manager = manager::make();
        let before_close = ask_node_before_close(&manager, Arc::clone(node));
        Sessions {
            manager,
            _before_close: before_close,
        }
    });
}

/// The sessions, once this process holds them.
pub fn manager() -> Option<PreviewManager> {
    SESSIONS.get().map(|sessions| sessions.manager.clone())
}

fn sessions() -> Result<PreviewManager, Failure> {
    manager().ok_or_else(|| hand_back_because(HandBack::Gate))
}

fn ask_node_before_close(manager: &PreviewManager, node: Arc<NodeCalls>) -> BeforeCloseGuard {
    manager.register_before_close(move |snapshots| {
        let node = Arc::clone(&node);
        async move {
            if snapshots.is_empty() {
                return;
            }
            let payload = json!({ "snapshots": snapshots });
            let asked = node.call(BEFORE_CLOSE, payload, BEFORE_CLOSE_TIMEOUT).await;
            if let Err(error) = asked {
                tracing::warn!(?error, "preview tabs closed before their pages unloaded");
            }
        }
        .boxed()
    })
}

/// A call as the contract's schema decodes it.
#[allow(clippy::large_enum_variant)]
enum Call {
    Open(PreviewOpenInput),
    PrepareOpen(PreviewOpenInput),
    PublishOpen(PreviewSessionSnapshot),
    ReportStatus(PreviewReportStatusInput),
    MarkHeadless {
        thread_id: String,
        tab_id: String,
    },
    Announce {
        thread_id: String,
        tab_id: String,
    },
    RequestReveal {
        thread_id: String,
        tab_id: String,
        force: bool,
    },
    Resize(PreviewResizeInput),
    Adjust(PreviewAdjustInput),
    Close(PreviewCloseInput),
    List(PreviewListInput),
}

/// A `TrimmedNonEmptyString` that is trimmed already.
fn text(value: &Value, max_length: usize) -> Option<String> {
    let text = value.as_str()?;
    let kept = !text.is_empty() && is_untrimmed(text) && text.encode_utf16().count() <= max_length;
    kept.then(|| text.to_owned())
}

fn thread_id(payload: &Value) -> Option<String> {
    text(payload.get("threadId")?, usize::MAX)
}

fn tab_id(payload: &Value) -> Option<String> {
    text(payload.get("tabId")?, TAB_ID_MAX_LENGTH)
}

/// `Some(None)` when the key is left out.
fn optional<T>(
    payload: &Value,
    key: &str,
    read: impl FnOnce(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match payload.get(key) {
        None => Some(None),
        Some(value) => read(value).map(Some),
    }
}

/// One of an enum's names.
fn literal<T: DeserializeOwned>(value: &Value) -> Option<T> {
    value.as_str()?;
    serde_json::from_value(value.clone()).ok()
}

fn profile_id(value: &Value) -> Option<String> {
    text(value, PROFILE_ID_MAX_LENGTH).filter(|id| !id.contains(char::is_control))
}

fn zoom_factor(value: &Value) -> Option<f64> {
    value.as_f64().filter(|zoom| ZOOM_LEVELS.contains(zoom))
}

fn viewport(value: &Value) -> Option<PreviewViewportSetting> {
    let dimension = |key: &str| {
        let dimension = value.get(key)?.as_i64()?;
        VIEWPORT_DIMENSION.contains(&dimension).then_some(dimension)
    };
    let tag = value.get("_tag")?.as_str()?;
    if tag == "fill" {
        return Some(PreviewViewportSetting::Fill);
    }
    let (width, height) = (dimension("width")?, dimension("height")?);
    if width * height > VIEWPORT_MAX_AREA {
        return None;
    }
    match tag {
        "freeform" => Some(PreviewViewportSetting::Freeform { width, height }),
        "preset" => {
            let preset_id = value.get("presetId")?.as_str()?;
            let known = VIEWPORT_PRESET_IDS.contains(&preset_id)
                || LEGACY_VIEWPORT_PRESET_IDS.contains(&preset_id);
            known.then(|| PreviewViewportSetting::Preset {
                width,
                height,
                preset_id: preset_id.to_owned(),
            })
        }
        _ => None,
    }
}

fn nav_status(value: &Value) -> Option<PreviewNavStatus> {
    let tag = value.get("_tag")?.as_str()?;
    if tag == "Idle" {
        return Some(PreviewNavStatus::Idle);
    }
    let string = |value: &Value, key: &str| value.get(key)?.as_str().map(str::to_owned);
    let url = text(value.get("url")?, URL_MAX_LENGTH)?;
    let title =
        string(value, "title").filter(|title| title.encode_utf16().count() <= TITLE_MAX_LENGTH)?;
    match tag {
        "Loading" => Some(PreviewNavStatus::Loading { url, title }),
        "Success" => Some(PreviewNavStatus::Success { url, title }),
        "LoadFailed" => Some(PreviewNavStatus::LoadFailed {
            url,
            title,
            code: value
                .get("code")?
                .as_i64()
                .filter(|code| (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(code))?,
            description: string(value, "description")?,
            download: optional(value, "download", |download| {
                Some(PreviewFileDownload {
                    id: string(download, "id")?,
                    file_name: string(download, "fileName")?,
                })
            })?,
        }),
        _ => None,
    }
}

fn open_input(payload: &Value, by_node: bool) -> Option<PreviewOpenInput> {
    let owner = |value: &Value| value.as_str().map(str::to_owned);
    Some(PreviewOpenInput {
        thread_id: thread_id(payload)?,
        url: optional(payload, "url", |url| text(url, URL_MAX_LENGTH))?,
        viewport: optional(payload, "viewport", viewport)?,
        profile_id: optional(payload, "profileId", profile_id)?,
        runtime: optional(payload, "runtime", literal)?,
        color_scheme: optional(payload, "colorScheme", literal)?,
        zoom_factor: optional(payload, "zoomFactor", zoom_factor)?,
        reveal: optional(payload, "reveal", Value::as_bool)?,
        // The contract does not have it, so a client that sends it is not heard.
        automation_owner: if by_node {
            optional(payload, "automationOwner", owner)?
        } else {
            None
        },
        before_publish: None,
    })
}

fn report_status_input(payload: &Value, by_node: bool) -> Option<PreviewReportStatusInput> {
    Some(PreviewReportStatusInput {
        thread_id: thread_id(payload)?,
        tab_id: tab_id(payload)?,
        nav_status: nav_status(payload.get("navStatus")?)?,
        can_go_back: payload.get("canGoBack")?.as_bool()?,
        can_go_forward: payload.get("canGoForward")?.as_bool()?,
        // As above: only the server's own browser speaks for its tabs.
        server_controlled: if by_node {
            optional(payload, "serverControlled", Value::as_bool)?
        } else {
            None
        },
    })
}

/// `None` for a method or an input that Node has to refuse or rewrite.
fn read(tag: &str, payload: &Value) -> Option<Call> {
    let (method, by_node) = match tag.strip_prefix(NODE) {
        Some(method) => (method, true),
        None => (tag.strip_prefix(CLIENT)?, false),
    };
    Some(match (method, by_node) {
        ("open", false) => Call::Open(open_input(payload, by_node)?),
        ("prepareOpen", true) => Call::PrepareOpen(open_input(payload, by_node)?),
        ("publishOpen", true) => {
            Call::PublishOpen(serde_json::from_value(payload.get("snapshot")?.clone()).ok()?)
        }
        ("markHeadless", true) => Call::MarkHeadless {
            thread_id: thread_id(payload)?,
            tab_id: tab_id(payload)?,
        },
        ("announce", true) => Call::Announce {
            thread_id: thread_id(payload)?,
            tab_id: tab_id(payload)?,
        },
        ("requestReveal", true) => Call::RequestReveal {
            thread_id: thread_id(payload)?,
            tab_id: tab_id(payload)?,
            force: payload.get("force")?.as_bool()?,
        },
        ("reportStatus", _) => Call::ReportStatus(report_status_input(payload, by_node)?),
        ("resize", _) => Call::Resize(PreviewResizeInput {
            thread_id: thread_id(payload)?,
            tab_id: tab_id(payload)?,
            viewport: viewport(payload.get("viewport")?)?,
        }),
        ("adjust", _) => Call::Adjust(PreviewAdjustInput {
            thread_id: thread_id(payload)?,
            tab_id: tab_id(payload)?,
            color_scheme: optional(payload, "colorScheme", literal)?,
            zoom_factor: optional(payload, "zoomFactor", zoom_factor)?,
            hard_reload: optional(payload, "hardReload", Value::as_bool)?,
            clear: optional(payload, "clear", literal)?,
        }),
        ("close", _) => Call::Close(PreviewCloseInput {
            thread_id: thread_id(payload)?,
            tab_id: optional(payload, "tabId", |id| text(id, TAB_ID_MAX_LENGTH))?,
        }),
        ("list", _) => Call::List(PreviewListInput {
            thread_id: thread_id(payload)?,
        }),
        _ => return None,
    })
}

/// Whether ortresd answers this client method.
pub fn handles(tag: &str) -> bool {
    tag == SUBSCRIBE_EVENTS
        || profiles_rpc::handles(tag)
        || CLIENT_UNARY.iter().any(|(method, _)| *method == tag)
}

/// Node answers what this refuses, and reaches the same sessions for it.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    if tag == SUBSCRIBE_EVENTS {
        return payload.is_object();
    }
    if profiles_rpc::handles(tag) {
        return profiles_rpc::is_valid_input(tag, payload);
    }
    handles(tag) && read(tag, payload).is_some()
}

fn encode(value: impl Serialize) -> Result<Value, Failure> {
    serde_json::to_value(value).map_err(|error| Failure::Die(json!(error.to_string())))
}

fn failure(error: PreviewError) -> Failure {
    let mut encoded = match encode(&error) {
        Ok(encoded) => encoded,
        Err(failure) => return failure,
    };
    if let PreviewError::PreviewInvalidUrlError { cause, .. } = &error {
        // The `PreviewUrlNormalizationError` that Node keeps as the cause words it alike.
        let mut normalization = json!({
            "name": "PreviewUrlNormalizationError",
            "message": error.to_string(),
        });
        if cause.is_some() {
            normalization["cause"] = json!({ "name": "TypeError", "message": "Invalid URL" });
        }
        encoded["cause"] = normalization;
    }
    Failure::Fail(encoded)
}

async fn answer(manager: PreviewManager, tag: &str, payload: &Value) -> Result<Value, Failure> {
    let request = read(tag, payload)
        .ok_or_else(|| Failure::Die(json!(format!("Invalid payload for {tag}"))))?;
    let done = |changed: Result<(), PreviewError>| changed.map(|()| Value::Null).map_err(failure);
    match request {
        Call::Open(input) => encode(manager.open(input).map_err(failure)?),
        Call::PrepareOpen(input) => encode(manager.prepare_open(input).map_err(failure)?),
        Call::PublishOpen(snapshot) => {
            manager.publish_open(&snapshot, None);
            Ok(Value::Null)
        }
        Call::ReportStatus(input) => done(manager.report_status(input)),
        Call::MarkHeadless { thread_id, tab_id } => {
            done(manager.mark_headless(&thread_id, &tab_id))
        }
        Call::Announce { thread_id, tab_id } => done(manager.announce(&thread_id, &tab_id)),
        Call::RequestReveal {
            thread_id,
            tab_id,
            force,
        } => done(manager.request_reveal(&thread_id, &tab_id, force)),
        Call::Resize(input) => encode(manager.resize(input).map_err(failure)?),
        Call::Adjust(input) => encode(manager.adjust(input).map_err(failure)?),
        Call::Close(input) => {
            manager.close(input).await;
            Ok(Value::Null)
        }
        Call::List(input) => encode(manager.list(input)),
    }
}

/// Subscribed once this returns.
fn events(manager: &PreviewManager) -> ChunkStream {
    stream::unfold(manager.queue_events(), |mut events| async move {
        let event = events.recv().await?;
        Some((encode(event).map(|event| vec![event]), events))
    })
    .boxed()
}

fn failed(failure: Failure) -> ChunkStream {
    stream::once(async { Err(failure) }).boxed()
}

/// A tab that a desktop app draws itself needs no browser here.
fn needs_server_browser(tag: &str, payload: &Value) -> bool {
    let runtime = match read(tag, payload) {
        Some(Call::Open(input)) => input.runtime,
        _ => None,
    };
    runtime == Some(PreviewRuntime::Server)
}

fn client_routes_with(
    mut router: Router,
    scopes: &Arc<Vec<String>>,
    without_node: bool,
    sessions: impl Fn() -> Result<PreviewManager, Failure> + Clone + Send + Sync + 'static,
) -> Router {
    for (tag, scope) in CLIENT_UNARY {
        let (scopes, sessions) = (scopes.clone(), sessions.clone());
        router = router.unary(tag, move |payload, _| {
            let allowed = require_scope(&scopes, scope).and_then(|()| {
                if without_node && needs_server_browser(tag, &payload) {
                    return Err(Failure::Die(json!(NEEDS_NODE)));
                }
                sessions()
            });
            async move { answer(allowed?, tag, &payload).await }.boxed()
        });
    }
    let scopes = scopes.clone();
    router.stream(SUBSCRIBE_EVENTS, move |_, _| {
        match require_scope(&scopes, SUBSCRIBE_EVENTS_SCOPE).and_then(|()| sessions()) {
            Ok(manager) => events(&manager),
            Err(failure) => failed(failure),
        }
    })
}

/// The methods of one client connection, for a session with `scopes`.
pub fn client_routes(router: Router, scopes: &Arc<Vec<String>>, node: &Arc<NodeCalls>) -> Router {
    let router = client_routes_with(router, scopes, node.answers_here(), sessions);
    profiles_rpc::client_routes(router, scopes, Arc::clone(node))
}

fn node_routes_with(
    mut router: Router,
    sessions: impl Fn() -> Result<PreviewManager, Failure> + Clone + Send + Sync + 'static,
) -> Router {
    for tag in NODE_UNARY {
        let sessions = sessions.clone();
        router = router.unary(tag, move |payload, _| {
            let sessions = sessions();
            async move { answer(sessions?, tag, &payload).await }.boxed()
        });
    }
    // `null` once subscribed, then the events.
    router.stream(NODE_EVENTS, move |_, _| match sessions() {
        Ok(manager) => {
            let events = events(&manager);
            stream::once(async { Ok(vec![Value::Null]) })
                .chain(events)
                .boxed()
        }
        Err(failure) => failed(failure),
    })
}

/// The internal methods of Node's `PreviewManager` and of what is built on it.
pub fn node_routes(router: Router) -> Router {
    let router = profiles_rpc::node_routes(node_routes_with(router, sessions));
    preview_automation_broker::rpc::node_routes(router)
}

#[cfg(test)]
#[path = "sessions_rpc_tests.rs"]
mod tests;
