use pretty_assertions::assert_eq;

use super::*;
use crate::preview::manager::{
    PreviewAppearancePreference, PreviewResizeInput, PreviewViewportSetting,
};

const MINUTE_MS: u64 = 60 * 1000;

impl Harness {
    fn open_as(&self, session: &str) -> Call {
        self.call(Operation::Open, opening(json!({}))).by(session)
    }

    /// An agent opens a tab on the desktop.
    fn open_on_desktop(&self, session: &str) -> Call {
        self.desktop.render_next();
        let input = json!({ "reuseExistingTab": false, "open": false });
        self.call(Operation::Open, input).by(session)
    }
}

fn assert_tab_limit(error: &PreviewAutomationError) {
    assert_eq!(error.tag, Tag::PreviewAutomationControlInterruptedError);
    assert_eq!(error.reason.as_deref(), Some("tabLimit"));
}

async fn opened(events: &mut broadcast::Receiver<PreviewEvent>) -> String {
    event_where(events, |event| match event {
        PreviewEvent::Opened { tab_id, .. } => Some(tab_id),
        _ => None,
    })
    .await
}

/// The TypeScript case also holds `manager.open`; in Rust that call cannot be interrupted, so here
/// only the browser launch is held.
#[tokio::test]
async fn opens_and_popups_reserve_the_budget_before_session_creation() {
    for (budget, limit) in [("agent", 8), ("server", 32)] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            let open = || harness.open_as("agent-a");
            for index in 1..limit - 3 {
                if budget == "agent" {
                    open().ok().await;
                } else {
                    let session = format!("other-{}", index / 8);
                    harness.open_as(&session).ok().await;
                }
            }

            let launch = Deferred::new();
            harness.world.state().context_gate = Some(Arc::clone(&launch));
            let mut events = harness.manager.subscribe_events();
            let first = open().fork();
            let popup = harness.world.make_context("about:blank");
            *lock(&popup.cdp_gate) = Some(Arc::clone(&launch));
            let resized = Deferred::new();
            let resizing = Arc::clone(&resized);
            popup.page.on_call(move |method, arguments| {
                if method == "setViewportSize" && arguments["width"] == 900 {
                    resizing.resolve(());
                }
                None
            });
            let opener = harness.world.page(0);
            let_tasks_run().await;
            opener.emit(PageEvent::Popup(popup.page.clone()));
            let last = open().fork();
            let overflow = open().fork();
            let reuse = harness.call(Operation::Open, json!({ "show": false }));
            let reused = reuse.tab(&tab_id).ok().await;
            assert_eq!(reused["tabId"], tab_id);

            for _ in 0..3 {
                let tab_id = opened(&mut events).await;
                let resized = harness.manager.resize(PreviewResizeInput {
                    thread_id: THREAD.to_owned(),
                    tab_id,
                    viewport: PreviewViewportSetting::Freeform {
                        width: 900,
                        height: 700,
                    },
                });
                resized.expect("the tab resizes");
            }
            // The same slots must stay reserved after publication, while pages are still opening.
            let during_launch = open().fork();
            let rejected_popup = harness.world.make_context("about:blank");
            opener.emit(PageEvent::Popup(rejected_popup.page.clone()));
            harness.status(&tab_id).await;
            launch.resolve(());

            for opening in [first, last] {
                let opening = opening.await.expect("the call ran");
                opening.expect("the tab opens");
            }
            for rejected in [overflow, during_launch] {
                let rejected = rejected.await.expect("the call ran");
                assert_tab_limit(&rejected.expect_err("the budget is full"));
            }
            resized.wait().await;
            let sessions = harness.sessions();
            let mut viewers = Vec::new();
            for session in &sessions {
                viewers.push(harness.attach(&session.tab_id, false).await);
            }
            assert_eq!(sessions.len(), limit);
            assert!(!popup.page.is_closed());
            assert!(rejected_popup.page.is_closed());
            let status = harness.status(&tab_id).await;
            assert_eq!(status["tabs"].as_array().map(Vec::len), Some(limit));
        })
        .await;
    }
}

/// The TypeScript case also makes `manager.open` itself die, which the Rust one cannot do.
#[tokio::test]
async fn failed_session_and_browser_launches_release_capacity_as_does_closing_a_tab() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let open = || harness.open_as("agent-a");
        for _ in 1..7 {
            open().ok().await;
        }
        let mut events = harness.manager.subscribe_events();
        harness.world.state().context_failure = Some("Chromium launch failed");
        open().err().await;
        let failed = opened(&mut events).await;
        // A failed launch must not leave a session a viewer can relaunch past the budget.
        assert_eq!(harness.sessions().len(), 7);
        {
            let mut state = harness.world.state();
            state.context_failure = None;
            state.page_setup_failure = Some("Target page, context or browser has been closed");
        }
        open().err().await;
        harness.world.state().page_setup_failure = None;
        // Setup that fails after the page exists must not leave the page or its context open.
        let last = harness.world.state().contexts.len() - 1;
        let context = harness.world.context(last);
        assert!(context.closed());
        assert!(context.page.is_closed());
        assert_eq!(harness.sessions().len(), 7);
        assert_eq!(open().ok().await["available"], true);
        assert_tab_limit(&open().err().await);
        let reopen = harness.call(Operation::Open, json!({ "show": false }));
        let missing = reopen.tab(&failed).err().await;
        assert_eq!(missing.tag, Tag::PreviewAutomationTabNotFoundError);
        let attached = harness.browser.attach_viewer(viewer_input(&failed, false));
        assert!(matches!(
            attached.await.err(),
            Some(ServerBrowserError::TabNotFound(_))
        ));
        let close = harness.call(Operation::Close, json!({})).tab(&tab_id);
        close.ok().await;
        assert_eq!(open().ok().await["available"], true);
        let status = harness.call(Operation::Status, json!({})).ok().await;
        assert_eq!(status["tabs"].as_array().map(Vec::len), Some(8));
    })
    .await;
}

