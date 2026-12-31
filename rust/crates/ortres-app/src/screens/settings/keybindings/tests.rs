use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use std::future::Future as _;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Task, TestAppContext};
use serde_json::{Value, json};

use core::prelude::v1::test;

use super::defaults::{COMMANDS, DEFAULTS};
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

fn find<'a>(model: &'a KeybindingsModel, command: &str) -> Vec<&'a KeybindingRow> {
    model
        .rows
        .iter()
        .filter(|row| row.command == command)
        .collect()
}

fn model(rules: Value) -> KeybindingsModel {
    let config = json!({ "keybindings": rules });
    KeybindingsModel::new(Server::from_config(ServerState::Ready, true, true, &config))
}

fn rule(command: &str, key: &str) -> Value {
    json!({ "command": command, "shortcut": { "key": key, "altKey": true } })
}

#[test]
fn the_servers_rules_are_merged_with_the_defaults() {
    let model = KeybindingsModel::recorded();
    let toggle = find(&model, "terminal.toggle");
    assert_eq!(toggle.len(), 1, "the file's rule replaces the default one");
    assert_eq!(toggle[0].key, "ctrl+`");
    assert_eq!(toggle[0].source, KeybindingSource::Custom);
    assert_eq!(toggle[0].default_key.as_deref(), Some("mod+j"));
    assert_eq!(
        find(&model, "sidebar.toggle")[0].source,
        KeybindingSource::Default
    );
    assert_eq!(
        find(&model, "script.test.run")[0].source,
        KeybindingSource::Project
    );
    assert!(!find(&model, "commandPalette.toggle").is_empty());
    assert_eq!(
        find(&model, "chat.find")[0].when,
        "!terminalFocus && !previewFocus"
    );
}

#[test]
fn nothing_is_shown_without_a_server() {
    let config = json!({});
    let server = Server::from_config(ServerState::NoServer, true, true, &config);
    assert!(KeybindingsModel::new(server).rows.is_empty());
}

#[test]
fn conditions_are_printed_as_the_web_prints_them() {
    assert_eq!(parse_when_expression_draft("  "), Ok(None));
    assert_eq!(
        parse_when_expression_draft("a&&!b&&(c||d)"),
        Ok(Some("(a && !b) && (c || d)".to_owned()))
    );
    for broken in ["terminalFocus &&", "(terminalFocus", "a b", "!"] {
        assert_eq!(
            parse_when_expression_draft(broken),
            Err(copy::INVALID_WHEN.to_owned())
        );
    }
    assert_eq!(
        unknown_when_variables("terminalFocus && onDeploy || isWeb"),
        ["onDeploy"]
    );
    assert!(unknown_when_variables("").is_empty());
}

#[test]
fn a_change_names_the_rule_it_replaces() {
    let mut model = KeybindingsModel::recorded();
    let id = find(&model, "terminal.toggle")[0].id.clone();
    model.edit(&id);
    model.record_shortcut("mod+shift+k");
    let request = model.save_editor().unwrap();
    assert_eq!(request.method, "server.upsertKeybinding");
    assert_eq!(
        request.input,
        json!({
            "command": "terminal.toggle",
            "key": "mod+shift+k",
            "when": "terminalFocus",
            "replace": { "command": "terminal.toggle", "key": "ctrl+`", "when": "terminalFocus" },
        })
    );
    assert!(model.save_editor().is_none(), "one request at a time");
    model.answered(Err(()));
    assert!(model.editing.is_some());

    let request = model.reset_row(&id).unwrap();
    assert_eq!(request.input["key"], "mod+j");
    assert_eq!(request.input.get("when"), None);
    model.answered(Ok(&json!({ "keybindings": [] })));
    assert!(model.editing.is_none());
    assert_eq!(find(&model, "terminal.toggle")[0].key, "mod+j");

    let id = find(&model, "sidebar.toggle")[0].id.clone();
    let request = model.unassign_row(&id).unwrap();
    assert_eq!(request.input["when"], "false");
}

#[test]
fn removing_sends_the_rule_and_reading_only_sends_nothing() {
    let mut held = model(json!([rule("sidebar.toggle", "x")]));
    let id = find(&held, "sidebar.toggle")[0].id.clone();
    assert_eq!(
        held.remove_row(&id).unwrap(),
        Request {
            method: "server.removeKeybinding",
            input: json!({ "command": "sidebar.toggle", "key": "alt+x" }),
        }
    );
    let config = json!({ "keybindings": [rule("sidebar.toggle", "x")] });
    let mut read_only = KeybindingsModel::new(Server::from_config(
        ServerState::Ready,
        false,
        true,
        &config,
    ));
    assert!(read_only.remove_row(&id).is_none());
    read_only.start_new();
    read_only.command_draft = Some("sidebar.toggle".to_owned());
    read_only.record_shortcut("mod+j");
    assert!(read_only.save_editor().is_none());
}

