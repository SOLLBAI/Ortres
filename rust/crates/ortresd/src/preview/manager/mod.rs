#![allow(
    dead_code,
    clippy::enum_variant_names,
    clippy::result_large_err,
    clippy::type_complexity,
    clippy::large_enum_variant
)]

//! Port of `apps/server/src/preview/Manager.ts` lines 1–513.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use futures::Stream;
use futures::future::BoxFuture;
use indexmap::IndexMap;
use ortres_shared::preview::{
    is_preview_url_normalization_error, new_preview_tab_id, normalize_preview_url,
};
use serde::{Deserialize, Serialize, Serializer};
use tokio::sync::{broadcast, mpsc};

/// `PreviewSessionState`.
#[derive(Debug, Clone, PartialEq)]
struct PreviewSessionState {
    thread_id: String,
    tab_id: String,
    snapshot: PreviewSessionSnapshot,
}

/// `ManagerState`.
#[derive(Debug, Clone)]
struct ManagerState {
    sessions: IndexMap<String, PreviewSessionState>,
    revision: u64,
}

/// `initialState`.
fn initial_state() -> ManagerState {
    ManagerState {
        sessions: IndexMap::new(),
        revision: 0,
    }
}

/// `PreviewEventDraft`: an event before `revision` and `serverEpoch` are attached.
#[derive(Debug, Clone, PartialEq)]
enum PreviewEventDraft {
    Opened {
        thread_id: String,
        tab_id: String,
        created_at: String,
        snapshot: PreviewSessionSnapshot,
    },
    Navigated {
        thread_id: String,
        tab_id: String,
        created_at: String,
        snapshot: PreviewSessionSnapshot,
    },
    Resized {
        thread_id: String,
        tab_id: String,
        created_at: String,
        snapshot: PreviewSessionSnapshot,
        request: Option<PreviewResizeRequest>,
    },
    Failed {
        thread_id: String,
        tab_id: String,
        created_at: String,
        url: String,
        title: String,
        code: i64,
        description: String,
        download: Option<PreviewFileDownload>,
    },
}

impl PreviewEventDraft {
    fn with_revision_and_epoch(self, revision: u64, server_epoch: &str) -> PreviewEvent {
        let server_epoch = server_epoch.to_string();
        match self {
            Self::Opened {
                thread_id,
                tab_id,
                created_at,
                snapshot,
            } => PreviewEvent::Opened {
                thread_id,
                tab_id,
                created_at,
                server_epoch,
                revision,
                snapshot,
            },
            Self::Navigated {
                thread_id,
                tab_id,
                created_at,
                snapshot,
            } => PreviewEvent::Navigated {
                thread_id,
                tab_id,
                created_at,
                server_epoch,
                revision,
                snapshot,
            },
            Self::Resized {
                thread_id,
                tab_id,
                created_at,
                snapshot,
                request,
            } => PreviewEvent::Resized {
                thread_id,
                tab_id,
                created_at,
                server_epoch,
                revision,
                snapshot,
                request,
            },
            Self::Failed {
                thread_id,
                tab_id,
                created_at,
                url,
                title,
                code,
                description,
                download,
            } => PreviewEvent::Failed {
                thread_id,
                tab_id,
                created_at,
                server_epoch,
                revision,
                url,
                title,
                code,
                description,
                download,
            },
        }
    }
}

/// `compositeKey`.
fn composite_key(thread_id: &str, tab_id: &str) -> String {
    format!("{thread_id}\u{0}{tab_id}")
}

/// `sessionsForThread`.
fn sessions_for_thread(state: &ManagerState, thread_id: &str) -> Vec<PreviewSessionState> {
    let mut out: Vec<PreviewSessionState> = Vec::new();
    for session in state.sessions.values() {
        if session.thread_id == thread_id {
            out.push(session.clone());
        }
    }
    out
}

/// `normalizeUrl`.
fn normalize_url(raw_url: &str) -> Result<String, PreviewError> {
    match normalize_preview_url(raw_url) {
        Ok(url) => Ok(url),
        Err(cause) => {
            if is_preview_url_normalization_error(&cause) {
                Err(PreviewError::PreviewInvalidUrlError {
                    input_length: cause.input_length,
                    reason: PreviewInvalidUrlReason::from_reason(cause.reason),
                    protocol: cause.protocol,
                    cause: cause.cause,
                })
            } else {
                Err(PreviewError::PreviewInvalidUrlError {
                    input_length: raw_url.encode_utf16().count(),
                    reason: PreviewInvalidUrlReason::Unexpected,
                    protocol: None,
                    cause: None,
                })
            }
        }
    }
}

/// `currentIsoTimestamp`.
fn current_iso_timestamp() -> String {
    crate::iso::format(jiff::Timestamp::now().as_millisecond() as f64).unwrap_or_default()
}

/// `PreviewSessionSnapshot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSessionSnapshot {
    pub thread_id: String,
    pub tab_id: String,
    pub nav_status: PreviewNavStatus,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport: Option<PreviewViewportSetting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_scheme: Option<PreviewAppearancePreference>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_zoom_factor"
    )]
    pub zoom_factor: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<PreviewRuntime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headless: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automation_owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reveal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reveal_request: Option<PreviewRevealRequest>,
    pub updated_at: String,
}

