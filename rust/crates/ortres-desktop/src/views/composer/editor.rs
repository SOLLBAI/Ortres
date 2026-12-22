//! Keyboard, input method and clipboard events of the message box.
//!
//! egui hands a frame's events over in one batch, and one frame can hold typing and the Enter
//! after it: Unikey sends a backspace and the accented letter as separate events. The composer
//! acts on a special key only once everything typed before it is in the text; the rest of the
//! batch waits for the next frame.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{ColorImage, Context, Event, Galley, Id, ImeEvent, Key, Modifiers};
use ortres_client::text_paste::{PasteKeyEvent, is_paste_as_text_shortcut};

#[derive(Clone, Debug, PartialEq)]
pub enum KeyAction {
    Send {
        alternate: bool,
    },
    Newline,
    Indent,
    Outdent,
    MenuUp,
    MenuDown,
    MenuAccept,
    MenuDismiss,
    /// An arrow in a box whose text came from the prompt history, or has none.
    History {
        backward: bool,
    },
    /// Ctrl+Shift+V: read the clipboard and keep it inline.
    RequestInlinePaste,
    PasteText(String),
    PasteImage(Arc<ColorImage>),
}

/// What decides who gets a key.
#[derive(Clone, Copy, Debug, Default)]
pub struct Situation {
    pub menu_open: bool,
    pub menu_has_items: bool,
    pub in_list: bool,
    /// A plain Enter breaks the line, and only Ctrl+Enter sends (`composerRequiresModifier`).
    pub requires_modifier: bool,
    pub can_recall: bool,
}

#[derive(Default)]
pub struct EventRouter {
    pending: VecDeque<Event>,
    to_editor: Vec<Event>,
    composing: bool,
    /// An input method finished in this batch, so an Enter beside it only confirmed its text.
    composed_in_batch: bool,
}

fn is_editing_event(event: &Event) -> bool {
    matches!(
        event,
        Event::Text(_)
            | Event::Key { .. }
            | Event::Ime(_)
            | Event::Paste(_)
            | Event::PasteImage(_)
            | Event::Cut
            | Event::Copy
    )
}

fn may_change_text(event: &Event) -> bool {
    !matches!(event, Event::Key { pressed: false, .. } | Event::Copy)
}

fn asks_for_inline_paste(key: Key, modifiers: Modifiers) -> bool {
    key == Key::V
        && is_paste_as_text_shortcut(
            &PasteKeyEvent {
                key: "v".to_owned(),
                meta_key: modifiers.mac_cmd,
                ctrl_key: modifiers.ctrl,
                shift_key: modifiers.shift,
                alt_key: modifiers.alt,
                ..PasteKeyEvent::default()
            },
            cfg!(target_os = "macos"),
        )
}

enum Step {
    Editor,
    Drop,
    Act(KeyAction),
}

impl EventRouter {
    /// Takes this frame's editing events out of egui's queue.
    pub fn begin(&mut self, events: &mut Vec<Event>) {
        self.composed_in_batch = false;
        let (editing, others) = std::mem::take(events)
            .into_iter()
            .partition(is_editing_event);
        *events = others;
        self.pending.extend::<Vec<Event>>(editing);
    }

    /// The next special key, if everything typed before it is already in the text.
    pub fn next_action(&mut self, situation: Situation) -> Option<KeyAction> {
        while let Some(event) = self.pending.pop_front() {
            match self.step(&event, situation) {
                Step::Drop => {}
                Step::Editor => self.to_editor.push(event),
                Step::Act(_) if self.to_editor.iter().any(may_change_text) => {
                    self.pending.push_front(event);
                    return None;
                }
                Step::Act(action) => return Some(action),
            }
        }
        None
    }

    /// Hands an arrow that recalled nothing to the text field.
    pub fn give_back(&mut self, key: Key) {
        self.to_editor.push(Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
    }

    /// Gives egui what the text field handles itself. Returns whether events wait for the next
    /// frame.
    pub fn finish(&mut self, events: &mut Vec<Event>) -> bool {
        events.append(&mut self.to_editor);
        !self.pending.is_empty()
    }

    /// Text that waited for a frame in which the box no longer has the focus.
    pub fn take_stranded_text(&mut self) -> String {
        self.composing = false;
        self.pending
            .drain(..)
            .filter_map(|event| match event {
                Event::Text(text) | Event::Paste(text) | Event::Ime(ImeEvent::Commit(text)) => {
                    Some(text)
                }
                _ => None,
            })
            .collect()
    }

    fn step(&mut self, event: &Event, situation: Situation) -> Step {
        match event {
            Event::Ime(ImeEvent::Preedit { text, .. }) if !text.is_empty() => {
                self.composing = true;
                self.composed_in_batch = true;
                Step::Editor
            }
            Event::Ime(ImeEvent::Preedit { .. } | ImeEvent::Commit(_)) => {
                self.composed_in_batch |= std::mem::take(&mut self.composing);
                Step::Editor
            }
            Event::Paste(text) => Step::Act(KeyAction::PasteText(text.clone())),
            Event::PasteImage(image) => Step::Act(KeyAction::PasteImage(Arc::clone(image))),
            Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                ..
            } => self.key(*key, *repeat, *modifiers, situation),
            _ => Step::Editor,
        }
    }

