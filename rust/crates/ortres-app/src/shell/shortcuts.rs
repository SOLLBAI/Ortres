//! Shell keyboard shortcuts (F5, #4147).
//!
//! What a key does and the chips that name it both come from [`Keymap`]: the server's
//! resolved keybindings, or the defaults without a server.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{App, Global};
use serde_json::Value;

use crate::live::Live;
use crate::screens::settings::keybindings::{Binding, When, bindings_from_json, default_bindings};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModifierState {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    /// Cmd on macOS, Super/Windows elsewhere.
    pub platform: bool,
}

/// The variables of the web app's `when` expressions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutContext {
    pub terminal_focus: bool,
    pub preview_focus: bool,
    pub right_panel_open: bool,
    pub model_picker_open: bool,
    pub composer_focus: bool,
    pub draft_thread_route: bool,
    pub usage_page_open: bool,
    pub editable_focus: bool,
    pub turn_running: bool,
    pub is_desktop: bool,
}

impl Default for ShortcutContext {
    fn default() -> Self {
        Self {
            terminal_focus: false,
            preview_focus: false,
            right_panel_open: false,
            model_picker_open: false,
            composer_focus: false,
            draft_thread_route: false,
            usage_page_open: false,
            editable_focus: false,
            turn_running: false,
            is_desktop: true,
        }
    }
}