/// As JavaScript writes it: `1`, not `1.0`.
fn serialize_zoom_factor<S: Serializer>(
    zoom_factor: &Option<f64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match zoom_factor {
        Some(zoom) if zoom.fract() == 0.0 => serializer.serialize_i64(*zoom as i64),
        zoom => zoom.serialize(serializer),
    }
}

/// `PreviewNavStatus`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum PreviewNavStatus {
    Idle,
    Loading {
        url: String,
        title: String,
    },
    Success {
        url: String,
        title: String,
    },
    LoadFailed {
        url: String,
        title: String,
        code: i64,
        description: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        download: Option<PreviewFileDownload>,
    },
}

/// `PreviewFileDownload`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewFileDownload {
    pub id: String,
    pub file_name: String,
}

/// `PreviewViewportSetting`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag")]
pub enum PreviewViewportSetting {
    #[serde(rename = "fill")]
    Fill,
    #[serde(rename = "freeform")]
    Freeform { width: i64, height: i64 },
    #[serde(rename = "preset")]
    Preset {
        width: i64,
        height: i64,
        #[serde(rename = "presetId")]
        preset_id: String,
    },
}

/// `FILL_PREVIEW_VIEWPORT`.
const FILL_PREVIEW_VIEWPORT: PreviewViewportSetting = PreviewViewportSetting::Fill;

/// `PreviewRuntime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewRuntime {
    Desktop,
    Server,
}

/// `PreviewAppearancePreference`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewAppearancePreference {
    System,
    Light,
    Dark,
}

/// `PreviewSessionSnapshot["revealRequest"]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewRevealRequest {
    pub id: String,
    pub force: bool,
}

/// `PreviewEvent`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum PreviewEvent {
    Opened {
        thread_id: String,
        tab_id: String,
        created_at: String,
        server_epoch: String,
        revision: u64,
        snapshot: PreviewSessionSnapshot,
    },
    Navigated {
        thread_id: String,
        tab_id: String,
        created_at: String,
        server_epoch: String,
        revision: u64,
        snapshot: PreviewSessionSnapshot,
    },
    Resized {
        thread_id: String,
        tab_id: String,
        created_at: String,
        server_epoch: String,
        revision: u64,
        snapshot: PreviewSessionSnapshot,
        #[serde(skip_serializing_if = "Option::is_none")]
        request: Option<PreviewResizeRequest>,
    },
    Failed {
        thread_id: String,
        tab_id: String,
        created_at: String,
        server_epoch: String,
        revision: u64,
        url: String,
        title: String,
        code: i64,
        description: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        download: Option<PreviewFileDownload>,
    },
    Closed {
        thread_id: String,
        tab_id: String,
        created_at: String,
        server_epoch: String,
        revision: u64,
    },
}

/// `PreviewResizedEvent["request"]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewResizeRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hard_reload: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clear: Option<PreviewAdjustClear>,
}

/// `PreviewAdjustInput["clear"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewAdjustClear {
    Cookies,
    Cache,
}

/// `PreviewInvalidUrlError["reason"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PreviewInvalidUrlReason {
    Empty,
    Parse,
    UnsupportedProtocol,
    Unexpected,
}

impl PreviewInvalidUrlReason {
    fn from_reason(reason: &str) -> Self {
        match reason {
            "empty" => Self::Empty,
            "parse" => Self::Parse,
            "unsupported-protocol" => Self::UnsupportedProtocol,
            _ => Self::Unexpected,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Empty => "empty",
            Self::Parse => "parse",
            Self::UnsupportedProtocol => "unsupported-protocol",
            Self::Unexpected => "unexpected",
        }
    }
}

/// `PreviewError`: `PreviewSessionLookupError | PreviewInvalidUrlError | PreviewControlRequiredError`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "_tag", rename_all_fields = "camelCase")]
pub enum PreviewError {
    PreviewSessionLookupError {
        thread_id: String,
        tab_id: String,
    },
    PreviewInvalidUrlError {
        input_length: usize,
        reason: PreviewInvalidUrlReason,
        #[serde(skip_serializing_if = "Option::is_none")]
        protocol: Option<String>,
        cause: Option<String>,
    },
    PreviewControlRequiredError {
        tab_id: String,
    },
}

impl fmt::Display for PreviewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PreviewSessionLookupError { thread_id, tab_id } => {
                write!(
                    formatter,
                    "Unknown preview session: thread={thread_id}, tab={tab_id}"
                )
            }
            Self::PreviewInvalidUrlError {
                input_length,
                reason,
                protocol,
                ..
            } => {
                let protocol = match protocol {
                    Some(protocol) => format!(": {protocol}"),
                    None => String::new(),
                };
                write!(
                    formatter,
                    "Invalid preview URL ({}{protocol}; input length {input_length}). Use an http(s) URL or a schemeless host such as localhost:5173. With preview_open, omit url when creating a new tab to open a blank tab.",
                    reason.as_str()
                )
            }
            Self::PreviewControlRequiredError { .. } => formatter
                .write_str("Take control of the server browser and use its viewer controls."),
        }
    }
}

impl std::error::Error for PreviewError {}

