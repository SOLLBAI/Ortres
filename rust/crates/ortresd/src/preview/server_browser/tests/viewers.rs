use pretty_assertions::assert_eq;

use super::*;

fn evaluate(expression: &str) -> Value {
    json!({ "expression": expression })
}

#[tokio::test]
async fn enforces_provider_ownership_and_explicit_targets_when_a_session_has_multiple_tabs() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let foreign_url = "http://localhost:5173/foreign";
        let as_b = |operation, input| harness.call(operation, input).tab(&tab_id).by("agent-b");
        let interrupted = |error: PreviewAutomationError| {
            assert_eq!(error.tag, Tag::PreviewAutomationControlInterruptedError);
            error.reason.expect("a reason")
        };

        let foreign = as_b(Operation::Navigate, json!({ "url": foreign_url })).err();
        assert_eq!(interrupted(foreign.await), "agentMismatch");
        let visited = harness.world.page(0).calls_of("goto");
        assert!(!visited.iter().any(|call| call["url"] == foreign_url));
        as_b(Operation::Snapshot, json!({})).ok().await;
        let foreign = as_b(Operation::Evaluate, evaluate("read()")).err();
        assert_eq!(interrupted(foreign.await), "agentMismatch");

        harness.open(json!({})).await;
        let ambiguous = harness.call(Operation::Evaluate, evaluate("ambiguous()"));
        assert_eq!(interrupted(ambiguous.err().await), "tabRequired");
        let ambiguous = harness.call(Operation::RecordingStop, json!({}));
        assert_eq!(interrupted(ambiguous.err().await), "tabRequired");
        let explicit = harness
            .call(Operation::RecordingStop, json!({}))
            .tab(&tab_id);
        let explicit = error_json(&explicit.err().await);
        assert_eq!(explicit["_tag"], "PreviewAutomationExecutionError");
        assert_eq!(
            explicit["cause"]["_tag"],
            "PreviewAutomationRecordingNotActiveError"
        );
        let owned = harness.call(Operation::Evaluate, evaluate("owned()"));
        assert_eq!(owned.tab(&tab_id).ok().await, "evaluated");
        assert_eq!(harness.world.state().contexts.len(), 2);

        let unclaimed = harness.person_opens(None).tab_id;
        let close = harness.call(Operation::Close, json!({})).tab(&unclaimed);
        let error = close.err().await;
        assert_eq!(
            error.message(),
            "This tab has no agent owner. Ask the user to close it in the browser panel."
        );
        assert_eq!(interrupted(error), "unclaimedTab");
        assert!(harness.session(&unclaimed).is_some());
    })
    .await;
}

#[tokio::test]
async fn a_first_still_that_never_returns_does_not_stall_the_tabs_later_captures() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let stuck = Deferred::new();
        harness.world.state().held_still = Some(Arc::clone(&stuck));
        let first = harness.attach(&tab_id, true).await;
        let cdp = harness.world.context(0).last_session();
        until(|| !cdp.calls_of("Page.captureScreenshot").is_empty()).await;
        harness.world.state().held_still = None;
        let snapshot = harness.call(Operation::Snapshot, json!({})).tab(&tab_id);
        let snapshotting = snapshot.fork();
        harness.clock.pass(2_000.0).await;
        let snapshot = snapshotting.await.expect("the call ran");
        let tree = snapshot.expect("a snapshot")["accessibilityTree"].clone();
        assert!(tree.as_str().is_some_and(|tree| tree.contains("delete")));
        let second = harness.attach(&tab_id, false).await;
        next_output(&second, "frame").await;
        stuck.resolve(());
        drop(first);
    })
    .await;
}

#[tokio::test]
async fn keeps_a_tabs_zoom_when_its_viewer_resizes() {
    in_time(async {
        let harness = Harness::new().await;
        let opened = harness.manager_opens(PreviewOpenInput {
            runtime: Some(PreviewRuntime::Server),
            zoom_factor: Some(1.5),
            ..blank_open()
        });
        let viewer = harness.attach(&opened.tab_id, true).await;
        viewer.input(json!({ "type": "takeControl" })).await;
        let cdp = harness.world.context(0).session(0);
        cdp.clear_calls();
        // Resizing the page resets Chromium's device metrics, so zoom must be applied again.
        let resize = json!({ "type": "resize", "width": 390, "height": 844 });
        viewer.input(resize).await;
        let metrics = cdp.calls_of("Emulation.setDeviceMetricsOverride");
        assert!(
            metrics
                .iter()
                .any(|metrics| metrics["deviceScaleFactor"].as_f64() == Some(3.0)),
            "{metrics:?}"
        );
    })
    .await;
}

