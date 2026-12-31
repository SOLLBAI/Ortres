use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Task, TestAppContext};
use serde_json::{Map, Value, json};

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn patch_value(changes: &[(&str, Value)]) -> Value {
    let mut map = Map::new();
    for (key, value) in changes {
        map.insert((*key).to_owned(), value.clone());
    }
    Value::Object(map)
}

#[test]
fn recorded_fixture_is_safe_and_sorted_into_groups() {
    let raw = include_str!("fixture.json");
    assert!(!raw.contains("/Users/"));
    assert!(!raw.contains("C:\\"));
    assert!(!raw.contains("sk-"));
    let model = KeybindingsModel::recorded();
    assert_eq!(model.page_state(), ScreenState::Ready);
    assert_eq!(model.environment_label, "This machine");
    assert_eq!(model.rows.len(), 4);
    assert_eq!(model.rows[0].command, "sidebar.toggle");
    assert_eq!(model.rows[0].key, "mod+b");
    assert_eq!(model.rows[0].source, KeybindingSource::Default);
    assert_eq!(model.rows[1].when, "terminalFocus");
    assert_eq!(model.rows[3].source, KeybindingSource::Project);
    let groups = group_keybinding_rows(&model.rows);
    assert_eq!(groups.len(), 3);
    assert_eq!(groups[0].title, copy::NAVIGATION);
    assert_eq!(groups[1].title, copy::TERMINAL);
    assert_eq!(groups[2].title, copy::PROJECT_SCRIPTS);
    assert_eq!(filter_keybinding_rows(&model.rows, "terminal").len(), 2);
    assert_eq!(filter_keybinding_rows(&model.rows, "toggle").len(), 2);
    assert_eq!(filter_keybinding_rows(&model.rows, "ctrl+`").len(), 1);
}

#[test]
fn loading_empty_failed_no_permission_and_disconnected_states() {
    assert_eq!(
        KeybindingsModel::from_fixture(&json!({ "loading": true })).page_state(),
        ScreenState::Loading
    );
    assert_eq!(
        KeybindingsModel::from_fixture(&json!({
            "environment": { "connected": false }
        }))
        .page_state(),
        ScreenState::Disconnected
    );
    assert_eq!(
        KeybindingsModel::from_fixture(&json!({ "failed": true })).page_state(),
        ScreenState::Failed
    );
    assert_eq!(
        KeybindingsModel::from_fixture(&json!({
            "environment": { "canWrite": false }
        }))
        .page_state(),
        ScreenState::NoPermission
    );
    assert_eq!(
        KeybindingsModel::from_fixture(&json!({
            "environment": { "canWrite": true },
            "keybindings": []
        }))
        .page_state(),
        ScreenState::Empty
    );
}

#[test]
fn shortcut_and_when_expression_rules_match_the_web() {
    let shortcut = Shortcut::parse("mod+shift+k");
    assert_eq!(
        shortcut_to_keybinding_parts(&shortcut),
        ["mod", "shift", "k"]
    );
    assert_eq!(shortcut_to_keybinding_input(&shortcut), "mod+shift+k");
    assert_eq!(Shortcut::parse("ctrl+space").to_input(), "ctrl+space");
    assert_eq!(Shortcut::parse("meta+escape").to_input(), "meta+esc");
    assert_eq!(parse_when_expression_draft("  "), Ok(None));
    assert_eq!(
        parse_when_expression_draft("terminalFocus && !previewOpen"),
        Ok(Some("terminalFocus&&!previewOpen".to_owned()))
    );
    assert_eq!(
        parse_when_expression_draft("terminalFocus &&"),
        Err(copy::INVALID_WHEN.to_owned())
    );
    assert_eq!(
        parse_when_expression_draft("(terminalFocus"),
        Err(copy::INVALID_WHEN.to_owned())
    );
    assert!(!conflicts_with_when("false", "terminalFocus"));
    assert!(conflicts_with_when("", "terminalFocus"));
    assert!(conflicts_with_when("terminalFocus", "terminalFocus"));
    assert!(!conflicts_with_when("terminalFocus", "previewOpen"));
}

