//! Keyboard shortcuts of the window: the server's resolved keybindings, matched as
//! `apps/web/src/keybindings.ts` matches them, turned into the actions this window has.

use std::sync::Arc;

use eframe::egui::{self, Event, Key, Modifiers};
use ortres_shared::keybinding_matching::{
    KeybindingShortcut, ShortcutEventLike, is_mac_platform, matches_keybinding_shortcut,
};
use serde_json::Value;

use crate::server::Server;
use crate::unported::{Screen, SettingsSection};
use crate::views::Action;
use crate::views::sidebar::Sidebar;

const PLATFORM: &str = if cfg!(target_os = "macos") {
    "MacIntel"
} else if cfg!(windows) {
    "Win32"
} else {
    "Linux"
};

const THREAD_JUMP_PREFIX: &str = "thread.jump.";

/// `KeybindingWhenNode`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum When {
    Identifier(String),
    Not(Box<When>),
    And(Box<When>, Box<When>),
    Or(Box<When>, Box<When>),
}

impl When {
    fn parse(node: &Value) -> Option<Self> {
        let child = |key| node.get(key).and_then(Self::parse).map(Box::new);
        Some(match node.get("type")?.as_str()? {
            "identifier" => Self::Identifier(node.get("name")?.as_str()?.to_owned()),
            "not" => Self::Not(child("node")?),
            "and" => Self::And(child("left")?, child("right")?),
            "or" => Self::Or(child("left")?, child("right")?),
            _ => return None,
        })
    }

    fn holds(&self, context: &WhenContext) -> bool {
        match self {
            Self::Identifier(name) => context.value(name),
            Self::Not(node) => !node.holds(context),
            Self::And(left, right) => left.holds(context) && right.holds(context),
            Self::Or(left, right) => left.holds(context) || right.holds(context),
        }
    }
}

/// `ShortcutMatchContext`, for what this window has; every other name is false.
#[derive(Clone, Copy, Debug, Default)]
pub struct WhenContext {
    pub editable_focus: bool,
    /// Only the message box asks with this set.
    pub composer_focus: bool,
    pub right_panel_open: bool,
}

impl WhenContext {
    fn value(&self, name: &str) -> bool {
        match name {
            "true" | "isDesktop" => true,
            "editableFocus" => self.editable_focus,
            "composerFocus" => self.composer_focus,
            "rightPanelOpen" => self.right_panel_open,
            _ => false,
        }
    }
}

/// `ResolvedKeybindingRule`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    command: String,
    shortcut: KeybindingShortcut,
    when: Option<When>,
}

/// The `keybindings` of a `ServerConfig`. A rule this build cannot read is left out.
pub fn parse_bindings(config: &Value) -> Vec<Binding> {
    let rules = config.get("keybindings").and_then(Value::as_array);
    let parse = |rule: &Value| {
        let shortcut = rule.get("shortcut")?;
        let flag = |key| shortcut.get(key).and_then(Value::as_bool);
        let when = match rule.get("whenAst") {
            None | Some(Value::Null) => None,
            Some(node) => Some(When::parse(node)?),
        };
        Some(Binding {
            command: rule.get("command")?.as_str()?.to_owned(),
            shortcut: KeybindingShortcut {
                key: shortcut.get("key")?.as_str()?.to_owned(),
                meta_key: flag("metaKey")?,
                ctrl_key: flag("ctrlKey")?,
                shift_key: flag("shiftKey")?,
                alt_key: flag("altKey")?,
                mod_key: flag("modKey")?,
            },
            when,
        })
    };
    rules.into_iter().flatten().filter_map(parse).collect()
}

fn applies(binding: &Binding, context: &WhenContext) -> bool {
    binding.when.as_ref().is_none_or(|when| when.holds(context))
}

/// `resolveShortcutCommand`: the last rule that applies wins.
fn resolve_command<'a>(
    event: &ShortcutEventLike,
    bindings: &'a [Binding],
    context: &WhenContext,
) -> Option<&'a str> {
    bindings
        .iter()
        .rev()
        .find(|binding| {
            applies(binding, context)
                && matches_keybinding_shortcut(event, &binding.shortcut, PLATFORM, None)
        })
        .map(|binding| binding.command.as_str())
}

/// The keys a shortcut needs on this platform, for `shortcutConflictKey`.
fn chord(shortcut: &KeybindingShortcut) -> (&str, bool, bool, bool, bool) {
    let mac = is_mac_platform(PLATFORM);
    (
        &shortcut.key,
        shortcut.meta_key || (shortcut.mod_key && mac),
        shortcut.ctrl_key || (shortcut.mod_key && !mac),
        shortcut.shift_key,
        shortcut.alt_key,
    )
}

