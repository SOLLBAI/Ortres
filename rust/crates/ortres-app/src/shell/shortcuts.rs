//! Shell keyboard shortcuts (F5, #4147).
//!
//! The default chords are copied from `packages/shared/src/keybindings.ts`; the
//! command names and `when` expressions are the web app's. Screens list the
//! command names they own in `registry.rs` and the title bar shows the label
//! from the same table, so one place defines what a shortcut does and what it
//! looks like.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModifierState {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    /// Cmd on macOS, Super/Windows elsewhere.
    pub platform: bool,
}

/// Context flags used by the web `when` expressions. F5 has no terminal or
/// composer yet, so the shell passes defaults (desktop, nothing focused).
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
            is_desktop: true,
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
                parts.push("Win".to_string());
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
        "arrowup" => "↑".to_string(),
        "arrowdown" => "↓".to_string(),
        "arrowleft" => "←".to_string(),
        "arrowright" => "→".to_string(),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShortcutBinding {
    pub command: &'static str,
    pub chord: &'static str,
    pub when: Option<&'static str>,
}

const fn binding(
    command: &'static str,
    chord: &'static str,
    when: Option<&'static str>,
) -> ShortcutBinding {
    ShortcutBinding {
        command,
        chord,
        when,
    }
}

/// Default bindings from `packages/shared/src/keybindings.ts`.
pub const DEFAULT_SHORTCUTS: &[ShortcutBinding] = &[
    binding("sidebar.toggle", "mod+b", None),
    binding("workspace.focusNext", "f6", None),
    binding("workspace.focusNext", "mod+f6", None),
    binding("workspace.focusPrevious", "shift+f6", None),
    binding("workspace.focusPrevious", "mod+shift+f6", None),
    binding("navigation.back", "mod+[", Some("!terminalFocus")),
    binding("navigation.forward", "mod+]", Some("!terminalFocus")),
    binding("terminal.toggle", "mod+j", None),
    binding("rightPanel.toggle", "mod+alt+b", None),
    binding("threadPanel.toggle", "mod+shift+b", Some("!terminalFocus")),
    binding(
        "rightPanel.new",
        "mod+t",
        Some("rightPanelOpen && !terminalFocus"),
    ),
    binding("rightPanel.close", "mod+w", Some("!terminalFocus")),
    binding("terminal.new", "mod+n", Some("terminalFocus")),
    binding("terminal.close", "mod+w", Some("terminalFocus")),
    binding("terminal.split", "mod+d", Some("terminalFocus")),
    binding(
        "terminal.splitVertical",
        "mod+shift+d",
        Some("terminalFocus"),
    ),
    binding("view.reopenClosed", "mod+shift+t", None),
    binding("diff.toggle", "mod+d", Some("!terminalFocus")),
    binding("issues.open", "mod+shift+i", Some("!terminalFocus")),
    binding("preview.toggle", "mod+shift+j", None),
    binding("preview.refresh", "mod+r", Some("previewFocus")),
    binding("preview.focusUrl", "mod+l", Some("previewFocus")),
    binding("preview.zoomIn", "mod+=", Some("previewFocus")),
    binding("preview.zoomOut", "mod+-", Some("previewFocus")),
    binding("preview.resetZoom", "mod+0", Some("previewFocus")),
    binding("preview.find", "mod+f", Some("previewFocus")),
    binding("commandPalette.toggle", "mod+k", Some("!terminalFocus")),
    binding("filePicker.toggle", "mod+p", Some("!terminalFocus")),
    binding(
        "projectSearch.toggle",
        "mod+shift+f",
        Some("!terminalFocus"),
    ),
    binding("usage.open", "mod+u", Some("!terminalFocus")),
    binding("chat.new", "mod+n", Some("!terminalFocus")),
    binding("chat.new", "mod+shift+o", Some("!terminalFocus")),
    binding("chat.newLocal", "mod+shift+n", Some("!terminalFocus")),
    binding(
        "chat.newWithoutProject",
        "mod+alt+n",
        Some("!terminalFocus"),
    ),
    binding(
        "chat.find",
        "mod+f",
        Some("!terminalFocus && !previewFocus"),
    ),
    binding("modelPicker.toggle", "mod+shift+m", Some("!terminalFocus")),
    binding("theme.select", "mod+alt+a", Some("!terminalFocus")),
    binding(
        "appearance.cycle",
        "mod+alt+shift+a",
        Some("!terminalFocus"),
    ),
    binding("themeEditor.toggle", "mod+alt+shift+t", None),
    binding("composer.stash", "mod+s", Some("!terminalFocus")),
    binding("composer.dictation", "mod+shift+d", Some("!terminalFocus")),
    binding("composer.host", "mod+shift+h", Some("!terminalFocus")),
    binding("composer.effort", "mod+shift+e", Some("!terminalFocus")),
    binding("composer.mode", "mod+shift+a", Some("!terminalFocus")),
    binding("composer.workspace", "mod+shift+x", Some("!terminalFocus")),
    binding("composer.branch", "mod+shift+g", Some("!terminalFocus")),
    binding(
        "composer.previousWorktree",
        "mod+shift+l",
        Some("!terminalFocus"),
    ),
    binding(
        "pullRequest.copyNumber",
        "mod+shift+k",
        Some("!terminalFocus"),
    ),
    binding("editor.openFavorite", "mod+o", None),
];