#[tokio::test]
async fn streams_to_a_read_only_viewer_without_allowing_takeover_input_or_viewport_changes() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let viewer = harness.attach(&tab_id, false).await;
        let context = harness.world.context(0);
        let session = context.last_session();
        context.page.clear_calls();
        session.clear_calls();
        let phone = json!({ "_tag": "freeform", "width": 390, "height": 844 });
        for message in [
            json!({ "type": "takeControl" }),
            json!({ "type": "key", "action": "down", "key": "a", "text": "a" }),
            json!({ "type": "resize", "width": 390, "height": 844 }),
            json!({ "type": "viewport", "setting": phone }),
        ] {
            viewer.input(message).await;
        }
        assert!(context.page.calls_of("setViewportSize").is_empty());
        let calls = session.calls();
        assert!(!calls.iter().any(|(method, _)| method.starts_with("Input.")));
        let mut outputs = Vec::new();
        while !tags(&outputs).contains(&"frame") {
            outputs.push(shown(&viewer.output.take().await));
        }
        assert!(outputs.contains(&json!({ "_tag": "frame", "data": "frame" })));
        assert!(tags(&outputs).contains(&"viewport"));
        assert!(outputs.contains(&json!({
            "_tag": "control",
            "canOperate": false,
            "controller": "agent",
            "dialog": null,
        })));

        let operator = harness.attach(&tab_id, true).await;
        for message in [
            json!({ "type": "takeControl" }),
            json!({ "type": "text", "text": "typed" }),
            json!({ "type": "resize", "width": 390, "height": 844 }),
        ] {
            operator.input(message).await;
        }
        let typed = context.last_session().calls_of("Input.insertText");
        assert_eq!(typed, [json!({ "text": "typed" })]);
        let resized = context.page.calls_of("setViewportSize");
        assert!(resized.contains(&json!({ "width": 390, "height": 844 })));
        operator.input(json!({ "type": "releaseControl" })).await;
    })
    .await;
}

#[tokio::test]
async fn takeover_waits_for_the_running_agent_and_revokes_snapshot_refs_before_returning_control() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let agent = |operation, input| harness.call(operation, input).tab(&tab_id);
        let snapshot = agent(Operation::Snapshot, json!({})).ok().await;
        let tree = snapshot["accessibilityTree"].as_str().expect("a tree");
        assert!(tree.contains("[ref=e1]"));
        let viewer = Arc::new(harness.attach(&tab_id, true).await);
        let context = harness.world.context(0);
        let (started, finish) = (Deferred::new(), Deferred::new());
        let (starting, finishing) = (Arc::clone(&started), Arc::clone(&finish));
        context.session(0).once("Runtime.evaluate", move || {
            starting.resolve(());
            finishing.wait().map(Ok).boxed()
        });
        let running = agent(Operation::Evaluate, evaluate("pending()")).fork();
        started.wait().await;
        let takeover = tokio::spawn(viewer.input(json!({ "type": "takeControl" })));
        while shown(&next_output(&viewer, "control").await)["controller"] != "you" {}
        let rejected = agent(Operation::Evaluate, evaluate("racing()")).err().await;
        assert_eq!(rejected.tag, Tag::PreviewAutomationControlInterruptedError);
        assert_eq!(rejected.reason.as_deref(), Some("humanControl"));
        assert!(!takeover.is_finished());
        finish.resolve(json!({ "result": { "value": "finished" } }));
        let finished = running.await.expect("the call ran");
        assert_eq!(finished.expect("the agent finishes"), "finished");
        takeover.await.expect("the takeover ends");
        viewer.input(json!({ "type": "releaseControl" })).await;
        let click = agent(Operation::Click, json!({ "locator": "aria-ref=e1" }));
        let stale = click.err().await;
        assert_eq!(stale.tag, Tag::PreviewAutomationInvalidSelectorError);
        assert!(context.page.calls_of("locator").is_empty());
        let resumed = agent(Operation::Evaluate, evaluate("resumed()"));
        assert_eq!(resumed.ok().await, "evaluated");
    })
    .await;
}

