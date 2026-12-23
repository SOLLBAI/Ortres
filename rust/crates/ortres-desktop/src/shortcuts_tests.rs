#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use eframe::egui::RawInput;
use serde_json::json;

use super::*;

/// The modifiers egui reports for the platform's mod key.
fn mod_key() -> Modifiers {
    let mac = cfg!(target_os = "macos");
    Modifiers {
        command: true,
        ctrl: !mac,
        mac_cmd: mac,
        ..Modifiers::NONE
    }
}

fn rule(key: &str, command: &str, shift: bool, when: Value) -> Value {
    let mut rule = json!({
        "command": command,
        "shortcut": { "key": key, "modKey": true, "shiftKey": shift, "altKey": false,
            "ctrlKey": false, "metaKey": false },
    });
    if !when.is_null() {
        rule["whenAst"] = when;
    }
    rule
}

fn identifier(name: &str) -> Value {
    json!({ "type": "identifier", "name": name })
}

fn config() -> Value {
    let no_terminal = json!({ "type": "not", "node": identifier("terminalFocus") });
    json!({ "keybindings": [
        rule("k", "commandPalette.toggle", false, no_terminal),
        rule("[", "thread.previous", true, Value::Null),
        rule("d", "diff.toggle", false, Value::Null),
        rule("n", "terminal.new", false, identifier("terminalFocus")),
        rule("j", "terminal.toggle", false, Value::Null),
        rule("z", "rightPanel.toggle", false,
            json!({ "type": "not", "node": identifier("editableFocus") })),
    ] })
}

fn key_event(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

/// The actions of one frame with these events, and the events left for widgets.
fn handle(events: Vec<Event>, palette_open: bool) -> (Vec<Action>, Vec<Event>) {
    handle_on(&Screen::Home, events, palette_open)
}

fn handle_on(screen: &Screen, events: Vec<Event>, palette_open: bool) -> (Vec<Action>, Vec<Event>) {
    let ctx = egui::Context::default();
    let mut shortcuts = Shortcuts::default();
    shortcuts.read(Some(Arc::new(config())));
    let state = WindowState {
        server: None,
        screen,
        sidebar: &Sidebar::default(),
        palette_open,
        right_panel_open: false,
    };
    let input = RawInput {
        events,
        ..Default::default()
    };
    let mut result = (Vec::new(), Vec::new());
    let mut output = ctx.run_ui(input, |ui| {
        result.0 = shortcuts.handle(ui.ctx(), &state);
        result.1 = ui.input(|input| input.events.clone());
    });
    output.textures_delta.clear();
    result
}

#[test]
fn runs_a_bound_command_and_takes_its_key() {
    let (actions, left) = handle(vec![key_event(Key::K, mod_key())], false);
    assert_eq!(actions, [Action::TogglePalette]);
    assert!(left.is_empty());
}

#[test]
fn leaves_unbound_unsupported_and_false_when_keys_alone() {
    for event in [
        key_event(Key::K, Modifiers::NONE),
        // Bound to the terminal, which this window does not have.
        key_event(Key::J, mod_key()),
        key_event(Key::N, mod_key()),
        key_event(Key::K, mod_key() | Modifiers::SHIFT),
    ] {
        let (actions, left) = handle(vec![event.clone()], false);
        assert!(actions.is_empty(), "{event:?}");
        assert_eq!(left, [event]);
    }
}

#[test]
fn the_settings_menu_accelerator_opens_settings() {
    let (actions, _) = handle(vec![key_event(Key::Comma, mod_key())], false);
    assert_eq!(
        actions,
        [Action::Open(Screen::Settings(SettingsSection::Root))]
    );
}

#[test]
fn an_open_palette_keeps_the_window_still() {
    let toggle = key_event(Key::Z, mod_key());
    assert_eq!(
        handle(vec![toggle.clone()], false).0,
        [Action::ToggleRightPanel]
    );
    assert!(handle(vec![toggle], true).0.is_empty());
}

#[test]
fn the_diff_key_works_on_a_thread_only() {
    let thread = Screen::Thread {
        environment_id: "env".to_owned(),
        thread_id: "t".to_owned(),
    };
    let press = || vec![key_event(Key::D, mod_key())];
    assert_eq!(
        handle_on(&thread, press(), false).0,
        [Action::ToggleChanges]
    );
    assert!(handle_on(&thread, press(), true).0.is_empty());
    assert!(handle(press(), false).0.is_empty());
}

#[test]
fn a_repeated_key_is_taken_but_runs_once() {
    let mut held = key_event(Key::K, mod_key());
    if let Event::Key { repeat, .. } = &mut held {
        *repeat = true;
    }
    // egui decides what repeats, from the keys still held.
    let (actions, left) = handle(vec![key_event(Key::K, mod_key()), held], false);
    assert_eq!(actions.len(), 1);
    assert!(left.is_empty());
}

#[test]
fn matches_shifted_punctuation_by_its_physical_key() {
    let shifted = Event::Key {
        key: Key::OpenCurlyBracket,
        physical_key: Some(Key::OpenBracket),
        pressed: true,
        repeat: false,
        modifiers: mod_key() | Modifiers::SHIFT,
    };
    let bindings = parse_bindings(&config());
    let Event::Key {
        key,
        physical_key,
        modifiers,
        ..
    } = shifted
    else {
        panic!("a key event");
    };
    let event = shortcut_event(key, physical_key, modifiers);
    assert_eq!(
        resolve_command(&event, &bindings, &WhenContext::default()),
        Some("thread.previous")
    );
}

#[test]
fn the_last_rule_that_applies_wins_and_labels_follow_it() {
    let config = json!({ "keybindings": [
        rule("k", "commandPalette.toggle", false, Value::Null),
        rule("k", "chat.new", false, identifier("rightPanelOpen")),
        rule("n", "chat.new", false, Value::Null),
    ] });
    let bindings = parse_bindings(&config);
    let closed = WhenContext::default();
    let open = WhenContext {
        right_panel_open: true,
        ..closed
    };
    let event = shortcut_event(Key::K, None, mod_key());
    assert_eq!(
        resolve_command(&event, &bindings, &closed),
        Some("commandPalette.toggle")
    );
    assert_eq!(resolve_command(&event, &bindings, &open), Some("chat.new"));
    let label = if cfg!(target_os = "macos") {
        "⌘K"
    } else {
        "Ctrl+K"
    };
    assert_eq!(
        shortcut_label(&bindings, "commandPalette.toggle", &closed).as_deref(),
        Some(label)
    );
    // The later rule has taken the chord.
    assert_eq!(
        shortcut_label(&bindings, "commandPalette.toggle", &open),
        None
    );
}

#[test]
fn navigation_follows_the_sidebar_and_stops_at_its_ends() {
    let order = ["a", "b", "c"];
    let to = |command, current| target_thread(command, &order, current);
    assert_eq!(to("thread.next", Some("a")), Some("b"));
    assert_eq!(to("thread.previous", Some("b")), Some("a"));
    assert_eq!(to("thread.next", Some("c")), None);
    assert_eq!(to("thread.previous", Some("a")), None);
    assert_eq!(to("thread.next", None), Some("a"));
    assert_eq!(to("thread.previous", None), Some("c"));
    assert_eq!(to("thread.next", Some("gone")), None);
    assert_eq!(to("thread.jump.3", None), Some("c"));
    assert_eq!(to("thread.jump.9", None), None);
}
