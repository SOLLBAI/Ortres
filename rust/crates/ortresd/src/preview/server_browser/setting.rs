use std::sync::Weak;

use futures::StreamExt;
use serde_json::json;

use super::resolve_navigation_url::{decode_base64, text};
use super::viewer_state::{IDLE_SWEEP_INTERVAL_MS, ViewerInput, js_number, modifiers_of, num};
use super::*;
use crate::mcp::preview_automation_broker::{
    PreviewAutomationConnectOptions, PreviewAutomationHost,
    PreviewAutomationOperation as Operation, PreviewAutomationStreamEvent,
    SERVER_BROWSER_AUTOMATION_CLIENT_ID,
};
use crate::usage_aggregator::js_round;

/// `PREVIEW_AUTOMATION_SERVER_OPERATIONS`.
const PREVIEW_AUTOMATION_SERVER_OPERATIONS: [Operation; 20] = [
    Operation::Status,
    Operation::Open,
    Operation::Navigate,
    Operation::Snapshot,
    Operation::Click,
    Operation::Type,
    Operation::Press,
    Operation::Scroll,
    Operation::Evaluate,
    Operation::WaitFor,
    Operation::RecordingStart,
    Operation::RecordingStop,
    Operation::Resize,
    Operation::SetColorScheme,
    Operation::Dialog,
    Operation::Close,
    Operation::Upload,
    Operation::Hover,
    Operation::Select,
    Operation::Drag,
];

/// One viewer's stream of the page. Every change of its parameters waits for the one before.
pub(super) struct Screencast {
    inner: Weak<Inner>,
    tab: Weak<ServerTab>,
    session: Arc<dyn BrowserCdpSession>,
    params: Chain,
    /// `screencastScale`.
    scale: Arc<Mutex<f64>>,
    quality: f64,
    max_width: f64,
    max_height: f64,
}

const PAGE_SWAPPING: &str = "Not attached to an active page";
const SCREENCAST_START_RETRIES: usize = 40;
const SCREENCAST_START_RETRY_MS: f64 = 50.0;

impl Screencast {
    fn start(&self, scale: f64) -> BoxFuture<'static, ()> {
        *lock(&self.scale) = scale;
        let Some(inner) = self.inner.upgrade() else {
            return async {}.boxed();
        };
        let (tab, session) = (self.tab.clone(), Arc::clone(&self.session));
        let (scale, quality) = (Arc::clone(&self.scale), self.quality);
        let (max_width, max_height) = (self.max_width, self.max_height);
        let clock = Arc::clone(&inner.clock);
        let stopped = move || tab.upgrade().is_none_or(|tab| tab.state().capturing > 0);
        self.params
            .then(&inner, async move {
                if stopped() {
                    return;
                }
                let _ = session.send("Page.stopScreencast", json!({})).await;
                let scale = *lock(&scale);
                let quality = if scale < 1.0 {
                    quality.min(SCREENCAST_MOTION_QUALITY)
                } else {
                    quality
                };
                let params = json!({
                    "format": "jpeg",
                    "quality": js_number(quality),
                    "maxWidth": js_number(js_round(max_width * scale).max(1.0)),
                    "maxHeight": js_number(js_round(max_height * scale).max(1.0)),
                });
                // Chrome refuses while a navigation swaps the page, and would then never send a frame.
                for _ in 0..SCREENCAST_START_RETRIES {
                    let started = session.send("Page.startScreencast", params.clone()).await;
                    if !started.is_err_and(|error| error.contains(PAGE_SWAPPING)) {
                        return;
                    }
                    clock.sleep(SCREENCAST_START_RETRY_MS).await;
                    if stopped() {
                        return;
                    }
                }
            })
            .boxed()
    }

    pub fn pause(&self) -> BoxFuture<'static, ()> {
        let Some(inner) = self.inner.upgrade() else {
            return async {}.boxed();
        };
        let session = Arc::clone(&self.session);
        self.params
            .then(&inner, async move {
                let _ = session.send("Page.stopScreencast", json!({})).await;
            })
            .boxed()
    }

    pub fn resume(&self) -> BoxFuture<'static, ()> {
        let scale = *lock(&self.scale);
        self.start(scale)
    }
}

