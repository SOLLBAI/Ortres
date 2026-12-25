use pretty_assertions::assert_eq;

use super::viewer_state::js_number;
use super::*;

type Reads = mpsc::UnboundedReceiver<Arc<Deferred<Result<Value, String>>>>;

/// Holds every size read of the desktop page until the test answers it.
fn defer_reads(harness: &Harness) -> Reads {
    let (asked, reads) = mpsc::unbounded_channel();
    harness.world.answer_sizes(move || {
        let read = Deferred::new();
        asked.send(Arc::clone(&read)).expect("the test listens");
        read.wait()
    });
    reads
}

fn measure_the_page(harness: &Harness) {
    harness.world.state().desktop_size_answer = None;
}

fn fail_reads(harness: &Harness) {
    harness
        .world
        .answer_sizes(|| async { Err("Cannot find context with specified id".to_owned()) }.boxed());
}

fn size(width: u32, height: u32) -> Result<Value, String> {
    Ok(json!({ "result": { "value": { "width": width, "height": height } } }))
}

#[tokio::test]
async fn tells_the_desktop_once_per_thread_when_its_agent_turns_start_and_end() {
    in_time(async {
        let mut harness = Harness::new().await;
        let end_first = harness.activity.begin(THREAD);
        // An overlapping turn on the same thread neither starts nor ends focus on its own.
        let end_second = harness.activity.begin(THREAD);
        let started = harness.turns.recv().await;
        assert_eq!(started, Some((THREAD.to_owned(), true)));
        end_first();
        assert!(harness.activity.active(THREAD));
        end_second();
        let ended = harness.turns.recv().await;
        assert_eq!(ended, Some((THREAD.to_owned(), false)));
        let_tasks_run().await;
        assert!(harness.turns.is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_desktop_status_answers_with_the_last_viewport_while_the_renderer_cannot_measure() {
    in_time(async {
        let (harness, _) = Harness::ready().await;
        harness.desktop.render_next();
        let tab_id = harness.open(json!({ "url": "https://example.com/" })).await;
        let mut reads = defer_reads(&harness);
        // A resize makes the next status measure again.
        let cdp = harness.world.desktop(0).context.session(0);
        cdp.emit("Page.frameResized", json!({}));

        let status = harness.call(Operation::Status, json!({})).tab(&tab_id);
        let status = status.fork();
        reads.recv().await.expect("a size read");
        harness.clock.pass(250.0).await;
        let status = status.await.expect("the call ran").expect("a status");

        assert_eq!(status["viewport"], json!({ "width": 1920, "height": 1080 }));
    })
    .await;
}

#[tokio::test]
async fn explicit_desktop_targets_fail_without_creating_a_server_tab() {
    for runtime in [Some(PreviewRuntime::Desktop), None] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            let desktop = harness.manager_opens(PreviewOpenInput {
                url: Some("https://example.com/original".to_owned()),
                runtime,
                ..blank_open()
            });
            let before = harness.sessions();
            let input = json!({ "url": "https://example.com/replacement", "open": true });
            let open = harness.call(Operation::Open, input).tab(&desktop.tab_id);
            let error = open.err().await;
            assert_eq!(error.tag, Tag::PreviewAutomationExecutionError);
            assert!(error.message().contains("desktop runtime"));
            assert!(error.message().contains("cannot control"));
            assert_eq!(harness.sessions(), before);
            assert_eq!(harness.world.state().contexts.len(), 1);
            assert_eq!(harness.open_exactly(json!({ "open": false })).await, tab_id);
        })
        .await;
    }
}

#[tokio::test]
async fn a_tab_the_desktop_does_not_draw_is_marked_headless_so_the_desktop_streams_it() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        harness.desktop.render_next();
        let desktop_tab = harness.open(json!({})).await;
        let headless = |tab_id: &str| harness.session(tab_id).expect("the tab").headless;
        assert_eq!(headless(&tab_id), Some(true));
        assert_eq!(headless(&desktop_tab), None);
    })
    .await;
}

