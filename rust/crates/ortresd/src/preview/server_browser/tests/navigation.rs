use pretty_assertions::assert_eq;

use super::*;

const ABORTED: &str = "net::ERR_ABORTED";

#[tokio::test]
async fn preview_open_reports_its_navigation_timeout_instead_of_the_request_budget() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        harness.world.navigate_first_with(|_| {
            async { Err(timeout_error("page.goto: Timeout 15000ms exceeded.")) }.boxed()
        });

        let input = opening(json!({ "url": "http://localhost:1337/" }));
        let error = harness.call(Operation::Open, input).err().await;

        assert_eq!(error.tag, Tag::PreviewAutomationTimeoutError);
        assert_eq!(error.timeout_ms, Some(15_000));
        assert_eq!(
            error.message(),
            "Preview automation open timed out after 15000ms."
        );
        // The failed open returned no tabId, so its tab must not linger and block later opens.
        let open: Vec<_> = harness
            .sessions()
            .into_iter()
            .map(|tab| tab.tab_id)
            .collect();
        assert_eq!(open, [tab_id]);
        assert!(!harness.world.page(1).calls_of("close").is_empty());
    })
    .await;
}

#[tokio::test]
async fn navigate_returns_the_committed_page_while_its_load_event_is_still_pending() {
    for (renderer, title) in [("idle", json!("Heavy page")), ("busy", Value::Null)] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            let page = harness.world.page(0);
            let heavy = "http://localhost:5173/heavy";
            let title_requested = Deferred::new();
            let (navigating, requested) = (Arc::clone(&page), Arc::clone(&title_requested));
            page.on_call(move |method, arguments| match method {
                // A busy main thread never answers title().
                "title" => {
                    requested.resolve(());
                    Some(if renderer == "busy" {
                        futures::future::pending().boxed()
                    } else {
                        async { Ok(json!("Heavy page")) }.boxed()
                    })
                }
                // The document commits and parses, but a stalled subresource holds back `load`.
                "goto" => {
                    navigating.commit(arguments["url"].as_str()?);
                    navigating.emit(PageEvent::Request(navigating.request(heavy, ABORTED)));
                    let loads = arguments["waitUntil"] == "load";
                    Some(answer_unless(loads, "page.goto", &arguments["timeout"]))
                }
                "waitForLoadState" => {
                    let loads = arguments["state"] == "load";
                    let timeout = &arguments["timeout"];
                    Some(answer_unless(loads, "page.waitForLoadState", timeout))
                }
                _ => None,
            });

            let input = json!({ "url": heavy, "timeoutMs": 4_000 });
            let mut result = harness.call(Operation::Navigate, input).tab(&tab_id).fork();
            let answered = tokio::select! {
                () = title_requested.wait() => None,
                answer = &mut result => Some(answer),
            };
            if answered.is_none() && renderer == "busy" {
                harness.clock.pass(250.0).await;
            }
            let status = match answered {
                Some(answer) => answer,
                None => result.await,
            };

            let status = status.expect("the call ran").expect("the page committed");
            assert_matches(
                &status,
                &json!({ "url": heavy, "title": title, "loading": true }),
            );
        })
        .await;
    }
}

fn answer_unless(times_out: bool, method: &str, timeout: &Value) -> PageResult<Value> {
    let message = format!("{method}: Timeout {timeout}ms exceeded.");
    async move {
        if times_out {
            Err(timeout_error(message))
        } else {
            Ok(Value::Null)
        }
    }
    .boxed()
}