#[test]
fn a_new_keybinding_needs_a_command_and_every_command_is_offered() {
    let mut model = KeybindingsModel::recorded();
    model.start_new();
    model.record_shortcut("mod+j");
    assert!(model.save_editor().is_none());
    model.command_draft = Some("thread.regenerateTitle".to_owned());
    let request = model.save_editor().unwrap();
    assert_eq!(
        request.input,
        json!({ "command": "thread.regenerateTitle", "key": "mod+j" })
    );
    let options = command_options(&model.rows);
    assert!(options.contains(&"thread.stop".to_owned()));
    assert!(options.contains(&"script.test.run".to_owned()));
}

#[test]
fn conflicts_compare_resolved_chords_and_ignore_false() {
    assert!(!conflicts_with_when("false", "terminalFocus"));
    assert!(conflicts_with_when("", "terminalFocus"));
    assert!(!conflicts_with_when("terminalFocus", "previewOpen"));
    let model = KeybindingsModel::recorded();
    let labels = keybinding_conflict_labels(&model.rows, "new", "ctrl+b", "", false);
    assert_eq!(labels, ["Sidebar: Toggle"]);
    assert!(keybinding_conflict_labels(&model.rows, "new", "ctrl+b", "false", false).is_empty());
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
    assert_eq!(command_label("view.reopenClosed"), "Reopen Closed Tab");
}

fn source(file: &str) -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    std::fs::read_to_string(root.join(file)).unwrap()
}

#[test]
fn the_defaults_and_commands_are_those_of_the_web_app() {
    let shared = source("packages/shared/src/keybindings.ts");
    let start = shared.find("DEFAULT_KEYBINDINGS: ReadonlyArray").unwrap();
    let end = shared.find("function normalizeKeyToken").unwrap();
    let written = shared[start..end].matches("command: \"").count();
    let jumps = 18;
    assert_eq!(DEFAULTS.len(), written + jumps);
    for (key, command, when) in DEFAULTS {
        if command.contains(".jump.") {
            continue;
        }
        assert!(shared.contains(&format!("\"{command}\"")), "{command}");
        assert!(shared.contains(&format!("key: \"{key}\"")), "{key}");
        assert!(
            when.is_empty() || shared.contains(&format!("\"{when}\"")),
            "{when}"
        );
    }
    let contracts = source("packages/contracts/src/keybindings.ts");
    for command in COMMANDS {
        assert!(
            command.contains(".jump.") || contracts.contains(&format!("\"{command}\"")),
            "{command}"
        );
    }
}

#[test]
fn every_source_string_exists_in_the_web_app() {
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/KeybindingsSettings.tsx",
        "apps/web/src/components/settings/KeybindingsSettings.logic.ts",
        "apps/web/src/components/settings/settingsSearch.ts",
        "apps/web/src/components/settings/SettingsSidebarNav.tsx",
    ] {
        sources.push_str(&source(file));
    }
    let sources = sources
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .split_whitespace()
        .collect::<String>();
    let labels = copy::COMMAND_LABELS.iter().map(|(_, label)| *label);
    for text in [
        copy::KEYBINDINGS,
        copy::SEARCH_KEYBINDINGS,
        copy::COMMAND,
        copy::SEARCH,
        copy::NO_RESULTS,
        copy::WHEN,
        copy::UNASSIGNED,
        copy::PRESS_SHORTCUT,
        copy::ALWAYS,
        copy::SAVE,
        copy::SAVING,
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
        copy::READ_ONLY,
        copy::UNABLE_TO_SAVE,
        copy::UNABLE_TO_REMOVE,
        copy::OPEN_FILE,
        copy::UNABLE_TO_OPEN,
        copy::NOT_OPENED,
        copy::INVALID_WHEN,
        copy::WHEN_EXPRESSION,
        copy::UNKNOWN_CONDITION,
        copy::UNKNOWN_CONDITIONS,
        copy::UNKNOWN_DETAIL,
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
    ]
    .into_iter()
    .chain(labels)
    {
        assert!(
            sources.contains(&text.split_whitespace().collect::<String>()),
            "copy is not from the web app: {text}"
        );
    }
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
