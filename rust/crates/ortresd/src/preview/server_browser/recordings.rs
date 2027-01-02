use std::sync::atomic::AtomicBool;

use serde_json::json;

use super::resolve_navigation_url::{normalized_url, resolve_navigation_url, text};
use super::viewer_state::{
    RequestedSize, cdp_error, editing_command, fixed_viewport_size, js_number, modifiers_of, num,
    page_error, size_json, tab_key, viewport_settings_equal,
};
use super::*;
use crate::mcp::preview_automation_broker::{
    PreviewAutomationOperation as Operation, PreviewAutomationRequest, PreviewAutomationResponse,
    PreviewAutomationResponseError, SERVER_BROWSER_AUTOMATION_CLIENT_ID,
};
use crate::preview::manager::{
    PreviewAdjustClear, PreviewAdjustInput, PreviewAppearancePreference, PreviewError,
    PreviewEvent, PreviewResizeInput, PreviewResizeRequest, PreviewRuntime, PreviewSessionSnapshot,
    PreviewViewportSetting,
};
use crate::preview::server_browser_page::to_operation_error;
use ortres_shared::preview_viewport::{
    PREVIEW_VIEWPORT_PRESETS, PreviewAutomationResizeInput,
    PreviewViewportSetting as ResolvedViewport, resolve_preview_viewport,
};

const PREVIEW_VIEWPORT_MIN_DIMENSION: i64 = 240;
const PREVIEW_VIEWPORT_MAX_DIMENSION: i64 = 3840;
const PREVIEW_VIEWPORT_MAX_AREA: i64 = 3840 * 2160;

const LEGACY_PREVIEW_VIEWPORT_PRESET_IDS: [&str; 8] = [
    "desktop-1920x1080",
    "desktop-1440x900",
    "laptop-1366x768",
    "laptop-1280x800",
    "ipad-pro-11",
    "iphone-15-pro",
    "pixel-8",
    "galaxy-s24",
];

/// `StoredPreviewViewportPresetId`.
fn is_stored_preset_id(preset_id: &str) -> bool {
    PREVIEW_VIEWPORT_PRESETS
        .iter()
        .any(|preset| preset.id == preset_id)
        || LEGACY_PREVIEW_VIEWPORT_PRESET_IDS.contains(&preset_id)
}

fn manager_error(error: PreviewError) -> SharedError {
    Arc::new(error)
}

/// `decodeViewportSetting`.
fn decode_viewport_setting(setting: Option<&Value>) -> Result<PreviewViewportSetting, SharedError> {
    let invalid = || js_error("The viewport setting is invalid.");
    let decoded: PreviewViewportSetting =
        serde_json::from_value(setting.cloned().unwrap_or(Value::Null)).map_err(|_| invalid())?;
    let fits = |width: &i64, height: &i64| {
        let sides = PREVIEW_VIEWPORT_MIN_DIMENSION..=PREVIEW_VIEWPORT_MAX_DIMENSION;
        sides.contains(width)
            && sides.contains(height)
            && width * height <= PREVIEW_VIEWPORT_MAX_AREA
    };
    let valid = match &decoded {
        PreviewViewportSetting::Fill => true,
        PreviewViewportSetting::Freeform { width, height } => fits(width, height),
        PreviewViewportSetting::Preset {
            width,
            height,
            preset_id,
        } => fits(width, height) && is_stored_preset_id(preset_id),
    };
    if valid { Ok(decoded) } else { Err(invalid()) }
}

/// `resolvePreviewViewport`, in the manager's type.
fn requested_viewport(input: &Value) -> Result<PreviewViewportSetting, SharedError> {
    let side = |name: &str| {
        input
            .get(name)
            .and_then(Value::as_u64)
            .and_then(|side| u32::try_from(side).ok())
    };
    let resolved = resolve_preview_viewport(&PreviewAutomationResizeInput {
        mode: text(input, "mode").unwrap_or_default(),
        preset: text(input, "preset"),
        width: side("width"),
        height: side("height"),
        orientation: text(input, "orientation"),
    })
    .map_err(js_error)?;
    Ok(match resolved {
        ResolvedViewport::Fill => PreviewViewportSetting::Fill,
        ResolvedViewport::Freeform { width, height } => PreviewViewportSetting::Freeform {
            width: width.into(),
            height: height.into(),
        },
        ResolvedViewport::Preset {
            width,
            height,
            preset_id,
        } => PreviewViewportSetting::Preset {
            width: width.into(),
            height: height.into(),
            preset_id: preset_id.to_owned(),
        },
    })
}

