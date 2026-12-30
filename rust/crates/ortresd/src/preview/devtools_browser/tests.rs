use std::collections::HashMap;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::frames::{PageState, preview_of};
use super::input::split_keys;
use super::launch::{arguments, launch_failure};
use super::locator::middle_of_visible;
use super::operations::typed_pieces;
use super::progress::{backoff, compress};
use super::snapshot::fill_iframes;
use super::*;
use crate::server_browser_contexts::LaunchOptions;

fn lines(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|&line| line.to_owned()).collect()
}

#[test]
fn a_call_log_shows_repeated_lines_once() {
    let log = lines(&[
        "waiting for #a",
        "  try",
        "  wait",
        "  try",
        "  wait",
        "done",
    ]);
    assert_eq!(
        compress(&log),
        lines(&[
            "  - waiting for #a",
            "    2 × try",
            "      - wait",
            "  - done",
        ])
    );
}

#[test]
fn short_timeouts_drop_the_long_waits() {
    assert_eq!(backoff(0.0), [0, 20, 50, 100, 100, 500]);
    assert_eq!(backoff(300.0), [0, 20, 50]);
    assert_eq!(backoff(1.0), [0]);
}

#[test]
fn console_arguments_read_as_playwright_shows_them() {
    let object = json!({
        "type": "object",
        "description": "Object",
        "preview": { "properties": [{ "name": "a", "value": "1" }, { "name": "b", "value": "x" }] },
    });
    assert_eq!(preview_of(&object), "{a: 1, b: x}");
    let sparse = json!({
        "type": "object",
        "subtype": "array",
        "description": "Array(4)",
        "preview": { "properties": [{ "name": "0", "value": "1" }, { "name": "3", "value": "2" }] },
    });
    assert_eq!(preview_of(&sparse), "[1, empty x 2, 2]");
    assert_eq!(preview_of(&json!({ "type": "undefined" })), "undefined");
    assert_eq!(
        preview_of(&json!({ "type": "string", "value": "hi" })),
        "hi"
    );
}

#[test]
fn a_plus_separates_keys_and_can_be_one() {
    assert_eq!(split_keys("Control+Shift+A"), ["Control", "Shift", "A"]);
    assert_eq!(split_keys("Control++"), ["Control", "+"]);
    assert_eq!(split_keys("+"), ["+"]);
}

#[test]
fn text_is_typed_in_pieces_with_line_breaks_apart() {
    let long = "a".repeat(65);
    let pieces = typed_pieces(&format!("{long}\r\n\nb"));
    let expected = [
        (false, "a".repeat(64)),
        (false, "a".to_owned()),
        (true, "\r\n\n".to_owned()),
        (false, "b".to_owned()),
    ];
    assert_eq!(pieces, expected);
}

#[test]
fn clicks_the_middle_of_what_shows() {
    let square = |left: f64, top: f64| {
        let (right, bottom) = (left + 10.0, top + 10.0);
        vec![left, top, right, top, right, bottom, left, bottom]
    };
    let viewport = (100.0, 100.0);
    let hidden = square(-20.0, 0.0);
    let cut = square(-5.0, 20.0);
    assert_eq!(
        middle_of_visible(&[hidden.clone(), cut], viewport),
        Some((2.5, 25.0))
    );
    assert_eq!(middle_of_visible(&[hidden], viewport), None);
}

#[test]
fn a_frames_tree_replaces_its_iframe_children() {
    let mut node = json!({
        "role": "generic",
        "children": ["text", { "role": "iframe", "ref": "e2" }, { "role": "iframe", "ref": "e3" }],
    });
    let mut trees = HashMap::from([
        ("e2".to_owned(), vec![json!("inner")]),
        ("e3".to_owned(), Vec::new()),
    ]);
    fill_iframes(&mut node, &mut trees);
    assert_eq!(
        node["children"],
        json!([
            "text",
            { "role": "iframe", "ref": "e2", "children": ["inner"] },
            { "role": "iframe", "ref": "e3" },
        ])
    );
}

#[test]
fn chrome_starts_with_the_callers_arguments_and_sandbox_choice() {
    let options = LaunchOptions {
        executable_path: "chrome".to_owned(),
        args: vec!["--own".to_owned()],
        chromium_sandbox: true,
        env: HashMap::new(),
    };
    let shared = arguments(&options, false, "/profile");
    assert!(!shared.contains(&"--no-sandbox".to_owned()));
    assert_eq!(
        shared[shared.len() - 4..],
        [
            "--own",
            "--user-data-dir=/profile",
            "--remote-debugging-pipe",
            "--no-startup-window",
        ]
    );
    let open = LaunchOptions {
        chromium_sandbox: false,
        ..options
    };
    let persistent = arguments(&open, true, "/profile");
    assert!(persistent.contains(&"--no-sandbox".to_owned()));
    assert_eq!(persistent.last().map(String::as_str), Some("about:blank"));
}

#[test]
fn a_sandbox_failure_is_named() {
    let failure = launch_failure("FATAL: No usable sandbox! Update your kernel");
    assert!(failure.starts_with("Chromium sandboxing failed!"));
    assert_eq!(
        launch_failure("boom"),
        "Failed to launch the browser process.\nBrowser logs:\nboom"
    );
}

#[test]
fn removing_a_frame_removes_those_inside_it() {
    let mut state = PageState::new("main", None);
    state.frame_attached("main", "outer", Some("main"));
    state.frame_attached("main", "inner", Some("outer"));
    state.frame_attached("main", "other", Some("main"));
    let ids = |state: &PageState| -> Vec<String> {
        let frames = state.ordered_frames();
        frames.iter().map(|frame| frame.cdp_id.clone()).collect()
    };
    assert_eq!(ids(&state), ["main", "outer", "inner", "other"]);
    state.frame_detached("outer", "remove");
    assert_eq!(ids(&state), ["main", "other"]);
}

#[test]
fn a_navigation_ends_the_wait_an_action_began() {
    let mut state = PageState::new("main", None);
    state.barriers.insert(1, false);
    state.requested_navigation("main", "main");
    assert_eq!(state.barriers.get(&1), Some(&true));
    let mut navigations = state.navigations.subscribe();
    let frame = json!({ "id": "main", "loaderId": "L", "url": "http://a/", "urlFragment": "#b" });
    state.committed("main", &frame, false);
    assert_eq!(state.barriers.get(&1), Some(&false));
    let navigation = navigations.try_recv().expect("a navigation");
    assert_eq!(navigation.url, "http://a/#b");
    let document = navigation.new_document.expect("a new document");
    assert_eq!(document.id.as_deref(), Some("L"));
}