#[tokio::test]
async fn stops_a_page_script_that_never_yields_before_it_navigates() {
    let next = "http://localhost:5173/next";
    for message in [
        None,
        Some(json!({ "type": "navigate", "url": next })),
        Some(json!({ "type": "history", "delta": -1 })),
        Some(json!({ "type": "history", "delta": 1 })),
        Some(json!({ "type": "reload" })),
        Some(json!({ "type": "reload", "ignoreCache": true })),
    ] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            let context = harness.world.context(0);
            let mut sessions = vec![context.session(0)];
            let viewer = match message {
                Some(_) => {
                    let viewer = harness.attach(&tab_id, true).await;
                    viewer.input(json!({ "type": "takeControl" })).await;
                    sessions.push(context.last_session());
                    Some(viewer)
                }
                None => None,
            };
            // As in Chrome: the hung renderer answers nothing, and a terminate reaches it only
            // while no navigation is pending.
            let stopped = Arc::new(Mutex::new(false));
            let navigated_after_stop: Arc<Mutex<Vec<bool>>> = Arc::default();
            let probed = Deferred::new();
            for cdp in sessions {
                let (stopped, probed) = (Arc::clone(&stopped), Arc::clone(&probed));
                let navigated_after_stop = Arc::clone(&navigated_after_stop);
                cdp.on_send(move |method, params| {
                    match method {
                        "Runtime.evaluate" if params["expression"] == "0" => {
                            probed.resolve(());
                            return Some(futures::future::pending().boxed());
                        }
                        "Runtime.terminateExecution" => *lock(&stopped) = true,
                        "Page.reload" => lock(&navigated_after_stop).push(*lock(&stopped)),
                        _ => {}
                    }
                    None
                });
            }
            let (order, stopping) = (Arc::clone(&navigated_after_stop), Arc::clone(&stopped));
            context.page.on_call(move |method, _| {
                if matches!(method, "goto" | "goBack" | "goForward" | "reload") {
                    lock(&order).push(*lock(&stopping));
                }
                None
            });

            let work = match (&viewer, message) {
                (Some(viewer), Some(message)) => viewer.input(message),
                _ => harness
                    .call(
                        Operation::Navigate,
                        json!({ "url": next, "timeoutMs": 5_000 }),
                    )
                    .tab(&tab_id)
                    .run()
                    .map(|answer| drop(answer.expect("the page navigates")))
                    .boxed(),
            };
            let mut result = tokio::spawn(work);
            let probing = tokio::select! {
                () = probed.wait() => true,
                _ = &mut result => false,
            };
            if probing {
                harness.clock.pass(1_000.0).await;
                result.await.expect("the navigation ends");
            }

            assert_eq!(*lock(&navigated_after_stop), [true]);
        })
        .await;
    }
}

#[tokio::test]
async fn navigate_fails_when_the_page_never_commits_within_its_timeout() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        harness.world.page(0).once("goto", || {
            async { Err(timeout_error("page.goto: Timeout 4000ms exceeded.")) }.boxed()
        });

        let input = json!({ "url": "http://10.255.255.1/", "timeoutMs": 4_000 });
        let navigate = harness.call(Operation::Navigate, input).tab(&tab_id);
        let error = navigate.err().await;

        assert_eq!(error.tag, Tag::PreviewAutomationTimeoutError);
        assert_eq!(error.timeout_ms, Some(4_000));
    })
    .await;
}

#[tokio::test]
async fn stop_settles_an_initial_navigation_with_its_request_event() {
    let pending = "https://example.com/pending";
    for request_timing in ["none", "during", "after-fragment", "same-url"] {
        in_time(async {
            let (harness, _) = Harness::ready().await;
            let mut events = harness.manager.subscribe_events();
            let started = Deferred::new();
            let committed: Arc<Deferred<Result<(), Error>>> = Deferred::new();
            let (starting, commit) = (Arc::clone(&started), Arc::clone(&committed));
            harness.world.navigate_first_with(move |_| {
                starting.resolve(());
                commit.wait()
            });
            let url = if request_timing == "after-fragment" {
                "https://example.com/pending#section"
            } else {
                pending
            };
            let tab_id = harness.person_opens(Some(url)).tab_id;
            let viewer = harness.attach(&tab_id, true).await;
            started.wait().await;
            let context = harness.world.context(1);
            let page = Arc::clone(&context.page);
            let request = page.request(pending, ABORTED);
            let (stopped_page, stopped_request) = (Arc::clone(&page), request.clone());
            context.last_session().on_send(move |method, _| {
                if method == "Page.stopLoading" {
                    committed.resolve(Err(js_failure("Error", ABORTED)));
                    if request_timing == "during" {
                        stopped_page.emit(PageEvent::Request(stopped_request.clone()));
                    }
                }
                None
            });

            viewer.input(json!({ "type": "stopLoading" })).await;

            let stopped = harness.status(&tab_id).await;
            assert_eq!(stopped["loading"], false, "{request_timing}");
            let idle = |status: &PreviewNavStatus| *status == PreviewNavStatus::Idle;
            navigated(&mut events, &tab_id, idle).await;
            let corrected = request_timing == "same-url";
            if corrected {
                let (navigating, request) = (Arc::clone(&page), request);
                page.once("goto", move || {
                    navigating.emit(PageEvent::Request(request));
                    async { Ok(Value::Null) }.boxed()
                });
                viewer
                    .input(json!({ "type": "navigate", "url": pending }))
                    .await;
            } else if request_timing != "none" {
                if request_timing == "after-fragment" {
                    page.emit(PageEvent::Request(request.clone()));
                }
                page.emit(PageEvent::RequestFailed(request));
            }
            let status = harness.status(&tab_id).await;
            assert_eq!(status["loading"], corrected, "{request_timing}");
            assert_eq!(harness.clock.sleeps(5_000.0), 0);
            if !corrected {
                let session = harness.session(&tab_id).expect("the tab");
                assert_eq!(session.nav_status, PreviewNavStatus::Idle);
            }
        })
        .await;
    }
}