#[tokio::test]
async fn a_server_started_without_the_desktop_browser_channel_marks_its_tabs_headless() {
    in_time(async {
        let dir = tempfile::tempdir().expect("a folder");
        // A WSL-only desktop starts its backend without the browser fds.
        let harness = Harness::start(dir.path(), false).await;
        let tab_id = harness.open(json!({})).await;
        let session = harness.session(&tab_id).expect("the tab");
        assert_eq!(session.headless, Some(true));
    })
    .await;
}

#[tokio::test]
async fn an_agents_tab_the_reloaded_desktop_dropped_goes_back_to_the_desktop() {
    in_time(async {
        let (harness, _) = Harness::ready().await;
        harness.desktop.render_next();
        let url = "https://example.com/?t=1";
        let input = json!({ "url": url, "reuseExistingTab": false, "open": false });
        let tab_id = harness.open_exactly(input).await;
        let key = DesktopTabKey {
            thread_id: THREAD.to_owned(),
            tab_id: tab_id.clone(),
        };
        // The renderer reloads on another thread: its webview goes, and it only mounts this
        // thread's tabs again once a preview event for the thread reaches it.
        harness.desktop.update(|state| {
            state.attaches_late = true;
            state.tabs.remove(&tab_id);
        });
        harness.desktop.detach(key.clone());
        let released = |state: &DesktopState| !state.released.is_empty();
        harness.desktop.until(released).await;

        let expression = json!({ "expression": "navigator.userAgent" });
        let evaluate = harness.call(Operation::Evaluate, expression).tab(&tab_id);
        let evaluating = evaluate.fork();
        // It is still reloading when the agent's call arrives, so it misses the first event.
        harness.clock.sleeping(10_000.0).await;
        let mut events = harness.manager.subscribe_events();
        for _ in 0..2 {
            harness.clock.pass(1_000.0).await;
            event_where(&mut events, |event| {
                matches!(event, PreviewEvent::Resized { thread_id, .. } if thread_id == THREAD)
                    .then_some(())
            })
            .await;
        }
        harness.desktop.attach(key);
        let answer = evaluating.await.expect("the call ran");
        assert_eq!(answer.expect("the script runs"), "evaluated");

        assert_eq!(harness.session(&tab_id).expect("the tab").headless, None);
        assert_eq!(harness.world.state().desktop_connections.len(), 2);
    })
    .await;
}

// Playwright emulates a light color scheme on every page it attaches to.
#[tokio::test]
async fn a_desktop_tab_left_on_the_system_appearance_clears_playwrights_light_emulation() {
    in_time(async {
        let harness = Harness::new().await;
        let desktop = harness.open_desktop_viewer().await;
        let emulated = desktop.context.page.calls_of("emulateMedia");
        assert!(emulated.contains(&json!({ "colorScheme": null })));
    })
    .await;
}

#[tokio::test]
async fn a_desktop_page_that_loaded_before_the_server_attached_reports_its_loaded_title() {
    in_time(async {
        let (harness, _) = Harness::ready().await;
        let mut events = harness.manager.subscribe_events();
        harness.desktop.render_next();
        let url = "https://example.com/loaded";
        harness.world.state().desktop_page_url = Some(url.to_owned());
        let tab_id = harness.open(json!({ "url": url })).await;
        let status = navigated(&mut events, &tab_id, |_| true).await;
        assert_eq!(
            status,
            PreviewNavStatus::Success {
                url: url.to_owned(),
                title: "test page".to_owned(),
            }
        );
    })
    .await;
}

