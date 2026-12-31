use std::future::Future as _;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::{Value, json};

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

#[test]
fn recorded_settings_and_issue_trackers_load_from_fixture() {
    let model = IntegrationsModel::recorded();
    assert_eq!(
        model.issue_tracker.view_state(),
        IssueTrackerViewState::Ready
    );
    assert!(model.browser.enable_agent_browser_access);
    assert_eq!(model.browser.viewport, PreviewViewportSetting::Fill);
    assert_eq!(model.browser.zoom, 1.0);
    assert_eq!(model.browser.search_engine_label(), "DuckDuckGo");
    assert_eq!(model.browser.link_target_label(), "Your default browser");
    assert_eq!(model.browser.appearance_label(), "System");
    assert_eq!(BrowserSettings::sleep_label(10), "After 10 minutes");

    let rows = model.tracker_rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].tracker.display_name, "Linear");
    assert!(rows[0].usable);
    assert!(rows[0].can_add_account);
    assert_eq!(
        rows[0].summary,
        "Connected as shop@example.invalid · 1 project linked"
    );
    assert_eq!(rows[1].tracker.display_name, "Vikunja");
    assert!(!rows[1].usable);
    assert_eq!(
        rows[1].summary,
        "Not connected. Add a personal api key to list its issues."
    );
}

#[test]
fn browser_rules_match_the_web_contracts() {
    assert_eq!(PREVIEW_ZOOM_LEVELS.len(), 17);
    assert_eq!(zoom_label(1.25), "125%");
    assert_eq!(zoom_label(0.33), "33%");
    assert!(valid_viewport_dimension(240));
    assert!(valid_viewport_dimension(3840));
    assert!(!valid_viewport_dimension(239));
    assert!(!valid_viewport_dimension(3841));
    assert!(valid_viewport_size(1920, 1080));
    assert!(!valid_viewport_size(3840, 2160 + 1));
    assert!(is_valid_search_url_template(
        "https://example.invalid/search?q=%s"
    ));
    assert!(is_valid_search_url_template("http://example.invalid/?q=%s"));
    assert!(!is_valid_search_url_template("ftp://example.invalid/?q=%s"));
    assert!(!is_valid_search_url_template(
        "https://example.invalid/search"
    ));
    assert!(!is_valid_search_url_template(&format!(
        "https://example.invalid/?q=%s&{}",
        "x".repeat(BROWSER_CUSTOM_SEARCH_URL_MAX_LENGTH)
    )));

    let sized = PreviewViewportSetting::Preset {
        preset_id: "ipad-mini".into(),
        width: 768,
        height: 1024,
    };
    assert_eq!(sized.select_value(), "ipad-mini");
    assert_eq!(sized.select_label(), "iPad Mini");
    let rotated = sized.rotate().unwrap();
    assert_eq!(
        rotated,
        PreviewViewportSetting::Preset {
            preset_id: "ipad-mini".into(),
            width: 1024,
            height: 768
        }
    );
    assert_eq!(
        PreviewViewportSetting::Freeform {
            width: 1280,
            height: 800
        }
        .select_label(),
        "Responsive"
    );
    assert_eq!(preset_size("iphone-se"), Some((375, 667)));
    assert_eq!(preset_size("unknown"), None);
    assert_eq!(BROWSER_SEARCH_ENGINES.len(), 7);
    assert_eq!(BROWSER_SLEEP_OPTIONS, [0, 5, 10, 30, 60]);
    assert_eq!(BROWSER_RECORDING_FRAME_RATES, [30, 60]);
}