/// `PreviewOpenInput` plus the extra `automationOwner` and `beforePublish` fields `open` accepts.
pub struct PreviewOpenInput {
    pub thread_id: String,
    pub url: Option<String>,
    pub viewport: Option<PreviewViewportSetting>,
    pub profile_id: Option<String>,
    pub runtime: Option<PreviewRuntime>,
    pub color_scheme: Option<PreviewAppearancePreference>,
    pub zoom_factor: Option<f64>,
    pub reveal: Option<bool>,
    pub automation_owner: Option<String>,
    /// Runs before the `opened` event publishes, so subscribers find state keyed by the tab.
    pub before_publish: Option<Box<dyn Fn(&PreviewSessionSnapshot) + Send + Sync>>,
}

/// `PreviewReportStatusInput` plus the extra `serverControlled` field `reportStatus` accepts.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewReportStatusInput {
    pub thread_id: String,
    pub tab_id: String,
    pub nav_status: PreviewNavStatus,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub server_controlled: Option<bool>,
}

/// `PreviewResizeInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewResizeInput {
    pub thread_id: String,
    pub tab_id: String,
    pub viewport: PreviewViewportSetting,
}

/// `PreviewAdjustInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewAdjustInput {
    pub thread_id: String,
    pub tab_id: String,
    pub color_scheme: Option<PreviewAppearancePreference>,
    pub zoom_factor: Option<f64>,
    pub hard_reload: Option<bool>,
    pub clear: Option<PreviewAdjustClear>,
}

/// `PreviewCloseInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewCloseInput {
    pub thread_id: String,
    pub tab_id: Option<String>,
}

/// `PreviewListInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewListInput {
    pub thread_id: String,
}

/// `PreviewListResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewListResult {
    pub sessions: Vec<PreviewSessionSnapshot>,
    pub server_epoch: String,
    pub revision: u64,
}

/// `mutateExistingSession` mutation result `{ next, emit, result }`.
struct Mutation<R> {
    next: PreviewSessionState,
    emit: Option<PreviewEventDraft>,
    result: R,
}

/// `close` waits for the returned future before it removes the sessions.
type BeforeCloseHandler =
    Arc<dyn Fn(Vec<PreviewSessionSnapshot>) -> BoxFuture<'static, ()> + Send + Sync>;

struct BeforeCloseHandlers {
    handlers: IndexMap<u64, BeforeCloseHandler>,
    next_id: u64,
}

struct Inner {
    server_epoch: String,
    state: Mutex<ManagerState>,
    events_pub_sub: broadcast::Sender<Arc<PreviewEvent>>,
    event_queues: Mutex<Vec<mpsc::UnboundedSender<PreviewEvent>>>,
    before_close: Mutex<BeforeCloseHandlers>,
}

/// `PreviewManager`. Clones share the same sessions, revisions, and event stream.
#[derive(Clone)]
pub struct PreviewManager {
    inner: Arc<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `registerBeforeClose` scope release: dropping the guard removes the handler.
pub struct BeforeCloseGuard {
    inner: Weak<Inner>,
    id: u64,
}

impl Drop for BeforeCloseGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            lock(&inner.before_close).handlers.shift_remove(&self.id);
        }
    }
}

/// `make`.
pub fn make() -> PreviewManager {
    let (events_pub_sub, _) = broadcast::channel(1024);
    PreviewManager {
        inner: Arc::new(Inner {
            server_epoch: uuid::Uuid::new_v4().to_string(),
            state: Mutex::new(initial_state()),
            events_pub_sub,
            event_queues: Mutex::default(),
            before_close: Mutex::new(BeforeCloseHandlers {
                handlers: IndexMap::new(),
                next_id: 0,
            }),
        }),
    }
}

/// `layer`.
pub fn layer() -> PreviewManager {
    make()
}

impl PreviewManager {
    /// Called with the state locked, so that events keep the order of their revisions.
    fn publish(&self, event: PreviewEvent) {
        lock(&self.inner.event_queues).retain(|queue| queue.send(event.clone()).is_ok());
        let _ = self.inner.events_pub_sub.send(Arc::new(event));
    }

    /// `registerBeforeClose`: the handler runs until the returned guard is dropped.
    pub fn register_before_close(
        &self,
        handler: impl Fn(Vec<PreviewSessionSnapshot>) -> BoxFuture<'static, ()> + Send + Sync + 'static,
    ) -> BeforeCloseGuard {
        let id = {
            let mut before_close = lock(&self.inner.before_close);
            let id = before_close.next_id;
            before_close.next_id += 1;
            before_close.handlers.insert(id, Arc::new(handler));
            id
        };
        BeforeCloseGuard {
            inner: Arc::downgrade(&self.inner),
            id,
        }
    }

    /// `mutateExistingSession`: publishes inside the lock to preserve state-transition order.
    fn mutate_existing_session<R>(
        &self,
        thread_id: &str,
        tab_id: &str,
        mutator: impl FnOnce(&PreviewSessionState) -> Result<Mutation<R>, PreviewError>,
    ) -> Result<R, PreviewError> {
        let mut state = lock(&self.inner.state);
        let key = composite_key(thread_id, tab_id);
        let Some(session) = state.sessions.get(&key).cloned() else {
            return Err(PreviewError::PreviewSessionLookupError {
                thread_id: thread_id.to_string(),
                tab_id: tab_id.to_string(),
            });
        };
        let mutation = mutator(&session)?;
        let revision = if mutation.emit.is_some() {
            state.revision + 1
        } else {
            state.revision
        };
        if let Some(emit) = mutation.emit {
            self.publish(emit.with_revision_and_epoch(revision, &self.inner.server_epoch));
        }
        state.sessions.insert(key, mutation.next);
        state.revision = revision;
        Ok(mutation.result)
    }