#[tokio::test]
async fn reports_a_valid_css_selector_that_matches_several_elements_as_ambiguous_not_invalid() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        harness.world.state().locator_error = Some(
            "locator.scrollIntoViewIfNeeded: Error: strict mode violation: \
             locator('button[aria-label=\\'Permissions: Full access\\']') resolved to 2 elements:"
                .to_owned(),
        );
        let failure = harness
            .call(
                Operation::Click,
                json!({
                    "selector": "button[aria-label='Permissions: Full access']",
                    "timeoutMs": 1_000,
                }),
            )
            .tab(&tab_id)
            .err()
            .await;
        assert_eq!(failure.tag, Tag::PreviewAutomationExecutionError);
        assert!(
            !failure
                .message()
                .to_lowercase()
                .contains("invalid selector"),
            "{}",
            failure.message()
        );
        assert!(
            failure.message().contains("2 elements"),
            "{}",
            failure.message()
        );
    })
    .await;
}

#[tokio::test]
async fn stops_typing_long_text_at_the_requests_deadline() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        // Each piece of keys takes 10 seconds here: over the request's 5, under the 15-second default.
        harness.world.state().type_delay_ms = 10_000.0;
        let input = json!({ "text": "a".repeat(200) });
        let failure = harness
            .call(Operation::Type, input)
            .tab(&tab_id)
            .within(5_000)
            .err()
            .await;
        assert_eq!(failure.tag, Tag::PreviewAutomationTimeoutError);
        assert_eq!(
            failure.message(),
            "Preview automation type timed out after 5000ms. \
             Typing stopped after 64 of 200 characters, which the field now holds. \
             Type the rest in another call or raise timeoutMs."
        );
        assert_eq!(harness.world.state().typed, vec!["a".repeat(64)]);
    })
    .await;
}

fn mouse(action: &str, x: i64, buttons: u8, button: &str) -> Value {
    json!({ "type": "mouse", "action": action, "x": x, "buttons": buttons, "button": button })
}

fn hover(x: i64) -> Value {
    mouse("move", x, 0, "none")
}

fn with(mut message: Value, name: &str, value: impl Into<Value>) -> Value {
    message[name] = value.into();
    message
}

#[tokio::test]
async fn orders_streamed_input_correctly_for_a_hover_burst_before_a_click() {
    let mut inputs: Vec<Value> = (0..120).map(hover).collect();
    inputs.push(mouse("down", 119, 1, "left"));
    inputs.push(mouse("up", 119, 0, "left"));
    let expected = [
        json!({ "type": "mouseMoved", "x": 119 }),
        json!({ "type": "mousePressed", "x": 119 }),
        json!({ "type": "mouseReleased", "x": 119 }),
    ];
    orders_streamed_input_correctly(inputs, &expected).await;
}

#[tokio::test]
async fn orders_streamed_input_correctly_for_a_wheel_burst_before_a_click() {
    let wheel = json!({ "type": "wheel", "x": 100, "y": 200, "deltaX": 0, "deltaY": 12 });
    let mut inputs = vec![wheel; 120];
    inputs.push(mouse("down", 100, 1, "left"));
    inputs.push(mouse("up", 100, 0, "left"));
    let expected = [
        json!({ "type": "mouseWheel", "x": 100, "y": 200, "deltaX": 0, "deltaY": 1440 }),
        json!({ "type": "mousePressed", "x": 100 }),
        json!({ "type": "mouseReleased", "x": 100 }),
    ];
    orders_streamed_input_correctly(inputs, &expected).await;
}

#[tokio::test]
async fn orders_streamed_input_correctly_for_modifier_changes_and_drag_points() {
    let inputs = vec![
        hover(1),
        with(hover(2), "modifiers", 2),
        with(hover(3), "modifiers", 2),
        mouse("down", 3, 1, "left"),
        mouse("move", 4, 1, "left"),
        mouse("move", 5, 1, "left"),
        mouse("up", 5, 0, "left"),
    ];
    let expected = [
        json!({ "type": "mouseMoved", "x": 1, "modifiers": 0 }),
        json!({ "type": "mouseMoved", "x": 3, "modifiers": 2 }),
        json!({ "type": "mousePressed", "x": 3 }),
        json!({ "type": "mouseMoved", "x": 4 }),
        json!({ "type": "mouseMoved", "x": 5 }),
        json!({ "type": "mouseReleased", "x": 5 }),
    ];
    orders_streamed_input_correctly(inputs, &expected).await;
}

