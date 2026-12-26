use pretty_assertions::assert_eq;

use super::*;

const UNLOADED: [&str; 3] = ["beforeunload", "pagehide", "visibilitychange"];

/// Makes the page listen for `beforeunload` and stay open until the answer is resolved.
fn hold_unload(page: &FakePage) -> Arc<Deferred<()>> {
    let gate = Deferred::new();
    let mut state = page.state();
    state.before_unload = BeforeUnload::Listen;
    state.unload_gate = Some(Arc::clone(&gate));
    gate
}

#[tokio::test]
async fn reports_a_pending_dialog_without_evaluating_the_page_and_resolves_it_explicitly() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let agent = |operation, input| harness.call(operation, input).tab(&tab_id);
        let context = harness.world.context(0);
        let page = &context.page;
        let url = json!({ "url": "http://localhost:5173" });
        agent(Operation::Navigate, url).ok().await;
        let (started, resolved) = (Deferred::new(), Deferred::new());
        let (starting, evaluation) = (Arc::clone(&started), Arc::clone(&resolved));
        context.session(0).on_send(move |method, _| {
            (method == "Runtime.evaluate").then(|| {
                starting.resolve(());
                evaluation.wait().map(Ok).boxed()
            })
        });
        let confirm = json!({ "expression": "confirm(\"Delete row?\")" });
        let blocked = agent(Operation::Evaluate, confirm).fork();
        started.wait().await;
        let dialog = FakeDialog::new("confirm", "Delete row?", move || {
            resolved.resolve(json!({ "result": { "value": true } }));
        });
        page.emit(PageEvent::Dialog(Arc::clone(&dialog) as Arc<dyn Dialog>));
        page.clear_calls();

        let status = harness.status(&tab_id).await;

        assert_matches(
            &status["dialog"],
            &json!({ "type": "confirm", "message": "Delete row?" }),
        );
        assert!(page.calls_of("title").is_empty());
        assert_eq!(dialog.dismisses.load(Ordering::Relaxed), 0);
        let other = json!({ "url": "http://localhost:5173/other" });
        let reuse = agent(Operation::Open, other).err().await;
        assert_eq!(reuse.tag, Tag::PreviewAutomationControlInterruptedError);
        assert_eq!(reuse.reason.as_deref(), Some("dialogPending"));
        assert!(page.calls_of("goto").is_empty());
        let accept = json!({ "accept": true });
        agent(Operation::Dialog, accept).ok().await;
        let answer = blocked.await.expect("the call ran");
        assert_eq!(answer.expect("the script ends"), true);
        assert_eq!(lock(&dialog.accepts).len(), 1);
        assert_eq!(harness.status(&tab_id).await["dialog"], Value::Null);
    })
    .await;
}

#[tokio::test]
async fn closing_an_isolated_tab_closes_its_context_only_after_the_page_closes() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let context = harness.world.context(0);
        let unload = hold_unload(&context.page);
        let close = harness.call(Operation::Close, json!({})).tab(&tab_id);
        close.ok().await;
        assert!(!context.closed());
        assert!(!context.page.is_closed());
        unload.resolve(());
        context.closing.wait().await;
        assert!(context.page.is_closed());
        assert_eq!(context.page.state().unload_events, UNLOADED);
    })
    .await;
}

#[tokio::test]
async fn closing_a_tab_force_closes_a_page_that_never_finishes_unloading() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let context = harness.world.context(0);
        let _unload = hold_unload(&context.page);
        let close = harness.call(Operation::Close, json!({})).tab(&tab_id);
        close.ok().await;
        harness.clock.sleeping(5_000.0).await;
        harness.clock.advance(4_999.0);
        let_tasks_run().await;
        assert!(!context.page.is_closed());
        assert!(!context.closed());
        harness.clock.advance(1.0);
        context.closing.wait().await;
        assert!(context.page.is_closed());
        until(|| harness.clock.sleeps(5_000.0) == 0).await;
    })
    .await;
}

#[tokio::test]
async fn closing_a_desktop_tab_during_setup_unloads_its_page_before_disconnecting() {
    in_time(async {
        let (harness, _) = Harness::ready().await;
        harness.desktop.render_next();
        let (gate, started) = (Deferred::new(), Deferred::new());
        {
            let mut state = harness.world.state();
            state.desktop_connection_gate = Some(Arc::clone(&gate));
            state.desktop_connection_started = Some(Arc::clone(&started));
        }
        let input = json!({ "reuseExistingTab": false, "open": false });
        let opening = harness.call(Operation::Open, input).fork();
        started.wait().await;
        let DesktopConnection {
            context, closes, ..
        } = harness.world.desktop(0);
        let page = &context.page;
        let unload = hold_unload(page);
        let mut sessions = harness.sessions().into_iter();
        let tab_id = sessions
            .find(|session| session.headless != Some(true))
            .expect("the desktop tab")
            .tab_id;
        let closing = harness.close_tab(&tab_id);
        let_tasks_run().await;
        assert!(!page.is_closed());
        gate.resolve(());
        tokio::select! {
            () = page.pagehide_watched.wait() => {}
            () = harness.desktop.until(|state| !state.released.is_empty()) => {}
        }
        assert!(harness.session(&tab_id).is_some());
        unload.resolve(());
        closing.await.expect("the tab closes");
        opening
            .await
            .expect("the call ran")
            .expect_err("the closed tab never opens");
        let released = |state: &DesktopState| !state.released.is_empty();
        harness.desktop.until(released).await;
        assert_eq!(page.state().unload_events, UNLOADED);
        assert!(page.is_closed());
        until(|| closes.load(Ordering::Relaxed) > 0).await;
    })
    .await;
}