impl ViewerOutputQueue {
    /// Adds `next`, or answers with the output a full queue had no room for. State a stalled viewer
    /// cannot miss compacts its backlog instead, under the queue's lock so that an older compaction
    /// can never land after a newer one.
    fn push(&self, next: ServerBrowserViewerOutput) -> Vec<ServerBrowserViewerOutput> {
        let mut queued = lock(&self.items);
        if queued.len() < VIEWER_OUTPUT_LIMIT {
            queued.push_back(next);
            self.ready.notify_one();
            return Vec::new();
        }
        if !matches!(
            next.tag(),
            "gone" | "reconnect" | "control" | "viewport" | "fileChooser"
        ) {
            return vec![next];
        }
        queued.push_back(next);
        // Without its latest size and control the viewer cannot map input at all.
        let (mut control, mut viewport) = (None, None);
        let mut frames = Vec::new();
        let mut rest = VecDeque::new();
        for item in queued.drain(..) {
            match item {
                ServerBrowserViewerOutput::Frame { .. } => frames.push(item),
                ServerBrowserViewerOutput::Control { .. } => control = Some(item),
                ServerBrowserViewerOutput::Viewport { .. } => viewport = Some(item),
                item => rest.push_back(item),
            }
        }
        let state: Vec<_> = [control, viewport].into_iter().flatten().collect();
        // Everything else is one-time; if it no longer fits, the oldest goes first.
        let excess = (rest.len() + state.len()).saturating_sub(VIEWER_OUTPUT_LIMIT);
        queued.extend(rest.into_iter().skip(excess));
        queued.extend(state);
        self.ready.notify_one();
        frames
    }
}

impl ViewerState {
    pub fn push(&self, next: ServerBrowserViewerOutput) {
        for dropped in self.output.push(next) {
            // Dropped frames must still release Chromium.
            if let ServerBrowserViewerOutput::Frame { ack, .. } = dropped
                && let Some(inner) = self.screencast.inner.upgrade()
            {
                inner.detach(ack());
            }
        }
    }
}

/// What one viewer's stream knows about the frames it got.
#[derive(Default)]
struct StreamedFrames {
    in_flight: i64,
    may_have_dropped: bool,
    motion: bool,
    recent: VecDeque<i64>,
    started: bool,
}

/// A viewer's own CDP session. Dropping it ends the stream.
pub(super) struct ViewerSession {
    inner: Arc<Inner>,
    cdp: Arc<dyn BrowserCdpSession>,
    ended: bool,
}

impl ViewerSession {
    async fn end(mut self) {
        end_stream(Arc::clone(&self.cdp)).await;
        self.ended = true;
    }
}

impl Drop for ViewerSession {
    fn drop(&mut self) {
        if !self.ended {
            self.inner.detach(end_stream(Arc::clone(&self.cdp)));
        }
    }
}

async fn end_stream(cdp: Arc<dyn BrowserCdpSession>) {
    let _ = cdp.send("Page.stopScreencast", json!({})).await;
    let _ = cdp.detach().await;
}

impl ServerBrowser {
    /// Streams the tab to a new viewer until the answer is dropped.
    pub async fn attach_viewer(
        &self,
        input: AttachViewerInput,
    ) -> Result<ServerBrowserViewer, ServerBrowserError> {
        let inner = &self.inner;
        let tab = inner.find_tab(&input.thread_id, &input.tab_id).await?;
        let launch_error = |cause| ServerBrowserError::Launch(ServerBrowserLaunchError { cause });
        // On its own task, so a caller that goes away cannot leave the session open.
        let opening = {
            let (inner, opened) = (
                Arc::clone(inner),
                tab.page.context().new_cdp_session(tab.page.as_ref()),
            );
            self.inner.runtime.spawn(async move {
                let cdp = opened.await.map_err(viewer_state::page_error)?;
                Ok(ViewerSession {
                    inner,
                    cdp,
                    ended: false,
                })
            })
        };
        let session = match opening.await {
            Ok(session) => session.map_err(launch_error)?,
            Err(error) => return Err(launch_error(Arc::new(error))),
        };
        let viewer = Arc::new(ViewerState {
            id: uuid::Uuid::new_v4().to_string(),
            can_operate: input.can_operate,
            output: Arc::default(),
            screencast: Screencast {
                inner: Arc::downgrade(inner),
                tab: Arc::downgrade(&tab),
                session: Arc::clone(&session.cdp),
                params: Chain::new(),
                scale: Arc::new(Mutex::new(1.0)),
                quality: js_round(input.quality).clamp(1.0, 100.0),
                max_width: input.max_width,
                max_height: input.max_height,
            },
            input: Mutex::new(ViewerInput::default()),
        });
        {
            let mut state = tab.state();
            // The tab told its viewers it is gone before this one was among them.
            if state.closing {
                return Err(launch_error(js_error("The preview tab closed.")));
            }
            state.viewers.push(Arc::clone(&viewer));
        }
        let attached = ServerBrowserViewer {
            output: Arc::clone(&viewer.output),
            inner: Arc::clone(inner),
            tab: Arc::clone(&tab),
            viewer: Arc::clone(&viewer),
            session: Some(session),
            settle_timer: Arc::default(),
        };
        tab.viewer_attached.send_modify(|changes| *changes += 1);
        inner.report_live_tabs();
        if input.can_operate && tab.agent_id.is_none() && tab.control.controller().is_none() {
            // Fails when another viewer took control in between; this one then only watches.
            let _ = tab.control.take(&viewer.id).await;
        }
        Inner::broadcast_control(&tab);
        Inner::push_file_chooser(&tab);
        let frames = attached.follow_screencast();
        let (measuring, measured) = (Arc::clone(inner), Arc::clone(&tab));
        inner.detach(async move { measuring.broadcast_viewport(&measured).await });
        viewer.screencast.start(1.0).await;
        // An idle page does not repaint for a new screencast, so the viewer starts from a still
        // unless a live frame beat it.
        if !lock(&frames).started {
            let still = Arc::clone(inner);
            inner.detach(async move { still.push_still(&tab, &viewer).await });
        }
        Ok(attached)
    }