/// `DESKTOP_PAINT_CAPTURE`: answered only once the guest paints a frame; one pixel keeps it cheap.
fn desktop_paint_capture() -> Value {
    json!({
        "format": "jpeg",
        "quality": 1,
        "clip": { "x": 0, "y": 0, "width": 1, "height": 1, "scale": 1 },
    })
}

impl Inner {
    pub(super) async fn execute_tab_operation(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        request: &PreviewAutomationRequest,
        deadline_ms: f64,
    ) -> OperationResult {
        let input = request.input.clone();
        let page = Arc::clone(&tab.page);
        let pages = &self.page_operations;
        // Time spent queued behind other work on this tab counts against the broker's deadline.
        let bounded = |mut input: Value| {
            let remaining = (deadline_ms - self.clock.performance_now()).floor();
            input["timeoutMs"] = js_number(remaining.max(1.0));
            input
        };
        match request.operation {
            Operation::Navigate => {
                let navigating = async {
                    let url = resolve_navigation_url(&input)?;
                    let readiness = text(&input, "readiness").unwrap_or("load");
                    let timeout = input
                        .get("timeoutMs")
                        .and_then(Value::as_u64)
                        .unwrap_or(request.timeout_ms);
                    self.navigate(tab, &url, readiness, timeout).await
                };
                self.record_action(tab, "navigate", navigating).await?;
                Ok(Some(
                    self.status_with_title(Some(tab), request.agent_session_id.as_deref())
                        .await,
                ))
            }
            Operation::Resize => self.resize(tab, &input, deadline_ms).await,
            Operation::SetColorScheme => {
                let color_scheme: PreviewAppearancePreference =
                    serde_json::from_value(input.get("colorScheme").cloned().unwrap_or_default())
                        .map_err(|error| js_error(error.to_string()))?;
                let snapshot = self
                    .manager
                    .adjust(PreviewAdjustInput {
                        thread_id: tab.thread_id.clone(),
                        tab_id: tab.tab_id.clone(),
                        color_scheme: Some(color_scheme),
                        zoom_factor: None,
                        hard_reload: None,
                        clear: None,
                    })
                    .map_err(manager_error)?;
                self.apply_rendering(tab, &snapshot).await?;
                Ok(Some(
                    json!({ "tabId": tab.tab_id, "colorScheme": color_scheme }),
                ))
            }
            Operation::Snapshot => self.snapshot(tab, &input).await,
            Operation::Click => {
                let click = pages.click(page, bounded(input), self.pointer_for(tab));
                self.record_action(tab, "click", click).await?;
                Ok(None)
            }
            Operation::Hover => {
                let hover = pages.hover(page, input, self.pointer_for(tab));
                self.record_action(tab, "hover", hover).await
            }
            Operation::Select => {
                self.record_action(tab, "select", pages.select(page, input))
                    .await
            }
            Operation::Drag => {
                let drag = pages.drag(page, input, self.pointer_for(tab));
                self.record_action(tab, "drag", drag).await
            }
            Operation::Upload => {
                self.record_action(tab, "upload", self.upload_files(tab, input))
                    .await
            }
            // As for click: typing stops at the broker's deadline instead of running on after the
            // reply.
            Operation::Type => {
                self.record_action(tab, "type", pages.type_text(page, bounded(input)))
                    .await
            }
            Operation::Press => {
                self.record_action(tab, "press", pages.press(page, input))
                    .await
            }
            Operation::Scroll => {
                self.record_action(tab, "scroll", pages.scroll(page, input))
                    .await
            }
            Operation::Evaluate => {
                pages
                    .evaluate(
                        Arc::clone(&tab.page),
                        Arc::clone(&tab.cdp),
                        input,
                        request.timeout_ms,
                    )
                    .await
            }
            Operation::WaitFor => pages.wait_for(page, input).await,
            Operation::RecordingStart => {
                let recording = self.start_recording(tab).await?;
                Ok(Some(json!({
                    "tabId": tab.tab_id,
                    "recording": true,
                    "startedAt": recording.started_at,
                })))
            }
            // `run_operation` answers these before a tab is resolved or queued.
            Operation::Status
            | Operation::Open
            | Operation::RecordingStop
            | Operation::Close
            | Operation::Dialog => Ok(None),
        }
    }

