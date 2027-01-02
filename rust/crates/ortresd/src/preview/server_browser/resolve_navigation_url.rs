use std::sync::atomic::AtomicBool;

use serde_json::json;

use super::viewer_state::{
    FrameDelivery, Recording, blocking, cdp_error, js_number, page_error, push_bounded,
};
use super::*;
use crate::mcp::preview_automation_broker::{
    PreviewAutomationOperation as Operation, PreviewAutomationRequest,
};
use crate::preview::manager::{
    PreviewCloseInput, PreviewListInput, PreviewOpenInput, PreviewRuntime,
};
use crate::preview::server_browser_page::net_error_codes::parse_net_error;
use crate::preview::server_browser_page::to_operation_error;
use ortres_orchestration::attachment_claims::PENDING_ATTACHMENT_THREAD_SEGMENT;
use ortres_shared::preview::normalize_preview_url;

const RECORDER_FRAME: &str = "([data, width]) => globalThis.__t3Recorder.frame(data, width)";
const RECORDER_STOP: &str = "() => globalThis.__t3Recorder.stop()";
const RECORDER_DOWNLOAD: &str = "() => globalThis.__t3Recorder.download()";
const RECORDER_CHUNK: &str = "(chunkIndex) => globalThis.__t3Recorder.chunk(chunkIndex)";
const RECORDER_CURSOR: &str = "([px, py, click]) => globalThis.__t3Recorder?.cursor(px, py, click)";

const DIALOG_PENDING: &str =
    "A browser dialog is pending. Read preview_status and use preview_dialog first.";
const SESSION_MISSING: &str = "The agent session is missing. Reconnect the provider.";
const SEVERAL_TABS: &str = "Multiple tabs belong to this agent session. Pass a tabId from preview_open or preview_status tabs.";

/// `RECORDING_SCREENCAST`.
fn recording_screencast() -> Value {
    json!({ "format": "jpeg", "quality": RECORDING_SCREENCAST_QUALITY, "everyNthFrame": 1 })
}

pub(super) fn normalized_url(url: &str) -> Result<String, SharedError> {
    normalize_preview_url(url).map_err(|error| js_error(error.message()))
}

pub(super) fn resolve_navigation_url(input: &Value) -> Result<String, SharedError> {
    if let Some(url) = text(input, "url") {
        return normalized_url(url);
    }
    let target = input.get("target").unwrap_or(&Value::Null);
    if text(target, "kind") == Some("url") {
        return normalized_url(text(target, "url").unwrap_or_default());
    }
    let path = text(target, "path").unwrap_or_default();
    let separator = if path.is_empty() || path.starts_with('/') {
        ""
    } else {
        "/"
    };
    Ok(format!(
        "{}://localhost:{}{separator}{path}",
        text(target, "protocol").unwrap_or("http"),
        target.get("port").unwrap_or(&Value::Null),
    ))
}

pub(super) fn text<'a>(input: &'a Value, name: &str) -> Option<&'a str> {
    input.get(name).and_then(Value::as_str)
}

/// `/ERR_[A-Z_]+/`.
fn names_net_error(message: &str) -> bool {
    message.match_indices("ERR_").any(|(index, name)| {
        message[index + name.len()..]
            .starts_with(|next: char| next.is_ascii_uppercase() || next == '_')
    })
}

fn is_download_start(cause: &SharedError) -> bool {
    cause.to_string().contains("Download is starting")
}

impl Inner {
    /// A pending dialog also leaves the probe unanswered, but its script is waiting, not stuck.
    pub(super) async fn leave_busy_page(
        &self,
        tab: &ServerTab,
        cdp: &Arc<dyn BrowserCdpSession>,
        budget_ms: Option<f64>,
    ) -> Result<(), SharedError> {
        if tab.state().dialog.is_some() {
            return Ok(());
        }
        self.page_operations
            .stop_unresponsive_script(Arc::clone(cdp), budget_ms)
            .await
    }