#[tokio::test]
async fn desktop_viewers_get_the_pages_css_size_and_keep_the_last_one_a_read_cannot_measure() {
    in_time(async {
        let harness = Harness::new().await;
        let mut reads = defer_reads(&harness);
        let desktop = harness.open_desktop_viewer().await;
        let resized = || desktop.cdp.emit("Page.frameResized", json!({}));
        let sizes = async || {
            let_tasks_run().await;
            viewport_sizes(&drain(&desktop.viewer))
        };
        // The read on attach never answers and gives up with no size to send.
        let blocked = reads.recv().await.expect("a size read");
        harness.clock.pass(1_000.0).await;
        let_tasks_run().await;
        // The next page load measures again.
        measure_the_page(&harness);
        desktop.cdp.emit("Page.loadEventFired", json!({}));
        assert_eq!(sizes().await, ["1920x1080"]);
        // While a dialog is open nothing reads. The host closing it clears it, and since closing
        // resizes nothing, the close itself remeasures.
        let reads = defer_reads(&harness);
        let dialog = FakeDialog::new("alert", "", || {});
        desktop.context.page.emit(PageEvent::Dialog(dialog));
        resized();
        let_tasks_run().await;
        assert!(reads.is_empty());
        measure_the_page(&harness);
        desktop.cdp.emit("Page.javascriptDialogClosed", json!({}));
        assert_eq!(sizes().await, ["1920x1080", "1920x1080"]);
        // The late answer, a read a navigation breaks and a hidden webview keep the last size.
        blocked.resolve(size(100, 100));
        let mut reads = defer_reads(&harness);
        resized();
        let broken = reads.recv().await.expect("a size read");
        broken.resolve(Err("Cannot find context with specified id".to_owned()));
        let_tasks_run().await;
        resized();
        let hidden = reads.recv().await.expect("a size read");
        hidden.resolve(size(0, 0));
        assert_eq!(sizes().await, ["1920x1080", "1920x1080"]);
        // Resizes during a read share one more read, so the newest size arrives last.
        resized();
        let first = reads.recv().await.expect("a size read");
        resized();
        resized();
        let_tasks_run().await;
        first.resolve(size(800, 500));
        let second = reads.recv().await.expect("a size read");
        second.resolve(size(1000, 600));
        assert_eq!(sizes().await, ["800x500", "1000x600", "1000x600"]);
        assert!(reads.is_empty());
    })
    .await;
}

/// An agent's desktop tab whose size the test changes.
struct ResizedTab {
    harness: Harness,
    tab_id: String,
    context: Arc<FakeContext>,
    events: broadcast::Receiver<PreviewEvent>,
}

impl ResizedTab {
    fn status(&self) -> JoinHandle<Answer> {
        let status = self.harness.call(Operation::Status, json!({}));
        status.tab(&self.tab_id).fork()
    }

    /// Asks for a size and waits until the session has it.
    async fn ask(&mut self, input: Value) -> JoinHandle<Answer> {
        let resize = self.harness.call(Operation::Resize, input);
        let result = resize.tab(&self.tab_id).fork();
        let tab_id = &self.tab_id;
        event_where(&mut self.events, |event| {
            matches!(event, PreviewEvent::Resized { tab_id: resized, .. } if resized == *tab_id)
                .then_some(())
        })
        .await;
        result
    }

    /// The desktop draws the new size once the session update reaches it.
    async fn resize(&mut self, input: Value, width: f64, height: f64) -> Option<Value> {
        let result = self.ask(input).await;
        *lock(&self.context.css_viewport) = Size { width, height };
        self.redraw();
        viewport(result).await
    }

    fn redraw(&self) {
        self.context.session(0).emit("Page.frameResized", json!({}));
    }

    /// A desktop that draws nothing for a second.
    async fn never_draws(&mut self, input: Value) -> Answer {
        let result = self.ask(input).await;
        let_tasks_run().await;
        self.harness.clock.pass(1_000.0).await;
        result.await.expect("the call ran")
    }
}

async fn viewport(answer: JoinHandle<Answer>) -> Option<Value> {
    let answer = answer.await.expect("the call ran");
    answer.expect("the call succeeds").get("viewport").cloned()
}

fn freeform(width: u32, height: u32) -> Value {
    json!({ "mode": "freeform", "width": width, "height": height })
}

fn css(width: u32, height: u32) -> Option<Value> {
    Some(json!({ "width": width, "height": height }))
}