    async fn snapshot(self: &Arc<Self>, tab: &Arc<ServerTab>, input: &Value) -> OperationResult {
        let recorded = Arc::clone(tab);
        let rendering = SnapshotRendering {
            page: Arc::clone(&tab.page),
            cdp: Arc::clone(&tab.cdp),
            render_scale: if tab.desktop.is_some() {
                RenderScale::Display
            } else {
                RenderScale::Fixed(RENDER_SCALE)
            },
            full_screenshot: input.get("fullScreenshot").and_then(Value::as_bool),
            diagnostics: Arc::new(move || {
                let state = recorded.state();
                SnapshotDiagnostics {
                    console_entries: state.console_entries.clone(),
                    network_entries: state.network_entries.clone(),
                    action_timeline: state.action_timeline.clone(),
                }
            }),
        };
        let metadata_only = input.get("pixelsRequired").and_then(Value::as_bool) == Some(false);
        let mut snapshot = Self::with_screencasts_paused(tab, async {
            if metadata_only {
                self.page_operations.snapshot_metadata(rendering).await
            } else {
                self.page_operations.snapshot(rendering).await
            }
        })
        .await?;
        if let Some(load_error) = self.load_error_of(tab) {
            snapshot["url"] = json!(load_error.url);
            snapshot["loadError"] = json!(load_error);
        }
        Ok(Some(snapshot))
    }

    async fn resize(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        input: &Value,
        deadline_ms: f64,
    ) -> OperationResult {
        let setting = requested_viewport(input)?;
        let from = fixed_viewport_size(&tab.state().setting);
        let to = fixed_viewport_size(&setting);
        let mut drawn = tab.desktop_resize.subscribe();
        self.manager
            .resize(PreviewResizeInput {
                thread_id: tab.thread_id.clone(),
                tab_id: tab.tab_id.clone(),
                viewport: setting.clone(),
            })
            .map_err(manager_error)?;
        self.apply_setting(tab, setting.clone()).await?;
        if tab.desktop.is_none() {
            let viewport = tab.viewport_size().unwrap_or(UNATTACHED_FILL_VIEWPORT);
            return Ok(Some(json!({
                "tabId": tab.tab_id,
                "setting": setting,
                "viewport": size_json(viewport),
            })));
        }
        let changed = tab.state().desktop_resize_undrawn || from != to;
        let remaining_ms = || (deadline_ms - self.clock.performance_now()).max(0.0);
        // The desktop draws the new size after the session update; its page resize says it has. Half
        // the time left keeps room for the read, which runs even if nothing was drawn, because a page
        // can keep another size than the one asked for.
        let mut undrawn = false;
        if changed {
            let painting = self.paint_desktop_page(tab);
            undrawn = self
                .within(
                    drawn.changed(),
                    (remaining_ms() / 2.0).min(DESKTOP_RESIZE_WAIT_MS),
                )
                .await
                .is_none();
            painting.store(false, Ordering::Relaxed);
        }
        let changes = tab.state().desktop_viewport_changes;
        let measured = self
            .within(self.measure_desktop_viewport(tab), remaining_ms())
            .await
            .flatten();
        // A window that does not paint, such as a minimized one, never draws the new size. Fill asks
        // for no size, so only a fixed one can be missed.
        let missed = undrawn && to.is_some() && measured != to;
        let unchanged = {
            let mut state = tab.state();
            state.desktop_resize_undrawn = missed;
            state.desktop_viewport_changes == changes
        };
        if missed {
            return Err(operation_error(
                "PreviewAutomationExecutionError",
                "The desktop did not draw the page at the new size. Show or restore the Ortres window and try again.",
            ));
        }
        let mut result = json!({ "tabId": tab.tab_id, "setting": setting });
        // Only a read after the draw, with no page resize or load during it, measures this resize.
        if let Some(measured) = measured.filter(|_| unchanged) {
            result["viewport"] = size_json(measured);
        }
        Ok(Some(result))
    }