#[tokio::test]
async fn orders_streamed_input_correctly_for_wheel_and_keyboard_boundaries() {
    let inputs = vec![
        hover(1),
        json!({ "type": "wheel", "x": 1, "deltaY": 20 }),
        json!({ "type": "wheel", "x": 1, "deltaY": 30 }),
        hover(2),
        json!({ "type": "key", "action": "down", "key": "a", "code": "KeyA", "text": "a" }),
        hover(3),
    ];
    let expected = [
        json!({ "type": "mouseMoved", "x": 1 }),
        json!({ "type": "mouseWheel", "deltaY": 50 }),
        json!({ "type": "mouseMoved", "x": 2 }),
        json!({ "type": "keyDown", "key": "a" }),
        json!({ "type": "mouseMoved", "x": 3 }),
    ];
    orders_streamed_input_correctly(inputs, &expected).await;
}

#[tokio::test]
async fn orders_streamed_input_correctly_for_wheel_position_modifier_and_direction_boundaries() {
    let wheel = |x: i64, delta_y: i64| json!({ "type": "wheel", "x": x, "deltaY": delta_y });
    let inputs = vec![
        with(wheel(1, 10), "deltaX", 5),
        with(wheel(1, 10), "deltaX", 5),
        wheel(2, 10),
        with(wheel(2, 10), "modifiers", 2),
        with(wheel(2, -10), "modifiers", 2),
        with(wheel(2, -10), "modifiers", 2),
    ];
    let expected = [
        json!({ "type": "mouseWheel", "x": 1, "deltaX": 10, "deltaY": 20, "modifiers": 0 }),
        json!({ "type": "mouseWheel", "x": 2, "deltaX": 0, "deltaY": 10, "modifiers": 0 }),
        json!({ "type": "mouseWheel", "x": 2, "deltaY": 10, "modifiers": 2 }),
        json!({ "type": "mouseWheel", "x": 2, "deltaY": -20, "modifiers": 2 }),
    ];
    orders_streamed_input_correctly(inputs, &expected).await;
}

#[tokio::test]
async fn orders_streamed_input_correctly_for_text_navigation_and_resize_boundaries() {
    let inputs = vec![
        hover(1),
        json!({ "type": "text", "text": "typed" }),
        hover(2),
        json!({ "type": "navigate", "url": "http://localhost:5173/next" }),
        hover(3),
        json!({ "type": "resize", "width": 640, "height": 480 }),
        hover(4),
    ];
    let expected = [
        json!({ "type": "mouseMoved", "x": 1 }),
        json!({ "text": "typed" }),
        json!({ "type": "mouseMoved", "x": 2 }),
        json!({ "type": "mouseMoved", "x": 3 }),
        json!({ "type": "mouseMoved", "x": 4 }),
    ];
    orders_streamed_input_correctly(inputs, &expected).await;
}

#[tokio::test]
async fn orders_streamed_input_correctly_for_ambiguous_button_fields() {
    let inputs = vec![
        json!({ "type": "mouse", "action": "move", "x": 1, "button": "none" }),
        json!({ "type": "mouse", "action": "move", "x": 2, "button": "none" }),
        json!({ "type": "mouse", "action": "move", "x": 3, "buttons": 0 }),
        json!({ "type": "mouse", "action": "move", "x": 4, "buttons": 0 }),
    ];
    let expected = [1, 2, 3, 4].map(|x| json!({ "type": "mouseMoved", "x": x }));
    orders_streamed_input_correctly(inputs, &expected).await;
}