    /// `open`.
    pub fn open(
        &self,
        mut input: PreviewOpenInput,
    ) -> Result<PreviewSessionSnapshot, PreviewError> {
        let before_publish = input.before_publish.take();
        let snapshot = self.prepare_open(input)?;
        self.publish_open(&snapshot, before_publish.as_deref());
        Ok(snapshot)
    }

    /// The session `open` would add. It exists only once `publish_open` has it.
    pub fn prepare_open(
        &self,
        input: PreviewOpenInput,
    ) -> Result<PreviewSessionSnapshot, PreviewError> {
        let PreviewOpenInput {
            thread_id,
            url,
            viewport,
            profile_id,
            runtime,
            color_scheme,
            zoom_factor,
            reveal,
            automation_owner,
            before_publish: _,
        } = input;
        // Persisted client surfaces must not bind to a different tab after a server restart.
        let tab_id = format!(
            "{}{}",
            new_preview_tab_id(),
            if runtime == Some(PreviewRuntime::Server) {
                format!("_{}", self.inner.server_epoch)
            } else {
                String::new()
            }
        );
        let updated_at = current_iso_timestamp();
        let nav_status = match url {
            Some(url) => PreviewNavStatus::Loading {
                url: normalize_url(&url)?,
                title: String::new(),
            },
            None => PreviewNavStatus::Idle,
        };
        Ok(PreviewSessionSnapshot {
            thread_id,
            tab_id,
            nav_status,
            can_go_back: false,
            can_go_forward: false,
            viewport: Some(viewport.unwrap_or(PreviewViewportSetting::Fill)),
            profile_id,
            runtime,
            color_scheme,
            zoom_factor,
            automation_owner: if runtime == Some(PreviewRuntime::Server) {
                automation_owner
            } else {
                None
            },
            reveal,
            headless: None,
            reveal_request: None,
            updated_at,
        })
    }

    /// Adds a prepared session. `before_publish` runs before its `opened` event.
    pub fn publish_open(
        &self,
        snapshot: &PreviewSessionSnapshot,
        before_publish: Option<&(dyn Fn(&PreviewSessionSnapshot) + Send + Sync)>,
    ) {
        let (thread_id, tab_id) = (snapshot.thread_id.clone(), snapshot.tab_id.clone());
        let mut state = lock(&self.inner.state);
        let revision = state.revision + 1;
        state.sessions.insert(
            composite_key(&thread_id, &tab_id),
            PreviewSessionState {
                thread_id: thread_id.clone(),
                tab_id: tab_id.clone(),
                snapshot: snapshot.clone(),
            },
        );
        if let Some(before_publish) = before_publish {
            before_publish(snapshot);
        }
        self.publish(PreviewEvent::Opened {
            thread_id,
            tab_id,
            created_at: snapshot.updated_at.clone(),
            server_epoch: self.inner.server_epoch.clone(),
            revision,
            snapshot: snapshot.clone(),
        });
        state.revision = revision;
    }

    /// `reportStatus`.
    pub fn report_status(&self, input: PreviewReportStatusInput) -> Result<(), PreviewError> {
        let PreviewReportStatusInput {
            thread_id,
            tab_id,
            nav_status,
            can_go_back,
            can_go_forward,
            server_controlled,
        } = input;
        self.mutate_existing_session(&thread_id, &tab_id, |session| {
            if session.snapshot.runtime == Some(PreviewRuntime::Server)
                && server_controlled != Some(true)
            {
                return Err(PreviewError::PreviewControlRequiredError {
                    tab_id: tab_id.clone(),
                });
            }
            let updated_at = current_iso_timestamp();
            let snapshot = PreviewSessionSnapshot {
                nav_status: nav_status.clone(),
                can_go_back,
                can_go_forward,
                viewport: Some(
                    session
                        .snapshot
                        .viewport
                        .clone()
                        .unwrap_or(PreviewViewportSetting::Fill),
                ),
                updated_at,
                ..session.snapshot.clone()
            };
            let emit = match &nav_status {
                PreviewNavStatus::LoadFailed {
                    url,
                    title,
                    code,
                    description,
                    download,
                } => PreviewEventDraft::Failed {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    created_at: snapshot.updated_at.clone(),
                    url: url.clone(),
                    title: title.clone(),
                    code: *code,
                    description: description.clone(),
                    download: download.clone(),
                },
                _ => PreviewEventDraft::Navigated {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    created_at: snapshot.updated_at.clone(),
                    snapshot: snapshot.clone(),
                },
            };
            Ok(Mutation {
                next: PreviewSessionState {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    snapshot: snapshot.clone(),
                },
                emit: Some(emit),
                result: (),
            })
        })
    }