    /// Electron resizes no hidden guest it does not paint; a pending capture makes the desktop paint
    /// it. Runs until the returned flag is cleared.
    fn paint_desktop_page(&self, tab: &Arc<ServerTab>) -> Arc<AtomicBool> {
        let waiting = Arc::new(AtomicBool::new(true));
        let painting = Arc::clone(&waiting);
        let tab = Arc::clone(tab);
        self.detach(async move {
            while painting.load(Ordering::Relaxed) && !tab.state().closing {
                let captured = tab
                    .cdp
                    .send("Page.captureScreenshot", desktop_paint_capture())
                    .await;
                if captured.is_err() {
                    return;
                }
                tokio::task::yield_now().await;
            }
        });
        waiting
    }

    pub(super) async fn handle_request(
        self: &Arc<Self>,
        connection_id: String,
        request: PreviewAutomationRequest,
    ) {
        let deadline_ms = self.clock.performance_now() + request.timeout_ms as f64;
        let outcome = self.run_operation(&request, deadline_ms).await;
        self.mark_used(&request);
        let (ok, result, error) = match outcome {
            Ok(result) => (true, result, None),
            Err(cause) => {
                let error = to_operation_error(cause.as_ref(), None);
                (
                    false,
                    None,
                    Some(PreviewAutomationResponseError {
                        tag: error.tag,
                        message: error.message,
                        detail: error.detail,
                    }),
                )
            }
        };
        self.broker.respond(PreviewAutomationResponse {
            client_id: SERVER_BROWSER_AUTOMATION_CLIENT_ID.to_owned(),
            connection_id,
            request_id: request.request_id,
            ok,
            result,
            error,
        });
    }

    pub(super) async fn mirror_manager_event(self: &Arc<Self>, event: PreviewEvent) {
        match event {
            PreviewEvent::Opened { snapshot, .. }
                if snapshot.runtime == Some(PreviewRuntime::Server) =>
            {
                let key = tab_key(&snapshot.thread_id, &snapshot.tab_id);
                let wanted = snapshot.automation_owner.is_none() || {
                    let state = lock(&self.state);
                    state.pending_tabs.contains_key(&key) || state.tabs.contains_key(&key)
                };
                if wanted {
                    let _ = self.ensure_tab(snapshot).await;
                }
            }
            PreviewEvent::Closed {
                thread_id, tab_id, ..
            } => {
                let key = tab_key(&thread_id, &tab_id);
                let tab = {
                    let mut state = lock(&self.state);
                    let tab = state.tabs.get(&key).cloned();
                    if tab.is_some() {
                        state.closed_sessions.insert(key.clone());
                    } else if state.pending_tabs.contains_key(&key) {
                        state.closed_pending_tabs.insert(key.clone());
                    }
                    tab
                };
                if let Some(tab) = tab {
                    self.drop_tab(&tab, false, false);
                    lock(&self.state).closed_sessions.remove(&key);
                }
            }
            PreviewEvent::Resized {
                thread_id,
                tab_id,
                snapshot,
                request,
                ..
            } => {
                if let Some(tab) = self.tab(&thread_id, &tab_id) {
                    self.mirror_setting(&tab, snapshot, request).await;
                }
            }
            _ => {}
        }
    }