/// Sends `inputs` while the page still holds an earlier move to x = -1.
async fn orders_streamed_input_correctly(inputs: Vec<Value>, expected: &[Value]) {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let viewer = harness.attach(&tab_id, true).await;
        viewer.input(json!({ "type": "takeControl" })).await;
        let session = harness.world.context(0).last_session();
        let (started, finish) = (Deferred::new(), Deferred::new());
        let (starting, finishing) = (Arc::clone(&started), Arc::clone(&finish));
        session.clear_calls();
        session.once("Input.dispatchMouseEvent", move || {
            starting.resolve(());
            finishing.wait().map(|()| Ok(json!({}))).boxed()
        });
        let running = tokio::spawn(viewer.input(hover(-1)));
        started.wait().await;
        let waiting: Vec<_> = inputs
            .into_iter()
            .map(|input| viewer.input(input))
            .collect();
        finish.resolve(());
        running.await.expect("the first move ends");
        futures::future::join_all(waiting).await;

        let calls = session.calls().into_iter();
        let dispatched: Vec<Value> = calls
            .filter(|(method, _)| method.starts_with("Input."))
            .map(|(_, params)| params)
            .collect();
        assert_eq!(dispatched.len(), expected.len() + 1, "{dispatched:?}");
        assert_matches(&dispatched[0], &json!({ "type": "mouseMoved", "x": -1 }));
        for (dispatched, expected) in dispatched[1..].iter().zip(expected) {
            assert_matches(dispatched, expected);
        }
    })
    .await;
}

fn key(action: &str, key: &str, code: &str, modifiers: u8) -> Value {
    json!({ "type": "key", "action": action, "key": key, "code": code, "modifiers": modifiers })
}

fn clipboard(viewer: &ServerBrowserViewer) -> Vec<Value> {
    let mut outputs = drain(viewer);
    outputs.retain(|output| output["_tag"] == "clipboard");
    outputs
}

fn copies(session: &FakeSession) -> usize {
    let keys = session.calls_of("Input.dispatchKeyEvent");
    let copies = keys
        .iter()
        .filter(|event| event["key"] == "c" && event["commands"] == json!(["copy"]));
    copies.count()
}

#[tokio::test]
async fn only_the_controlling_viewers_copy_and_cut_keys_reach_its_clipboard() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let watcher = harness.attach(&tab_id, false).await;
        let viewer = harness.attach(&tab_id, true).await;
        viewer.input(json!({ "type": "takeControl" })).await;
        harness.world.state().page_copy = "unprompted".to_owned();
        for message in [
            json!({ "type": "mouse", "action": "move", "x": 10, "y": 10 }),
            json!({ "type": "wheel", "x": 10, "y": 10, "deltaY": 40 }),
            key("down", "v", "KeyV", 4),
            json!({ "type": "unknown" }),
        ] {
            viewer.input(message).await;
        }
        assert!(clipboard(&viewer).is_empty());
        harness.world.state().key_copy = "copied".to_owned();
        viewer.input(key("down", "c", "KeyC", 4)).await;
        assert_eq!(copies(&harness.world.context(0).last_session()), 1);
        let copied = json!({ "_tag": "clipboard", "text": "copied" });
        assert_eq!(clipboard(&viewer), [copied]);
        harness.world.state().key_copy = "cut".to_owned();
        viewer.input(key("down", "x", "KeyX", 2)).await;
        let cut = json!({ "_tag": "clipboard", "text": "cut" });
        assert_eq!(clipboard(&viewer), [cut]);
        {
            let mut state = harness.world.state();
            state.page_copy = "left over".to_owned();
            state.key_copy = String::new();
        }
        viewer.input(key("down", "c", "KeyC", 4)).await;
        assert!(clipboard(&viewer).is_empty());
        assert!(clipboard(&watcher).is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_busy_embedded_frame_does_not_hold_a_copy_key_back_from_the_page() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let context = harness.world.context(0);
        let viewer = harness.attach(&tab_id, true).await;
        viewer.input(json!({ "type": "takeControl" })).await;
        let page_session = context.last_session();
        let frame = harness.world.frame();
        let navigated = PageEvent::FrameNavigated(Arc::clone(&frame) as Arc<dyn Frame>);
        context.page.emit(navigated);
        frame.recording.wait().await;

        // The frame answers its copy read only once the page has the key and the input after it,
        // like a frame busy for longer than the user waits.
        let key_reached = Deferred::new();
        let reached = Arc::clone(&key_reached);
        page_session.on_send(move |method, params| {
            if method == "Input.dispatchKeyEvent" && params["type"] == "keyUp" {
                reached.resolve(());
            }
            None
        });
        let read = Arc::clone(&key_reached);
        context.last_session().on_send(move |method, params| {
            (method == "Runtime.evaluate" && params["contextId"] == 7).then(|| {
                let empty = json!({ "result": { "value": "" } });
                read.wait().map(|()| Ok(empty)).boxed()
            })
        });

        harness.world.state().key_copy = "copied".to_owned();
        let copying = viewer.input(key("down", "c", "KeyC", 4));
        viewer.input(key("up", "c", "KeyC", 4)).await;
        copying.await;
        assert_eq!(copies(&page_session), 1);
        let copied = json!({ "_tag": "clipboard", "text": "copied" });
        assert_eq!(clipboard(&viewer), [copied]);
    })
    .await;
}