    pub async fn clear_profile(&self, profile_id: &str) -> Result<(), PreviewClearProfileError> {
        self.inner
            .contexts
            .clear_profile(profile_id)
            .await
            .map_err(|cause| PreviewClearProfileError {
                profile_id: profile_id.to_owned(),
                cause,
            })
    }

    /// Starts the loops `make` forks.
    pub(super) fn start(
        inner: Arc<Inner>,
        agent_turns: broadcast::Receiver<PreviewAgentTurnChange>,
    ) -> Self {
        let closing = Arc::downgrade(&inner);
        let before_close =
            inner
                .manager
                .register_before_close(move |snapshots| match closing.upgrade() {
                    Some(inner) => inner.before_close(snapshots),
                    None => async {}.boxed(),
                });
        // Subscribe before spawning: a tab opened right after startup would otherwise publish its
        // `opened` event to no one and never load.
        let mut manager_events =
            unbounded(&inner, inner.manager.subscribe_events().into_receiver());
        let mut agent_turns = unbounded(&inner, agent_turns);
        let mut detached = inner.desktop_channel.detached();
        let mut attached = inner.desktop_channel.attached();
        let mut tasks = Vec::new();
        let mut run = |work: BoxFuture<'static, ()>| {
            tasks.push(inner.runtime.spawn(work).abort_handle());
        };
        let mirroring = Arc::clone(&inner);
        run(async move {
            while let Some(event) = manager_events.recv().await {
                mirroring
                    .mirror_manager_event(Arc::unwrap_or_clone(event))
                    .await;
            }
        }
        .boxed());
        let dropping = Arc::clone(&inner);
        run(async move {
            while let Some(key) = detached.next().await {
                if let Some(tab) = dropping.tab(&key.thread_id, &key.tab_id)
                    && tab.desktop.is_some()
                {
                    dropping.drop_tab(&tab, false, false);
                }
            }
        }
        .boxed());
        // The desktop keeps the tabs an agent uses focused until its turn ends, not just per command.
        let turning = Arc::clone(&inner);
        run(async move {
            while let Some(change) = agent_turns.recv().await {
                turning
                    .desktop_channel
                    .turn(change.thread_id, change.active)
                    .await;
            }
        }
        .boxed());
        // Reconnect returned pages immediately so all clients keep receiving URL and title changes.
        let returning = Arc::clone(&inner);
        run(async move {
            while let Some(key) = attached.next().await {
                if returning.tab(&key.thread_id, &key.tab_id).is_none()
                    && let Some(snapshot) = returning.server_session(&key.thread_id, &key.tab_id)
                {
                    let _ = returning.ensure_tab(snapshot).await;
                }
            }
        }
        .boxed());
        let sweeping = Arc::clone(&inner);
        run(async move {
            loop {
                sweeping.close_idle_agent_tabs();
                sweeping.clock.sleep(IDLE_SWEEP_INTERVAL_MS).await;
            }
        }
        .boxed());
        // The broker disconnects timed-out hosts, including slow first installs. Reconnect.
        let hosting = Arc::clone(&inner);
        run(async move {
            loop {
                hosting.host_session().await;
                hosting.clock.sleep(HOST_RECONNECT_DELAY_MS).await;
            }
        }
        .boxed());
        Self {
            inner,
            running: Mutex::new(Some(Running {
                tasks,
                before_close,
            })),
        }
    }

    /// Closes the browser and waits for it.
    pub async fn close(&self) {
        self.shut_down().await;
    }

    fn shut_down(&self) -> Promise<()> {
        let Some(running) = lock(&self.running).take() else {
            return async {}.boxed().shared();
        };
        let inner = Arc::clone(&self.inner);
        self.inner.promise(
            async move {
                inner.contexts.close().await;
                for task in running.tasks {
                    task.abort();
                }
                drop(running.before_close);
            },
            (),
        )
    }
}