    /// `markHeadless`.
    pub fn mark_headless(&self, thread_id: &str, tab_id: &str) -> Result<(), PreviewError> {
        self.mutate_existing_session(thread_id, tab_id, |session| {
            if session.snapshot.headless == Some(true) {
                return Ok(Mutation {
                    next: session.clone(),
                    emit: None,
                    result: (),
                });
            }
            let snapshot = PreviewSessionSnapshot {
                headless: Some(true),
                updated_at: current_iso_timestamp(),
                ..session.snapshot.clone()
            };
            Ok(Mutation {
                next: PreviewSessionState {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    snapshot: snapshot.clone(),
                },
                emit: Some(PreviewEventDraft::Resized {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    created_at: snapshot.updated_at.clone(),
                    snapshot: snapshot.clone(),
                    request: None,
                }),
                result: (),
            })
        })
    }

    /// `announce`.
    pub fn announce(&self, thread_id: &str, tab_id: &str) -> Result<(), PreviewError> {
        self.mutate_existing_session(thread_id, tab_id, |session| {
            Ok(Mutation {
                next: session.clone(),
                emit: Some(PreviewEventDraft::Resized {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    created_at: current_iso_timestamp(),
                    snapshot: session.snapshot.clone(),
                    request: None,
                }),
                result: (),
            })
        })
    }

    /// `resize`.
    pub fn resize(
        &self,
        input: PreviewResizeInput,
    ) -> Result<PreviewSessionSnapshot, PreviewError> {
        let PreviewResizeInput {
            thread_id,
            tab_id,
            viewport,
        } = input;
        self.mutate_existing_session(&thread_id, &tab_id, |session| {
            let updated_at = current_iso_timestamp();
            let snapshot = PreviewSessionSnapshot {
                viewport: Some(viewport.clone()),
                updated_at,
                ..session.snapshot.clone()
            };
            Ok(Mutation {
                next: PreviewSessionState {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    snapshot: snapshot.clone(),
                },
                emit: Some(PreviewEventDraft::Resized {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    created_at: snapshot.updated_at.clone(),
                    snapshot: snapshot.clone(),
                    request: None,
                }),
                result: snapshot.clone(),
            })
        })
    }

    /// `adjust`.
    pub fn adjust(
        &self,
        input: PreviewAdjustInput,
    ) -> Result<PreviewSessionSnapshot, PreviewError> {
        let PreviewAdjustInput {
            thread_id,
            tab_id,
            color_scheme,
            zoom_factor,
            hard_reload,
            clear,
        } = input;
        self.mutate_existing_session(&thread_id, &tab_id, |session| {
            let updated_at = current_iso_timestamp();
            let mut snapshot = PreviewSessionSnapshot {
                updated_at,
                ..session.snapshot.clone()
            };
            if let Some(color_scheme) = color_scheme {
                snapshot.color_scheme = Some(color_scheme);
            }
            if let Some(zoom_factor) = zoom_factor {
                snapshot.zoom_factor = Some(zoom_factor);
            }
            let hard_reload = hard_reload == Some(true);
            let request = if hard_reload || clear.is_some() {
                Some(PreviewResizeRequest {
                    hard_reload: hard_reload.then_some(true),
                    clear,
                })
            } else {
                None
            };
            Ok(Mutation {
                next: PreviewSessionState {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    snapshot: snapshot.clone(),
                },
                emit: Some(PreviewEventDraft::Resized {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    created_at: snapshot.updated_at.clone(),
                    snapshot: snapshot.clone(),
                    request,
                }),
                result: snapshot.clone(),
            })
        })
    }

    /// `close`.
    pub async fn close(&self, input: PreviewCloseInput) {
        let PreviewCloseInput { thread_id, tab_id } = input;
        // Unload runs outside the state lock; tabs opened meanwhile belong to a later close.
        let current = lock(&self.inner.state).clone();
        let targets = match tab_id {
            Some(tab_id) => current
                .sessions
                .get(&composite_key(&thread_id, &tab_id))
                .cloned()
                .into_iter()
                .collect(),
            None => sessions_for_thread(&current, &thread_id),
        };
        let handlers: Vec<BeforeCloseHandler> = {
            let before_close = lock(&self.inner.before_close);
            before_close.handlers.values().cloned().collect()
        };
        let snapshots: Vec<PreviewSessionSnapshot> = targets
            .iter()
            .map(|target| target.snapshot.clone())
            .collect();
        for handler in handlers {
            handler(snapshots.clone()).await;
        }
        let created_at = current_iso_timestamp();
        let mut state = lock(&self.inner.state);
        let mut events_to_emit: Vec<PreviewEvent> = Vec::new();
        let mut revision = state.revision;
        for target in &targets {
            if state
                .sessions
                .shift_remove(&composite_key(&target.thread_id, &target.tab_id))
                .is_none()
            {
                continue;
            }
            revision += 1;
            events_to_emit.push(PreviewEvent::Closed {
                thread_id: target.thread_id.clone(),
                tab_id: target.tab_id.clone(),
                created_at: created_at.clone(),
                server_epoch: self.inner.server_epoch.clone(),
                revision,
            });
        }
        if events_to_emit.is_empty() {
            return;
        }
        for event in events_to_emit {
            self.publish(event);
        }
        state.revision = revision;
    }

    /// `list`.
    pub fn list(&self, input: PreviewListInput) -> PreviewListResult {
        let state = lock(&self.inner.state);
        let mut sessions: Vec<PreviewSessionSnapshot> =
            sessions_for_thread(&state, &input.thread_id)
                .into_iter()
                .map(|session| session.snapshot)
                .collect();
        sessions.sort_by(|a, b| a.updated_at.cmp(&b.updated_at));
        PreviewListResult {
            sessions,
            server_epoch: self.inner.server_epoch.clone(),
            revision: state.revision,
        }
    }