#[test]
fn conflicts_compare_resolved_chords_and_ignore_false() {
    let rows = vec![
        KeybindingRow {
            id: "a".into(),
            command: "terminal.toggle".into(),
            key: "mod+k".into(),
            when: "terminalFocus".into(),
            source: KeybindingSource::Custom,
            is_unassigned: false,
            default_key: None,
            default_when: String::new(),
            conflicts: Vec::new(),
            preview_labels: Vec::new(),
        },
        KeybindingRow {
            id: "b".into(),
            command: "terminal.close".into(),
            key: "ctrl+k".into(),
            when: String::new(),
            source: KeybindingSource::Custom,
            is_unassigned: false,
            default_key: None,
            default_when: String::new(),
            conflicts: Vec::new(),
            preview_labels: Vec::new(),
        },
        KeybindingRow {
            id: "c".into(),
            command: "sidebar.toggle".into(),
            key: "ctrl+k".into(),
            when: "false".into(),
            source: KeybindingSource::Custom,
            is_unassigned: false,
            default_key: None,
            default_when: String::new(),
            conflicts: Vec::new(),
            preview_labels: Vec::new(),
        },
    ];
    let labels = keybinding_conflict_labels(&rows, "a", "ctrl+k", "terminalFocus", false);
    assert_eq!(labels, ["Terminal: Close"]);
    let labels = keybinding_conflict_labels(&rows, "a", "mod+k", "terminalFocus", true);
    assert_eq!(labels, ["Terminal: Close"]);
    assert!(keybinding_conflict_labels(&rows, "a", "ctrl+k", "false", false).is_empty());
    assert!(keybinding_conflict_labels(&rows, "a", "", "", false).is_empty());
}

#[test]
fn editor_records_shortcuts_and_sends_one_patch() {
    let mut model = KeybindingsModel::recorded();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    let id = model.rows[0].id.clone();
    model.edit(&id);
    model.record_shortcut("mod+shift+k");
    assert_eq!(model.key_draft, "mod+shift+k");
    assert!(!model.recording);
    assert!(model.editor_conflicts().is_empty());
    model.save_editor(&on_mutation).unwrap();
    assert_eq!(sent.lock().unwrap().len(), 1);
    assert!(sent.lock().unwrap()[0]["keybindings"]["sidebar.toggle"]["key"] == "mod+shift+k");
    assert!(model.editing.is_none());
}

#[test]
fn remove_unassign_reset_and_read_only_use_the_mutation_path() {
    let mut model = KeybindingsModel::recorded();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |changes| {
        sink.lock().unwrap().push(patch_value(changes));
    });
    let custom_id = "terminal.toggle\u{0}ctrl+`\u{0}terminalFocus";
    model.unassign_row(custom_id, &on_mutation);
    assert!(model.rows.iter().any(|row| row.is_unassigned));
    assert_eq!(sent.lock().unwrap().len(), 1);
    let unassigned_id = model
        .rows
        .iter()
        .find(|row| row.is_unassigned)
        .unwrap()
        .id
        .clone();
    model.remove_row(&unassigned_id, &on_mutation);
    assert_eq!(sent.lock().unwrap().len(), 2);
    assert_eq!(
        sent.lock().unwrap()[1]["keybindings"]["terminal.toggle"],
        Value::Null
    );

    let mut read_only = KeybindingsModel::recorded();
    read_only.can_write = false;
    let before = read_only.rows.clone();
    read_only.remove_row(&before[0].id, &on_mutation);
    assert_eq!(read_only.rows, before);
    assert_eq!(sent.lock().unwrap().len(), 2);

    let mut custom = KeybindingsModel::from_fixture(&json!({
        "keybindings": [{ "command": "terminal.toggle", "key": "alt+t", "when": "" }]
    }));
    let custom_id = custom.rows[0].id.clone();
    assert_eq!(custom.rows[0].source, KeybindingSource::Custom);
    custom.reset_row(&custom_id, &on_mutation);
    assert_eq!(custom.rows[0].key, "ctrl+`");
    assert_eq!(custom.rows[0].source, KeybindingSource::Default);
}

