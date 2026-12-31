//! The parsed text of the rows on screen, kept between frames so that each is parsed once.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::base::text::TextViewState;
use gpui_kit::*;

use super::rows::RowKey;

/// Texts off screen are dropped beyond this many.
const MOST_HELD: usize = 200;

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