/// `formatShortcutKeyLabel`.
fn key_label(key: &str) -> String {
    match key {
        " " => "Space".to_owned(),
        "escape" => "Esc".to_owned(),
        "arrowup" => "Up".to_owned(),
        "arrowdown" => "Down".to_owned(),
        "arrowleft" => "Left".to_owned(),
        "arrowright" => "Right".to_owned(),
        "pageup" => "PageUp".to_owned(),
        "pagedown" => "PageDown".to_owned(),
        _ => {
            let mut characters = key.chars();
            characters.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(characters).collect()
            })
        }
    }
}

/// `formatShortcutLabel`.
fn format_label(shortcut: &KeybindingShortcut) -> String {
    let (key, meta, ctrl, shift, alt) = chord(shortcut);
    let key = key_label(key);
    if is_mac_platform(PLATFORM) {
        let held = [(ctrl, "⌃"), (alt, "⌥"), (shift, "⇧"), (meta, "⌘")];
        let held: String = held.iter().filter(|(on, _)| *on).map(|(_, s)| *s).collect();
        return format!("{held}{key}");
    }
    let held = [
        (ctrl, "Ctrl"),
        (alt, "Alt"),
        (shift, "Shift"),
        (meta, "Meta"),
    ];
    let mut parts: Vec<&str> = held.iter().filter(|(on, _)| *on).map(|(_, s)| *s).collect();
    parts.push(&key);
    parts.join("+")
}

/// `shortcutLabelForCommand`: the label of the shortcut that still reaches `command`.
pub fn shortcut_label(
    bindings: &[Binding],
    command: &str,
    context: &WhenContext,
) -> Option<String> {
    let mut claimed = Vec::new();
    for binding in bindings.iter().rev().filter(|rule| applies(rule, context)) {
        let keys = chord(&binding.shortcut);
        if claimed.contains(&keys) {
            continue;
        }
        if binding.command == command {
            return Some(format_label(&binding.shortcut));
        }
        claimed.push(keys);
    }
    None
}

/// `KeyboardEvent.key`, lowercased.
fn dom_key(key: Key) -> String {
    match key {
        Key::ArrowDown => "arrowdown".to_owned(),
        Key::ArrowLeft => "arrowleft".to_owned(),
        Key::ArrowRight => "arrowright".to_owned(),
        Key::ArrowUp => "arrowup".to_owned(),
        Key::Space => " ".to_owned(),
        // egui shows a typographic minus.
        Key::Minus => "-".to_owned(),
        _ => key.symbol_or_name().to_lowercase(),
    }
}

/// `KeyboardEvent.code` for the keys shortcut matching reads it for.
fn dom_code(key: Key) -> Option<String> {
    let punctuation = match key {
        Key::Backtick => "Backquote",
        Key::Backslash => "Backslash",
        Key::OpenBracket => "BracketLeft",
        Key::CloseBracket => "BracketRight",
        Key::Comma => "Comma",
        Key::Equals => "Equal",
        Key::Minus => "Minus",
        Key::Period => "Period",
        Key::Quote => "Quote",
        Key::Semicolon => "Semicolon",
        Key::Slash => "Slash",
        _ => {
            let name = key.name();
            return match name.as_bytes() {
                [b'A'..=b'Z'] => Some(format!("Key{name}")),
                [b'0'..=b'9'] => Some(format!("Digit{name}")),
                _ => None,
            };
        }
    };
    Some(punctuation.to_owned())
}

fn shortcut_event(key: Key, physical: Option<Key>, modifiers: Modifiers) -> ShortcutEventLike {
    ShortcutEventLike {
        key: dom_key(key),
        code: dom_code(physical.unwrap_or(key)),
        shift_key: modifiers.shift,
        alt_key: modifiers.alt,
        meta_key: modifiers.mac_cmd,
        ctrl_key: modifiers.ctrl,
        repeat: None,
        event_type: None,
        alt_graph: false,
    }
}

/// The thread a navigation command goes to: `resolveAdjacentThreadId`, or the jump index.
fn target_thread<'a>(command: &str, order: &[&'a str], current: Option<&str>) -> Option<&'a str> {
    if let Some(number) = command.strip_prefix(THREAD_JUMP_PREFIX) {
        let index = number.parse::<usize>().ok()?.checked_sub(1)?;
        return order.get(index).copied();
    }
    let previous = command == "thread.previous";
    let Some(current) = current else {
        return if previous {
            order.last()
        } else {
            order.first()
        }
        .copied();
    };
    let index = order.iter().position(|id| *id == current)?;
    let next = if previous {
        index.checked_sub(1)?
    } else {
        index + 1
    };
    order.get(next).copied()
}