struct Stopping {
    method: &'static str,
    message: Value,
    abort_event: &'static str,
    blank: bool,
}

#[tokio::test]
async fn viewer_stop_settles() {
    let unreachable = || json!({ "type": "navigate", "url": "http://10.255.255.1/" });
    let case = |method, message, abort_event, blank| Stopping {
        method,
        message,
        abort_event,
        blank,
    };
    for stopping in [
        case("goto", unreachable(), "before", false),
        case(
            "goBack",
            json!({ "type": "history", "delta": -1 }),
            "before",
            false,
        ),
        case(
            "goForward",
            json!({ "type": "history", "delta": 1 }),
            "before",
            false,
        ),
        case("reload", json!({ "type": "reload" }), "after", false),
        case("reload", json!({ "type": "reload" }), "none", false),
        case("goto", unreachable(), "before", true),
        case("goto", unreachable(), "after", true),
        case("goto", unreachable(), "none", true),
    ] {
        in_time(stop_settles(stopping)).await;
    }
}

async fn stop_settles(case: Stopping) {
    let Stopping {
        method,
        message,
        abort_event,
        blank,
    } = case;
    let fixed = "http://localhost:5173/fixed";
    let (harness, tab_id) = Harness::ready().await;
    let mut events = harness.manager.subscribe_events();
    let viewer = Arc::new(harness.attach(&tab_id, true).await);
    viewer.input(json!({ "type": "takeControl" })).await;
    let context = harness.world.context(0);
    let page = Arc::clone(&context.page);
    let started = Deferred::new();
    let committed: Arc<Deferred<Result<(), Error>>> = Deferred::new();
    let (starting, commit) = (Arc::clone(&started), Arc::clone(&committed));
    page.once(method, move || {
        starting.resolve(());
        commit.wait().map(|end| end.map(|()| Value::Null)).boxed()
    });
    let navigation = tokio::spawn(viewer.input(message));
    started.wait().await;
    let request = page.request("https://example.com/pending", ABORTED);
    let (typed, cancelled) = (Deferred::new(), Deferred::new());
    let cdp = context.last_session();
    {
        let (typed, cancelled) = (Arc::clone(&typed), Arc::clone(&cancelled));
        let (page, request) = (Arc::clone(&page), request.clone());
        let committed = Arc::clone(&committed);
        cdp.on_send(move |operation, _| {
            if operation == "Input.insertText" {
                typed.resolve(());
            }
            if operation == "Page.stopLoading" {
                cancelled.resolve(());
                committed.resolve(Err(js_failure("Error", ABORTED)));
                if abort_event == "before" {
                    page.emit(PageEvent::RequestFailed(request.clone()));
                }
            }
            None
        });
    }
    let correcting = Arc::clone(&viewer);
    let correction = tokio::spawn(async move {
        if !blank {
            let navigate = json!({ "type": "navigate", "url": fixed });
            correcting.input(navigate).await;
        }
        let text = json!({ "type": "text", "text": "hello" });
        correcting.input(text).await;
    });

    // The text reaches the page while the first navigation is still uncommitted.
    typed.wait().await;
    let last_goto = page.calls_of("goto").pop().expect("a navigation");
    let url = if blank { "http://10.255.255.1/" } else { fixed };
    assert_matches(&last_goto, &json!({ "url": url, "waitUntil": "commit" }));
    assert_eq!(
        cdp.calls_of("Input.insertText"),
        [json!({ "text": "hello" })]
    );
    page.emit(PageEvent::Request(request.clone()));
    navigated(&mut events, &tab_id, |status| {
        matches!(status, PreviewNavStatus::Loading { .. })
    })
    .await;
    let reader = harness.attach(&tab_id, false).await;
    reader.input(json!({ "type": "stopLoading" })).await;
    assert!(!cancelled.is_settled());
    if abort_event == "none" && !blank {
        committed.resolve(Ok(()));
    }
    viewer.input(json!({ "type": "stopLoading" })).await;
    assert!(cancelled.is_settled());
    if abort_event == "after" {
        page.emit(PageEvent::RequestFailed(request));
    }
    assert_eq!(harness.clock.sleeps(5_000.0), 0);

    assert_eq!(harness.status(&tab_id).await["loading"], false);
    let settled = navigated(&mut events, &tab_id, |status| match status {
        PreviewNavStatus::Idle => blank,
        PreviewNavStatus::Success { .. } => !blank,
        _ => false,
    })
    .await;
    if let PreviewNavStatus::Success { url, .. } = settled {
        assert_eq!(url, fixed);
    } else {
        let session = harness.session(&tab_id).expect("the tab");
        assert_eq!(session.nav_status, PreviewNavStatus::Idle);
    }
    let calls = if method == "goto" && !blank { 2 } else { 1 };
    assert_eq!(page.calls_of(method).len(), calls);
    viewer.input(json!({ "type": "releaseControl" })).await;
    navigation.await.expect("the navigation ends");
    correction.await.expect("the correction ends");
}