#[tokio::test]
async fn agents_read_a_humans_tab_with_no_arguments_and_act_on_it_only_while_nobody_drives() {
    in_time(async {
        let harness = Harness::new().await;
        let opened = harness.person_opens(Some("http://localhost:5173/mine"));
        let tab_id = opened.tab_id;
        let viewer = harness.attach(&tab_id, true).await;
        let agent = |operation, input| harness.call(operation, input).tab(&tab_id);
        let refusal = |error: PreviewAutomationError| {
            assert_eq!(error.tag, Tag::PreviewAutomationControlInterruptedError);
            error.reason.expect("a reason")
        };
        let status = harness.call(Operation::Status, json!({})).ok().await;
        assert_eq!(status["tabId"], tab_id);
        assert_matches(
            &status["control"],
            &json!({ "owner": "human", "ownedByCaller": false }),
        );
        let tabs = status["tabs"].as_array().expect("tabs");
        assert_eq!(tabs.len(), 1);
        assert_matches(
            &tabs[0],
            &json!({ "tabId": tab_id, "owner": "human", "ownedByCaller": false, "visible": true }),
        );
        let evaluated = harness.call(Operation::Evaluate, evaluate("read()"));
        assert_eq!(refusal(evaluated.err().await), "humanControl");
        agent(Operation::Snapshot, json!({})).ok().await;
        let url = "http://localhost:5173/agent";
        let navigate = || agent(Operation::Navigate, json!({ "url": url }));
        assert_eq!(refusal(navigate().err().await), "humanControl");
        viewer.input(json!({ "type": "releaseControl" })).await;
        assert_matches(
            &harness.status(&tab_id).await["control"],
            &json!({ "owner": "unclaimed", "ownedByCaller": false }),
        );
        navigate().ok().await;
        let visited = harness.world.page(0).calls_of("goto");
        assert!(visited.iter().any(|call| call["url"] == url));
        viewer.input(json!({ "type": "takeControl" })).await;
        let press = agent(Operation::Press, json!({ "key": "Enter" }));
        assert_eq!(refusal(press.err().await), "humanControl");
    })
    .await;
}

#[tokio::test]
async fn a_sessions_own_tab_stays_its_default_while_other_sessions_tabs_are_listed() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let other = harness.call(Operation::Open, opening(json!({})));
        let other = other.by("agent-b").ok().await["tabId"].clone();
        let status = harness.call(Operation::Status, json!({})).ok().await;
        assert_eq!(status["tabId"], tab_id);
        let tabs = status["tabs"].as_array().expect("tabs");
        for (listed, owned) in [(json!(tab_id), true), (other, false)] {
            let mut tabs = tabs.iter();
            let tab = tabs.find(|tab| tab["tabId"] == listed).expect("the tab");
            assert_matches(tab, &json!({ "owner": "agent", "ownedByCaller": owned }));
        }
    })
    .await;
}

// The cases below are not in the TypeScript file.

fn screencast_frame(session_id: u32) -> Value {
    json!({
        "data": base64(b"live"),
        "sessionId": session_id,
        "metadata": { "deviceWidth": 1280 },
    })
}

#[tokio::test]
async fn a_dropped_viewer_releases_its_keys_gives_control_back_and_ends_its_stream() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let viewer = harness.attach(&tab_id, true).await;
        let session = harness.world.context(0).last_session();
        viewer.input(json!({ "type": "takeControl" })).await;
        viewer.input(key("down", "a", "KeyA", 0)).await;
        viewer.input(mouse("down", 7, 1, "left")).await;
        session.clear_calls();

        drop(viewer);

        until(|| session.detached.load(Ordering::Relaxed)).await;
        let calls: Vec<Value> = session
            .calls()
            .into_iter()
            .map(|(method, params)| json!([method, params["type"], params["key"]]))
            .collect();
        assert_eq!(
            calls,
            [
                json!(["Input.dispatchKeyEvent", "keyUp", "a"]),
                json!(["Input.dispatchMouseEvent", "mouseReleased", null]),
                json!(["Page.stopScreencast", null, null]),
            ]
        );
        assert!(harness.tab(&tab_id).viewers().is_empty());
        let resumed = harness.call(Operation::Evaluate, evaluate("resumed()"));
        assert_eq!(resumed.tab(&tab_id).ok().await, "evaluated");
    })
    .await;
}

