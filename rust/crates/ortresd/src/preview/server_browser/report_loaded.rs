use std::sync::Weak;

use serde_json::json;

use super::viewer_state::{
    ABORTED_NAVIGATION_DOWNLOAD_WAIT_MS, AbortedNavigation, DesktopClose, PAGE_CLOSE_GRACE_MS,
    TITLE_WORLD, TabState, TitleWatch, cdp_error, fixed_viewport_size, page_error, push_bounded,
    reported_url, tab_key, title_change,
};
use super::*;
use crate::mcp::preview_automation_broker::{
    PreviewAutomationHostFocus, PreviewAutomationLiveTab, SERVER_BROWSER_AUTOMATION_CLIENT_ID,
};
use crate::pdf_document_navigation::{install_pdf_document_navigation, is_pdf_asset_url};
use crate::preview::manager::{
    PreviewAppearancePreference, PreviewCloseInput, PreviewListInput, PreviewNavStatus,
    PreviewRuntime, PreviewSessionSnapshot, PreviewViewportSetting,
};
use crate::preview::server_browser_page::net_error_codes::parse_net_error;
use crate::preview::server_browser_page::{
    console_text, invalidate_refs, to_operation_error, without_data_payload,
};
use crate::preview::session_control::SessionControl;
use crate::usage_aggregator::js_round;
use ortres_provider::acp_content::utf16_prefix;
use ortres_shared::app_links::app_link_url;

/// `INCOGNITO_BROWSER_PROFILE_ID`.
pub(super) const INCOGNITO_BROWSER_PROFILE_ID: &str = "incognito";

/// Closes something a tab that never opened leaves behind.
type Close = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

#[rustfmt::skip]
const PAGEHIDE_SCRIPT: &str = r#"(name) => {
  const target = globalThis;
  target.addEventListener("pagehide", () => Reflect.apply(Reflect.get(target, name), target, []));
}"#;