pub fn chords_for_command(command: &str) -> Vec<&'static ShortcutBinding> {
    DEFAULT_SHORTCUTS
        .iter()
        .filter(|binding| binding.command == command)
        .collect()
}

pub fn binding_for_command(command: &str) -> Option<&'static ShortcutBinding> {
    DEFAULT_SHORTCUTS
        .iter()
        .find(|binding| binding.command == command)
}

/// Format a command's default chord for the menu label; unknown commands fall
/// back to the supplied chord (menu specs hold the web hard-coded chords too).
pub fn label_for_command(command: &str, fallback_chord: &str, is_mac: bool) -> String {
    let chord = binding_for_command(command)
        .map(|binding| binding.chord)
        .unwrap_or(fallback_chord);
    KeyChord::parse(chord)
        .map(|parsed| parsed.display(is_mac))
        .unwrap_or_else(|| chord.to_string())
}

/// Find the command triggered by a key event in the given context.
pub fn command_for(
    key: &str,
    modifiers: ModifierState,
    context: ShortcutContext,
    is_mac: bool,
) -> Option<&'static str> {
    for binding in DEFAULT_SHORTCUTS {
        if !when_matches(binding.when, context) {
            continue;
        }
        let Some(chord) = KeyChord::parse(binding.chord) else {
            continue;
        };
        if chord.matches(key, modifiers, is_mac) {
            return Some(binding.command);
        }
    }
    None
}

pub fn when_matches(when: Option<&str>, context: ShortcutContext) -> bool {
    let Some(when) = when else {
        return true;
    };
    when.split("&&").all(|term| {
        let term = term.trim();
        let (negated, name) = match term.strip_prefix('!') {
            Some(name) => (true, name.trim()),
            None => (false, term),
        };
        let value = match name {
            "terminalFocus" => context.terminal_focus,
            "previewFocus" => context.preview_focus,
            "rightPanelOpen" => context.right_panel_open,
            "modelPickerOpen" => context.model_picker_open,
            "composerFocus" => context.composer_focus,
            "draftThreadRoute" => context.draft_thread_route,
            "usagePageOpen" => context.usage_page_open,
            "editableFocus" => context.editable_focus,
            "isDesktop" => context.is_desktop,
            "isWeb" => !context.is_desktop,
            _ => false,
        };
        if negated { !value } else { value }
    })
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

    #[test]
    fn context_decides_conflicting_chords() {
        let normal = ShortcutContext::default();
        assert_eq!(
            command_for("d", state(true, false, false, false), normal, false),
            Some("diff.toggle")
        );
        let terminal = ShortcutContext {
            terminal_focus: true,
            ..normal
        };
        assert_eq!(
            command_for("d", state(true, false, false, false), terminal, false),
            Some("terminal.split")
        );
        assert_eq!(
            command_for("b", state(true, false, false, false), normal, false),
            Some("sidebar.toggle")
        );
        assert_eq!(
            command_for("k", state(true, false, false, false), normal, false),
            Some("commandPalette.toggle")
        );
    }

    #[test]
    fn default_bindings_parse_and_have_targets() {
        for binding in DEFAULT_SHORTCUTS {
            assert!(
                KeyChord::parse(binding.chord).is_some(),
                "binding chord {} should parse",
                binding.chord
            );
        }
        assert!(binding_for_command("usage.open").is_some());
        assert!(chords_for_command("chat.new").len() >= 2);
        assert_eq!(
            command_action("usage.open"),
            CommandAction::OpenScreen("U1")
        );
        assert_eq!(
            command_action("sidebar.toggle"),
            CommandAction::ToggleSidebar
        );
        assert_eq!(command_action("unknown.command"), CommandAction::Noop);
        assert_eq!(label_for_command("sidebar.toggle", "", false), "Ctrl+B");
    }
}