    async fn mirror_setting(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        snapshot: PreviewSessionSnapshot,
        request: Option<PreviewResizeRequest>,
    ) {
        let viewport = snapshot
            .viewport
            .clone()
            .unwrap_or(PreviewViewportSetting::Fill);
        // Desktop tabs only record the setting, so status need not wait behind an agent action.
        if tab.desktop.is_some() {
            tab.state().setting = viewport.clone();
        }
        let (inner, applied) = (Arc::clone(self), Arc::clone(tab));
        let result = tab
            .control
            .system(move || async move {
                let tab = &applied;
                let equal = viewport_settings_equal(&viewport, &tab.state().setting);
                if !equal {
                    inner.apply_setting(tab, viewport).await?;
                }
                inner.apply_rendering(tab, &snapshot).await?;
                let clear = match request.as_ref().and_then(|request| request.clear) {
                    Some(PreviewAdjustClear::Cookies) => Some("Network.clearBrowserCookies"),
                    Some(PreviewAdjustClear::Cache) => Some("Network.clearBrowserCache"),
                    None => None,
                };
                if let Some(clear) = clear {
                    tab.cdp.send(clear, json!({})).await.map_err(cdp_error)?;
                }
                if request.and_then(|request| request.hard_reload) == Some(true) {
                    tab.state().pending_initial_request_url = None;
                    inner.leave_busy_page(tab, &tab.cdp, None).await?;
                    tab.cdp
                        .send("Page.reload", json!({ "ignoreCache": true }))
                        .await
                        .map_err(cdp_error)?;
                }
                Ok(())
            })
            .await;
        if let Err(cause) = result {
            tracing::warn!(cause = %cause, "server preview could not apply a tab setting");
        }
    }