#[tokio::test]
async fn a_desktop_tab_reports_the_size_the_desktop_draws_after_a_resize() {
    in_time(async {
        let (harness, _) = Harness::ready().await;
        fail_reads(&harness);
        harness.desktop.render_next();
        let tab_id = harness.open(json!({})).await;
        let mut tab = ResizedTab {
            context: harness.world.desktop(0).context,
            events: harness.manager.subscribe_events(),
            harness,
            tab_id,
        };
        let fill = || json!({ "mode": "fill" });

        // A size no read measured after the resize is unknown, never a default or the last one.
        let resized = tab.resize(freeform(900, 600), 900.0, 600.0).await;
        assert_eq!(resized, None);
        // A hidden guest takes the new size only while the desktop paints it, which a capture asks
        // for.
        let captures = tab.context.session(0).calls_of("Page.captureScreenshot");
        assert!(captures.iter().any(|capture| capture["clip"].is_object()));
        measure_the_page(&tab.harness);
        let resized = tab.resize(freeform(1280, 760), 1280.0, 760.0).await;
        assert_eq!(resized, css(1280, 760));
        fail_reads(&tab.harness);
        assert_eq!(viewport(tab.status()).await, css(1280, 760));
        let resized = tab.resize(freeform(1000, 700), 1000.0, 700.0).await;
        assert_eq!(resized, None);
        measure_the_page(&tab.harness);
        // A page can keep another size than the fixed one asked for; both report the page's.
        let resized = tab.resize(freeform(844, 390), 560.0, 760.0).await;
        assert_eq!(resized, css(560, 760));
        assert_eq!(viewport(tab.status()).await, css(560, 760));
        let unpainted = Deferred::new();
        tab.harness.world.state().held_still = Some(Arc::clone(&unpainted));
        // Fill asks for no size, so a page that keeps its size without a resize is not undrawn.
        let kept = tab.never_draws(fill()).await.expect("fill succeeds");
        assert_eq!(kept.get("viewport").cloned(), css(560, 760));
        // A desktop that never draws the new size, such as a minimized window, fails the resize.
        let undrawn = tab.never_draws(freeform(1440, 900)).await;
        undrawn.expect_err("nothing was drawn");
        // The same size again still waits for a draw rather than reporting the old size.
        let retried = tab.never_draws(freeform(1440, 900)).await;
        retried.expect_err("nothing was drawn");
        tab.harness.world.state().held_still = None;
        unpainted.resolve(());
        let resized = tab.resize(fill(), 1234.0, 700.0).await;
        assert_eq!(resized, css(1234, 700));
        // No page resize or load since that read, so status answers without reading again.
        let mut reads = defer_reads(&tab.harness);
        assert_eq!(viewport(tab.status()).await, css(1234, 700));
        assert!(reads.is_empty());

        // A status during a read waits for it rather than answer the size before it.
        let refill = |tab: &ResizedTab| {
            let resize = tab
                .harness
                .call(Operation::Resize, json!({ "mode": "fill" }));
            resize.tab(&tab.tab_id).fork()
        };
        let filled = refill(&tab);
        let read = reads.recv().await.expect("a size read");
        let during = tab.status();
        let_tasks_run().await;
        read.resolve(size(1100, 650));
        assert_eq!(viewport(during).await, css(1100, 650));
        assert_eq!(viewport(filled).await, css(1100, 650));
        // A page resize during that read makes its answer old: status reads again, and the resize
        // result has no size.
        let outdated = refill(&tab);
        let old_read = reads.recv().await.expect("a size read");
        let later = tab.status();
        let_tasks_run().await;
        tab.redraw();
        tab.harness
            .world
            .answer_sizes(|| async { size(1000, 600) }.boxed());
        old_read.resolve(size(1100, 650));
        assert_eq!(viewport(later).await, css(1000, 600));
        assert_eq!(viewport(outdated).await, None);
        // So does a load during that read, which may have measured the page before it.
        let mut reads = defer_reads(&tab.harness);
        let reloaded = refill(&tab);
        let page_read = reads.recv().await.expect("a size read");
        let after_load = tab.status();
        let_tasks_run().await;
        let loaded = tab.context.session(0);
        loaded.emit("Page.loadEventFired", json!({}));
        tab.harness
            .world
            .answer_sizes(|| async { size(900, 560) }.boxed());
        page_read.resolve(size(1000, 600));
        assert_eq!(viewport(after_load).await, css(900, 560));
        assert_eq!(viewport(reloaded).await, None);
    })
    .await;
}