    pub(super) async fn navigate(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        url: &str,
        readiness: &str,
        timeout: u64,
    ) -> Result<(), SharedError> {
        tab.state().pending_initial_request_url = None;
        let started_at = self.clock.performance_now();
        let remaining = || (timeout as f64 - (self.clock.performance_now() - started_at)).max(1.0);
        self.leave_busy_page(tab, &tab.cdp, Some(timeout as f64 / 2.0))
            .await?;
        let navigation = tab.page.goto(
            url,
            NavigationOptions {
                wait_until: "commit",
                timeout: remaining(),
            },
        );
        if readiness == "none" {
            // The navigation runs on by itself; the queue waits for it before the next action.
            tab.control.track(self.promise(
                async move {
                    let _ = navigation.await;
                },
                (),
            ));
            return Ok(());
        }
        let ready = async {
            navigation.await?;
            // Once the target commits, a stalled subresource only delays readiness; report the
            // loading tab.
            let state = if readiness == "domContentLoaded" {
                "domcontentloaded"
            } else {
                "load"
            };
            match tab.page.wait_for_load_state(state, Some(remaining())).await {
                Err(cause) if cause.name != "TimeoutError" => Err(cause),
                _ => Ok(()),
            }
        };
        if let Err(cause) = ready.await {
            if cause.message.contains("Download is starting") {
                return Err(operation_error(
                    "PreviewAutomationExecutionError",
                    format!(
                        "{url} is a file this browser cannot show, so it was downloaded instead. preview_status lists it under downloads."
                    ),
                ));
            }
            if names_net_error(&cause.message) {
                return Err(operation_error(
                    "PreviewAutomationExecutionError",
                    format!(
                        "Navigation to {url} failed: {}",
                        parse_net_error(&cause.message).0
                    ),
                ));
            }
            return Err(Arc::new(to_operation_error(&cause, Some(timeout))));
        }
        self.assert_navigation_succeeded(tab)
    }

    pub(super) async fn with_capture_lock<T>(
        tab: &ServerTab,
        operation: impl Future<Output = Result<T, SharedError>>,
    ) -> Result<T, SharedError> {
        let _capturing = tab.capture_lock.lock().await;
        if tab.state().closing {
            return Err(js_error("The preview tab closed."));
        }
        operation.await
    }

    pub(super) async fn start_recording(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
    ) -> Result<Arc<Recording>, SharedError> {
        let start = {
            let mut state = tab.state();
            let start = state.recording_start.unwrap_or(0) + 1;
            state.recording_start = Some(start);
            start
        };
        let started = Self::with_capture_lock(tab, async {
            if let Some(recording) = tab.state().recording.clone() {
                return Ok(recording);
            }
            let encoder = self.contexts.scratch_page().await?;
            let mut session = None;
            let recording = self.open_recording(tab, &encoder, &mut session).await;
            if recording.is_err() {
                let _ = encoder.close(false).await;
                if let Some(session) = session {
                    let _ = session.detach().await;
                }
            }
            recording
        })
        .await;
        let mut state = tab.state();
        if state.recording_start == Some(start) {
            state.recording_start = None;
        }
        started
    }

    async fn open_recording(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        encoder: &Arc<dyn BrowserPage>,
        session: &mut Option<Arc<dyn BrowserCdpSession>>,
    ) -> Result<Arc<Recording>, SharedError> {
        let frame_rate = self.profiles.recording_frame_rate();
        encoder
            .evaluate(
                &self.page_operations.recording_encoder_script(frame_rate),
                None,
            )
            .await
            .map_err(page_error)?;
        // Seed idle pages before returning so an immediate stop has a frame to encode.
        let first_frame = self
            .page_operations
            .capture_viewport(Arc::clone(&tab.cdp), RECORDING_SCREENCAST_QUALITY)
            .await?;
        encoder
            .evaluate(
                RECORDER_FRAME,
                Some(json!([first_frame, js_number(recorded_width(tab))])),
            )
            .await
            .map_err(page_error)?;
        let opened = tab
            .page
            .context()
            .new_cdp_session(tab.page.as_ref())
            .await
            .map_err(page_error)?;
        *session = Some(Arc::clone(&opened));
        let frames_in_flight = Arc::new(FrameDelivery {
            pending: Mutex::new(None),
            delivering: watch::Sender::new(false),
            stopping: AtomicBool::new(false),
        });
        self.record_screencast(tab, encoder, &opened, &frames_in_flight);
        opened
            .send("Page.startScreencast", recording_screencast())
            .await
            .map_err(cdp_error)?;
        let recording = Arc::new(Recording {
            encoder: Arc::clone(encoder),
            session: opened,
            started_at: self.now_iso(),
            frames_in_flight,
        });
        let mut state = tab.state();
        if state.closing {
            return Err(js_error("The tab closed while the recording started."));
        }
        state.recording = Some(Arc::clone(&recording));
        Ok(recording)
    }