#[tokio::test]
async fn a_late_failure_from_a_request_that_predates_tracking_leaves_a_newer_navigation_loading() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let page = harness.world.page(0);
        let refused = "net::ERR_CONNECTION_REFUSED";
        page.emit(PageEvent::Request(
            page.request("https://example.com/next", refused),
        ));
        // A popup's first request can start before the tab listens for requests.
        page.emit(PageEvent::RequestFailed(
            page.request("https://example.com/first", refused),
        ));
        assert_eq!(harness.status(&tab_id).await["loading"], true);
    })
    .await;
}

#[tokio::test]
async fn a_request_whose_frame_is_not_available_yet_is_not_a_main_navigation() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let page = harness.world.page(0);
        let frameless = PageRequest {
            frame: None,
            ..page.request("https://example.com/early", "net::ERR_CONNECTION_REFUSED")
        };
        page.emit(PageEvent::Request(frameless.clone()));
        assert_eq!(harness.status(&tab_id).await["loading"], false);
        page.emit(PageEvent::RequestFailed(frameless));
        assert_eq!(harness.status(&tab_id).await["loading"], false);
    })
    .await;
}

#[tokio::test]
async fn an_app_links_aborted_request_leaves_the_page_it_was_clicked_on() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let page = harness.world.page(0);
        // Chromium hands the link to the OS, aborts the request and keeps the current page.
        let direct = page.request("obsidian://open?vault=notes", ABORTED);
        page.emit(PageEvent::Request(direct.clone()));
        page.emit(PageEvent::RequestFailed(direct));
        assert_eq!(harness.status(&tab_id).await["loading"], false);

        // A page that redirects to an app link ends its navigation there; the redirect itself
        // finished.
        let open = page.request("https://example.com/open", ABORTED);
        page.emit(PageEvent::Request(open.clone()));
        assert_eq!(harness.status(&tab_id).await["loading"], true);
        let redirected = PageRequest {
            redirected_from: Some(open.id),
            ..page.request("obsidian://open?vault=notes", ABORTED)
        };
        page.emit(PageEvent::Request(redirected.clone()));
        page.emit(PageEvent::RequestFailed(redirected));
        assert_eq!(harness.status(&tab_id).await["loading"], false);
    })
    .await;
}