/// `stallViewer`: fills a viewer's output with frames and counts those not acknowledged yet.
fn stall_viewer(viewer: &ServerBrowserViewer) -> Arc<Mutex<usize>> {
    let unacked = Arc::new(Mutex::new(0));
    let mut items = lock(&viewer.output.items);
    while items.len() < VIEWER_OUTPUT_LIMIT {
        *lock(&unacked) += 1;
        let acked = Arc::clone(&unacked);
        items.push_back(ServerBrowserViewerOutput::Frame {
            data: Vec::new(),
            ack: Arc::new(move || {
                *lock(&acked) -= 1;
                async {}.boxed()
            }),
        });
    }
    unacked
}

async fn all_acked(unacked: &Mutex<usize>) {
    until(|| *lock(unacked) == 0).await;
}

#[tokio::test]
async fn a_stalled_desktop_viewer_still_gets_its_size_control_and_reconnect() {
    in_time(async {
        let harness = Harness::new().await;
        let desktop = harness.open_desktop_viewer().await;
        let viewer = &desktop.viewer;
        let outputs = async || {
            let_tasks_run().await;
            drain(viewer)
        };
        let resized = |width: f64, height: f64| {
            json!({ "_tag": "viewport", "width": js_number(width), "height": js_number(height) })
        };
        let control = |controller: &str, can_operate: bool| {
            json!({
                "_tag": "control",
                "canOperate": can_operate,
                "controller": controller,
                "dialog": null,
            })
        };
        // Ready once the sizes measured on attach and on a first resize both arrived.
        let_tasks_run().await;
        desktop.resize(1920.0, 1080.0);
        let sizes = viewport_sizes(&outputs().await);
        assert_eq!(sizes, ["1920x1080", "1920x1080"]);
        viewer.input(json!({ "type": "takeControl" })).await;
        let chooser = FakeChooser::new(".csv");
        desktop.context.page.open_file_chooser(chooser);
        let chooser = shown(&next_output(viewer, "fileChooser").await);
        outputs().await;
        // A resize compacts a full backlog but keeps control, the open picker and one-time
        // notifications in order.
        viewer.input(json!({ "type": "takeControl" })).await;
        let notifications = [
            ServerBrowserViewerOutput::FileChooserClosed {
                id: "chooser-0".to_owned(),
            },
            ServerBrowserViewerOutput::Popup {
                tab_id: "popup-1".to_owned(),
            },
            ServerBrowserViewerOutput::Download {
                id: "download-1".to_owned(),
                file_name: "report.csv".to_owned(),
                size_bytes: 3,
            },
            ServerBrowserViewerOutput::Clipboard {
                text: "copied".to_owned(),
            },
        ];
        let mut expected = vec![chooser];
        expected.extend(notifications.iter().map(shown));
        lock(&viewer.output.items).extend(notifications);
        let unacked = stall_viewer(viewer);
        desktop.resize(1000.0, 600.0);
        expected.push(control("you", true));
        expected.push(resized(1000.0, 600.0));
        assert_eq!(outputs().await, expected);
        all_acked(&unacked).await;
        // A control change keeps only the newest size.
        desktop.resize(900.0, 500.0);
        let_tasks_run().await;
        desktop.resize(1200.0, 700.0);
        let_tasks_run().await;
        let unacked = stall_viewer(viewer);
        viewer.input(json!({ "type": "releaseControl" })).await;
        let released = [control("unclaimed", true), resized(1200.0, 700.0)];
        assert_eq!(outputs().await, released);
        all_acked(&unacked).await;
        // Notifications that no longer fit go oldest first, never the size.
        lock(&viewer.output.items).extend((0..VIEWER_OUTPUT_LIMIT).map(|copy| {
            ServerBrowserViewerOutput::Clipboard {
                text: format!("copy {copy}"),
            }
        }));
        desktop.resize(1000.0, 600.0);
        let compacted = outputs().await;
        let oldest = json!({ "_tag": "clipboard", "text": "copy 1" });
        assert_eq!(compacted.first(), Some(&oldest));
        assert_eq!(compacted.last(), Some(&resized(1000.0, 600.0)));
        // The desktop takes the page back; a resize after it cannot bury the reconnect.
        let unacked = stall_viewer(viewer);
        harness.desktop.detach(DesktopTabKey {
            thread_id: THREAD.to_owned(),
            tab_id: desktop.tab_id.clone(),
        });
        let released = |state: &DesktopState| !state.released.is_empty();
        harness.desktop.until(released).await;
        desktop.resize(1000.0, 600.0);
        assert_eq!(outputs().await, [json!({ "_tag": "reconnect" })]);
        all_acked(&unacked).await;
    })
    .await;
}