impl Drop for ServerBrowser {
    fn drop(&mut self) {
        drop(self.shut_down());
    }
}

/// The manager's and the agents' events come from a bounded channel; the work they start can wait
/// for a browser launch, so they queue here without a limit.
fn unbounded<T: Clone + Send + 'static>(
    inner: &Inner,
    mut events: broadcast::Receiver<T>,
) -> tokio::sync::mpsc::UnboundedReceiver<T> {
    let (queue, queued) = tokio::sync::mpsc::unbounded_channel();
    inner.detach(async move {
        loop {
            let event = tokio::select! {
                () = queue.closed() => return,
                event = events.recv() => event,
            };
            match event {
                Ok(event) => {
                    if queue.send(event).is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!(missed, "server preview missed events");
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
    queued
}

impl Inner {
    /// `hostSession`: serves the broker's requests until it disconnects this host.
    async fn host_session(self: &Arc<Self>) {
        let mut events = self.broker.connect(
            PreviewAutomationHost {
                client_id: SERVER_BROWSER_AUTOMATION_CLIENT_ID.to_owned(),
                environment_id: self.environment_id.clone(),
                supported_operations: Some(PREVIEW_AUTOMATION_SERVER_OPERATIONS.to_vec()),
            },
            Some(PreviewAutomationConnectOptions {
                preferred: Some(true),
            }),
        );
        while let Some(event) = events.next().await {
            match event {
                PreviewAutomationStreamEvent::Connected { connection_id } => {
                    lock(&self.state).host_connection_id = Some(connection_id);
                    self.report_live_tabs();
                }
                PreviewAutomationStreamEvent::Request {
                    connection_id,
                    request,
                } => {
                    let inner = Arc::clone(self);
                    self.detach(async move { inner.handle_request(connection_id, request).await });
                }
            }
        }
    }

    async fn push_still(self: &Arc<Self>, tab: &Arc<ServerTab>, viewer: &ViewerState) {
        let quality = viewer.screencast.quality as u32;
        let still = Self::with_capture_lock(tab, async {
            let captured = self.promise(
                self.page_operations
                    .capture_viewport(Arc::clone(&viewer.screencast.session), quality),
                Err(js_error("The preview tab closed.")),
            );
            self.within(captured, VIEWER_STILL_TIMEOUT_MS)
                .await
                .transpose()
        })
        .await;
        if let Ok(Some(data)) = still
            && !data.is_empty()
        {
            viewer.push(ServerBrowserViewerOutput::Frame {
                data: decode_base64(&data),
                ack: Arc::new(|| async {}.boxed()),
            });
        }
    }

    /// `ack` of a streamed frame: paced, so a fast viewer still gets no more than about 30 a second.
    fn frame_ack(
        self: &Arc<Self>,
        cdp: Arc<dyn BrowserCdpSession>,
        frames: Arc<Mutex<StreamedFrames>>,
        arrived_at: i64,
        session_id: Option<Value>,
    ) -> FrameAck {
        let inner = Arc::clone(self);
        Arc::new(move || {
            let inner = Arc::clone(&inner);
            let (cdp, frames) = (Arc::clone(&cdp), Arc::clone(&frames));
            let params = json!({ "sessionId": session_id });
            async move {
                inner.sleep_until(arrived_at + SCREENCAST_ACK_PACE_MS).await;
                lock(&frames).in_flight -= 1;
                let _ = cdp.send("Page.screencastFrameAck", params).await;
            }
            .boxed()
        })
    }
}

impl ServerBrowserViewer {
    fn follow_screencast(&self) -> Arc<Mutex<StreamedFrames>> {
        let frames = Arc::new(Mutex::new(StreamedFrames::default()));
        let cdp = &self.viewer.screencast.session;
        let session = Arc::downgrade(cdp);
        let (inner, tab) = (Arc::downgrade(&self.inner), Arc::downgrade(&self.tab));
        let viewer = Arc::downgrade(&self.viewer);
        let settle_timer = Arc::clone(&self.settle_timer);
        let streamed = Arc::clone(&frames);
        cdp.on(
            "Page.screencastFrame",
            Box::new(move |frame| {
                let (Some(inner), Some(tab), Some(viewer), Some(session)) = (
                    inner.upgrade(),
                    tab.upgrade(),
                    viewer.upgrade(),
                    session.upgrade(),
                ) else {
                    return;
                };
                let arrived_at = inner.clock.now_ms();
                let scrolled_at = lock(&viewer.input).scrolled_at;
                if let Some(scale) = lock(&streamed).arrive(arrived_at, scrolled_at) {
                    drop(viewer.screencast.start(scale));
                }
                let settled = Arc::clone(&streamed);
                let (settling, still) = (Arc::clone(&inner), Arc::clone(&viewer));
                let timer = inner.set_timeout(SCREENCAST_SETTLE_MS as f64, move || {
                    let was_moving = {
                        let mut frames = lock(&settled);
                        if !frames.motion && !frames.may_have_dropped {
                            return;
                        }
                        frames.may_have_dropped = false;
                        if frames.motion {
                            frames.recent.clear();
                        }
                        std::mem::take(&mut frames.motion)
                    };
                    if was_moving {
                        drop(still.screencast.start(1.0));
                    }
                    let pushing = Arc::clone(&settling);
                    settling.detach(async move { pushing.push_still(&tab, &still).await });
                });
                if let Some(earlier) = lock(&settle_timer).replace(timer) {
                    earlier.abort();
                }
                viewer.push(ServerBrowserViewerOutput::Frame {
                    data: decode_base64(text(&frame, "data").unwrap_or_default()),
                    ack: inner.frame_ack(
                        session,
                        Arc::clone(&streamed),
                        arrived_at,
                        frame.get("sessionId").cloned(),
                    ),
                });
            }),
        );
        frames
    }

    /// Sends one message from the viewer. It takes its place in the tab's queue at once; the
    /// returned future ends when the page has handled it.
    pub fn input(&self, raw: Value) -> BoxFuture<'static, ()> {
        if !self.viewer.can_operate || !(raw.is_object() || raw.is_array()) {
            return async {}.boxed();
        }
        let (tab, viewer) = (&self.tab, &self.viewer);
        let handled = match text(&raw, "type") {
            Some("takeControl") => {
                let taking = tab.control.take(&viewer.id);
                Inner::broadcast_control(tab);
                let tab = Arc::clone(tab);
                async move {
                    taking.await?;
                    Inner::push_file_chooser(&tab);
                    Ok(())
                }
                .boxed()
            }
            Some("releaseControl") => {
                let releasing = tab.control.release(&viewer.id, self.release_input());
                Inner::broadcast_control(tab);
                releasing
            }
            Some("dialog")
                if tab.control.controller().as_deref() == Some(viewer.id.as_str())
                    && raw.get("accept").is_some_and(Value::is_boolean) =>
            {
                let accept = raw.get("accept").and_then(Value::as_bool) == Some(true);
                let prompt_text = text(&raw, "promptText").map(str::to_owned);
                let tab = Arc::clone(tab);
                async move { Inner::resolve_dialog(&tab, accept, prompt_text).await }.boxed()
            }
            _ => self.dispatch(raw),
        };
        let tab = Arc::clone(tab);
        self.inner
            .promise(
                async move {
                    if handled.await.is_err() {
                        Inner::broadcast_control(&tab);
                    }
                },
                (),
            )
            .boxed()
    }

    fn dispatch(&self, message: Value) -> BoxFuture<'static, Result<(), SharedError>> {
        let control = &self.tab.control;
        let viewer_id = &self.viewer.id;
        let inner = Arc::clone(&self.inner);
        let (tab, viewer) = (Arc::clone(&self.tab), Arc::clone(&self.viewer));
        let send = move |message: Value| {
            Arc::clone(&inner).dispatch_viewer_input(
                Arc::clone(&tab),
                Arc::clone(&viewer.screencast.session),
                Arc::clone(&viewer),
                message,
            )
        };
        let modifiers = modifiers_of(&message);
        let number = |name: &str| num(message.get(name), 0.0);
        match text(&message, "type") {
            Some("mouse")
                if text(&message, "action") == Some("move")
                    && text(&message, "button") == Some("none")
                    && message.get("buttons").and_then(Value::as_f64) == Some(0.0) =>
            {
                control.human_latest(
                    viewer_id,
                    &format!("hover:{modifiers}"),
                    message,
                    move |message| send(message).map(|sent| sent.map(drop)),
                    |_, next| next,
                )
            }
            Some("wheel") => {
                // A reversal stays separate so scrolling clamped at an edge behaves as if unmerged.
                let key = format!(
                    "wheel:{}:{}:{modifiers}:{}:{}",
                    number("x"),
                    number("y"),
                    sign(number("deltaX")),
                    sign(number("deltaY")),
                );
                control.human_latest(
                    viewer_id,
                    &key,
                    message,
                    move |message| send(message).map(|sent| sent.map(drop)),
                    |waiting, mut next| {
                        for delta in ["deltaX", "deltaY"] {
                            next[delta] =
                                js_number(num(waiting.get(delta), 0.0) + num(next.get(delta), 0.0));
                        }
                        next
                    },
                )
            }
            _ => {
                let sent = control.human(viewer_id, move || send(message));
                async move {
                    if let Some(copy_read) = sent.await? {
                        copy_read.await;
                    }
                    Ok(())
                }
                .boxed()
            }
        }
    }

    fn release_input(
        &self,
    ) -> impl FnOnce() -> BoxFuture<'static, Result<(), SharedError>> + Send + 'static {
        let viewer = Arc::clone(&self.viewer);
        move || {
            async move {
                Inner::release_viewer_input(&viewer, viewer.screencast.session.as_ref()).await;
                Ok(())
            }
            .boxed()
        }
    }

    /// Detaches and waits until the page let go of this viewer.
    pub async fn close(mut self) {
        self.detach().await;
    }

    fn detach(&mut self) -> Promise<()> {
        let Some(session) = self.session.take() else {
            return async {}.boxed().shared();
        };
        if let Some(timer) = lock(&self.settle_timer).take() {
            timer.abort();
        }
        let disconnected = self
            .tab
            .control
            .disconnect(&self.viewer.id, self.release_input());
        let (inner, tab) = (Arc::clone(&self.inner), Arc::clone(&self.tab));
        let viewer = Arc::clone(&self.viewer);
        self.inner.promise(
            async move {
                let _ = disconnected.await;
                tab.state()
                    .viewers
                    .retain(|attached| !Arc::ptr_eq(attached, &viewer));
                Inner::broadcast_control(&tab);
                inner.report_live_tabs();
                session.end().await;
            },
            (),
        )
    }
}

impl Drop for ServerBrowserViewer {
    fn drop(&mut self) {
        drop(self.detach());
    }
}

impl StreamedFrames {
    /// Counts a frame. Answers with the scale to stream at when the page starts or stops moving.
    fn arrive(&mut self, arrived_at: i64, scrolled_at: i64) -> Option<f64> {
        self.started = true;
        // Chromium may drop the final frame during a burst; a still follows when it settles.
        if self.in_flight > 0 {
            self.may_have_dropped = true;
        }
        self.in_flight += 1;
        self.recent.push_back(arrived_at);
        while self
            .recent
            .front()
            .is_some_and(|first| *first < arrived_at - SCREENCAST_MOTION_WINDOW_MS)
        {
            self.recent.pop_front();
        }
        let since_scroll = arrived_at - scrolled_at;
        if !self.motion
            && self.recent.len() >= SCREENCAST_MOTION_FRAMES
            && since_scroll < SCREENCAST_MOTION_WINDOW_MS
        {
            self.motion = true;
            return Some(0.5);
        }
        if self.motion && since_scroll > SCREENCAST_SETTLE_MS {
            self.motion = false;
            self.recent.clear();
            return Some(1.0);
        }
        None
    }
}

/// `Math.sign`.
fn sign(value: f64) -> i8 {
    if value > 0.0 {
        1
    } else if value < 0.0 {
        -1
    } else {
        0
    }
}