#[tokio::test]
async fn a_navigation_that_fails_while_a_load_reads_its_title_keeps_its_failure() {
    let missing = "https://example.com/missing";
    for request_timing in ["before", "during"] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            let mut events = harness.manager.subscribe_events();
            let page = harness.world.page(0);
            let held_title = Deferred::new();
            let title = Arc::clone(&held_title);
            page.once("title", move || title.wait().map(Ok).boxed());
            let failing = page.request(missing, "net::ERR_NAME_NOT_RESOLVED");
            if request_timing == "before" {
                page.emit(PageEvent::Request(failing.clone()));
            }
            let options = NavigationOptions {
                wait_until: "load",
                timeout: 0.0,
            };
            let first = page.goto("https://example.com/first", options).await;
            first.expect("the page navigates");
            until(|| !page.calls_of("title").is_empty()).await;
            if request_timing == "during" {
                page.emit(PageEvent::Request(failing.clone()));
            }
            page.emit(PageEvent::RequestFailed(failing));
            held_title.resolve(json!("Held"));
            // This load reports after the held one, so its Success marks the end.
            page.emit(PageEvent::Load);

            let mut statuses = Vec::new();
            event_where(&mut events, |event| {
                statuses.push(match event {
                    PreviewEvent::Failed { url, .. } => format!("LoadFailed {url}"),
                    PreviewEvent::Navigated { snapshot, .. } if snapshot.tab_id == tab_id => {
                        match snapshot.nav_status {
                            PreviewNavStatus::Loading { url, .. } => format!("Loading {url}"),
                            PreviewNavStatus::Success { title, .. } => format!("Success {title}"),
                            _ => return None,
                        }
                    }
                    _ => return None,
                });
                statuses.last()?.starts_with("Success").then_some(())
            })
            .await;
            assert_eq!(
                statuses,
                [
                    format!("Loading {missing}"),
                    format!("LoadFailed {missing}"),
                    "Success test page".to_owned(),
                ],
                "{request_timing}"
            );
        })
        .await;
    }
}

const ERROR_PAGE: &str = "chrome-error://chromewebdata/";

fn certificate_error() -> PreviewAutomationLoadError {
    PreviewAutomationLoadError {
        url: "https://device.local/".to_owned(),
        code: -202,
        description: "ERR_CERT_AUTHORITY_INVALID".to_owned(),
    }
}

fn data_url() -> String {
    format!("data:text/html,{}", "PAYLOAD".repeat(300))
}

/// Status and snapshot both name the failed address and why it failed.
async fn assert_load_error(harness: &Harness, tab_id: &str, expected: &PreviewAutomationLoadError) {
    let failed = json!({ "url": expected.url, "loadError": expected });
    assert_matches(&harness.status(tab_id).await, &failed);
    let snapshot = harness.call(Operation::Snapshot, json!({})).tab(tab_id);
    assert_matches(&snapshot.ok().await, &failed);
}

async fn assert_no_load_error(harness: &Harness, tab_id: &str) {
    assert_eq!(harness.status(tab_id).await.get("loadError"), None);
    let snapshot = harness.call(Operation::Snapshot, json!({})).tab(tab_id);
    assert_eq!(snapshot.ok().await.get("loadError"), None);
}

#[tokio::test]
async fn reports_why_a_page_failed_to_load_while_the_tab_shows_the_error_page() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let page = harness.world.page(0);
        let certificate_error = certificate_error();
        let failing = |url: &str| page.request(url, "net::ERR_CERT_AUTHORITY_INVALID");
        let fail = |request: PageRequest| {
            page.emit(PageEvent::Request(request.clone()));
            page.emit(PageEvent::RequestFailed(request));
        };
        assert_no_load_error(&harness, &tab_id).await;
        fail(failing(&certificate_error.url));
        page.commit(ERROR_PAGE);
        assert_load_error(&harness, &tab_id, &certificate_error).await;

        fail(PageRequest {
            frame: Some(harness.world.frame().id()),
            ..failing("https://frame.local/")
        });
        assert_load_error(&harness, &tab_id, &certificate_error).await;

        // Clearing must happen before the next navigation replaces the error page.
        page.emit(PageEvent::Request(failing("https://device.local/login")));
        assert_no_load_error(&harness, &tab_id).await;

        fail(failing(&data_url()));
        let status = harness.status(&tab_id).await;
        assert_eq!(status["loadError"]["url"], "data:text/html,…");
        let request = failing(&certificate_error.url);
        let navigating = Arc::clone(&page);
        page.once("goto", move || {
            navigating.emit(PageEvent::Request(request.clone()));
            navigating.emit(PageEvent::RequestFailed(request));
            navigating.emit(PageEvent::Load);
            async { Ok(Value::Null) }.boxed()
        });
        let input = json!({ "url": certificate_error.url });
        let navigate = harness.call(Operation::Navigate, input).tab(&tab_id);
        let error = navigate.err().await;
        assert_eq!(error.tag, Tag::PreviewAutomationExecutionError);
        assert_eq!(
            error.reason.as_deref(),
            Some("Navigation to https://device.local/ failed: ERR_CERT_AUTHORITY_INVALID")
        );
    })
    .await;
}

