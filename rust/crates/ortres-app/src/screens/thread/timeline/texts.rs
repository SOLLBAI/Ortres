//! The parsed text of the rows on screen, kept between frames so that each is parsed once.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::base::text::TextViewState;
use gpui_kit::*;

use super::rows::RowKey;

/// Texts off screen are dropped beyond this many.
const MOST_HELD: usize = 200;

/// What a person typed, as Markdown that shows it as typed: only `~~` strikes through, and the
/// leading whitespace of each line stays.
pub(super) fn user_message_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut in_fence = false;
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let trimmed = line.trim_start_matches([' ', '\t']);
        let fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if fence {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        let prefix_len = line.len() - trimmed.len();
        let (prefix, rest) = line.split_at(prefix_len);
        for character in prefix.chars() {
            match character {
                // The text view drops ordinary white space at the start of a line.
                ' ' => out.push_str("&nbsp;"),
                '\t' => out.push_str("&nbsp;&nbsp;&nbsp;&nbsp;"),
                _ => out.push(character),
            }
        }
        escape_single_tildes(rest, &mut out);
    }
    out
}

fn escape_single_tildes(text: &str, out: &mut String) {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut in_code = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'`' {
            let start = index;
            while index < bytes.len() && bytes[index] == b'`' {
                index += 1;
            }
            in_code = !in_code;
            out.push_str(&text[start..index]);
            continue;
        }
        if byte == b'~' && !in_code {
            let start = index;
            while index < bytes.len() && bytes[index] == b'~' {
                index += 1;
            }
            match index - start {
                1 => out.push_str("\\~"),
                2 => out.push_str("~~"),
                run => {
                    for _ in 0..run {
                        out.push_str("\\~");
                    }
                }
            }
            continue;
        }
        let character = text[index..].chars().next().unwrap_or('\u{FFFD}');
        out.push(character);
        index += character.len_utf8();
    }
}

struct Held {
    text: String,
    state: Entity<TextViewState>,
    used: u64,
    drawn: bool,
    /// The search result its highlights show, 0 for none.
    marked: u64,
}

#[derive(Default)]
pub struct Texts {
    held: HashMap<RowKey, Held>,
    frame: u64,
}

impl Texts {
    pub fn next_frame(&mut self) {
        self.frame += 1;
        if self.held.len() > MOST_HELD {
            let last = self.frame - 1;
            self.held.retain(|_, held| held.used >= last);
        }
    }

    /// The items with text that is selected, or being selected.
    pub fn selected(&self, cx: &App) -> HashSet<Arc<str>> {
        let selected = self.held.iter().filter(|(_, held)| {
            let state = held.state.read(cx);
            state.is_selecting() || !state.selected_text().is_empty()
        });
        selected.map(|(key, _)| Arc::clone(&key.item)).collect()
    }

    /// Drops the texts of rows that are not of `items`.
    pub fn retain(&mut self, items: &HashSet<&str>) {
        self.held.retain(|key, _| items.contains(&*key.item));
    }

    #[cfg(test)]
    pub fn holds(&self, key: &RowKey) -> bool {
        self.held.contains_key(key)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.held.len()
    }

    /// The state of the row, showing `text`.
    pub fn state(&mut self, key: &RowKey, text: &str, cx: &mut App) -> Entity<TextViewState> {
        if let Some(held) = self.held.get_mut(key) {
            held.used = self.frame;
            let state = held.state.clone();
            if held.text != text {
                text.clone_into(&mut held.text);
                held.marked = 0;
                state.update(cx, |state, cx| state.set_text(text, cx));
            }
            return state;
        }
        let state = cx.new(|cx| TextViewState::markdown(text, cx));
        let held = Held {
            text: text.to_owned(),
            state: state.clone(),
            used: self.frame,
            drawn: false,
            marked: 0,
        };
        self.held.insert(key.clone(), held);
        state
    }

    /// Whether the row was drawn before, which gives its text the links and chips of the chat.
    pub fn was_drawn(&mut self, key: &RowKey) -> bool {
        self.held
            .get_mut(key)
            .is_some_and(|held| std::mem::replace(&mut held.drawn, true))
    }

    pub fn marked(&self, key: &RowKey) -> u64 {
        self.held.get(key).map_or(0, |held| held.marked)
    }

    pub fn set_marked(&mut self, key: &RowKey, mark: u64) {
        if let Some(held) = self.held.get_mut(key) {
            held.marked = mark;
        }
    }

    /// Removes the highlights of a search that is over.
    pub fn unmark(&mut self, cx: &mut App) {
        for held in self.held.values_mut().filter(|held| held.marked != 0) {
            held.marked = 0;
            held.state
                .update(cx, |state, cx| state.clear_range_highlights(cx));
        }
    }
}