impl ShortcutContext {
    fn value(self, name: &str, is_mac: bool) -> bool {
        match name {
            "terminalFocus" => self.terminal_focus,
            "previewFocus" => self.preview_focus,
            "rightPanelOpen" => self.right_panel_open,
            "modelPickerOpen" => self.model_picker_open,
            "composerFocus" => self.composer_focus,
            "draftThreadRoute" => self.draft_thread_route,
            "usagePageOpen" => self.usage_page_open,
            "editableFocus" => self.editable_focus,
            "turnRunning" => self.turn_running,
            "isDesktop" => self.is_desktop,
            "isWeb" => !self.is_desktop,
            "isMac" => is_mac,
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyChord {
    key: String,
    mod_key: bool,
    control: bool,
    alt: bool,
    shift: bool,
    platform: bool,
}

impl KeyChord {
    pub fn parse(chord: &str) -> Option<Self> {
        let chord = chord.trim().to_ascii_lowercase();
        if chord.is_empty() {
            return None;
        }
        let (modifiers, key) = if chord.ends_with("++") {
            (&chord[..chord.len() - 2], "+")
        } else if let Some((modifiers, key)) = chord.rsplit_once('+') {
            (modifiers, key)
        } else {
            ("", chord.as_str())
        };
        if key.is_empty() {
            return None;
        }
        let mut parsed = Self {
            key: normalize_key(key),
            mod_key: false,
            control: false,
            alt: false,
            shift: false,
            platform: false,
        };
        if !modifiers.is_empty() {
            for modifier in modifiers.split('+') {
                match modifier {
                    "mod" | "cmdorctrl" => parsed.mod_key = true,
                    "ctrl" | "control" => parsed.control = true,
                    "alt" | "option" => parsed.alt = true,
                    "shift" => parsed.shift = true,
                    "meta" | "cmd" | "command" | "platform" | "super" | "win" => {
                        parsed.platform = true
                    }
                    "fn" => {}
                    _ => return None,
                }
            }
        }
        Some(parsed)
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// What has to be held and pressed: Ctrl, Cmd or Super, Alt, Shift and the key.
    fn pressed(&self, is_mac: bool) -> (bool, bool, bool, bool, String) {
        let control = self.control || (self.mod_key && !is_mac);
        let platform = self.platform || (self.mod_key && is_mac);
        (control, platform, self.alt, self.shift, self.key.clone())
    }

    pub fn matches(&self, key: &str, state: ModifierState, is_mac: bool) -> bool {
        if normalize_key(key) != self.key {
            return false;
        }
        let expected_control = self.control || (self.mod_key && !is_mac);
        let expected_platform = self.platform || (self.mod_key && is_mac);
        state.control == expected_control
            && state.platform == expected_platform
            && state.alt == self.alt
            && state.shift == self.shift
    }

    pub fn display(&self, is_mac: bool) -> String {
        let mut parts: Vec<String> = Vec::new();
        if is_mac {
            if self.control {
                parts.push("⌃".to_string());
            }
            if self.alt {
                parts.push("⌥".to_string());
            }
            if self.shift {
                parts.push("⇧".to_string());
            }
            if self.platform || self.mod_key {
                parts.push("⌘".to_string());
            }
        } else {
            if self.control || self.mod_key {
                parts.push("Ctrl".to_string());
            }
            if self.alt {
                parts.push("Alt".to_string());
            }
            if self.shift {
                parts.push("Shift".to_string());
            }
            if self.platform {
                parts.push("Meta".to_string());
            }
        }
        parts.push(display_key(&self.key));
        if is_mac {
            parts.concat()
        } else {
            parts.join("+")
        }
    }
}

pub fn normalize_key(key: &str) -> String {
    let lower = key.to_ascii_lowercase();
    match lower.as_str() {
        "esc" => "escape".to_string(),
        "space" => " ".to_string(),
        "return" => "enter".to_string(),
        "up" => "arrowup".to_string(),
        "down" => "arrowdown".to_string(),
        "left" => "arrowleft".to_string(),
        "right" => "arrowright".to_string(),
        _ => lower,
    }
}

fn display_key(key: &str) -> String {
    if key.chars().count() == 1 {
        return key.to_ascii_uppercase();
    }
    match key {
        "enter" => "Enter".to_string(),
        "escape" => "Esc".to_string(),
        "tab" => "Tab".to_string(),
        "space" | " " => "Space".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        "arrowup" => "Up".to_string(),
        "arrowdown" => "Down".to_string(),
        "arrowleft" => "Left".to_string(),
        "arrowright" => "Right".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(chars.as_str());
                    out
                }
                None => String::new(),
            }
        }
    }
}

struct Rule {
    command: String,
    chord: KeyChord,
    when: Option<When>,
}

impl Rule {
    fn holds(&self, context: ShortcutContext, is_mac: bool) -> bool {
        let value = |name: &str| context.value(name, is_mac);
        self.when.as_ref().is_none_or(|when| when.holds(&value))
    }
}

/// The bindings in force, a later one before an earlier one as in `keybindings.ts`.
pub struct Keymap {
    rules: Vec<Rule>,
}

impl Keymap {
    fn new(bindings: Vec<Binding>) -> Self {
        let rules = bindings.into_iter().filter_map(|binding| {
            Some(Rule {
                chord: KeyChord::parse(&binding.key)?,
                when: When::parse(&binding.when),
                command: binding.command,
            })
        });
        Self {
            rules: rules.collect(),
        }
    }

    pub fn defaults() -> Self {
        Self::new(default_bindings())
    }

    /// The server's resolved bindings, which hold the defaults it has not replaced.
    pub fn from_config(config: &Value) -> Self {
        let rules = &config["keybindings"];
        if rules.is_array() {
            Self::new(bindings_from_json(rules))
        } else {
            Self::defaults()
        }
    }

    /// The command a key event triggers in the given context.
    pub fn command_for(
        &self,
        key: &str,
        modifiers: ModifierState,
        context: ShortcutContext,
        is_mac: bool,
    ) -> Option<&str> {
        self.rules
            .iter()
            .rev()
            .find(|rule| rule.holds(context, is_mac) && rule.chord.matches(key, modifiers, is_mac))
            .map(|rule| rule.command.as_str())
    }