#[tokio::test]
async fn preview_open_rejects_a_desktop_navigation_that_failed_before_automation_attached() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let url = "https://user:secret@device.local/?token=private#fragment";
        harness.world.state().desktop_page_url = Some(ERROR_PAGE.to_owned());
        harness.desktop.update(|state| {
            state.renders_next = true;
            state.load_failure = Some(PreviewAutomationLoadError {
                url: url.to_owned(),
                ..certificate_error()
            });
        });
        let input = json!({ "url": url, "reuseExistingTab": false, "open": false });
        let error = harness.call(Operation::Open, input).err().await;
        assert_eq!(error.tag, Tag::PreviewAutomationExecutionError);
        assert_eq!(
            error.reason.as_deref(),
            Some("Navigation to https://device.local/ failed: ERR_CERT_AUTHORITY_INVALID")
        );
        let error = error_json(&error).to_string();
        for secret in ["secret", "private", "fragment"] {
            assert!(!error.contains(secret), "{error}");
        }
        let open: Vec<_> = harness
            .sessions()
            .into_iter()
            .map(|tab| tab.tab_id)
            .collect();
        assert_eq!(open, [tab_id]);
    })
    .await;
}

#[tokio::test]
async fn reports_a_desktop_tabs_load_failure_from_before_the_server_connected() {
    in_time(async {
        let harness = Harness::new().await;
        harness.desktop.render_next();
        let tab_id = harness.person_opens(None).tab_id;
        let fail_with = |failure: PreviewAutomationLoadError| {
            harness.desktop.update(|state| {
                state.load_failures.insert(tab_id.clone(), failure);
            });
        };
        fail_with(certificate_error());
        let _viewer = harness.attach(&tab_id, false).await;
        let page = harness.world.desktop(0).context.page.clone();
        page.commit(ERROR_PAGE);
        assert_load_error(&harness, &tab_id, &certificate_error()).await;
        fail_with(PreviewAutomationLoadError {
            url: data_url(),
            ..certificate_error()
        });
        let status = harness.status(&tab_id).await;
        assert_eq!(status["loadError"]["url"], "data:text/html,…");
        // A navigation the server sees supersedes it, even before the error page goes.
        let retry = page.request("https://device.local/retry", ABORTED);
        page.emit(PageEvent::Request(retry));
        assert_no_load_error(&harness, &tab_id).await;
    })
    .await;
}

/// The TypeScript case runs the watch script in a real Chromium; here the page's answer to it is
/// played by the test, so only what the server does with the answer is covered.
#[tokio::test]
async fn a_pages_title_change_without_navigation_reaches_its_session() {
    in_time(async {
        let harness = Harness::new().await;
        let mut events = harness.manager.subscribe_events();
        let title = Arc::new(Mutex::new("Original".to_owned()));
        let (watch, mut watches) = mpsc::unbounded_channel();
        let read = Arc::clone(&title);
        harness.world.navigate_first_with(move |page| {
            page.on_call(move |method, _| {
                let title = lock(&read).clone();
                (method == "title").then(|| async move { Ok(json!(title)) }.boxed())
            });
            let context = page.context.upgrade().expect("the context is alive");
            context.session(0).on_send(move |method, params| {
                (method == "Runtime.evaluate" && params["contextId"] == 11).then(|| {
                    let changed = Deferred::new();
                    let _ = watch.send(Arc::clone(&changed));
                    changed.wait()
                })
            });
            async { Ok(()) }.boxed()
        });
        let url = "https://fixture.test/";
        let tab_id = harness.person_opens(Some(url)).tab_id;
        for next in ["Original", "Replaced", "Updated"] {
            let reported = navigated(&mut events, &tab_id, |status| {
                matches!(status, PreviewNavStatus::Success { .. })
            })
            .await;
            let expected = PreviewNavStatus::Success {
                url: url.to_owned(),
                title: next.to_owned(),
            };
            assert_eq!(reported, expected);
            let changed = watches.recv().await.expect("the title is watched");
            let title_after = if next == "Original" {
                "Replaced"
            } else {
                "Updated"
            };
            *lock(&title) = title_after.to_owned();
            if next != "Updated" {
                changed.resolve(Ok(json!({ "result": {} })));
            }
        }
    })
    .await;
}