    fn key(&self, key: Key, repeat: bool, modifiers: Modifiers, situation: Situation) -> Step {
        if self.composing || self.composed_in_batch {
            return if key == Key::Enter {
                Step::Drop
            } else {
                Step::Editor
            };
        }
        let menu = |action, backward| {
            if situation.menu_has_items {
                Step::Act(action)
            } else if situation.can_recall {
                Step::Act(KeyAction::History { backward })
            } else {
                Step::Editor
            }
        };
        match key {
            Key::Enter if modifiers.shift || modifiers.alt => Step::Act(KeyAction::Newline),
            // A held key must not send the next message too.
            Key::Enter if repeat => Step::Drop,
            Key::Enter if modifiers.command => Step::Act(KeyAction::Send { alternate: true }),
            Key::Enter if situation.menu_has_items => Step::Act(KeyAction::MenuAccept),
            Key::Enter if situation.requires_modifier => Step::Act(KeyAction::Newline),
            Key::Enter => Step::Act(KeyAction::Send { alternate: false }),
            Key::Tab if modifiers.is_none() && situation.menu_has_items => {
                Step::Act(KeyAction::MenuAccept)
            }
            Key::Tab if situation.in_list && modifiers.is_none() => Step::Act(KeyAction::Indent),
            Key::Tab if situation.in_list && modifiers.shift_only() => {
                Step::Act(KeyAction::Outdent)
            }
            Key::Tab => Step::Drop,
            Key::ArrowUp if modifiers.is_none() => menu(KeyAction::MenuUp, true),
            Key::ArrowDown if modifiers.is_none() => menu(KeyAction::MenuDown, false),
            Key::Escape if situation.menu_open => Step::Act(KeyAction::MenuDismiss),
            _ if asks_for_inline_paste(key, modifiers) => Step::Act(KeyAction::RequestInlinePaste),
            _ => Step::Editor,
        }
    }
}

fn byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(index, _)| index)
}

/// The selection as byte offsets; the end of the text before the box was ever focused.
pub fn selection(ctx: &Context, id: Id, text: &str) -> Range<usize> {
    let Some(range) = TextEditState::load(ctx, id).and_then(|state| state.cursor.char_range())
    else {
        return text.len()..text.len();
    };
    let range = range.as_sorted_char_range();
    byte_index(text, range.start.0)..byte_index(text, range.end.0)
}

/// `isCaretOnVisualEdge`: whether the caret is on the first line, or the last, as drawn in
/// `galley`. Text not drawn yet has only the lines its breaks make.
pub fn caret_is_on_edge(
    ctx: &Context,
    id: Id,
    text: &str,
    galley: Option<&Galley>,
    first: bool,
) -> bool {
    if text.is_empty() {
        return true;
    }
    let range = selection(ctx, id, text);
    let beyond = if first {
        &text[..range.start]
    } else {
        &text[range.end..]
    };
    if !range.is_empty() || beyond.contains('\n') {
        return false;
    }
    let Some(galley) = galley.filter(|galley| galley.text() == text) else {
        return true;
    };
    let cursor = TextEditState::load(ctx, id)
        .and_then(|state| state.cursor.char_range())
        .map_or(galley.end(), |range| range.primary);
    let row = galley.layout_from_cursor(cursor).row;
    if first {
        row == 0
    } else {
        row + 1 == galley.rows.len()
    }
}

fn caret(text: &str, byte: usize) -> CCursorRange {
    let before = text.get(..byte).unwrap_or(text);
    CCursorRange::one(CCursor::new(before.chars().count()))
}

/// Replaces `range` and puts the caret at `caret_at`, in bytes of the new text.
pub fn replace(
    ctx: &Context,
    id: Id,
    text: &mut String,
    range: Range<usize>,
    replacement: &str,
    caret_at: usize,
) {
    text.replace_range(range, replacement);
    let mut state = TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(caret(text, caret_at)));
    state.store(ctx, id);
}

/// Forgets the undo history with the text, and puts the caret at the end.
pub fn reset(ctx: &Context, id: Id, text: &str) {
    let mut state = TextEditState::default();
    state.cursor.set_char_range(Some(caret(text, text.len())));
    state.store(ctx, id);
}