    pub(super) async fn release_viewer_input(
        viewer: &ViewerState,
        session: &dyn BrowserCdpSession,
    ) {
        let (keys, buttons) = {
            let mut input = lock(&viewer.input);
            input.requested_size = None;
            (
                std::mem::take(&mut input.pressed_keys),
                std::mem::take(&mut input.pressed_buttons),
            )
        };
        for (key, code) in keys.into_values() {
            let _ = session
                .send(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyUp", "key": key, "code": code }),
                )
                .await;
        }
        for (button, (x, y)) in buttons {
            let _ = session
                .send(
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mouseReleased",
                        "button": button,
                        "x": js_number(x),
                        "y": js_number(y),
                        "buttons": 0,
                        "clickCount": 1,
                    }),
                )
                .await;
        }
    }

    /// Answers with the copy read a copy or cut key started; it runs outside the input queue.
    pub(super) async fn dispatch_viewer_input(
        self: Arc<Self>,
        tab: Arc<ServerTab>,
        session: Arc<dyn BrowserCdpSession>,
        viewer: Arc<ViewerState>,
        message: Value,
    ) -> Result<Option<Promise<()>>, SharedError> {
        let field = |name: &str| num(message.get(name), 0.0);
        match text(&message, "type").unwrap_or_default() {
            "mouse" => dispatch_mouse(session.as_ref(), &viewer, &message).await?,
            "wheel" => {
                lock(&viewer.input).scrolled_at = self.clock.now_ms();
                session
                    .send(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseWheel",
                            "x": js_number(field("x")),
                            "y": js_number(field("y")),
                            "deltaX": js_number(field("deltaX")),
                            "deltaY": js_number(field("deltaY")),
                            "modifiers": modifiers_of(&message),
                        }),
                    )
                    .await
                    .map_err(cdp_error)?;
            }
            "key" => {
                return self
                    .dispatch_key(&tab, session.as_ref(), &viewer, &message)
                    .await;
            }
            "text" => {
                if let Some(text) = text(&message, "text").filter(|text| !text.is_empty()) {
                    let text = ortres_provider::acp_content::utf16_prefix(text, 10_000);
                    session
                        .send("Input.insertText", json!({ "text": text }))
                        .await
                        .map_err(cdp_error)?;
                }
            }
            "resize" => self.resize_for_viewer(&tab, &viewer, &message).await?,
            "viewport" => {
                let setting = decode_viewport_setting(message.get("setting"))?;
                self.manager
                    .resize(PreviewResizeInput {
                        thread_id: tab.thread_id.clone(),
                        tab_id: tab.tab_id.clone(),
                        viewport: setting.clone(),
                    })
                    .map_err(manager_error)?;
                self.apply_setting(&tab, setting).await?;
            }
            // A stalled navigation must not block a corrected URL or further viewer input; only the
            // bounded wait for a page script that never yields comes first.
            "navigate" => {
                if let Some(url) = text(&message, "url") {
                    let url = normalized_url(url)?;
                    tab.state().pending_initial_request_url = None;
                    self.leave_busy_page(&tab, &session, None).await?;
                    self.follow_navigation(&tab, tab.page.goto(&url, VIEWER_NAVIGATION_OPTIONS));
                }
            }
            "history" => {
                tab.state().pending_initial_request_url = None;
                self.leave_busy_page(&tab, &session, None).await?;
                let navigation = if field("delta") < 0.0 {
                    tab.page.go_back(VIEWER_NAVIGATION_OPTIONS)
                } else {
                    tab.page.go_forward(VIEWER_NAVIGATION_OPTIONS)
                };
                self.follow_navigation(&tab, navigation);
            }
            "stopLoading" => {
                let generation = {
                    let mut state = tab.state();
                    state.stopped_generation = Some(state.navigation_generation);
                    state.navigation_generation
                };
                session
                    .send("Page.stopLoading", json!({}))
                    .await
                    .map_err(cdp_error)?;
                // Stopping a committed document need not emit Playwright's load or requestfailed
                // events.
                self.settle_stopped_navigation(&tab, generation);
            }
            "reload" => self.reload_for_viewer(&tab, &session, &message).await?,
            "probe" => {
                let (x, y) = (field("x"), field("y"));
                let answer = session
                    .send(
                        "Runtime.evaluate",
                        json!({
                            "expression": format!(
                                "({EDITABLE_AT_POINT_SCRIPT})({}, {})",
                                js_number(x),
                                js_number(y)
                            ),
                            "returnByValue": true,
                        }),
                    )
                    .await
                    .map_err(cdp_error)?;
                viewer.push(ServerBrowserViewerOutput::Probe {
                    x,
                    y,
                    editable: answer.pointer("/result/value").and_then(Value::as_bool)
                        == Some(true),
                });
            }
            _ => {}
        }
        Ok(None)
    }

    async fn dispatch_key(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        session: &dyn BrowserCdpSession,
        viewer: &Arc<ViewerState>,
        message: &Value,
    ) -> Result<Option<Promise<()>>, SharedError> {
        let modifiers = modifiers_of(message);
        let key = text(message, "key").unwrap_or_default();
        let code = text(message, "code").unwrap_or_default();
        let pressed = if code.is_empty() { key } else { code };
        if text(message, "action") == Some("up") {
            session
                .send(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyUp", "key": key, "code": code, "modifiers": modifiers }),
                )
                .await
                .map_err(cdp_error)?;
            lock(&viewer.input).pressed_keys.shift_remove(pressed);
            return Ok(None);
        }
        let command = editing_command(key, modifiers);
        let copying = tab.desktop.is_none() && matches!(command, Some("copy" | "cut"));
        // Copy keys get disjoint millisecond windows so each frame's copy belongs to one key.
        if copying {
            let keyed_until = tab.state().copy_keyed_until;
            while self.clock.now_ms() <= keyed_until {
                self.sleep_until(keyed_until + 1).await;
            }
        }
        let since = self.clock.now_ms();
        let mut event = json!({
            "type": "rawKeyDown",
            "key": key,
            "code": code,
            "modifiers": modifiers,
            "windowsVirtualKeyCode": js_number(num(message.get("keyCode"), virtual_key_code(key))),
        });
        if let Some(text) = text(message, "text").filter(|text| !text.is_empty()) {
            event["type"] = json!("keyDown");
            event["text"] = json!(text);
            event["unmodifiedText"] = json!(text);
        }
        if let Some(command) = command {
            event["commands"] = json!([command]);
        }
        session
            .send("Input.dispatchKeyEvent", event)
            .await
            .map_err(cdp_error)?;
        lock(&viewer.input)
            .pressed_keys
            .insert(pressed.to_owned(), (key.to_owned(), code.to_owned()));
        if !copying {
            return Ok(None);
        }
        let until = self.clock.now_ms();
        tab.state().copy_keyed_until = until;
        // A busy frame answers late; its read must not hold later input.
        let (copied_tab, viewer) = (Arc::clone(tab), Arc::clone(viewer));
        Ok(Some(tab.copy_reads.then(self, async move {
            if let Some(text) = Self::take_copied_text(&copied_tab, since, until).await {
                viewer.push(ServerBrowserViewerOutput::Clipboard { text });
            }
        })))
    }

    async fn resize_for_viewer(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        viewer: &ViewerState,
        message: &Value,
    ) -> Result<(), SharedError> {
        let side = |name: &str, limit: f64| {
            crate::usage_aggregator::js_round(num(message.get(name), 0.0)).min(limit)
        };
        let size = Size {
            width: side("width", 3840.0),
            height: side("height", 2160.0),
        };
        if size.width < 100.0 || size.height < 100.0 {
            return Ok(());
        }
        lock(&viewer.input).requested_size = Some(RequestedSize {
            size,
            order: Self::next_sequence(&self.viewer_resize_order),
        });
        let fills = matches!(tab.state().setting, PreviewViewportSetting::Fill);
        if !fills || tab.desktop.is_some() || tab.viewport_size() == Some(size) {
            return Ok(());
        }
        tab.page.set_viewport_size(size).await.map_err(page_error)?;
        self.apply_zoom(tab).await?;
        self.broadcast_viewport(tab).await;
        Ok(())
    }

    async fn reload_for_viewer(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        session: &Arc<dyn BrowserCdpSession>,
        message: &Value,
    ) -> Result<(), SharedError> {
        let crashed_url = {
            let mut state = tab.state();
            state.pending_initial_request_url = None;
            state
                .crash
                .as_ref()
                .map(|crash| state.crashed_url.clone().unwrap_or(crash.url.clone()))
        };
        if let Some(url) = crashed_url {
            self.follow_navigation(tab, tab.page.goto(&url, VIEWER_NAVIGATION_OPTIONS));
            return Ok(());
        }
        self.leave_busy_page(tab, session, None).await?;
        if message.get("ignoreCache").and_then(Value::as_bool) == Some(true) {
            session
                .send("Page.reload", json!({ "ignoreCache": true }))
                .await
                .map_err(cdp_error)?;
            return Ok(());
        }
        self.follow_navigation(tab, tab.page.reload(VIEWER_NAVIGATION_OPTIONS));
        Ok(())
    }

    /// `control.trackUntilHandoff(navigation)`.
    fn follow_navigation(&self, tab: &ServerTab, navigation: PageResult<()>) {
        tab.control.track_until_handoff(self.promise(
            async move {
                let _ = navigation.await;
            },
            (),
        ));
    }
}