#[tokio::test]
async fn a_full_server_takes_back_the_slot_of_the_longest_idle_agent_tab_nobody_views() {
    in_time(async {
        let harness = Harness::new().await;
        let mut tabs: Vec<String> = Vec::new();
        for index in 0..32_u64 {
            harness.clock.move_date_to(index);
            let session = format!("agent-{}", index / 8);
            let opened = harness.open_on_desktop(&session).ok().await;
            tabs.push(opened["tabId"].as_str().expect("a tab id").to_owned());
        }

        harness.clock.move_date_to(100);
        let observe = harness.call(Operation::Status, json!({})).tab(&tabs[0]);
        observe.by("agent-observer").ok().await;

        // Inside the idle window every desktop tab keeps its slot.
        harness.clock.move_date_to(29 * MINUTE_MS);
        assert_tab_limit(&harness.open_on_desktop("agent-new").err().await);
        assert!(harness.desktop.released().is_empty());

        harness.clock.move_date_to(31 * MINUTE_MS);
        // A session at its own limit couldn't use a freed slot, so nothing closes for it.
        assert_tab_limit(&harness.open_on_desktop("agent-3").err().await);
        assert!(harness.desktop.released().is_empty());
        // Tabs a desktop window shows keep their slots however long they sit idle.
        for tab_id in &tabs {
            harness.desktop.show(tab_id);
        }
        assert_tab_limit(&harness.open_on_desktop("agent-new").err().await);
        assert!(harness.desktop.released().is_empty());
        harness.desktop.update(|state| {
            state.shown.clear();
            state.shown.insert(tabs[1].clone());
        });
        let reclaimed = harness.world.desktop(2).context;
        reclaimed.page.state().before_unload = BeforeUnload::Listen;
        let mut events = harness.manager.subscribe_events();
        let fresh = harness.open_on_desktop("agent-new").ok().await;
        let fresh = fresh["tabId"].as_str().expect("a tab id").to_owned();
        let released = |state: &DesktopState| !state.released.is_empty();
        harness.desktop.until(released).await;
        assert_eq!(
            reclaimed.page.state().unload_events,
            ["beforeunload", "pagehide", "visibilitychange"]
        );
        event_where(&mut events, |event| {
            matches!(event, PreviewEvent::Closed { tab_id, .. } if tab_id == tabs[2]).then_some(())
        })
        .await;
        assert_eq!(harness.desktop.released(), [tabs[2].clone()]);
        let open: HashSet<String> = harness
            .sessions()
            .into_iter()
            .map(|tab| tab.tab_id)
            .collect();
        let mut expected: HashSet<String> = tabs.iter().cloned().collect();
        expected.remove(&tabs[2]);
        expected.insert(fresh);
        assert_eq!(open, expected);

        // A second open must reclaim a different tab while the first page is unloading.
        let closing = harness.world.desktop(3).context;
        let unload = Deferred::new();
        {
            let mut state = closing.page.state();
            state.before_unload = BeforeUnload::Listen;
            state.unload_gate = Some(Arc::clone(&unload));
        }
        let first = harness.open_on_desktop("agent-concurrent").fork();
        closing.page.pagehide_watched.wait().await;
        let second = harness.open_on_desktop("agent-concurrent").ok().await;
        assert_eq!(second["available"], true);
        assert!(!first.is_finished());
        unload.resolve(());
        let first = first.await.expect("the call ran").expect("the tab opens");
        assert_eq!(first["available"], true);
        assert_eq!(harness.sessions().len(), 32);
        assert!(harness.session(&tabs[3]).is_none());
        assert!(harness.session(&tabs[4]).is_none());

        // Another agent takes the freed slot before the open that freed it goes on.
        let (dropped, finish) = (Deferred::new(), Deferred::new());
        let (dropping, finishing) = (Arc::clone(&dropped), Arc::clone(&finish));
        let _held = harness.manager.register_before_close(move |_| {
            let first = !dropping.is_settled();
            dropping.resolve(());
            if first {
                finishing.wait()
            } else {
                async {}.boxed()
            }
        });
        let reclaiming = harness.open_on_desktop("agent-reclaiming").fork();
        dropped.wait().await;
        let taking = harness.open_on_desktop("agent-taking-free-slot").ok().await;
        assert_eq!(taking["available"], true);
        finish.resolve(());
        let reclaiming = reclaiming.await.expect("the call ran");
        assert_eq!(reclaiming.expect("the tab opens")["available"], true);
        assert_eq!(harness.sessions().len(), 32);
    })
    .await;
}

#[tokio::test]
async fn a_popup_opens_in_its_openers_appearance() {
    in_time(async {
        let harness = Harness::new().await;
        let opener = harness.manager_opens(PreviewOpenInput {
            runtime: Some(PreviewRuntime::Server),
            color_scheme: Some(PreviewAppearancePreference::Dark),
            ..blank_open()
        });
        let _viewer = harness.attach(&opener.tab_id, true).await;
        let mut events = harness.manager.subscribe_events();
        let popup = harness.world.make_context("about:blank");
        let page = harness.world.page(0);
        page.emit(PageEvent::Popup(popup.page.clone()));
        let snapshot = event_where(&mut events, |event| match event {
            PreviewEvent::Opened { snapshot, .. } => Some(snapshot),
            _ => None,
        })
        .await;
        let dark = Some(PreviewAppearancePreference::Dark);
        assert_eq!(snapshot.color_scheme, dark);
    })
    .await;
}