#[tokio::test]
async fn the_picture_starts_again_when_a_navigation_refused_it() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let _viewer = harness.attach(&tab_id, true).await;
        let session = harness.world.context(0).last_session();
        let starts = || session.calls_of("Page.startScreencast").len();
        let before = starts();
        session.once("Page.startScreencast", || {
            async { Err("Protocol error: Not attached to an active page".to_owned()) }.boxed()
        });
        let snapshot = harness.call(Operation::Snapshot, json!({})).tab(&tab_id);
        let snapshotting = snapshot.fork();
        harness.clock.pass(50.0).await;
        snapshotting
            .await
            .expect("the call ran")
            .expect("a snapshot");
        assert_eq!(starts(), before + 2);
    })
    .await;
}

#[tokio::test]
async fn a_streamed_frame_is_acknowledged_no_sooner_than_the_pace() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let viewer = harness.attach(&tab_id, false).await;
        let session = harness.world.context(0).last_session();
        next_output(&viewer, "frame").await;
        session.emit("Page.screencastFrame", screencast_frame(5));
        let ServerBrowserViewerOutput::Frame { data, ack } = next_output(&viewer, "frame").await
        else {
            panic!("a frame");
        };
        assert_eq!(data, b"live");
        let acked = || session.calls_of("Page.screencastFrameAck");
        let acking = tokio::spawn(ack());
        harness.clock.sleeping(100.0).await;
        harness.clock.advance(99.0);
        let_tasks_run().await;
        assert!(acked().is_empty());
        harness.clock.advance(1.0);
        acking.await.expect("the frame is acknowledged");
        assert_eq!(acked(), [json!({ "sessionId": 5 })]);
    })
    .await;
}

#[tokio::test]
async fn a_frame_a_stalled_viewer_has_no_room_for_is_still_acknowledged() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let viewer = harness.attach(&tab_id, false).await;
        let session = harness.world.context(0).last_session();
        next_output(&viewer, "frame").await;
        let popup = |index: usize| ServerBrowserViewerOutput::Popup {
            tab_id: index.to_string(),
        };
        lock(&viewer.output.items).extend((0..VIEWER_OUTPUT_LIMIT).map(popup));
        session.emit("Page.screencastFrame", screencast_frame(5));
        assert!(!tags(&drain(&viewer)).contains(&"frame"));
        harness.clock.pass(100.0).await;
        until(|| session.calls_of("Page.screencastFrameAck") == [json!({ "sessionId": 5 })]).await;
    })
    .await;
}

#[tokio::test]
async fn a_page_that_closes_under_a_running_agent_ends_the_call_and_its_viewers() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        let viewer = harness.attach(&tab_id, false).await;
        let context = harness.world.context(0);
        let started = Deferred::new();
        let (starting, page) = (Arc::clone(&started), Arc::clone(&context.page));
        context.session(0).once("Runtime.evaluate", move || {
            starting.resolve(());
            let closed = page.closed();
            closed.map(|()| Err("Target closed".to_owned())).boxed()
        });
        let running = harness.call(Operation::Evaluate, evaluate("pending()"));
        let running = running.tab(&tab_id).fork();
        started.wait().await;

        let closed = BrowserPage::close(context.page.as_ref(), false).await;
        closed.expect("the page closes");

        next_output(&viewer, "gone").await;
        let answer = running.await.expect("the call ran");
        let error = answer.expect_err("the page is gone");
        assert_eq!(error.tag, Tag::PreviewAutomationExecutionError);
        assert!(harness.session(&tab_id).is_none());
    })
    .await;
}

#[tokio::test]
async fn a_dropped_server_closes_its_browser() {
    in_time(async {
        let (harness, _) = Harness::ready().await;
        let context = harness.world.context(0);
        drop(harness);
        context.closing.wait().await;
    })
    .await;
}

#[test]
fn a_viewer_output_never_prints_its_content() {
    let copied = ServerBrowserViewerOutput::Clipboard {
        text: "SECRET".to_owned(),
    };
    assert_eq!(format!("{copied:?}"), "clipboard");
}