async fn dispatch_mouse(
    session: &dyn BrowserCdpSession,
    viewer: &ViewerState,
    message: &Value,
) -> Result<(), SharedError> {
    let action = text(message, "action");
    let kind = match action {
        Some("down") => "mousePressed",
        Some("up") => "mouseReleased",
        _ => "mouseMoved",
    };
    let button = match text(message, "button") {
        Some("left") => "left",
        Some("middle") => "middle",
        Some("right") => "right",
        _ => "none",
    };
    let (x, y) = (num(message.get("x"), 0.0), num(message.get("y"), 0.0));
    let click_count = if kind == "mouseMoved" { 0.0 } else { 1.0 };
    session
        .send(
            "Input.dispatchMouseEvent",
            json!({
                "type": kind,
                "x": js_number(x),
                "y": js_number(y),
                "button": button,
                "buttons": js_number(num(message.get("buttons"), 0.0)),
                "clickCount": js_number(num(message.get("clickCount"), click_count)),
                "modifiers": modifiers_of(message),
            }),
        )
        .await
        .map_err(cdp_error)?;
    if button != "none" {
        let mut input = lock(&viewer.input);
        if action == Some("down") {
            input.pressed_buttons.insert(button, (x, y));
        } else if action == Some("up") {
            input.pressed_buttons.shift_remove(button);
        }
    }
    Ok(())
}

/// `key.length === 1 ? key.toUpperCase().charCodeAt(0) : 0`.
fn virtual_key_code(key: &str) -> f64 {
    if key.encode_utf16().count() != 1 {
        return 0.0;
    }
    key.to_uppercase()
        .encode_utf16()
        .next()
        .map_or(0.0, f64::from)
}