    /// Chrome withholds frames while acks are outstanding, so ack on arrival and let a slow encoder
    /// skip to the newest frame instead of throttling the capture.
    fn record_screencast(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        encoder: &Arc<dyn BrowserPage>,
        opened: &Arc<dyn BrowserCdpSession>,
        frames: &Arc<FrameDelivery>,
    ) {
        let (inner, tab) = (Arc::downgrade(self), Arc::downgrade(tab));
        let (encoder, frames) = (Arc::clone(encoder), Arc::clone(frames));
        let session = Arc::downgrade(opened);
        opened.on(
            "Page.screencastFrame",
            Box::new(move |frame| {
                let (Some(inner), Some(tab), Some(session)) =
                    (inner.upgrade(), tab.upgrade(), session.upgrade())
                else {
                    return;
                };
                let acking = Arc::clone(&session);
                let ack = json!({ "sessionId": frame.get("sessionId") });
                inner.detach(async move {
                    let _ = acking.send("Page.screencastFrameAck", ack).await;
                });
                if frames.stopping.load(Ordering::Relaxed) {
                    return;
                }
                let css_width = tab.viewport_size().map_or_else(
                    || {
                        frame
                            .pointer("/metadata/deviceWidth")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0)
                    },
                    |size| size.width,
                );
                {
                    let mut pending = lock(&frames.pending);
                    *pending = Some((
                        text(&frame, "data").unwrap_or_default().to_owned(),
                        css_width,
                    ));
                    if frames.delivering.send_replace(true) {
                        return;
                    }
                }
                inner.detach(deliver_pending(
                    Arc::clone(&encoder),
                    session,
                    Arc::clone(&frames),
                ));
            }),
        );
    }

    pub(super) async fn with_screencasts_paused<T>(
        tab: &Arc<ServerTab>,
        capture: impl Future<Output = Result<T, SharedError>>,
    ) -> Result<T, SharedError> {
        Self::with_capture_lock(tab, async {
            let (viewers, recording) = {
                let mut state = tab.state();
                state.capturing += 1;
                (state.viewers.clone(), state.recording.clone())
            };
            futures::join!(
                futures::future::join_all(
                    viewers
                        .iter()
                        .map(|viewer| viewer.screencast.pause())
                        .collect::<Vec<_>>()
                ),
                async {
                    if let Some(recording) = &recording {
                        let _ = recording
                            .session
                            .send("Page.stopScreencast", json!({}))
                            .await;
                    }
                }
            );
            let captured = capture.await;
            let (viewers, still_recording) = {
                let mut state = tab.state();
                state.capturing -= 1;
                let same = state
                    .recording
                    .as_ref()
                    .zip(recording.as_ref())
                    .is_some_and(|(current, paused)| Arc::ptr_eq(current, paused));
                (state.viewers.clone(), same)
            };
            futures::join!(
                futures::future::join_all(
                    viewers
                        .iter()
                        .map(|viewer| viewer.screencast.resume())
                        .collect::<Vec<_>>()
                ),
                async {
                    if let Some(recording) = recording.as_ref().filter(|_| still_recording) {
                        let _ = recording
                            .session
                            .send("Page.startScreencast", recording_screencast())
                            .await;
                    }
                }
            );
            captured
        })
        .await
    }

    pub(super) async fn stop_recording(&self, tab: &Arc<ServerTab>) -> OperationResult {
        Self::with_capture_lock(tab, async {
            let Some(recording) = tab.state().recording.clone() else {
                return Err(operation_error(
                    "PreviewAutomationRecordingNotActiveError",
                    "No recording is active for this tab.",
                ));
            };
            let saved = self.save_recording(tab, &recording).await;
            let saved = match saved {
                Ok(artifact) => {
                    let _ = recording.encoder.close(false).await;
                    tab.state().recording = None;
                    Ok(Some(artifact))
                }
                // Keep the recording active so a failed save or stop can be tried again.
                Err(error) => Err(error),
            };
            saved
        })
        .await
    }

    async fn save_recording(
        &self,
        tab: &Arc<ServerTab>,
        recording: &Recording,
    ) -> Result<Value, SharedError> {
        let encoder = &recording.encoder;
        recording
            .frames_in_flight
            .stopping
            .store(true, Ordering::Relaxed);
        // Bound every stop step: a screencast that never answers must not hold the tab.
        let mut partial = false;
        let stopped = self
            .within(
                recording.session.send("Page.stopScreencast", json!({})),
                RECORDING_DOWNLOAD_TIMEOUT_MS,
            )
            .await;
        let screencast_stopped = matches!(stopped, Some(Ok(_)));
        if !screencast_stopped {
            partial = true;
            tracing::warn!(
                tab_id = tab.tab_id.as_str(),
                "preview recording screencast stop timed out"
            );
        }
        let frames_settled = self
            .within(
                async {
                    let mut delivering = recording.frames_in_flight.delivering.subscribe();
                    let _ = delivering.wait_for(|delivering| !delivering).await;
                },
                RECORDING_DOWNLOAD_TIMEOUT_MS,
            )
            .await;
        if frames_settled.is_none() {
            partial = true;
            tracing::warn!(
                tab_id = tab.tab_id.as_str(),
                "preview recording frames did not settle"
            );
        }
        let detached = self
            .within(recording.session.detach(), RECORDING_DOWNLOAD_TIMEOUT_MS)
            .await;
        if detached.is_none() {
            partial = true;
            tracing::warn!(
                tab_id = tab.tab_id.as_str(),
                "preview recording screencast detach timed out"
            );
        }
        // A screencast can miss the last paint when the page goes idle.
        let readable = {
            let state = tab.state();
            !state.closing && state.dialog.is_none()
        };
        if screencast_stopped
            && readable
            && let Some(final_frame) = self
                .page_operations
                .capture_final_recording_frame(Arc::clone(&tab.cdp), RECORDING_SCREENCAST_QUALITY)
                .await?
        {
            let _ = encoder
                .evaluate(
                    RECORDER_FRAME,
                    Some(json!([final_frame, js_number(recorded_width(tab))])),
                )
                .await;
        }
        let stopped = match self
            .within(
                encoder.evaluate(RECORDER_STOP, None),
                RECORDING_DOWNLOAD_TIMEOUT_MS,
            )
            .await
        {
            Some(result) => result.map_err(page_error)?,
            None => {
                return Err(operation_error(
                    "PreviewAutomationExecutionError",
                    "Stopping the recording encoder timed out; the recording was kept so you can try again.",
                ));
            }
        };
        let count = stopped.get("count").and_then(Value::as_u64).unwrap_or(0);
        let bytes = stopped.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        // Checked before the transfer so an oversized video never lands in this process.
        if bytes > PROVIDER_SEND_TURN_MAX_FILE_BYTES {
            return Err(operation_error(
                "PreviewAutomationRecordingTooLargeError",
                "The recording is larger than the attachment limit.",
            ));
        }
        let Some(mime_type) =
            text(&stopped, "mimeType").filter(|mime_type| !mime_type.is_empty() && bytes > 0)
        else {
            return Err(operation_error(
                "PreviewAutomationExecutionError",
                "The recording captured no frames.",
            ));
        };
        let extension = if mime_type.starts_with("video/mp4") {
            "mp4"
        } else {
            "webm"
        };
        let pending_id = format!(
            "{PENDING_ATTACHMENT_THREAD_SEGMENT}-{}-{extension}",
            uuid::Uuid::new_v4()
        );
        let path = self
            .attachments_dir
            .join(format!("{pending_id}.{extension}"));
        let attachments_dir = self.attachments_dir.clone();
        blocking(move || std::fs::create_dir_all(attachments_dir)).await?;
        if bytes >= RECORDING_BINARY_EXPORT_MIN_BYTES {
            Self::export_recording(encoder, &path, bytes).await?;
        } else {
            let mut data = Vec::new();
            for index in 0..count {
                let chunk = encoder
                    .evaluate(RECORDER_CHUNK, Some(json!(index)))
                    .await
                    .map_err(page_error)?;
                data.extend(decode_base64(chunk.as_str().unwrap_or_default()));
            }
            if data.len() as u64 != bytes {
                return Err(js_error("The recording transfer is incomplete."));
            }
            let file = path.clone();
            blocking(move || std::fs::write(file, data)).await?;
        }
        let mut artifact = json!({
            "id": pending_id,
            "tabId": tab.tab_id,
            "path": path,
            "mimeType": mime_type.split(';').next().unwrap_or(mime_type),
            "sizeBytes": bytes,
            "createdAt": self.now_iso(),
            "uploadedAttachmentId": pending_id,
        });
        if partial {
            artifact["incomplete"] = json!(true);
            artifact["warning"] = json!(
                "The end of the recording may be missing because stopping its screencast did not finish."
            );
        }
        Ok(artifact)
    }

    async fn export_recording(
        encoder: &Arc<dyn BrowserPage>,
        path: &std::path::Path,
        bytes: u64,
    ) -> Result<(), SharedError> {
        let mut staged = path.as_os_str().to_owned();
        staged.push(".partial");
        let staged_path = PathBuf::from(staged);
        let saved = async {
            let (download, _) = futures::try_join!(
                encoder.wait_for_download(RECORDING_DOWNLOAD_TIMEOUT_MS),
                encoder.evaluate(RECORDER_DOWNLOAD, None),
            )
            .map_err(page_error)?;
            download
                .save_as(staged_path.clone())
                .await
                .map_err(page_error)?;
            let (from, to) = (staged_path.clone(), path.to_owned());
            blocking(move || {
                if std::fs::metadata(&from)?.len() != bytes {
                    return Ok(false);
                }
                std::fs::rename(from, to)?;
                Ok(true)
            })
            .await
        };
        let saved = saved.await;
        let _ = blocking(move || std::fs::remove_file(staged_path)).await;
        if saved? {
            Ok(())
        } else {
            Err(js_error("The recording download is incomplete."))
        }
    }

    pub(super) fn pointer_for(self: &Arc<Self>, tab: &Arc<ServerTab>) -> PointerReporter {
        let (inner, tab) = (Arc::clone(self), Arc::clone(tab));
        Arc::new(move |point, phase| {
            let (inner, tab) = (Arc::clone(&inner), Arc::clone(&tab));
            Box::pin(async move { inner.show_pointer(&tab, point, phase).await })
        })
    }

    async fn show_pointer(&self, tab: &Arc<ServerTab>, (x, y): (f64, f64), phase: &'static str) {
        let (encoder, watched) = {
            let state = tab.state();
            (
                state
                    .recording
                    .as_ref()
                    .map(|recording| Arc::clone(&recording.encoder)),
                !state.viewers.is_empty(),
            )
        };
        if !watched && encoder.is_none() && tab.desktop.is_none() {
            return;
        }
        let show = |phase: &'static str| {
            let sequence = Self::next_sequence(&self.pointer_sequence);
            for viewer in tab.viewers() {
                viewer.push(ServerBrowserViewerOutput::Pointer {
                    phase,
                    x,
                    y,
                    sequence,
                });
            }
            if tab.desktop.is_some() {
                let drawn = if phase == "click" {
                    DesktopBrowserPointerPhase::Click
                } else {
                    DesktopBrowserPointerPhase::Move
                };
                self.detach(self.desktop_channel.pointer(tab.desktop_key(), drawn, x, y));
            }
            if let Some(encoder) = &encoder {
                let drawn = encoder.evaluate(
                    RECORDER_CURSOR,
                    Some(json!([js_number(x), js_number(y), phase == "click"])),
                );
                self.detach(async move {
                    let _ = drawn.await;
                });
            }
        };
        show("move");
        self.sleep_until(self.clock.now_ms() + AGENT_CURSOR_MOVE_MS)
            .await;
        if phase != "click" {
            return;
        }
        show("click");
        self.sleep_until(self.clock.now_ms() + AGENT_CURSOR_CLICK_LEAD_MS)
            .await;
    }

    pub(super) async fn record_action<T>(
        &self,
        tab: &ServerTab,
        action: &str,
        run: impl Future<Output = Result<T, SharedError>>,
    ) -> Result<T, SharedError> {
        let id = uuid::Uuid::new_v4().to_string();
        let event = json!({
            "id": id,
            "action": action,
            "status": "running",
            "startedAt": self.now_iso(),
        });
        push_bounded(
            &mut tab.state().action_timeline,
            event,
            Some(ACTION_TIMELINE_LIMIT),
        );
        let result = run.await;
        let completed_at = self.now_iso();
        let mut state = tab.state();
        if let Some(event) = state
            .action_timeline
            .iter_mut()
            .find(|event| text(event, "id") == Some(id.as_str()))
        {
            event["completedAt"] = json!(completed_at);
            match &result {
                Ok(_) => event["status"] = json!("succeeded"),
                Err(cause) => {
                    event["status"] = json!("failed");
                    event["error"] = json!(cause.to_string().split('\n').next());
                }
            }
        }
        result
    }

    fn owned_tabs(&self, request: &PreviewAutomationRequest) -> Vec<Arc<ServerTab>> {
        self.tabs()
            .into_iter()
            .filter(|tab| {
                tab.thread_id == request.thread_id
                    && tab.agent_id.is_some()
                    && tab.agent_id == request.agent_session_id
            })
            .collect()
    }

    async fn require_tab(
        self: &Arc<Self>,
        request: &PreviewAutomationRequest,
        agent_session_id: &str,
    ) -> Result<Arc<ServerTab>, SharedError> {
        if request.tab_id_explicit != Some(true) && self.owned_tabs(request).len() > 1 {
            return Err(control_interrupted(SEVERAL_TABS, "tabRequired"));
        }
        let tab = match &request.tab_id {
            None => self.latest_thread_tab(&request.thread_id, Some(agent_session_id)),
            Some(tab_id) => self.find_tab(&request.thread_id, tab_id).await.ok(),
        };
        let Some(tab) = tab else {
            return Err(operation_error(
                "PreviewAutomationTabNotFoundError",
                "No server preview tab is open for this thread. Call preview_open first.",
            ));
        };
        if !viewer_state::is_read_operation(request.operation)
            && !tab.control.agent_may_act(agent_session_id)
        {
            return Err(control_interrupted(
                "This tab belongs to another agent session. You can read it, but open your own tab to act.",
                "agentMismatch",
            ));
        }
        Ok(tab)
    }

    pub(super) fn mark_used(&self, request: &PreviewAutomationRequest) {
        let now = self.clock.now_ms();
        for tab in self.tabs() {
            if tab.thread_id == request.thread_id
                && ((tab.agent_id.is_some() && tab.agent_id == request.agent_session_id)
                    || Some(&tab.tab_id) == request.tab_id.as_ref())
            {
                tab.state().used_at = now;
            }
        }
    }

    /// `control.agent(agentSessionId, run, deadlineMs)`. The deadline is checked here because it is
    /// on this module's clock.
    async fn as_agent<Fut>(
        &self,
        tab: &ServerTab,
        agent_session_id: &str,
        deadline_ms: Option<f64>,
        run: impl FnOnce() -> Fut + Send + 'static,
    ) -> OperationResult
    where
        Fut: Future<Output = OperationResult> + Send + 'static,
    {
        let clock = Arc::clone(&self.clock);
        tab.control
            .agent(
                agent_session_id,
                move || async move {
                    if deadline_ms.is_some_and(|deadline| clock.performance_now() >= deadline) {
                        let expired: SharedError = Arc::new(Error {
                            name: "TimeoutError".to_owned(),
                            message: "This browser request expired before it could start."
                                .to_owned(),
                        });
                        return Err(expired);
                    }
                    run().await
                },
                None,
            )
            .await
    }

    pub(super) async fn run_operation(
        self: &Arc<Self>,
        request: &PreviewAutomationRequest,
        deadline_ms: f64,
    ) -> OperationResult {
        let session = request
            .agent_session_id
            .as_deref()
            .filter(|session| !session.is_empty());
        match request.operation {
            Operation::Status => {
                let tab = match &request.tab_id {
                    None => self.latest_thread_tab(&request.thread_id, session),
                    Some(tab_id) => self.tab(&request.thread_id, tab_id),
                };
                return Ok(Some(self.status_with_title(tab.as_ref(), session).await));
            }
            Operation::RecordingStop => return self.stop_thread_recording(request).await,
            _ => {}
        }
        let Some(agent_session_id) = session else {
            return Err(control_interrupted(SESSION_MISSING, "interrupted"));
        };
        if request.operation == Operation::Open {
            return self.open(request, agent_session_id, deadline_ms).await;
        }
        let tab = self.require_tab(request, agent_session_id).await?;
        match request.operation {
            // Closing must unblock an action waiting on a dialog, without queueing behind it.
            Operation::Close => return self.close_owned_tab(&tab).await,
            // Resolve dialogs outside the queue, with ownership checked, to unblock waiting clicks.
            Operation::Dialog => {
                if tab.control.controller().is_some() {
                    return Err(control_interrupted(
                        "A human controls this tab.",
                        "humanControl",
                    ));
                }
                let accept = request.input.get("accept").and_then(Value::as_bool) == Some(true);
                let prompt_text = text(&request.input, "promptText").map(str::to_owned);
                Self::resolve_dialog(&tab, accept, prompt_text).await?;
                return Ok(Some(self.status_with_title(Some(&tab), session).await));
            }
            _ => {}
        }
        let reading = viewer_state::is_read_operation(request.operation);
        let (inner, acting, request) = (Arc::clone(self), Arc::clone(&tab), request.clone());
        if reading
            && tab.agent_id.as_deref() != Some(agent_session_id)
            && !tab.control.agent_can_act_now(agent_session_id)
        {
            return tab
                .control
                .observe(move || async move {
                    if acting.state().dialog.is_some() {
                        return Err(control_interrupted(
                            "A browser dialog is pending. Read preview_status.",
                            "dialogPending",
                        ));
                    }
                    inner
                        .execute_tab_operation(&acting, &request, deadline_ms)
                        .await
                })
                .await;
        }
        self.as_agent(
            &tab,
            agent_session_id,
            Some(deadline_ms),
            move || async move {
                if acting.state().dialog.is_some() {
                    return Err(control_interrupted(DIALOG_PENDING, "dialogPending"));
                }
                let generation = acting.control.generation();
                acting.state().agent_operating = !reading;
                Self::update_file_chooser_interception(&acting);
                let result = inner
                    .execute_tab_operation(&acting, &request, deadline_ms)
                    .await;
                acting.state().agent_operating = false;
                Self::update_file_chooser_interception(&acting);
                if generation != acting.control.generation() {
                    acting.invalidate_refs();
                }
                result
            },
        )
        .await
    }

    async fn close_owned_tab(self: &Arc<Self>, tab: &Arc<ServerTab>) -> OperationResult {
        if tab.agent_id.is_none() {
            return Err(control_interrupted(
                "This tab has no agent owner. Ask the user to close it in the browser panel.",
                "unclaimedTab",
            ));
        }
        if tab.control.controller().is_some() {
            return Err(control_interrupted(
                "A human controls this tab.",
                "humanControl",
            ));
        }
        self.close_session(tab).await;
        Ok(Some(json!({})))
    }

    /// `manager.close`, then `dropTab(tab, false)`.
    async fn close_session(self: &Arc<Self>, tab: &Arc<ServerTab>) {
        self.manager
            .close(PreviewCloseInput {
                thread_id: tab.thread_id.clone(),
                tab_id: Some(tab.tab_id.clone()),
            })
            .await;
        self.drop_tab(tab, false, false);
    }

    async fn stop_thread_recording(
        self: &Arc<Self>,
        request: &PreviewAutomationRequest,
    ) -> OperationResult {
        let explicit = request.tab_id_explicit == Some(true);
        if !explicit && self.owned_tabs(request).len() > 1 {
            return Err(control_interrupted(SEVERAL_TABS, "tabRequired"));
        }
        let agent_session_id = request.agent_session_id.clone().unwrap_or_default();
        let recordings: Vec<Arc<ServerTab>> = self
            .tabs()
            .into_iter()
            .filter(|candidate| {
                candidate.thread_id == request.thread_id
                    && candidate.control.agent_may_act(&agent_session_id)
                    && {
                        let state = candidate.state();
                        state.recording.is_some() || state.recording_start.is_some()
                    }
            })
            .collect();
        let target_tab_id = request.tab_id.clone().or_else(|| {
            self.latest_thread_tab(&request.thread_id, request.agent_session_id.as_deref())
                .map(|tab| tab.tab_id.clone())
        });
        let tab = recordings
            .iter()
            .find(|candidate| Some(&candidate.tab_id) == target_tab_id.as_ref())
            .or(match recordings.as_slice() {
                [only] if !explicit => Some(only),
                _ => None,
            });
        let Some(tab) = tab else {
            return Err(operation_error(
                "PreviewAutomationRecordingNotActiveError",
                "No recording is active for this thread.",
            ));
        };
        let (inner, stopping) = (Arc::clone(self), Arc::clone(tab));
        // A stop cannot act twice (a retry finds no recording); dropping a late one would leave
        // capture running.
        self.as_agent(tab, &agent_session_id, None, move || async move {
            inner.stop_recording(&stopping).await
        })
        .await
    }

    async fn open(
        self: &Arc<Self>,
        request: &PreviewAutomationRequest,
        agent_session_id: &str,
        deadline_ms: f64,
    ) -> OperationResult {
        let open = &request.input;
        let url = text(open, "url").map(normalized_url).transpose()?;
        let reuse = open.get("reuseExistingTab").and_then(Value::as_bool) != Some(false);
        let explicit = request.tab_id_explicit == Some(true);
        if reuse && !explicit && self.owned_tabs(request).len() > 1 {
            return Err(control_interrupted(
                "Multiple tabs are open. Pass tabId or reuseExistingTab=false.",
                "tabRequired",
            ));
        }
        let found = match request.tab_id.as_deref().filter(|_| reuse) {
            Some(tab_id) => match self.find_tab(&request.thread_id, tab_id).await {
                Ok(tab) => Some(tab),
                Err(ServerBrowserError::TabNotFound(_)) => None,
                Err(ServerBrowserError::Launch(error)) => return Err(Arc::new(error)),
            },
            None => None,
        };
        if reuse && explicit && found.is_none() {
            return Err(self.missing_open_target(request));
        }
        // Reusing another session's tab requires explicit tabId; reading it grants no implicit
        // takeover.
        let existing =
            found.filter(|tab| explicit || tab.agent_id.as_deref() == Some(agent_session_id));
        let navigation_timeout = request.timeout_ms.min(NAVIGATION_TIMEOUT_MS);
        let is_new = existing.is_none();
        let tab = match existing {
            Some(tab) => tab,
            None => {
                let profile_id = self.resolve_open_profile(text(open, "profileId"))?;
                self.close_idle_agent_tabs();
                self.open_tab(
                    PreviewOpenInput {
                        thread_id: request.thread_id.clone(),
                        url: url.clone().filter(|url| !url.is_empty()),
                        viewport: None,
                        profile_id,
                        runtime: Some(PreviewRuntime::Server),
                        color_scheme: None,
                        zoom_factor: None,
                        reveal: Some(false),
                        automation_owner: Some(agent_session_id.to_owned()),
                        before_publish: None,
                    },
                    true,
                )
                .await?
            }
        };
        if !is_new && tab.state().dialog.is_some() {
            return Err(control_interrupted(DIALOG_PENDING, "dialogPending"));
        }
        let reveal = open
            .get("open")
            .and_then(Value::as_bool)
            .or_else(|| open.get("show").and_then(Value::as_bool));
        let (inner, opened) = (Arc::clone(self), Arc::clone(&tab));
        let owner = agent_session_id.to_owned();
        self.as_agent(
            &tab,
            agent_session_id,
            Some(deadline_ms),
            move || async move {
                if opened.state().dialog.is_some() {
                    return Err(control_interrupted(DIALOG_PENDING, "dialogPending"));
                }
                if is_new {
                    inner
                        .settle_opened_tab(&opened, url.is_some(), navigation_timeout)
                        .await?;
                } else if let Some(url) = &url {
                    inner
                        .navigate(&opened, url, "load", navigation_timeout)
                        .await?;
                }
                if reveal != Some(false) {
                    inner.reveal(&opened, reveal, deadline_ms).await?;
                }
                Ok(Some(
                    inner.status_with_title(Some(&opened), Some(&owner)).await,
                ))
            },
        )
        .await
    }

    fn missing_open_target(&self, request: &PreviewAutomationRequest) -> SharedError {
        let desktop = self
            .manager
            .list(PreviewListInput {
                thread_id: request.thread_id.clone(),
            })
            .sessions
            .iter()
            .any(|session| {
                Some(&session.tab_id) == request.tab_id.as_ref()
                    && session.runtime != Some(PreviewRuntime::Server)
            });
        if desktop {
            operation_error(
                "PreviewAutomationExecutionError",
                "This tab belongs to the desktop runtime. This environment's server browser cannot control desktop tabs. Omit tabId to open a server tab instead.",
            )
        } else {
            operation_error(
                "PreviewAutomationTabNotFoundError",
                "The requested server preview tab does not exist.",
            )
        }
    }

    /// Waits for a new tab's first page. A failed open returns no tabId; a leftover hidden tab would
    /// block later reuse.
    async fn settle_opened_tab(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        has_url: bool,
        navigation_timeout: u64,
    ) -> Result<(), SharedError> {
        let settled = async {
            let initial_navigation = tab.state().initial_navigation.clone();
            if let Some(navigation) = initial_navigation {
                navigation.await?;
            }
            if has_url {
                let _ = tab
                    .page
                    .wait_for_load_state("load", Some(navigation_timeout as f64))
                    .await;
            }
            self.assert_navigation_succeeded(tab)
        };
        let Err(cause) = settled.await else {
            return Ok(());
        };
        // Playwright rejects downloads too; their tab must survive to save the file.
        if !is_download_start(&cause) {
            self.close_session(tab).await;
        }
        Err(cause)
    }

    async fn reveal(
        &self,
        tab: &Arc<ServerTab>,
        reveal: Option<bool>,
        deadline_ms: f64,
    ) -> Result<(), SharedError> {
        let force = reveal == Some(true);
        let attached = tab.viewer_attached.subscribe();
        self.manager
            .request_reveal(&tab.thread_id, &tab.tab_id, force)
            .map_err(|error| -> SharedError { Arc::new(error) })?;
        if !force {
            return Ok(());
        }
        // Only an explicit show is sure to reach a client; desktop tabs are visible without a viewer.
        let remaining_ms = deadline_ms - self.clock.performance_now();
        if tab.desktop.is_none() {
            if tab.viewers().is_empty() {
                self.await_viewer(attached, remaining_ms.min(REVEAL_VIEWER_WAIT_MS))
                    .await;
            }
        } else if !self.is_visible(tab) {
            // A desktop panel reports the revealed tab shown a few hops after the reveal.
            let wait_ms = remaining_ms.clamp(0.0, REVEAL_DESKTOP_SHOWN_WAIT_MS);
            self.desktop_channel
                .await_shown(
                    tab.desktop_key(),
                    Duration::from_secs_f64(wait_ms / 1_000.0),
                )
                .await;
        }
        Ok(())
    }
}

/// The CSS width the encoder draws the page at.
fn recorded_width(tab: &ServerTab) -> f64 {
    tab.viewport_size()
        .map_or(UNATTACHED_FILL_VIEWPORT.width, |size| size.width)
}

async fn deliver_pending(
    encoder: Arc<dyn BrowserPage>,
    session: Arc<dyn BrowserCdpSession>,
    frames: Arc<FrameDelivery>,
) {
    loop {
        let (data, width) = {
            let mut pending = lock(&frames.pending);
            let Some(next) = pending.take() else {
                frames.delivering.send_replace(false);
                return;
            };
            next
        };
        let accepted = encoder
            .evaluate(RECORDER_FRAME, Some(json!([data, js_number(width)])))
            .await
            .map_or(true, |answer| answer.as_bool() == Some(true));
        if !accepted {
            lock(&frames.pending).take();
            let _ = session.send("Page.stopScreencast", json!({})).await;
        }
    }
}

/// `Buffer.from(data, "base64")`.
pub(super) fn decode_base64(data: &str) -> Vec<u8> {
    ortres_forge::auth_utils::base64_url_decode(&data.replace('+', "-").replace('/', "_"))
        .unwrap_or_default()
}