#[tokio::test]
async fn closing_a_desktop_tab_waits_for_unload_before_removal() {
    for source in ["agent", "client", "all", "concurrent"] {
        in_time(async {
            let (harness, _) = Harness::ready().await;
            harness.desktop.render_next();
            let input = json!({ "reuseExistingTab": false, "open": false });
            let tab_id = harness.open_exactly(input).await;
            let DesktopConnection {
                context, closes, ..
            } = harness.world.desktop(0);
            let page = Arc::clone(&context.page);
            // The desktop removes the webview once the session closes, dropping an unload in
            // progress.
            let mut events = harness.manager.subscribe_events();
            let session_closed = Deferred::new();
            let (removing, removed) = (Arc::clone(&page), Arc::clone(&session_closed));
            tokio::spawn(async move {
                event_where(&mut events, |event| {
                    matches!(event, PreviewEvent::Closed { .. }).then_some(())
                })
                .await;
                removing.state().removed = true;
                removed.resolve(());
            });
            let unload = hold_unload(&page);
            let close_all = || {
                let manager = Arc::clone(&harness.manager);
                let input = PreviewCloseInput {
                    thread_id: THREAD.to_owned(),
                    tab_id: None,
                };
                tokio::spawn(async move { manager.close(input).await })
            };
            let closing = match source {
                "agent" => {
                    let close = harness.call(Operation::Close, json!({})).tab(&tab_id);
                    vec![tokio::spawn(close.ok().map(drop))]
                }
                "all" => vec![close_all()],
                "concurrent" => vec![harness.close_tab(&tab_id), harness.close_tab(&tab_id)],
                _ => vec![harness.close_tab(&tab_id)],
            };
            // The page finishes unloading once the server listens for it, or too late if it never
            // does.
            tokio::select! {
                () = page.pagehide_watched.wait() => {}
                () = session_closed.wait() => {}
            }
            assert_eq!(closes.load(Ordering::Relaxed), 0, "{source}");
            let opened_during_close = (source == "all").then(|| harness.person_opens(None).tab_id);
            unload.resolve(());
            for closing in closing {
                closing.await.expect("the tab closes");
            }
            let released = |state: &DesktopState| !state.released.is_empty();
            harness.desktop.until(released).await;
            assert_eq!(page.state().unload_events, UNLOADED, "{source}");
            until(|| closes.load(Ordering::Relaxed) > 0).await;
            let_tasks_run().await;
            assert_eq!(closes.load(Ordering::Relaxed), 1, "{source}");
            assert!(opened_during_close.is_none_or(|tab_id| harness.session(&tab_id).is_some()));
        })
        .await;
    }
}

#[tokio::test]
async fn closing_a_tab_with_an_unsaved_changes_guard_still_closes_it() {
    in_time(async {
        let harness = Harness::new().await;
        // A profile context is shared, so closing the tab cannot fall back to closing its context.
        harness
            .browser
            .profile_reporter()
            .report(PreviewReportProfilesInput {
                profiles: vec![profile("profile-work", "Work")],
                default_profile_id: "profile-work".to_owned(),
                recording_frame_rate: None,
            })
            .await;
        let tab_id = harness.open(json!({ "profileId": "profile-work" })).await;
        let requests = harness.world.state().context_requests.clone();
        assert_eq!(requests, [("profile-work".to_owned(), false)]);
        let page = harness.world.page(0);
        page.state().before_unload = BeforeUnload::Guard;
        let close = harness.call(Operation::Close, json!({})).tab(&tab_id);
        close.ok().await;
        // The mock raises the dialog inside `close`, so an unanswered guard leaves the page open.
        until(|| page.is_closed()).await;
        let dialog = page.state().before_unload_dialog.clone();
        assert_eq!(lock(&dialog.expect("the guard asked").accepts).len(), 1);
        assert_eq!(page.state().unload_events, UNLOADED);
    })
    .await;
}

#[tokio::test]
async fn a_tab_whose_renderer_crashes_stays_open_instead_of_vanishing() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let url = format!("https://example.com/app?{}", "a".repeat(3000));
        let crashed = harness.world.page(0);
        crashed.commit(&url);
        crashed.emit(PageEvent::Crash);
        until(|| harness.world.state().contexts.len() == 2).await;
        let status = harness.status(&tab_id).await;
        assert_eq!(status["tabId"], tab_id);
        assert_eq!(
            status["loadError"],
            json!({ "url": &url[..2048], "code": -2, "description": "Page crashed" })
        );
        // The crashed page cannot load anything again, so Reload goes to the page that replaced it.
        let viewer = harness.attach(&tab_id, true).await;
        viewer.input(json!({ "type": "takeControl" })).await;
        viewer.input(json!({ "type": "reload" })).await;
        let visited = harness.world.page(1).calls_of("goto");
        assert!(visited.iter().any(|call| call["url"] == url));
    })
    .await;
}