#[tokio::test]
async fn the_tab_the_desktop_shows_is_visible_and_picked_for_agents_without_a_tab() {
    in_time(async {
        let harness = Harness::new().await;
        let open_desktop_tab = async |url: &str| {
            harness.desktop.render_next();
            let tab_id = harness.person_opens(Some(url)).tab_id;
            harness.status(&tab_id).await;
            tab_id
        };
        let recent_tab = open_desktop_tab("http://localhost:5173/recent").await;
        let shown_tab = open_desktop_tab("http://localhost:5173/shown").await;
        // Opened first and used last, so recency or insertion order alone picks it.
        harness.clock.move_date_to(1);
        harness.status(&recent_tab).await;

        harness.desktop.show(&shown_tab);
        let status = harness.call(Operation::Status, json!({})).by("agent-b");
        let status = status.ok().await;
        assert_matches(&status, &json!({ "tabId": shown_tab, "visible": true }));
        let tabs = status["tabs"].as_array().expect("tabs");
        assert_eq!(tabs.len(), 2);
        assert_matches(&tabs[0], &json!({ "tabId": recent_tab, "visible": false }));
        assert_matches(&tabs[1], &json!({ "tabId": shown_tab, "visible": true }));
    })
    .await;
}

/// Reveals wait for the client, which acts only once the reveal request reaches it.
async fn reveal_requested(events: &mut broadcast::Receiver<PreviewEvent>) -> String {
    event_where(events, |event| match event {
        PreviewEvent::Navigated { snapshot, .. } => {
            snapshot.reveal_request.map(|_| snapshot.tab_id)
        }
        _ => None,
    })
    .await
}

#[tokio::test]
async fn preview_open_reports_a_tab_it_shows_as_visible_once_the_client_attaches() {
    in_time(async {
        let harness = Harness::new().await;
        let mut events = harness.manager.subscribe_events();
        let input = json!({ "reuseExistingTab": false, "open": true });
        let opening = harness.call(Operation::Open, input).fork();
        // Like a real client, the stream attaches asynchronously after the reveal request arrives.
        let tab_id = reveal_requested(&mut events).await;
        let _viewer = harness.attach(&tab_id, false).await;
        let opened = opening.await.expect("the call ran").expect("the tab opens");
        assert_eq!(opened["visible"], true);
    })
    .await;
}

#[tokio::test]
async fn preview_open_reports_a_hidden_desktop_tab_it_reveals_as_visible() {
    in_time(async {
        let harness = Harness::new().await;
        let mut events = harness.manager.subscribe_events();
        harness.desktop.render_next();
        let input = json!({ "reuseExistingTab": false, "open": false });
        let created = harness.call(Operation::Open, input).ok().await;
        let tab_id = created["tabId"].as_str().expect("a tab id");
        assert_eq!(created["visible"], false);
        let open = harness.call(Operation::Open, json!({ "open": true }));
        let opening = open.tab(tab_id).fork();
        // Like the desktop renderer, the docked panel reports the tab shown after the reveal
        // arrives. The report crosses the client, the desktop main process and its pipe, so it lands
        // a task later.
        reveal_requested(&mut events).await;
        let_tasks_run().await;
        assert!(!opening.is_finished());
        harness.desktop.show(tab_id);

        let opened = opening.await.expect("the call ran").expect("the tab opens");
        assert_eq!(opened["visible"], true);
        let tabs = opened["tabs"].as_array().expect("tabs");
        assert_eq!(tabs.len(), 1);
        assert_matches(&tabs[0], &json!({ "tabId": tab_id, "visible": true }));
    })
    .await;
}