#[test]
fn issue_tracker_helpers_follow_the_web_rules() {
    let model = IntegrationsModel::recorded();
    let bindings = model.issue_tracker.all_bindings();
    let linear = &model.issue_tracker.trackers[0];
    assert_eq!(
        bound_issue_tracker_scopes("linear", None, bindings.get("project-shop")),
        vec!["ENG".to_owned(), "OPS".to_owned()]
    );
    assert!(bound_issue_tracker_scopes("vikunja", None, bindings.get("project-shop")).is_empty());
    assert_eq!(
        issue_tracker_binding_for(
            "linear",
            None,
            &["ENG".to_owned(), "OPS".to_owned()],
            &["OPS".to_owned(), "NEW".to_owned()]
        ),
        Some(IssueTrackerProjectBinding {
            tracker: "linear".into(),
            account_id: None,
            scope: "OPS".into(),
            additional_scopes: vec!["NEW".into()],
        })
    );
    assert_eq!(issue_tracker_binding_for("linear", None, &[], &[]), None);
    let options = issue_tracker_scope_options(linear, &["ENG".to_owned()]);
    assert_eq!(
        options,
        vec![
            ("ENG".into(), "Engineering".into(), true),
            ("OPS".into(), "Operations".into(), true)
        ]
    );
    assert!(has_issue_tracker_teams(linear, &bindings));
    let vikunja = &model.issue_tracker.trackers[1];
    assert!(!has_issue_tracker_teams(vikunja, &bindings));

    let rejected = IssueTrackerConnection {
        connected: true,
        account: None,
        account_id: None,
        ..linear.clone()
    };
    assert_eq!(
        issue_tracker_summary(&rejected, &bindings),
        "The saved credential was rejected."
    );
    let mut connected_no_link = linear.clone();
    connected_no_link.account_id = Some("other-account".into());
    assert_eq!(
        issue_tracker_summary(&connected_no_link, &bindings),
        "Connected as shop@example.invalid · no projects linked yet. Pick a team for a project to list its issues."
    );
    let mut unbound = BTreeMap::new();
    unbound.insert(
        "only".to_owned(),
        IssueTrackerProjectBinding {
            tracker: "linear".into(),
            account_id: None,
            scope: "ENG".into(),
            additional_scopes: Vec::new(),
        },
    );
    assert_eq!(
        issue_tracker_summary(linear, &unbound),
        "Connected as shop@example.invalid · 1 project linked"
    );
}

#[test]
fn every_state_has_its_view() {
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let state = |patch: Value| {
        let mut fixture = value.clone();
        for (key, patch_value) in patch.as_object().unwrap() {
            if key == "issueTracker" {
                for (inner_key, inner_value) in patch_value.as_object().unwrap() {
                    fixture["issueTracker"][inner_key] = inner_value.clone();
                }
            } else {
                fixture[key] = patch_value.clone();
            }
        }
        IntegrationsModel::from_fixture(&fixture)
    };
    assert_eq!(
        state(json!({ "issueTracker": { "isLoading": true } }))
            .issue_tracker
            .view_state(),
        IssueTrackerViewState::Loading
    );
    assert_eq!(
        state(json!({ "issueTracker": { "trackers": [] } }))
            .issue_tracker
            .view_state(),
        IssueTrackerViewState::Empty
    );
    assert_eq!(
        state(json!({ "issueTracker": { "error": "closed" } }))
            .issue_tracker
            .view_state(),
        IssueTrackerViewState::Failed
    );
    assert_eq!(
        state(json!({ "issueTracker": { "canRead": false } }))
            .issue_tracker
            .view_state(),
        IssueTrackerViewState::NoPermission
    );
    assert_eq!(
        state(json!({ "issueTracker": { "disconnected": true } }))
            .issue_tracker
            .view_state(),
        IssueTrackerViewState::Disconnected
    );
}