    /// `requestReveal`.
    pub fn request_reveal(
        &self,
        thread_id: &str,
        tab_id: &str,
        force: bool,
    ) -> Result<(), PreviewError> {
        self.mutate_existing_session(thread_id, tab_id, |session| {
            let snapshot = PreviewSessionSnapshot {
                reveal: Some(true),
                reveal_request: Some(PreviewRevealRequest {
                    id: uuid::Uuid::new_v4().to_string(),
                    force,
                }),
                updated_at: current_iso_timestamp(),
                ..session.snapshot.clone()
            };
            Ok(Mutation {
                next: PreviewSessionState {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    snapshot: snapshot.clone(),
                },
                emit: Some(PreviewEventDraft::Navigated {
                    thread_id: session.thread_id.clone(),
                    tab_id: session.tab_id.clone(),
                    created_at: snapshot.updated_at.clone(),
                    snapshot: snapshot.clone(),
                }),
                result: (),
            })
        })
    }

    /// `events`: a stream of events published from subscription on.
    pub fn events(&self) -> impl Stream<Item = PreviewEvent> + Send + use<> {
        let receiver = self.inner.events_pub_sub.subscribe();
        futures::stream::unfold(receiver, |mut receiver| async move {
            loop {
                match receiver.recv().await {
                    Ok(event) => return Some((Arc::unwrap_or_clone(event), receiver)),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        })
    }

    /// `subscribeEvents` without a limit on the events that wait: a client that is slow to take
    /// them still gets every one, as from Node's unbounded `PubSub`.
    pub fn queue_events(&self) -> mpsc::UnboundedReceiver<PreviewEvent> {
        let (queue, events) = mpsc::unbounded_channel();
        lock(&self.inner.event_queues).push(queue);
        events
    }

    /// `subscribeEvents`: each receiver is one subscription; dropping it unsubscribes.
    pub fn subscribe_events(&self) -> PreviewEvents {
        PreviewEvents(self.inner.events_pub_sub.subscribe())
    }
}

/// A subscription of `subscribeEvents`. The channel holds its events behind an `Arc`, since it
/// has room for all of them from the start.
pub struct PreviewEvents(broadcast::Receiver<Arc<PreviewEvent>>);

impl PreviewEvents {
    pub async fn recv(&mut self) -> Result<PreviewEvent, broadcast::error::RecvError> {
        self.0.recv().await.map(Arc::unwrap_or_clone)
    }

    #[cfg(test)]
    pub fn try_recv(&mut self) -> Result<PreviewEvent, broadcast::error::TryRecvError> {
        self.0.try_recv().map(Arc::unwrap_or_clone)
    }

    /// The receiver itself, for who forwards the events without looking at them.
    pub fn into_receiver(self) -> broadcast::Receiver<Arc<PreviewEvent>> {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use pretty_assertions::assert_eq;

    use super::*;

    const DRAIN_LIMIT: usize = 100;
    static NEXT_THREAD_ID: AtomicU64 = AtomicU64::new(0);

    fn fresh_thread_id() -> String {
        let next = NEXT_THREAD_ID.fetch_add(1, Ordering::SeqCst) + 1;
        format!("thread-{next}")
    }

    fn drain(receiver: &mut PreviewEvents) -> Vec<PreviewEvent> {
        let mut events = Vec::new();
        while let Ok(event) = receiver.try_recv() {
            events.push(event);
            if events.len() >= DRAIN_LIMIT {
                break;
            }
        }
        events
    }

    fn open_input(thread_id: &str) -> PreviewOpenInput {
        PreviewOpenInput {
            thread_id: thread_id.to_string(),
            url: None,
            viewport: None,
            profile_id: None,
            runtime: None,
            color_scheme: None,
            zoom_factor: None,
            reveal: None,
            automation_owner: None,
            before_publish: None,
        }
    }

    fn status_input(
        thread_id: &str,
        tab_id: &str,
        nav_status: PreviewNavStatus,
        can_go_back: bool,
        can_go_forward: bool,
    ) -> PreviewReportStatusInput {
        PreviewReportStatusInput {
            thread_id: thread_id.to_string(),
            tab_id: tab_id.to_string(),
            nav_status,
            can_go_back,
            can_go_forward,
            server_controlled: None,
        }
    }

    fn event_type(event: &PreviewEvent) -> &'static str {
        match event {
            PreviewEvent::Opened { .. } => "opened",
            PreviewEvent::Navigated { .. } => "navigated",
            PreviewEvent::Resized { .. } => "resized",
            PreviewEvent::Failed { .. } => "failed",
            PreviewEvent::Closed { .. } => "closed",
        }
    }

    fn event_meta(event: &PreviewEvent) -> (&str, u64) {
        match event {
            PreviewEvent::Opened {
                server_epoch,
                revision,
                ..
            }
            | PreviewEvent::Navigated {
                server_epoch,
                revision,
                ..
            }
            | PreviewEvent::Resized {
                server_epoch,
                revision,
                ..
            }
            | PreviewEvent::Failed {
                server_epoch,
                revision,
                ..
            }
            | PreviewEvent::Closed {
                server_epoch,
                revision,
                ..
            } => (server_epoch, *revision),
        }
    }

    #[test]
    fn opens_a_session_and_emits_opened_with_normalized_url() -> Result<(), PreviewError> {
        let manager = make();
        let thread_id = fresh_thread_id();
        let mut events = manager.subscribe_events();

        let snapshot = manager.open(PreviewOpenInput {
            url: Some("localhost:5173".to_string()),
            ..open_input(&thread_id)
        })?;
        assert!(snapshot.tab_id.starts_with("tab_"));
        assert_eq!(
            snapshot.nav_status,
            PreviewNavStatus::Loading {
                url: "http://localhost:5173/".to_string(),
                title: String::new(),
            }
        );

        let events = drain(&mut events);
        assert_eq!(events.len(), 1);
        assert_eq!(event_type(&events[0]), "opened");
        if let PreviewEvent::Opened { tab_id, .. } = &events[0] {
            assert_eq!(tab_id, &snapshot.tab_id);
        }
        Ok(())
    }

    #[test]
    fn keeps_the_tabs_profile_across_status_reports() -> Result<(), PreviewError> {
        let manager = make();
        let thread_id = fresh_thread_id();

        let opened = manager.open(PreviewOpenInput {
            profile_id: Some("work".to_string()),
            ..open_input(&thread_id)
        })?;
        assert_eq!(opened.profile_id.as_deref(), Some("work"));

        manager.report_status(status_input(
            &thread_id,
            &opened.tab_id,
            PreviewNavStatus::Success {
                url: "http://localhost:5173/".to_string(),
                title: "Dev".to_string(),
            },
            true,
            false,
        ))?;
        let listed = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        let profile = listed
            .sessions
            .iter()
            .find(|session| session.tab_id == opened.tab_id)
            .and_then(|session| session.profile_id.as_deref());
        assert_eq!(profile, Some("work"));
        Ok(())
    }

    #[test]
    fn opens_a_server_tab_with_the_requested_zoom_and_appearance() -> Result<(), PreviewError> {
        let manager = make();
        let thread_id = fresh_thread_id();

        let opened = manager.open(PreviewOpenInput {
            runtime: Some(PreviewRuntime::Server),
            zoom_factor: Some(0.8),
            color_scheme: Some(PreviewAppearancePreference::Dark),
            ..open_input(&thread_id)
        })?;

        assert_eq!(opened.zoom_factor, Some(0.8));
        assert_eq!(opened.color_scheme, Some(PreviewAppearancePreference::Dark));
        Ok(())
    }

    #[test]
    fn reissues_presentation_requests_without_replaying_them_on_navigation()
    -> Result<(), PreviewError> {
        let manager = make();
        let thread_id = fresh_thread_id();
        let mut events = manager.subscribe_events();
        let opened = manager.open(PreviewOpenInput {
            runtime: Some(PreviewRuntime::Server),
            reveal: Some(false),
            ..open_input(&thread_id)
        })?;
        manager.request_reveal(&thread_id, &opened.tab_id, true)?;
        let listed = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        assert_eq!(listed.sessions.len(), 1);
        let first = listed.sessions[0].clone();
        assert_eq!(first.reveal, Some(true));
        assert_eq!(
            first.reveal_request.as_ref().map(|request| request.force),
            Some(true)
        );
        manager.report_status(PreviewReportStatusInput {
            server_controlled: Some(true),
            ..status_input(
                &thread_id,
                &opened.tab_id,
                PreviewNavStatus::Success {
                    url: "http://localhost:5173/".to_string(),
                    title: "Dev".to_string(),
                },
                false,
                false,
            )
        })?;
        let navigated = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        assert_eq!(navigated.sessions[0].reveal_request, first.reveal_request);
        manager.request_reveal(&thread_id, &opened.tab_id, false)?;
        let listed = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        let second = listed.sessions[0].clone();
        assert_ne!(
            second.reveal_request.as_ref().map(|request| &request.id),
            first.reveal_request.as_ref().map(|request| &request.id)
        );
        assert_eq!(
            second.reveal_request.as_ref().map(|request| request.force),
            Some(false)
        );
        let events = drain(&mut events);
        let last = events.last();
        assert_eq!(last.map(event_type), Some("navigated"));
        if let Some(PreviewEvent::Navigated { snapshot, .. }) = last {
            assert_eq!(snapshot.reveal_request, second.reveal_request);
        }
        Ok(())
    }

    #[test]
    fn orders_list_snapshots_and_events_with_one_monotonic_revision() -> Result<(), PreviewError> {
        let manager = make();
        let thread_id = fresh_thread_id();
        let mut events = manager.subscribe_events();
        let before = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });

        let opened = manager.open(PreviewOpenInput {
            url: Some("http://localhost:5173".to_string()),
            ..open_input(&thread_id)
        })?;
        manager.report_status(status_input(
            &thread_id,
            &opened.tab_id,
            PreviewNavStatus::Success {
                url: "http://localhost:5173/ready".to_string(),
                title: "Ready".to_string(),
            },
            true,
            false,
        ))?;

        let events = drain(&mut events);
        let listed = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        assert_eq!(events.len(), 2);
        assert_eq!(event_meta(&events[0]).0, listed.server_epoch.as_str());
        assert_eq!(event_meta(&events[1]).0, listed.server_epoch.as_str());
        assert!(event_meta(&events[0]).1 > before.revision);
        assert!(event_meta(&events[1]).1 > event_meta(&events[0]).1);
        assert_eq!(listed.revision, event_meta(&events[1]).1);
        assert_eq!(listed.sessions.len(), 1);
        Ok(())
    }