#[test]
fn keyboard_search_and_visible_range_work_without_a_mouse() {
    let mut model = KeybindingsModel::recorded();
    model.move_selection(1);
    assert_eq!(model.selected.as_deref(), Some(model.rows[1].id.as_str()));
    model.set_query("terminal");
    assert_eq!(model.filtered_rows().len(), 2);
    model.escape();
    assert_eq!(model.query, "");
    let id = model.rows[0].id.clone();
    model.edit(&id);
    model.escape();
    assert!(model.editing.is_none());

    assert_eq!(visible_range(0.0, 96.0, 48.0, 100), 0..2);
    assert_eq!(visible_range(96.0, 96.0, 48.0, 100), 2..4);
    assert_eq!(visible_range(5000.0, 96.0, 48.0, 4), 4..4);
    assert_eq!(visible_range(0.0, 0.0, 48.0, 4), 0..0);
}

#[test]
fn every_source_string_exists_in_the_web_app() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/KeybindingsSettings.tsx",
        "apps/web/src/components/settings/KeybindingsSettings.logic.ts",
        "apps/web/src/components/settings/settingsSearch.ts",
        "apps/web/src/components/settings/SettingsSidebarNav.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let sources = sources
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<String>();
    for text in [
        copy::KEYBINDINGS,
        copy::SEARCH_KEYBINDINGS,
        copy::COMMAND,
        copy::WHEN,
        copy::UNASSIGNED,
        copy::PRESS_SHORTCUT,
        copy::ALWAYS,
        copy::SAVE,
        copy::CANCEL,
        copy::REMOVE,
        copy::RESET_TO_DEFAULT,
        copy::ADD_KEYBINDING,
        copy::NEW_KEYBINDING,
        copy::UNASSIGN,
        copy::CUSTOM,
        copy::PROJECT,
        copy::NO_MATCHING,
        copy::NO_SHORTCUT,
        copy::MATCHING_WINS,
        copy::CONNECT_ENV,
        copy::READ_ONLY,
        copy::SAVE_ERROR,
        copy::INVALID_WHEN,
        copy::WHEN_EXPRESSION,
        copy::CONFLICTS_WITH,
        copy::CONFLICTS_MORE,
        copy::NAVIGATION,
        copy::THREADS,
        copy::COMPOSER,
        copy::TERMINAL,
        copy::PREVIEW_DIFF,
        copy::APPEARANCE,
        copy::PROJECT_SCRIPTS,
        copy::OTHER,
        copy::CONFLICTS_ONE,
        copy::ACTIONS_FOR,
        copy::EDIT_SHORTCUT_FOR,
        copy::EDIT_WHEN_FOR,
        copy::RUN_SCRIPT,
    ] {
        assert!(
            sources.contains(&text.split_whitespace().collect::<String>()),
            "copy is not from the web app: {text}"
        );
    }
}

#[test]
fn key_presses_are_recorded_as_the_file_spells_them() {
    assert_eq!(
        recorded_input(true, false, true, false, "k", false).as_deref(),
        Some("mod+shift+k")
    );
    assert_eq!(
        recorded_input(true, false, false, true, "k", true).as_deref(),
        Some("mod+ctrl+k")
    );
    assert_eq!(
        recorded_input(false, false, false, false, "escape", false),
        None
    );
    assert_eq!(command_label("script.test.run"), "Run Script: Test");
    assert_eq!(command_label("rightPanel.toggle"), "Right Panel: Toggle");
}

#[test]
fn a_new_keybinding_needs_a_command() {
    let mut model = KeybindingsModel::recorded();
    let on_mutation: OnMutation = Arc::new(|_| {});
    model.start_new();
    model.record_shortcut("mod+j");
    assert!(model.save_editor(&on_mutation).is_err());
    model.command_draft = Some("sidebar.toggle".to_owned());
    model.save_editor(&on_mutation).unwrap();
    assert_eq!(model.rows.len(), 5);
}

#[gpui_kit::test]
fn renders_the_recorded_screen_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let opening =
            cx.update(|cx| open_screen(cx, theme, KeybindingsModel::recorded(), Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the settings window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the settings screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