#[test]
fn commands_are_central_and_keep_pending_state() {
    let mut model = IntegrationsModel::recorded();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let refreshed = Arc::new(AtomicUsize::new(0));
    let refreshed_clone = Arc::clone(&refreshed);
    let on_command: OnCommand = Arc::new(move |command| {
        seen_clone.lock().unwrap().push(command.clone());
        ActionOutcome::Success
    });
    let on_refresh: OnRefresh = Arc::new(move || {
        refreshed_clone.fetch_add(1, Ordering::SeqCst);
    });

    assert_eq!(
        model.update_browser("activity-bar", json!("left"), &on_command, &on_refresh),
        ActionOutcome::Interrupted
    );
    assert!(seen.lock().unwrap().is_empty());

    assert_eq!(
        model.update_browser(
            "browserSearchEngine",
            json!("custom"),
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Success
    );
    assert_eq!(model.browser.search_engine, "custom");
    assert_eq!(
        model.update_browser(
            "browserDefaultZoomFactor",
            json!(1.25),
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Success
    );
    assert_eq!(model.browser.zoom, 1.25);
    assert_eq!(
        model.update_browser(
            "browserDefaultZoomFactor",
            json!(0.42),
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Interrupted
    );
    assert_eq!(
        model.update_browser(
            "browserCustomSearchUrl",
            json!(" https://example.invalid/?q=%s "),
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Success
    );
    assert_eq!(
        model.browser.custom_search_url,
        "https://example.invalid/?q=%s"
    );
    assert_eq!(
        model.update_device("enableDeviceSupport", true, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(model.device.enable_device_support);
    assert_eq!(
        model.update_device("enableAgentDeviceAccess", true, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(model.device.enable_agent_device_access);
    assert_eq!(
        model.update_device("enableDeviceSupport", false, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(!model.device.enable_device_support && !model.device.enable_agent_device_access);
    assert_eq!(refreshed.load(Ordering::SeqCst), 6);
    assert_eq!(seen.lock().unwrap().len(), 6);

    let failure: OnCommand = Arc::new(|_| ActionOutcome::Failure("denied".into()));
    assert_eq!(
        model.update_browser(
            "browserRecordingFrameRate",
            json!(60),
            &failure,
            &on_refresh
        ),
        ActionOutcome::Failure("denied".into())
    );
    assert_eq!(model.browser.recording_frame_rate, 30);
    assert_eq!(model.toasts.len(), 1);
    assert_eq!(model.toasts[0].description.as_deref(), Some("denied"));
    assert!(model.pending_keys.is_empty());

    let interrupted: OnCommand = Arc::new(|_| ActionOutcome::Interrupted);
    assert_eq!(
        model.update_browser(
            "browserRecordingFrameRate",
            json!(60),
            &interrupted,
            &on_refresh
        ),
        ActionOutcome::Interrupted
    );
    assert_eq!(model.browser.recording_frame_rate, 30);
    assert!(model.pending_keys.is_empty());

    model
        .pending_keys
        .insert("browser:browserRecordingFrameRate".into());
    assert_eq!(
        model.update_browser(
            "browserRecordingFrameRate",
            json!(60),
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Interrupted
    );
    model.pending_keys.clear();
    model.can_write = false;
    assert_eq!(
        model.update_browser(
            "browserRecordingFrameRate",
            json!(60),
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Interrupted
    );
    model.can_write = true;
}

#[test]
fn tracker_connect_and_bind_are_guarded_and_revert_failed_picks() {
    let mut model = IntegrationsModel::recorded();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let refreshed = Arc::new(AtomicUsize::new(0));
    let refreshed_clone = Arc::clone(&refreshed);
    let on_command: OnCommand = Arc::new(move |command| {
        seen_clone.lock().unwrap().push(command.clone());
        ActionOutcome::Success
    });
    let on_refresh: OnRefresh = Arc::new(move || {
        refreshed_clone.fetch_add(1, Ordering::SeqCst);
    });

    // A required base URL is refused before any command is sent.
    assert!(matches!(
        model.connect_tracker(
            1,
            Some("token".into()),
            false,
            None,
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Failure(_)
    ));
    assert!(
        model
            .tracker(1)
            .unwrap()
            .failure
            .as_deref()
            .unwrap()
            .contains("Vikunja")
    );
    assert!(seen.lock().unwrap().is_empty());

    model.set_tracker_base_url_draft(1, " https://tasks.example.invalid ");
    assert_eq!(
        model.connect_tracker(
            1,
            Some("token".into()),
            false,
            None,
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Success
    );
    match seen.lock().unwrap().last().unwrap() {
        IntegrationCommand::ConnectIssueTracker {
            environment_id,
            tracker,
            token,
            base_url,
            add_account,
            ..
        } => {
            assert_eq!(environment_id, "env-local");
            assert_eq!(tracker, "vikunja");
            assert_eq!(token.as_deref(), Some("token"));
            assert_eq!(base_url.as_deref(), Some("https://tasks.example.invalid"));
            assert!(!add_account);
        }
        other => panic!("unexpected command: {other:?}"),
    }
    assert!(!model.tracker(1).unwrap().busy);

    // Disconnect sends a connect with no token.
    assert_eq!(
        model.connect_tracker(0, None, false, None, &on_command, &on_refresh),
        ActionOutcome::Success
    );
    assert!(matches!(
        seen.lock().unwrap().last().unwrap(),
        IntegrationCommand::ConnectIssueTracker { token: None, .. }
    ));

    // Bind keeps existing scopes first and saves under the right account map.
    assert_eq!(
        model.bind_project(
            0,
            "project-shop",
            &["OPS".into(), "NEW".into()],
            &on_command,
            &on_refresh
        ),
        ActionOutcome::Success
    );
    assert_eq!(
        model
            .issue_tracker
            .bindings
            .get("project-shop")
            .unwrap()
            .scope,
        "OPS"
    );
    assert_eq!(
        model
            .issue_tracker
            .bindings
            .get("project-shop")
            .unwrap()
            .additional_scopes,
        vec!["NEW".to_owned()]
    );
    assert!(matches!(
        seen.lock().unwrap().last().unwrap(),
        IntegrationCommand::BindIssueTrackerProject { project_id, .. } if project_id == "project-shop"
    ));

    let failure: OnCommand = Arc::new(|_| ActionOutcome::Failure("save failed".into()));
    let before = model.issue_tracker.bindings.get("project-shop").cloned();
    model
        .issue_tracker
        .picks
        .insert("project-shop".into(), vec!["ENG".into()]);
    assert_eq!(
        model.bind_project(0, "project-shop", &[], &failure, &on_refresh),
        ActionOutcome::Failure("save failed".into())
    );
    assert_eq!(
        model.issue_tracker.picks.get("project-shop"),
        Some(&vec!["ENG".to_owned()])
    );
    assert_eq!(
        model.issue_tracker.bindings.get("project-shop"),
        before.as_ref()
    );
    assert!(!model.issue_tracker.saving);
    assert_eq!(refreshed.load(Ordering::SeqCst), 3);
}

#[test]
fn long_tracker_lists_only_draw_near_the_viewport() {
    let mut value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let trackers: Vec<Value> = (0..5000)
        .map(|index| {
            json!({
                "tracker": format!("tracker-{index}"),
                "displayName": format!("Tracker {index}"),
                "connected": false,
                "requiresBaseUrl": false,
                "credentialLabel": "API key",
                "scopeNoun": "team",
                "scopes": []
            })
        })
        .collect();
    value["issueTracker"]["trackers"] = json!(trackers);
    value["issueTracker"]["bindings"] = json!({});
    let model = IntegrationsModel::from_fixture(&value);
    assert_eq!(model.tracker_rows().len(), 5000);
    let visible = model.visible_row_range(0.0, 720.0);
    let expected = ((720.0 + 2.0 * INTEGRATION_OVERSCAN_PX) / ESTIMATED_INTEGRATION_ROW_PX).ceil()
        as usize
        + 1;
    assert!(visible.len() <= expected);
    assert_eq!(visible.start, 0);
    let middle = model.visible_row_range(20_000.0, 720.0);
    assert!(middle.start > 0 && middle.end <= 5000 && middle.len() <= expected);
    let mut screen = IntegrationsScreen::new(
        Theme::light(),
        model,
        Arc::new(|_| ActionOutcome::Interrupted),
        Arc::new(|| {}),
    );
    screen.scroll_by(120.0);
    assert_eq!(screen.scroll_top, 120.0);
    screen.scroll_to(-10.0);
    assert_eq!(screen.scroll_top, 0.0);
}

#[test]
fn fixture_has_no_secrets_or_machine_paths() {
    let fixture = include_str!("fixture.json");
    for forbidden in [
        "/home/",
        "/Users/",
        "C:\\",
        "sk-",
        "ghp_",
        "Bearer ",
        "lin_api_",
        "~/.ortres",
    ] {
        assert!(!fixture.contains(forbidden), "fixture mentions {forbidden}");
    }
}

#[test]
fn every_source_string_exists_in_the_web_app() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/IntegrationsSettings.tsx",
        "apps/web/src/components/settings/IssueTrackerSettings.tsx",
        "apps/web/src/components/settings/settingsSearch.ts",
        "packages/client-runtime/src/state/issueTrackers.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::AGENT_ACCESS,
        copy::AGENT_BROWSER_ACCESS,
        copy::AGENT_BROWSER_ACCESS_DESCRIPTION,
        copy::AGENT_BROWSER_ACCESS_PROJECT_DESCRIPTION,
        copy::RESET_AGENT_BROWSER_ACCESS,
        copy::BROWSING,
        copy::ONLY_DESKTOP,
        copy::OPEN_LINKS_IN,
        copy::YOUR_DEFAULT_BROWSER,
        copy::LINK_TARGET_DESCRIPTION,
        copy::RESET_LINK_TARGET,
        copy::SEARCH_ENGINE,
        copy::SEARCH_ENGINE_DESCRIPTION,
        copy::RESET_SEARCH_ENGINE,
        copy::CUSTOM,
        copy::CUSTOM_SEARCH_URL,
        copy::CUSTOM_SEARCH_HELP,
        copy::CUSTOM_SEARCH_INVALID,
        copy::DUCK_DUCK_GO,
        copy::GOOGLE,
        copy::BING,
        copy::BRAVE_SEARCH,
        copy::KAGI,
        copy::ECOSIA,
        copy::DEFAULT_VIEWPORT,
        copy::VIEWPORT_DESCRIPTION,
        copy::RESET_VIEWPORT,
        copy::FILL_PANEL,
        copy::RESPONSIVE,
        copy::STANDARD,
        copy::DEFAULT_VIEWPORT_WIDTH,
        copy::DEFAULT_VIEWPORT_HEIGHT,
        copy::ROTATE,
        copy::ROTATE_LANDSCAPE,
        copy::ROTATE_PORTRAIT,
        copy::DEFAULT_ZOOM,
        copy::ZOOM_DESCRIPTION,
        copy::RESET_ZOOM,
        copy::DEFAULT_APPEARANCE,
        copy::APPEARANCE_DESCRIPTION,
        copy::RESET_APPEARANCE,
        copy::SYSTEM,
        copy::LIGHT,
        copy::DARK,
        copy::AUTO_SHOW_PREVIEW,
        copy::AUTO_SHOW_PREVIEW_DESCRIPTION,
        copy::RESET_AUTO_SHOW_PREVIEW,
        copy::SLEEP_HIDDEN_TABS,
        copy::SLEEP_DESCRIPTION,
        copy::RESET_SLEEP,
        copy::NEVER,
        copy::AFTER_5_MINUTES,
        copy::AFTER_10_MINUTES,
        copy::AFTER_30_MINUTES,
        copy::AFTER_1_HOUR,
        copy::RECORDINGS,
        copy::FRAME_RATE,
        copy::FRAME_RATE_DESCRIPTION,
        copy::RESET_FRAME_RATE,
        copy::SHOW_KEY_PRESSES,
        copy::SHOW_MOUSE_PRESSES,
        copy::MOUSE_PRESSES_DESCRIPTION,
        copy::OPEN_PR_LINKS,
        copy::OPEN_PR_LINKS_DESCRIPTION,
        copy::RESET_OPEN_PR_LINKS,
        copy::DEVICES,
        copy::DEVICE_HUB,
        copy::AGENT_DEVICE_ACCESS,
        copy::UPDATE,
        copy::UPDATING,
        copy::CHECK_VERSIONS,
        copy::CHECKING,
        copy::DEVICE_SETTINGS_NOT_SAVED,
        copy::COULD_NOT_UPDATE,
        copy::ISSUE_TRACKERS,
        copy::COULD_NOT_LOAD_ISSUE_TRACKERS,
        copy::RETRY,
        copy::SERVER_URL,
        copy::SERVER_URL_DESCRIPTION,
        copy::ENTER_SERVER_URL_FIRST,
        copy::TOGGLE_DETAILS,
        copy::DISCONNECT,
        copy::CREDENTIAL_REJECTED,
        copy::STORED_ON_SERVER,
        copy::CREATE_ONE,
        copy::PROJECTS,
        copy::BIND_DESCRIPTION,
        copy::NOT_BOUND,
        copy::SCOPE_LABEL,
        copy::ANOTHER_ACCOUNT,
        copy::ADD_ACCOUNT,
        copy::ADD_ACCOUNT_DESCRIPTION,
        copy::FOR_NEW_ACCOUNT,
        copy::REQUEST_FAILED,
        copy::NOT_CONNECTED,
        copy::REJECTED_CREDENTIAL,
        copy::CONNECTED_NO_PROJECTS,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
    let plural = format!(
        "one {{{}}} other {{{}}}",
        copy::CONNECTED_ONE_PROJECT.replace("1 project", "{count} project"),
        copy::CONNECTED_PROJECTS
    );
    assert!(sources.contains(&squash(&plural)));
}

#[gpui_kit::test]
fn renders_light_and_dark_and_all_states(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut models = vec![IntegrationsModel::recorded()];
    for (key, patch) in [
        ("loading", json!({ "isLoading": true })),
        ("failed", json!({ "error": "The connection closed." })),
        ("no-permission", json!({ "canRead": false })),
        ("disconnected", json!({ "disconnected": true })),
    ] {
        let _ = key;
        let mut fixture = value.clone();
        for (field, field_value) in patch.as_object().unwrap() {
            fixture[field] = field_value.clone();
        }
        models.push(IntegrationsModel::from_fixture(&fixture));
    }
    for model in models {
        for theme in [Theme::light(), Theme::dark()] {
            let on_command: OnCommand = Arc::new(|_| ActionOutcome::Success);
            let on_refresh: OnRefresh = Arc::new(|| {});
            let opening =
                cx.update(|cx| open_screen(cx, theme, model.clone(), on_command, on_refresh));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("the settings window opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("the integrations screen draws");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