    /// `shortcutLabelForCommand`: the latest chord of the command no later rule has taken.
    pub fn label(&self, command: &str, context: ShortcutContext, is_mac: bool) -> Option<String> {
        let mut claimed = HashSet::new();
        self.rules
            .iter()
            .rev()
            .filter(|rule| rule.holds(context, is_mac))
            .filter(|rule| claimed.insert(rule.chord.pressed(is_mac)))
            .find(|rule| rule.command == command)
            .map(|rule| rule.chord.display(is_mac))
    }
}

#[derive(Default)]
struct Held(Option<(Arc<Value>, Rc<Keymap>)>);

impl Global for Held {}

/// The keybindings of the connected server, or the defaults without one.
pub fn keymap(cx: &mut App) -> Rc<Keymap> {
    let Some(config) = Live::get(cx).and_then(Live::server_config) else {
        return Rc::new(Keymap::defaults());
    };
    if let Some(Held(Some((seen, keymap)))) = cx.try_global::<Held>()
        && Arc::ptr_eq(seen, &config)
    {
        return keymap.clone();
    }
    let keymap = Rc::new(Keymap::from_config(&config));
    cx.set_global(Held(Some((config, keymap.clone()))));
    keymap
}

/// The chip of a command for menus and tooltips, with nothing focused.
pub fn label(command: &str, cx: &mut App) -> Option<String> {
    let context = ShortcutContext::default();
    keymap(cx).label(command, context, cfg!(target_os = "macos"))
}

/// `words` with the command's chip behind it, as the web's tooltips put it.
pub fn hint(words: &str, command: &str, cx: &mut App) -> String {
    match label(command, cx) {
        Some(label) => format!("{words} ({label})"),
        None => words.to_owned(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandAction {
    /// Open another page through the screen registry.
    OpenScreen(&'static str),
    /// A panel or overlay of the current page: the placeholder opens the web
    /// app on the page that is already showing.
    OpenOverlay(&'static str),
    ToggleSidebar,
    NewThread,
    Back,
    Forward,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Reload,
    CloseWindow,
    Noop,
}

/// The keys of the app's own menu, for what no command of the page took:
/// the accelerators of `DesktopApplicationMenu.ts`.
pub fn app_action(key: &str, held: ModifierState, is_mac: bool) -> Option<CommandAction> {
    let (modifier, other) = if is_mac {
        (held.platform, held.control)
    } else {
        (held.control, held.platform)
    };
    if !modifier || other || held.alt {
        return None;
    }
    match (key, held.shift) {
        (",", false) => Some(CommandAction::OpenScreen("F8")),
        ("=" | "+", _) => Some(CommandAction::ZoomIn),
        ("-", false) => Some(CommandAction::ZoomOut),
        ("0", false) => Some(CommandAction::ZoomReset),
        _ => None,
    }
}

pub fn command_action(command: &str) -> CommandAction {
    match command {
        "sidebar.toggle" => CommandAction::ToggleSidebar,
        "navigation.back" => CommandAction::Back,
        "navigation.forward" => CommandAction::Forward,
        "chat.new" | "chat.newLocal" | "chat.newWithoutProject" => CommandAction::NewThread,
        "commandPalette.toggle" => CommandAction::OpenOverlay("U5"),
        "filePicker.toggle" | "projectSearch.toggle" => CommandAction::OpenOverlay("D8"),
        "usage.open" => CommandAction::OpenScreen("U1"),
        "issues.open" => CommandAction::OpenScreen("P9"),
        "chat.find" => CommandAction::OpenOverlay("C13"),
        "diff.toggle" => CommandAction::OpenOverlay("D1"),
        "rightPanel.toggle" | "rightPanel.new" | "rightPanel.close" => {
            CommandAction::OpenOverlay("C5")
        }
        "threadPanel.toggle" => CommandAction::OpenOverlay("C12"),
        "terminal.toggle"
        | "terminal.new"
        | "terminal.close"
        | "terminal.split"
        | "terminal.splitVertical" => CommandAction::OpenOverlay("T1"),
        "preview.toggle" | "preview.refresh" | "preview.focusUrl" | "preview.zoomIn"
        | "preview.zoomOut" | "preview.resetZoom" | "preview.find" => {
            CommandAction::OpenOverlay("T2")
        }
        "modelPicker.toggle" => CommandAction::OpenOverlay("C8"),
        "theme.select" | "appearance.cycle" => CommandAction::OpenScreen("S6"),
        "themeEditor.toggle" => CommandAction::OpenScreen("S7"),
        "composer.stash" => CommandAction::OpenOverlay("C11"),
        "composer.dictation" => CommandAction::OpenOverlay("T4"),
        "composer.host"
        | "composer.effort"
        | "composer.mode"
        | "composer.workspace"
        | "composer.branch"
        | "composer.previousWorktree" => CommandAction::OpenOverlay("C2"),
        _ => CommandAction::Noop,
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use serde_json::json;

    use super::*;

    fn state(control: bool, alt: bool, shift: bool, platform: bool) -> ModifierState {
        ModifierState {
            control,
            alt,
            shift,
            platform,
        }
    }

    #[test]
    fn the_keys_of_the_menu_work_without_a_command_of_the_page() {
        let control = state(true, false, false, false);
        let command = state(false, false, false, true);
        let settings = Some(CommandAction::OpenScreen("F8"));
        assert_eq!(app_action(",", control, false), settings);
        assert_eq!(app_action(",", command, true), settings);
        assert_eq!(app_action(",", control, true), None);
        let shifted = state(true, false, true, false);
        assert_eq!(app_action("=", shifted, false), Some(CommandAction::ZoomIn));
        assert_eq!(
            app_action("-", control, false),
            Some(CommandAction::ZoomOut)
        );
        assert_eq!(
            app_action("0", control, false),
            Some(CommandAction::ZoomReset)
        );
        assert_eq!(
            app_action("0", state(true, true, false, false), false),
            None
        );
    }

    #[test]
    fn parses_chords_and_modifiers() {
        let chord = KeyChord::parse("mod+shift+i").unwrap();
        assert_eq!(chord.key(), "i");
        assert!(chord.matches("I", state(false, false, true, true), true));
        assert!(chord.matches("i", state(true, false, true, false), false));
        assert!(!chord.matches("i", state(true, false, false, false), false));
        assert!(KeyChord::parse("mod++").unwrap().key() == "+");
        assert!(KeyChord::parse("mod+[").unwrap().matches(
            "[",
            state(true, false, false, false),
            false
        ));
        assert!(KeyChord::parse("").is_none());
        assert!(KeyChord::parse("bogus+x").is_none());
    }

    #[test]
    fn formats_shortcuts_for_each_platform() {
        let chord = KeyChord::parse("mod+shift+i").unwrap();
        assert_eq!(chord.display(true), "⇧⌘I");
        assert_eq!(chord.display(false), "Ctrl+Shift+I");
        let plain = KeyChord::parse("f6").unwrap();
        assert_eq!(plain.display(true), "F6");
        assert_eq!(plain.display(false), "F6");
        assert_eq!(KeyChord::parse("mod+,").unwrap().display(false), "Ctrl+,");
    }

    fn config(rules: &[(&str, &str, Value)]) -> Value {
        let rules: Vec<Value> = rules
            .iter()
            .map(|(command, key, when)| {
                let shortcut = json!({"key": key, "modKey": true});
                json!({"command": command, "shortcut": shortcut, "whenAst": when})
            })
            .collect();
        json!({"keybindings": rules})
    }

    const CTRL: ModifierState = ModifierState {
        control: true,
        alt: false,
        shift: false,
        platform: false,
    };

    #[test]
    fn context_decides_conflicting_chords() {
        let keymap = Keymap::defaults();
        let normal = ShortcutContext::default();
        let terminal = ShortcutContext {
            terminal_focus: true,
            ..normal
        };
        assert_eq!(
            keymap.command_for("d", CTRL, normal, false),
            Some("diff.toggle")
        );
        assert_eq!(
            keymap.command_for("d", CTRL, terminal, false),
            Some("terminal.split")
        );
        assert_eq!(
            keymap.command_for("k", CTRL, normal, false),
            Some("commandPalette.toggle")
        );
    }

    #[test]
    fn usage_period_shortcuts_avoid_macos_screenshots_and_cover_all_periods() {
        let keymap = Keymap::defaults();
        let usage = ShortcutContext {
            usage_page_open: true,
            ..ShortcutContext::default()
        };
        let mac_shift = state(false, false, true, true);
        let mac_alt = state(false, true, false, true);
        // macOS reserves Cmd+Shift+3 and Cmd+Shift+4 for screenshots.
        assert_eq!(keymap.command_for("3", mac_shift, usage, true), None);
        assert_eq!(keymap.command_for("4", mac_shift, usage, true), None);
        assert_eq!(
            keymap.command_for("1", mac_shift, usage, true),
            Some("usage.period.day")
        );
        assert_eq!(
            keymap.command_for("2", mac_shift, usage, true),
            Some("usage.period.week")
        );
        assert_eq!(
            keymap.command_for("3", mac_alt, usage, true),
            Some("usage.period.month")
        );
        assert_eq!(
            keymap.command_for("4", mac_alt, usage, true),
            Some("usage.period.quarter")
        );
        assert_eq!(
            keymap.command_for("3", state(true, false, true, false), usage, false),
            Some("usage.period.month")
        );
        assert_eq!(
            keymap.command_for("4", state(true, false, true, false), usage, false),
            Some("usage.period.quarter")
        );
        assert_eq!(
            keymap.label("usage.period.month", usage, true).as_deref(),
            Some("⌥⌘3")
        );
        assert_eq!(
            keymap.label("usage.period.quarter", usage, true).as_deref(),
            Some("⌥⌘4")
        );
    }

    #[test]
    fn the_server_s_bindings_replace_the_defaults() {
        let terminal = json!({"type": "identifier", "name": "terminalFocus"});
        let not_terminal = json!({"type": "not", "node": terminal});
        let keymap = Keymap::from_config(&config(&[
            ("sidebar.toggle", "b", Value::Null),
            ("usage.open", "y", not_terminal),
            ("diff.toggle", "b", terminal.clone()),
        ]));
        let normal = ShortcutContext::default();
        let in_terminal = ShortcutContext {
            terminal_focus: true,
            ..normal
        };
        assert_eq!(keymap.command_for("u", CTRL, normal, false), None);
        assert_eq!(
            keymap.command_for("y", CTRL, normal, false),
            Some("usage.open")
        );
        assert_eq!(keymap.command_for("y", CTRL, in_terminal, false), None);
        assert_eq!(
            keymap.command_for("b", CTRL, in_terminal, false),
            Some("diff.toggle")
        );
        // The later rule takes the chord, so the sidebar has none left there.
        assert_eq!(keymap.label("sidebar.toggle", in_terminal, false), None);
        assert_eq!(
            keymap.label("sidebar.toggle", normal, false).as_deref(),
            Some("Ctrl+B")
        );
        assert_eq!(
            keymap.label("usage.open", normal, true).as_deref(),
            Some("⌘Y")
        );
    }

    #[test]
    fn default_bindings_parse_and_have_targets() {
        let defaults = default_bindings();
        assert_eq!(Keymap::defaults().rules.len(), defaults.len());
        assert_eq!(
            command_action("usage.open"),
            CommandAction::OpenScreen("U1")
        );
        assert_eq!(
            command_action("sidebar.toggle"),
            CommandAction::ToggleSidebar
        );
        assert_eq!(command_action("unknown.command"), CommandAction::Noop);
    }

    #[test]
    fn arrow_keys_of_the_window_match_their_bindings() {
        let chord = KeyChord::parse("alt+arrowup").unwrap();
        assert!(chord.matches("up", state(false, true, false, false), false));
        assert_eq!(chord.display(false), "Alt+Up");
    }
}