    #[test]
    fn resizes_a_tab_and_preserves_its_viewport_across_navigation_reports()
    -> Result<(), PreviewError> {
        let manager = make();
        let thread_id = fresh_thread_id();
        let mut events = manager.subscribe_events();
        let opened = manager.open(PreviewOpenInput {
            url: Some("http://localhost:5173".to_string()),
            ..open_input(&thread_id)
        })?;

        let resized = manager.resize(PreviewResizeInput {
            thread_id: thread_id.clone(),
            tab_id: opened.tab_id.clone(),
            viewport: PreviewViewportSetting::Freeform {
                width: 1024,
                height: 768,
            },
        })?;
        assert_eq!(
            resized.viewport,
            Some(PreviewViewportSetting::Freeform {
                width: 1024,
                height: 768,
            })
        );

        manager.report_status(status_input(
            &thread_id,
            &opened.tab_id,
            PreviewNavStatus::Success {
                url: "http://localhost:5173/resized".to_string(),
                title: "Resized".to_string(),
            },
            true,
            false,
        ))?;
        let listed = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        assert_eq!(listed.sessions[0].viewport, resized.viewport);

        let events = drain(&mut events);
        let types: Vec<&str> = events.iter().map(event_type).collect();
        assert_eq!(types, vec!["opened", "resized", "navigated"]);
        Ok(())
    }