/// What the window looks like when a key arrives.
pub struct WindowState<'a> {
    pub server: Option<&'a Server>,
    pub screen: &'a Screen,
    pub sidebar: &'a Sidebar,
    pub palette_open: bool,
    pub right_panel_open: bool,
}

impl WindowState<'_> {
    fn navigate(&self, command: &str) -> Option<Action> {
        let server = self.server?;
        let session = server.connection.session()?;
        let order: Vec<&str> = self.sidebar.thread_ids().collect();
        let current = match self.screen {
            Screen::Thread { thread_id, .. } => Some(thread_id.as_str()),
            _ => None,
        };
        Some(Action::Open(Screen::Thread {
            environment_id: session.environment_id().to_owned(),
            thread_id: target_thread(command, &order, current)?.to_owned(),
        }))
    }

    /// The action of `command`; `None` when this window cannot run it now.
    fn action(&self, command: &str) -> Option<Action> {
        // While the palette is open the window behind it does not move.
        let window = !self.palette_open;
        match command {
            "commandPalette.toggle" => Some(Action::TogglePalette),
            "appearance.cycle" | "theme.select" => Some(Action::ToggleTheme),
            "rightPanel.toggle" if window => Some(Action::ToggleRightPanel),
            "rightPanel.close" if window && self.right_panel_open => Some(Action::ToggleRightPanel),
            "diff.toggle" if window && matches!(self.screen, Screen::Thread { .. }) => {
                Some(Action::ToggleChanges)
            }
            "chat.new" | "chat.newLocal" | "chat.newWithoutProject" => {
                Some(Action::Open(Screen::NewThread))
            }
            "thread.previous" | "thread.next" if window => self.navigate(command),
            _ if window && command.starts_with(THREAD_JUMP_PREFIX) => self.navigate(command),
            _ => None,
        }
    }
}

/// The bindings of the connected server, parsed once per configuration.
#[derive(Default)]
pub struct Shortcuts {
    config: Option<Arc<Value>>,
    bindings: Vec<Binding>,
}

impl Shortcuts {
    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// The command this key runs, whether or not this window has it.
    pub fn command(
        &self,
        key: Key,
        physical_key: Option<Key>,
        modifiers: Modifiers,
        context: &WhenContext,
    ) -> Option<&str> {
        let event = shortcut_event(key, physical_key, modifiers);
        resolve_command(&event, &self.bindings, context)
    }

    /// Takes over a new configuration. A disconnect keeps the bindings already read.
    pub fn read(&mut self, config: Option<Arc<Value>>) {
        let Some(config) = config else { return };
        if self
            .config
            .as_ref()
            .is_none_or(|held| !Arc::ptr_eq(held, &config))
        {
            self.bindings = parse_bindings(&config);
            self.config = Some(config);
        }
    }

    /// Takes the key presses that are shortcuts out of this frame's input, before any widget
    /// reads it, and returns their actions. Keys of other commands stay where they are.
    pub fn handle(&mut self, ctx: &egui::Context, state: &WindowState<'_>) -> Vec<Action> {
        let session = state.server.and_then(|server| server.connection.session());
        self.read(session.and_then(|session| session.server_config()));
        let pressed = |event: &Event| matches!(event, Event::Key { pressed: true, .. });
        if !ctx.input(|input| input.events.iter().any(pressed)) {
            return Vec::new();
        }
        // As the web app: shortcuts run while a field has focus unless their `when` says not.
        let context = WhenContext {
            editable_focus: ctx.text_edit_focused(),
            composer_focus: false,
            right_panel_open: state.right_panel_open,
        };
        let mut actions = Vec::new();
        ctx.input_mut(|input| {
            let mut typed = false;
            input.events.retain(|event| {
                let Event::Key {
                    key,
                    physical_key,
                    pressed: true,
                    repeat,
                    modifiers,
                } = *event
                else {
                    return true;
                };
                let event = shortcut_event(key, physical_key, modifiers);
                let action = match resolve_command(&event, &self.bindings, &context) {
                    Some(command) => state.action(command),
                    // The desktop app's menu accelerator for Settings.
                    None if key == Key::Comma
                        && modifiers.command
                        && !modifiers.shift
                        && !modifiers.alt =>
                    {
                        Some(Action::Open(Screen::Settings(SettingsSection::Root)))
                    }
                    None => None,
                };
                let Some(action) = action else { return true };
                typed |= !modifiers.ctrl && !modifiers.mac_cmd;
                if !repeat {
                    actions.push(action);
                }
                false
            });
            // A shortcut without Ctrl or Cmd must not also type its character.
            if typed {
                input
                    .events
                    .retain(|event| !matches!(event, Event::Text(_)));
            }
        });
        actions
    }
}

#[cfg(test)]
#[path = "shortcuts_tests.rs"]
mod tests;