impl Inner {
    pub(super) fn report_loaded(self: &Arc<Self>, tab: &Arc<ServerTab>) -> BoxFuture<'static, ()> {
        let inner = Arc::clone(self);
        let tab = Arc::clone(tab);
        async move {
            let url = tab.page.url();
            // Chromium's error page loads after `requestfailed` and must not clear LoadFailed.
            if url == "about:blank" || url.starts_with("chrome-error://") {
                return;
            }
            // A navigation that starts and fails during the title read leaves the URL unchanged.
            let before = |state: &TabState| (state.navigation_generation, state.load_error.clone());
            let started = before(&tab.state());
            let title = tab.page.title().await.unwrap_or_default();
            let title = utf16_prefix(&title, viewer_state::TITLE_LIMIT).to_owned();
            {
                let state = tab.state();
                if before(&state) != started || state.loading || tab.page.url() != url {
                    return;
                }
            }
            inner.report(
                &tab,
                PreviewNavStatus::Success {
                    url: reported_url(&url),
                    title: title.clone(),
                },
            );
            let watching = Arc::clone(&inner);
            inner.detach(async move { watching.watch_title(&tab, title).await });
        }
        .boxed()
    }

    /// A title change fires no page event, so one watch per document reports the next one.
    async fn watch_title(self: &Arc<Self>, tab: &Arc<ServerTab>, title: String) {
        // Chromium keeps one world per name and document, so a new document gets a new context.
        let Ok(context_id) = isolated_world(tab.cdp.as_ref(), TITLE_WORLD).await else {
            return;
        };
        let watch = {
            let mut state = tab.state();
            if state
                .title_watch
                .as_ref()
                .is_some_and(|watch| watch.context_id == context_id && watch.title == title)
            {
                return;
            }
            state.title_watch_sequence += 1;
            let watch = TitleWatch {
                sequence: state.title_watch_sequence,
                context_id,
                title,
            };
            state.title_watch = Some(watch.clone());
            watch
        };
        let changed = tab
            .cdp
            .send(
                "Runtime.evaluate",
                json!({
                    "contextId": watch.context_id,
                    "expression": title_change(&watch.title),
                    "awaitPromise": true,
                }),
            )
            .await
            .is_ok_and(|answer| answer.get("exceptionDetails").is_none());
        {
            let mut state = tab.state();
            if state.title_watch.as_ref() != Some(&watch) {
                return;
            }
            state.title_watch = None;
            // A dropped tab's page can still change its title while it unloads.
            if !changed || state.closing || state.load_error.is_some() {
                return;
            }
        }
        self.report_loaded(tab).await;
    }

    pub(super) fn report_live_tabs(&self) {
        let (connection_id, tabs) = {
            let state = lock(&self.state);
            let Some(connection_id) = state.host_connection_id.clone() else {
                return;
            };
            (
                connection_id,
                state.tabs.values().cloned().collect::<Vec<_>>(),
            )
        };
        self.broker.focus_host(PreviewAutomationHostFocus {
            client_id: SERVER_BROWSER_AUTOMATION_CLIENT_ID.to_owned(),
            environment_id: self.environment_id.clone(),
            connection_id,
            focused: true,
            live_tabs: Some(
                tabs.iter()
                    .map(|tab| PreviewAutomationLiveTab {
                        thread_id: tab.thread_id.clone(),
                        tab_id: tab.tab_id.clone(),
                        visible: Some(!tab.state().viewers.is_empty()),
                    })
                    .collect(),
            ),
        });
    }

    /// Desktop pages have no Playwright viewport; an isolated world keeps page script from
    /// overriding the CSS size. A failed read answers `None` and keeps the last usable size.
    async fn read_desktop_viewport(&self, tab: &ServerTab) -> Option<Size> {
        let read = async {
            let context_id = isolated_world(tab.cdp.as_ref(), "t3-preview-viewport").await?;
            tab.cdp
                .send(
                    "Runtime.evaluate",
                    json!({
                        "expression": "({ width: innerWidth, height: innerHeight })",
                        "contextId": context_id,
                        "returnByValue": true,
                    }),
                )
                .await
        };
        // A navigation can destroy the isolated world mid-read.
        let answer = self
            .within(read, DESKTOP_VIEWPORT_READ_TIMEOUT_MS)
            .await
            .and_then(Result::ok);
        let side = |name: &str| {
            answer
                .as_ref()?
                .pointer("/result/value")?
                .get(name)?
                .as_f64()
                .filter(|side| *side > 0.0)
        };
        let size = side("width")
            .zip(side("height"))
            .map(|(width, height)| Size { width, height });
        let mut state = tab.state();
        if size.is_some() {
            state.desktop_viewport = size;
        } else {
            state.desktop_viewport_stale = true;
        }
        size
    }

    /// Reads run one at a time, and callers that arrive during a read share the next one.
    pub(super) fn measure_desktop_viewport(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
    ) -> Promise<Option<Size>> {
        let mut state = tab.state();
        if let Some(next) = &state.desktop_viewport_next {
            return next.clone();
        }
        let previous = state.desktop_viewport_read.clone();
        let inner = Arc::clone(self);
        let measured = Arc::clone(tab);
        let next = self.promise(
            async move {
                previous.await;
                let read = {
                    let mut state = measured.state();
                    state.desktop_viewport_next = None;
                    state.desktop_viewport_stale = false;
                    let reader = Arc::clone(&inner);
                    let tab = Arc::clone(&measured);
                    let read = inner.promise(
                        async move { reader.read_desktop_viewport(&tab).await },
                        None,
                    );
                    state.desktop_viewport_read = read.clone();
                    read
                };
                read.await
            },
            None,
        );
        state.desktop_viewport_next = Some(next.clone());
        next
    }

    pub(super) async fn layout_size(self: &Arc<Self>, tab: &Arc<ServerTab>) -> Option<Size> {
        // A dialog blocks page script; its close measures again.
        if tab.desktop.is_some() {
            if tab.state().dialog.is_none()
                && let Some(size) = self.measure_desktop_viewport(tab).await
            {
                return Some(size);
            }
            return tab.state().desktop_viewport;
        }
        let zoom_factor = tab.state().zoom_factor;
        let layout = |side: f64| js_round(side / zoom_factor).max(1.0);
        tab.viewport_size().map(|size| Size {
            width: layout(size.width),
            height: layout(size.height),
        })
    }

    /// Page resizes and loads mark the size stale; only then does status read the page. One during
    /// the read it waits for can leave that answer old, so it reads once more.
    pub(super) async fn desktop_status_viewport(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
    ) -> Option<Size> {
        let (changes, measure, read) = {
            let state = tab.state();
            (
                state.desktop_viewport_changes,
                state.desktop_viewport_stale || state.dialog.is_some(),
                state.desktop_viewport_read.clone(),
            )
        };
        if measure {
            self.layout_size(tab).await;
        } else {
            read.await;
        }
        let changed = tab.state().desktop_viewport_changes != changes;
        if changed {
            self.layout_size(tab).await;
        }
        tab.state().desktop_viewport
    }

    pub(super) async fn apply_zoom(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
    ) -> Result<(), SharedError> {
        if tab.desktop.is_some() {
            return Ok(());
        }
        let Some(size) = tab.viewport_size() else {
            return Ok(());
        };
        let zoom_factor = tab.state().zoom_factor;
        if zoom_factor == 1.0 {
            return tab.page.set_viewport_size(size).await.map_err(page_error);
        }
        let layout = self.layout_size(tab).await.unwrap_or(size);
        tab.cdp
            .send(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": viewer_state::js_number(layout.width),
                    "height": viewer_state::js_number(layout.height),
                    "deviceScaleFactor": viewer_state::js_number(RENDER_SCALE * zoom_factor),
                    "mobile": false,
                }),
            )
            .await
            .map_err(cdp_error)?;
        Ok(())
    }

    pub(super) async fn broadcast_viewport(self: &Arc<Self>, tab: &Arc<ServerTab>) {
        let Some(size) = self.layout_size(tab).await else {
            return;
        };
        let viewers = {
            let state = tab.state();
            if state.closing {
                return;
            }
            state.viewers.clone()
        };
        for viewer in viewers {
            viewer.push(ServerBrowserViewerOutput::Viewport {
                width: size.width,
                height: size.height,
            });
        }
    }

    pub(super) async fn apply_setting(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        setting: PreviewViewportSetting,
    ) -> Result<(), SharedError> {
        tab.state().setting = setting.clone();
        if tab.desktop.is_some() {
            return Ok(());
        }
        let size = fixed_viewport_size(&setting)
            .or_else(|| {
                tab.viewers()
                    .iter()
                    .filter_map(|viewer| lock(&viewer.input).requested_size)
                    .max_by_key(|requested| requested.order)
                    .map(|requested| requested.size)
            })
            .unwrap_or(UNATTACHED_FILL_VIEWPORT);
        tab.page.set_viewport_size(size).await.map_err(page_error)?;
        self.apply_zoom(tab).await?;
        self.broadcast_viewport(tab).await;
        Ok(())
    }

    pub(super) async fn apply_rendering(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        snapshot: &PreviewSessionSnapshot,
    ) -> Result<(), SharedError> {
        let color_scheme = snapshot
            .color_scheme
            .unwrap_or(PreviewAppearancePreference::System);
        let changed = {
            let mut state = tab.state();
            std::mem::replace(&mut state.color_scheme, color_scheme) != color_scheme
        };
        if changed {
            tab.page
                .emulate_media(match color_scheme {
                    PreviewAppearancePreference::System => None,
                    PreviewAppearancePreference::Light => Some("light"),
                    PreviewAppearancePreference::Dark => Some("dark"),
                })
                .await
                .map_err(page_error)?;
        }
        if tab.desktop.is_some() {
            return Ok(());
        }
        let zoom_factor = snapshot.zoom_factor.unwrap_or(1.0);
        let changed = {
            let mut state = tab.state();
            std::mem::replace(&mut state.zoom_factor, zoom_factor) != zoom_factor
        };
        if changed {
            self.apply_zoom(tab).await?;
            self.broadcast_viewport(tab).await;
        }
        Ok(())
    }

    /// Closing the session makes the desktop destroy its webview, which drops an unload still in
    /// progress, and `runBeforeUnload` resolves before it runs. So wait for the page's `pagehide`.
    async fn unload_desktop_page(&self, page: Arc<dyn BrowserPage>) {
        let unloaded = Arc::new(Notify::new());
        let binding = format!("__t3PreviewUnloaded{}", uuid::Uuid::new_v4().simple());
        let failed = Arc::clone(&unloaded);
        let hidden = Arc::clone(&unloaded);
        self.detach(async move {
            let unload = async {
                page.expose_function(&binding, Arc::new(move || hidden.notify_one()))
                    .await?;
                page.evaluate(PAGEHIDE_SCRIPT, Some(json!(binding))).await?;
                page.close(true).await
            };
            if unload.await.is_err() {
                failed.notify_one();
            }
        });
        self.within(unloaded.notified(), PAGE_CLOSE_GRACE_MS).await;
    }

    /// The handler of `manager.registerBeforeClose`.
    pub(super) fn before_close(
        self: &Arc<Self>,
        snapshots: Vec<PreviewSessionSnapshot>,
    ) -> BoxFuture<'static, ()> {
        let waits: Vec<_> = snapshots
            .iter()
            .filter_map(|snapshot| self.before_close_tab(snapshot))
            .collect();
        futures::future::join_all(waits).map(|_| ()).boxed()
    }

    fn before_close_tab(
        self: &Arc<Self>,
        snapshot: &PreviewSessionSnapshot,
    ) -> Option<BoxFuture<'static, ()>> {
        let key = tab_key(&snapshot.thread_id, &snapshot.tab_id);
        let tab = {
            let mut state = lock(&self.state);
            match state.tabs.get(&key) {
                Some(tab) => Arc::clone(tab),
                None => {
                    let opening = state.pending_tabs.get(&key)?.promise.clone();
                    state.closed_pending_tabs.insert(key);
                    drop(state);
                    let opening = opening?;
                    let inner = Arc::clone(self);
                    return Some(
                        async move {
                            inner.within(opening, PAGE_CLOSE_GRACE_MS).await;
                        }
                        .boxed(),
                    );
                }
            }
        };
        drop(tab.control.close());
        tab.desktop.as_ref()?;
        let mut state = tab.state();
        if state.dialog.is_some() {
            return None;
        }
        if let Some(unloading) = &state.unloading {
            return Some(unloading.clone().boxed());
        }
        state.closing = true;
        let inner = Arc::clone(self);
        let unloaded = Arc::clone(&tab);
        // The page's listeners accept its `beforeunload` dialog only while the tab lives.
        let unloading = self.promise(
            async move {
                inner.unload_desktop_page(Arc::clone(&unloaded.page)).await;
            },
            (),
        );
        state.unloading = Some(unloading.clone());
        Some(unloading.boxed())
    }

    pub(super) fn drop_tab(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        close_session: bool,
        reopening: bool,
    ) {
        let key = tab.key();
        let session_open = {
            let mut state = lock(&self.state);
            if !state
                .tabs
                .get(&key)
                .is_some_and(|current| Arc::ptr_eq(current, tab))
            {
                return;
            }
            state.tabs.shift_remove(&key);
            !state.closed_sessions.contains(&key)
        };
        let (viewers, run_before_unload, recording) = {
            let mut state = tab.state();
            state.closing = true;
            clear_aborted_navigation(&mut state);
            (
                state.viewers.clone(),
                // A pending dialog would block `beforeunload` from running at all, and a crashed
                // page never answers it, so that close would not finish.
                state.dialog.is_none() && state.crash.is_none(),
                state.recording.clone(),
            )
        };
        tab.viewer_attached.send_modify(|changes| *changes += 1);
        // A desktop page outlives the connection unless its session closed with it.
        let reconnect = (tab.desktop.is_some() || reopening) && !close_session && session_open;
        for viewer in viewers {
            viewer.push(if reconnect {
                ServerBrowserViewerOutput::Reconnect
            } else {
                ServerBrowserViewerOutput::Gone
            });
        }
        drop(tab.control.close());
        if let Some(close) = &tab.desktop {
            self.detach(close());
        } else {
            self.close_page(tab, run_before_unload);
        }
        if let Some(recording) = recording {
            let closed = recording.encoder.close(false);
            self.detach(async move {
                let _ = closed.await;
            });
        }
        let downloads = self.download_dir(tab);
        self.detach(async move {
            let _ = viewer_state::blocking(move || std::fs::remove_dir_all(downloads)).await;
        });
        self.report_live_tabs();
        if close_session {
            let manager = Arc::clone(&self.manager);
            let input = PreviewCloseInput {
                thread_id: tab.thread_id.clone(),
                tab_id: Some(tab.tab_id.clone()),
            };
            self.detach(async move { manager.close(input).await });
        }
    }

    fn close_page(self: &Arc<Self>, tab: &Arc<ServerTab>, run_before_unload: bool) {
        let closing = tab.page.close(run_before_unload);
        let page = Arc::clone(&tab.page);
        self.detach(async move {
            if closing.await.is_err() {
                let _ = page.close(false).await;
            }
        });
        // `runBeforeUnload` returns before the page closes, so closing an isolated context must wait
        // for it. Holding the tab keeps its `beforeunload` listener alive until then.
        let inner = Arc::clone(self);
        let tab = Arc::clone(tab);
        self.detach(async move {
            let closed = inner.within(tab.page.closed(), PAGE_CLOSE_GRACE_MS).await;
            // A renderer that never finishes unloading would outlive its tab, so force it closed.
            if closed.is_none() {
                let forced = tab.page.close(false);
                inner.detach(async move {
                    let _ = forced.await;
                });
                tab.page.closed().await;
            }
            if tab.isolated_context {
                let context = tab.page.context();
                lock(&inner.state).prepared_contexts.remove(&context.id());
                let _ = context.close().await;
            }
        });
    }

    async fn desktop_renders(&self, snapshot: &PreviewSessionSnapshot) -> bool {
        if !self.desktop_channel.available() || snapshot.headless == Some(true) {
            return false;
        }
        let key = DesktopTabKey {
            thread_id: snapshot.thread_id.clone(),
            tab_id: snapshot.tab_id.clone(),
        };
        let attached = self
            .desktop_channel
            .await_attached(key.clone(), DESKTOP_ATTACH_TIMEOUT);
        if self.desktop_channel.is_attached(&key) {
            return attached.await;
        }
        // A reloaded desktop mounts a thread's tabs again only once an event for it arrives, and a
        // renderer still reloading misses events, so repeat it until the wait ends.
        let announce = async {
            loop {
                let _ = self.manager.announce(&key.thread_id, &key.tab_id);
                self.clock.sleep(1_000.0).await;
            }
        };
        tokio::select! {
            biased;
            () = announce => false,
            attached = attached => attached,
        }
    }

    async fn connect_desktop(
        &self,
        snapshot: &PreviewSessionSnapshot,
    ) -> Result<(Arc<dyn BrowserPage>, DesktopClose), SharedError> {
        let endpoint = self
            .desktop_channel
            .endpoint(DesktopTabKey {
                thread_id: snapshot.thread_id.clone(),
                tab_id: snapshot.tab_id.clone(),
            })
            .await?;
        let connected = self.contexts.connect_desktop_page(&endpoint.url).await?;
        let endpoint = Arc::new(Mutex::new(Some(endpoint)));
        let close_browser = connected.close_browser;
        let close: DesktopClose = Arc::new(move || {
            let closed = close_browser();
            let endpoint = Arc::clone(&endpoint);
            async move {
                closed.await;
                drop(lock(&endpoint).take());
            }
            .boxed()
        });
        Ok((connected.page, close))
    }

    pub(super) fn create_tab(
        self: &Arc<Self>,
        snapshot: PreviewSessionSnapshot,
        crashed_url: Option<String>,
    ) -> BoxFuture<'static, Result<Arc<ServerTab>, SharedError>> {
        let inner = Arc::clone(self);
        async move {
            let mut opened: Vec<Close> = Vec::new();
            let tab = inner.set_up_tab(&snapshot, &mut opened, crashed_url).await;
            if tab.is_err() {
                // An unpublished tab is in no list, so nothing else would ever close it.
                for close in opened.into_iter().rev() {
                    close().await;
                }
            }
            tab
        }
        .boxed()
    }

    async fn set_up_tab(
        self: &Arc<Self>,
        snapshot: &PreviewSessionSnapshot,
        opened: &mut Vec<Close>,
        crashed_url: Option<String>,
    ) -> Result<Arc<ServerTab>, SharedError> {
        let key = tab_key(&snapshot.thread_id, &snapshot.tab_id);
        let adopted = lock(&self.state).adopted_pages.remove(&key);
        let desktop = if adopted.is_none() && self.desktop_renders(snapshot).await {
            Some(self.connect_desktop(snapshot).await?)
        } else {
            None
        };
        match &desktop {
            Some((page, close)) => {
                let close = Arc::clone(close);
                opened.push(Box::new(move || close()));
                // Attaching over CDP emulates a light scheme; a tab on System follows the desktop's.
                page.emulate_media(None).await.map_err(page_error)?;
            }
            // Otherwise a desktop that attaches late, or has no channel to draw it, shows its own page.
            None => {
                let _ = self
                    .manager
                    .mark_headless(&snapshot.thread_id, &snapshot.tab_id);
            }
        }
        let isolated_context = adopted.is_none()
            && desktop.is_none()
            && ((snapshot.automation_owner.is_some() && snapshot.profile_id.is_none())
                || snapshot.profile_id.as_deref() == Some(INCOGNITO_BROWSER_PROFILE_ID));
        let context = match (&adopted, &desktop) {
            (Some(adopted), _) => adopted.page.context(),
            (None, Some((page, _))) => page.context(),
            (None, None) => {
                self.contexts
                    .context_for(
                        snapshot.profile_id.as_deref().unwrap_or("default"),
                        isolated_context.then_some(key.as_str()),
                    )
                    .await?
            }
        };
        if isolated_context {
            let context = Arc::clone(&context);
            opened.push(Box::new(move || {
                async move {
                    let _ = context.close().await;
                }
                .boxed()
            }));
        }
        if adopted
            .as_ref()
            .is_some_and(|adopted| adopted.page.is_closed())
        {
            return Err(js_error("The popup closed before it opened."));
        }
        if desktop.is_none() {
            self.prepare_context(context.as_ref()).await?;
        }
        let page = match (&adopted, &desktop) {
            (Some(adopted), _) => Arc::clone(&adopted.page),
            (None, Some((page, _))) => Arc::clone(page),
            (None, None) => context.new_page().await.map_err(page_error)?,
        };
        if desktop.is_none() {
            let page = Arc::clone(&page);
            opened.push(Box::new(move || {
                async move {
                    let _ = page.close(false).await;
                }
                .boxed()
            }));
        }
        let cdp = context
            .new_cdp_session(page.as_ref())
            .await
            .map_err(page_error)?;
        install_pdf_document_navigation(Arc::clone(&cdp))
            .await
            .map_err(cdp_error)?;
        // The desktop's page is already a normal browser. A popup's first request precedes this
        // override, so its Sec-CH-UA brands still name HeadlessChrome.
        if desktop.is_none() {
            (self.present_as_chrome)(Arc::clone(&cdp)).await?;
            Self::record_copies(cdp.as_ref()).await.map_err(cdp_error)?;
        }
        page.set_default_timeout(NAVIGATION_TIMEOUT_MS);
        page.set_default_navigation_timeout(NAVIGATION_TIMEOUT_MS);
        let is_adopted = adopted.is_some();
        let tab = self.new_tab(
            snapshot,
            page,
            cdp,
            isolated_context,
            desktop.map(|(_, close)| close),
            adopted.map(|adopted| adopted.opener_tab_id),
            crashed_url,
        );
        if tab.desktop.is_none() {
            let setting = tab.state().setting.clone();
            tab.page
                .set_viewport_size(
                    fixed_viewport_size(&setting).unwrap_or(UNATTACHED_FILL_VIEWPORT),
                )
                .await
                .map_err(page_error)?;
        }
        self.apply_rendering(&tab, snapshot).await?;
        if tab.desktop.is_some() {
            self.follow_desktop_page(&tab);
            tab.cdp
                .send("Page.enable", json!({}))
                .await
                .map_err(cdp_error)?;
        }
        let (weak_inner, weak_tab) = (Arc::downgrade(self), Arc::downgrade(&tab));
        tab.page.listen(Box::new(move |event| {
            if let (Some(inner), Some(tab)) = (weak_inner.upgrade(), weak_tab.upgrade()) {
                inner.on_page_event(&tab, event);
            }
        }));
        // An adopted popup's frames may have loaded before the tab listened.
        if is_adopted {
            for frame in tab.page.frames() {
                self.record_frame_copies(&tab, frame);
            }
        }
        Self::update_file_chooser_interception(&tab);
        let closed = {
            let mut state = lock(&self.state);
            let closed = state.closed_pending_tabs.remove(&key);
            if !closed {
                state.tabs.insert(key, Arc::clone(&tab));
            }
            closed
        };
        if closed {
            if tab.desktop.is_some() {
                tab.state().closing = true;
                self.unload_desktop_page(Arc::clone(&tab.page)).await;
            }
            tab.control.close().await;
            return Err(Arc::new(ServerBrowserTabNotFoundError {
                thread_id: tab.thread_id.clone(),
                tab_id: tab.tab_id.clone(),
            }));
        }
        let (weak_inner, weak_tab) = (Arc::downgrade(self), Arc::downgrade(&tab));
        tab.page.listen(Box::new(move |event| {
            let (Some(inner), Some(tab)) = (weak_inner.upgrade(), weak_tab.upgrade()) else {
                return;
            };
            match event {
                PageEvent::Close => inner.drop_tab(&tab, true, false),
                PageEvent::Crash => inner.reopen_crashed_tab(&tab),
                _ => {}
            }
        }));
        // The page may have closed on another thread before the listener above.
        if tab.page.is_closed() {
            self.drop_tab(&tab, true, false);
        }
        self.report_live_tabs();
        // A desktop page navigates on its own and can finish loading before these listeners attach.
        if tab.desktop.is_some() {
            let inner = Arc::clone(self);
            let loaded = Arc::clone(&tab);
            self.detach(async move {
                if loaded.page.wait_for_load_state("load", None).await.is_ok() {
                    inner.report_loaded(&loaded).await;
                }
            });
        }
        self.start_initial_navigation(&tab, snapshot, is_adopted);
        Ok(tab)
    }

    #[allow(clippy::too_many_arguments)]
    fn new_tab(
        self: &Arc<Self>,
        snapshot: &PreviewSessionSnapshot,
        page: Arc<dyn BrowserPage>,
        cdp: Arc<dyn BrowserCdpSession>,
        isolated_context: bool,
        desktop: Option<DesktopClose>,
        opener_tab_id: Option<String>,
        crashed_url: Option<String>,
    ) -> Arc<ServerTab> {
        let now = self.clock.now_ms();
        let controlled_page = Arc::clone(&page);
        let control = SessionControl::new(snapshot.automation_owner.as_deref(), move || {
            invalidate_refs(controlled_page.as_ref());
        });
        // The page a crash left behind is blank; the session still names what crashed.
        let crash = match &snapshot.nav_status {
            PreviewNavStatus::LoadFailed {
                url,
                code,
                description,
                ..
            } if desktop.is_none() && opener_tab_id.is_none() => Some(PreviewAutomationLoadError {
                url: url.clone(),
                code: *code,
                description: description.clone(),
            }),
            _ => None,
        };
        let state = TabState {
            frame_sessions: IndexMap::new(),
            copy_keyed_until: 0,
            used_at: now,
            viewers: Vec::new(),
            console_entries: Vec::new(),
            network_entries: Vec::new(),
            action_timeline: Vec::new(),
            agent_operating: false,
            file_chooser_intercepted: false,
            downloads: Vec::new(),
            file_chooser: None,
            dialog: None,
            setting: snapshot
                .viewport
                .clone()
                .unwrap_or(PreviewViewportSetting::Fill),
            color_scheme: PreviewAppearancePreference::System,
            zoom_factor: 1.0,
            desktop_viewport: None,
            desktop_viewport_read: async { None }.boxed().shared(),
            desktop_viewport_next: None,
            desktop_viewport_stale: true,
            desktop_viewport_changes: 0,
            desktop_resize_undrawn: false,
            loading: false,
            load_error: None,
            crash,
            crashed_url,
            closing: false,
            recording: None,
            recording_start: None,
            initial_navigation: None,
            pending_initial_request_url: None,
            navigation_generation: 0,
            navigation_request: None,
            stopped_generation: None,
            title_watch: None,
            title_watch_sequence: 0,
            aborted_navigation: None,
            capturing: 0,
            unloading: None,
        };
        let inner = Arc::downgrade(self);
        Arc::new_cyclic(|tab: &Weak<ServerTab>| {
            let tab = tab.clone();
            ServerTab {
                thread_id: snapshot.thread_id.clone(),
                tab_id: snapshot.tab_id.clone(),
                page,
                cdp,
                created_at: now,
                agent_id: snapshot.automation_owner.clone(),
                control,
                isolated_context,
                desktop,
                profile_id: snapshot.profile_id.clone(),
                opener_tab_id,
                on_file_chooser: Arc::new(move |chooser| {
                    if let (Some(inner), Some(tab)) = (inner.upgrade(), tab.upgrade()) {
                        let offered = Arc::clone(&tab);
                        drop(tab.file_chooser_offers.then(&inner, async move {
                            Inner::offer_file_chooser(&offered, chooser).await;
                        }));
                    }
                }),
                file_chooser_offers: Chain::new(),
                copy_reads: Chain::new(),
                viewer_attached: watch::Sender::new(0),
                desktop_resize: watch::Sender::new(0),
                capture_lock: tokio::sync::Mutex::new(()),
                last_report: Mutex::new((0, None)),
                report_sequence: AtomicU64::new(0),
                state: Mutex::new(state),
            }
        })
    }

    /// The desktop resizes and zooms its webview itself; viewers map input with the new size.
    fn follow_desktop_page(self: &Arc<Self>, tab: &Arc<ServerTab>) {
        let on = |event: &str, change: fn(&ServerTab)| {
            let (inner, tab_ref) = (Arc::downgrade(self), Arc::downgrade(tab));
            tab.cdp.on(
                event,
                Box::new(move |_| {
                    let (Some(inner), Some(tab)) = (inner.upgrade(), tab_ref.upgrade()) else {
                        return;
                    };
                    change(&tab);
                    let watched = {
                        let mut state = tab.state();
                        state.desktop_viewport_stale = true;
                        state.desktop_viewport_changes += 1;
                        !state.viewers.is_empty()
                    };
                    if watched {
                        let measuring = Arc::clone(&inner);
                        inner.detach(async move { measuring.broadcast_viewport(&tab).await });
                    }
                }),
            );
        };
        on("Page.frameResized", |tab| {
            tab.desktop_resize.send_modify(|resizes| *resizes += 1);
        });
        // A read a navigation broke has a fresh page to measure.
        on("Page.loadEventFired", |_| {});
        // Closing a dialog resizes nothing, and the host can close it without us.
        on("Page.javascriptDialogClosed", |tab| {
            tab.state().dialog = None;
        });
    }

    fn on_page_event(self: &Arc<Self>, tab: &Arc<ServerTab>, event: PageEvent) {
        match event {
            PageEvent::Request(request) => self.on_request(tab, &request),
            PageEvent::RequestFailed(request) => self.on_request_failed(tab, &request),
            PageEvent::Load => {
                {
                    let mut state = tab.state();
                    state.pending_initial_request_url = None;
                    state.loading = false;
                }
                self.detach(self.report_loaded(tab));
            }
            PageEvent::FrameNavigated(frame) => {
                self.close_replaced_file_chooser(tab);
                // Same-document navigations (SPA routes) fire no load event.
                if frame.id() == tab.page.main_frame().id() && !tab.state().loading {
                    self.detach(self.report_loaded(tab));
                }
                if tab.desktop.is_none() {
                    self.record_frame_copies(tab, frame);
                }
            }
            PageEvent::Response(response) => {
                let entry = json!({
                    "url": without_data_payload(&response.url),
                    "method": response.method,
                    "status": response.status,
                    "failed": false,
                    "timestamp": self.now_iso(),
                });
                push_bounded(&mut tab.state().network_entries, entry, None);
            }
            PageEvent::Console(message) => {
                let entry = json!({
                    "level": message.kind,
                    "text": utf16_prefix(&console_text(&message), 2_000),
                    "timestamp": self.now_iso(),
                });
                push_bounded(&mut tab.state().console_entries, entry, None);
            }
            PageEvent::Dialog(dialog) => {
                // Closing is already decided, so an unsaved-changes guard must not keep the page
                // open.
                if dialog.kind() == "beforeunload" && tab.state().closing {
                    let accepted = dialog.accept(None);
                    self.detach(async move {
                        let _ = accepted.await;
                    });
                    return;
                }
                tab.state().dialog = Some(dialog);
                Self::broadcast_control(tab);
            }
            PageEvent::Download(download) => self.save_download(tab, download),
            // Popups become tabs and keep `window.opener`, so sign-in popups can report back.
            PageEvent::Popup(popup) => {
                let inner = Arc::clone(self);
                let opener = Arc::clone(tab);
                self.detach(async move { inner.adopt_popup(&opener, popup).await });
            }
            PageEvent::Close | PageEvent::Crash => {}
        }
    }

    fn on_request(self: &Arc<Self>, tab: &Arc<ServerTab>, request: &PageRequest) {
        if !is_main_frame_navigation(tab, request) {
            return;
        }
        if app_link_url(&request.url).is_some() {
            // A redirect into an app link ends the navigation that led there.
            let generation = {
                let state = tab.state();
                (request.redirected_from.is_some()
                    && request.redirected_from == state.navigation_request)
                    .then_some(state.navigation_generation)
            };
            if let Some(generation) = generation {
                self.settle_aborted_navigation(tab, generation, &request.url, None);
            }
            return;
        }
        let stopped_generation = {
            let mut state = tab.state();
            // Playwright can deliver the first request after Stop has already settled its navigation.
            let stopped = state.pending_initial_request_url.as_deref()
                == Some(request.url.as_str())
                && state.stopped_generation == Some(state.navigation_generation);
            state.pending_initial_request_url = None;
            state.navigation_generation += 1;
            state.navigation_request = Some(request.id);
            clear_aborted_navigation(&mut state);
            state.loading = true;
            state.load_error = None;
            state.crash = None;
            state.crashed_url = None;
            if stopped {
                state.stopped_generation = Some(state.navigation_generation);
            }
            stopped.then_some(state.navigation_generation)
        };
        if let Some(generation) = stopped_generation {
            self.settle_stopped_navigation(tab, generation);
            return;
        }
        self.report(
            tab,
            PreviewNavStatus::Loading {
                url: reported_url(&request.url),
                title: String::new(),
            },
        );
    }

    fn on_request_failed(self: &Arc<Self>, tab: &Arc<ServerTab>, request: &PageRequest) {
        let error_text = request.failure.clone().unwrap_or_default();
        let entry = json!({
            "url": without_data_payload(&request.url),
            "method": request.method,
            "status": null,
            "failed": true,
            "errorText": error_text,
            "timestamp": self.now_iso(),
        });
        push_bounded(&mut tab.state().network_entries, entry, None);
        // Chromium aborts an app link's request and keeps the page, so it is no navigation.
        if app_link_url(&request.url).is_some() || !is_main_frame_navigation(tab, request) {
            return;
        }
        let aborted = error_text.contains("ERR_ABORTED");
        let failure = {
            let mut state = tab.state();
            // Newer navigations own status; untracked initial popup requests yield to any tracked
            // navigation.
            let generation = if state.navigation_request == Some(request.id) {
                state.navigation_generation
            } else {
                0
            };
            if generation != state.navigation_generation {
                return;
            }
            // An aborted navigation is usually a download; its `download` event settles the status.
            if aborted {
                if state.stopped_generation == Some(generation) {
                    drop(state);
                    self.settle_stopped_navigation(tab, generation);
                    return;
                }
                clear_aborted_navigation(&mut state);
                state.aborted_navigation = Some(AbortedNavigation {
                    url: request.url.clone(),
                    generation,
                    timer: self.await_aborted_download(tab, generation, request.url.clone()),
                });
                return;
            }
            state.loading = false;
            let (description, code) = parse_net_error(&error_text);
            let failure = PreviewAutomationLoadError {
                url: reported_url(&request.url),
                code: i64::from(code),
                description,
            };
            state.load_error = Some(failure.clone());
            failure
        };
        self.report(
            tab,
            PreviewNavStatus::LoadFailed {
                url: failure.url,
                title: String::new(),
                code: failure.code,
                description: failure.description,
                download: None,
            },
        );
    }

    fn await_aborted_download(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        generation: u64,
        url: String,
    ) -> tokio::task::AbortHandle {
        let (inner, tab) = (Arc::downgrade(self), Arc::downgrade(tab));
        self.set_timeout(ABORTED_NAVIGATION_DOWNLOAD_WAIT_MS, move || {
            let (Some(inner), Some(tab)) = (inner.upgrade(), tab.upgrade()) else {
                return;
            };
            {
                let mut state = tab.state();
                if state
                    .aborted_navigation
                    .as_ref()
                    .is_none_or(|aborted| aborted.generation != generation)
                {
                    return;
                }
                state.aborted_navigation = None;
                if state.closing {
                    return;
                }
            }
            inner.settle_aborted_navigation(&tab, generation, &url, None);
        })
    }

    fn start_initial_navigation(
        self: &Arc<Self>,
        tab: &Arc<ServerTab>,
        snapshot: &PreviewSessionSnapshot,
        adopted: bool,
    ) {
        let PreviewNavStatus::Loading { url, .. } = &snapshot.nav_status else {
            return;
        };
        let opened_here = !adopted && tab.desktop.is_none();
        // Existing desktop and popup PDFs can start loading before interception attaches.
        if !opened_here && !is_pdf_asset_url(url) {
            return;
        }
        {
            let mut state = tab.state();
            state.loading = true;
            state.pending_initial_request_url =
                reqwest::Url::parse(url).ok().map(|mut initial_url| {
                    initial_url.set_fragment(None);
                    initial_url.to_string()
                });
        }
        let navigation = if !opened_here && tab.page.url() == *url {
            tab.page.reload(VIEWER_NAVIGATION_OPTIONS)
        } else {
            tab.page.goto(url, VIEWER_NAVIGATION_OPTIONS)
        };
        let navigation: Promise<Result<(), SharedError>> = self.promise(
            async move {
                navigation.await.map_err(|cause| -> SharedError {
                    Arc::new(to_operation_error(&cause, Some(NAVIGATION_TIMEOUT_MS)))
                })
            },
            Err(js_error("The preview tab closed.")),
        );
        tab.state().initial_navigation = Some(navigation.clone());
        if tab.agent_id.is_some() {
            tab.control.track(navigation);
        }
    }

    /// The thread's server session with this tab id.
    pub(super) fn server_session(
        &self,
        thread_id: &str,
        tab_id: &str,
    ) -> Option<PreviewSessionSnapshot> {
        self.manager
            .list(PreviewListInput {
                thread_id: thread_id.to_owned(),
            })
            .sessions
            .into_iter()
            .find(|session| {
                session.tab_id == tab_id && session.runtime == Some(PreviewRuntime::Server)
            })
    }
}

pub(super) fn clear_aborted_navigation(state: &mut TabState) {
    if let Some(aborted) = state.aborted_navigation.take() {
        aborted.timer.abort();
    }
}

/// Playwright's `request.frame()` throws for a request issued before its frame exists, so such a
/// request is not a main-frame navigation.
fn is_main_frame_navigation(tab: &ServerTab, request: &PageRequest) -> bool {
    request.is_navigation_request
        && request.frame.is_some()
        && request.frame == Some(tab.page.main_frame().id())
}

async fn isolated_world(cdp: &dyn BrowserCdpSession, world: &str) -> Result<i64, String> {
    let tree = cdp.send("Page.getFrameTree", json!({})).await?;
    let frame_id = tree
        .pointer("/frameTree/frame/id")
        .cloned()
        .unwrap_or(Value::Null);
    let created = cdp
        .send(
            "Page.createIsolatedWorld",
            json!({ "frameId": frame_id, "worldName": world }),
        )
        .await?;
    created
        .get("executionContextId")
        .and_then(Value::as_i64)
        .ok_or_else(|| "The page has no isolated world.".to_owned())
}