    #[test]
    fn rejects_client_status_reports_for_server_tabs_without_changing_state_or_emitting_events()
    -> Result<(), PreviewError> {
        let manager = make();
        let thread_id = fresh_thread_id();
        let opened = manager.open(PreviewOpenInput {
            runtime: Some(PreviewRuntime::Server),
            reveal: Some(false),
            ..open_input(&thread_id)
        })?;
        let mut events = manager.subscribe_events();
        let before = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        let input = PreviewReportStatusInput {
            thread_id: thread_id.clone(),
            tab_id: opened.tab_id.clone(),
            nav_status: PreviewNavStatus::Success {
                url: "http://localhost:5173/changed".to_string(),
                title: "Changed".to_string(),
            },
            can_go_back: true,
            can_go_forward: true,
            server_controlled: None,
        };
        let rejected = manager.report_status(input.clone());
        assert!(matches!(
            rejected,
            Err(PreviewError::PreviewControlRequiredError { .. })
        ));
        assert_eq!(
            manager.list(PreviewListInput {
                thread_id: thread_id.clone(),
            }),
            before
        );
        assert_eq!(drain(&mut events), Vec::new());

        manager.report_status(PreviewReportStatusInput {
            server_controlled: Some(true),
            ..input.clone()
        })?;
        let listed = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        assert_eq!(listed.sessions[0].nav_status, input.nav_status);
        assert_eq!(listed.sessions[0].can_go_back, true);
        assert_eq!(listed.sessions[0].can_go_forward, true);
        let events = drain(&mut events);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            PreviewEvent::Navigated { snapshot, .. } if snapshot.nav_status == input.nav_status
        ));
        Ok(())
    }

    #[tokio::test]
    async fn gives_every_tab_in_a_batch_close_its_own_monotonic_revision()
    -> Result<(), PreviewError> {
        let manager = make();
        let thread_id = fresh_thread_id();
        manager.open(PreviewOpenInput {
            url: Some("http://localhost:5173".to_string()),
            ..open_input(&thread_id)
        })?;
        manager.open(PreviewOpenInput {
            url: Some("http://localhost:3000".to_string()),
            ..open_input(&thread_id)
        })?;
        let mut events = manager.subscribe_events();

        manager
            .close(PreviewCloseInput {
                thread_id: thread_id.clone(),
                tab_id: None,
            })
            .await;

        let events = drain(&mut events);
        let listed = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|event| event_type(event) == "closed"));
        assert!(event_meta(&events[1]).1 > event_meta(&events[0]).1);
        assert_eq!(listed.revision, event_meta(&events[1]).1);
        assert_eq!(listed.sessions.len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn close_with_explicit_tab_id_removes_only_that_tab() -> Result<(), PreviewError> {
        let manager = make();
        let thread_id = fresh_thread_id();
        let a = manager.open(PreviewOpenInput {
            url: Some("http://localhost:5173".to_string()),
            ..open_input(&thread_id)
        })?;
        let b = manager.open(PreviewOpenInput {
            url: Some("http://localhost:3000".to_string()),
            ..open_input(&thread_id)
        })?;

        manager
            .close(PreviewCloseInput {
                thread_id: thread_id.clone(),
                tab_id: Some(a.tab_id.clone()),
            })
            .await;

        let listed = manager.list(PreviewListInput {
            thread_id: thread_id.clone(),
        });
        let tab_ids: Vec<&str> = listed
            .sessions
            .iter()
            .map(|session| session.tab_id.as_str())
            .collect();
        assert_eq!(tab_ids, vec![b.tab_id.as_str()]);
        Ok(())
    }
}
