//! Highlights what the search found in the messages on screen.

use std::ops::Range;

use gpui_kit::base::text::RangeHighlight;
use gpui_kit::*;

use super::rows::TimelineRow;
use super::view::TimelineView;
use crate::screens::thread::find::FindMatch;

/// Where `query` stands in `text`, whatever the case, without overlaps.
fn occurrences(text: &str, query: &str) -> Vec<Range<usize>> {
    let query: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let text: Vec<(Range<usize>, char)> = text
        .char_indices()
        .flat_map(|(at, letter)| {
            let range = at..at + letter.len_utf8();
            letter
                .to_lowercase()
                .map(move |lower| (range.clone(), lower))
        })
        .collect();
    let mut found = Vec::new();
    let mut at = 0;
    while !query.is_empty() && at + query.len() <= text.len() {
        let part = &text[at..at + query.len()];
        if part.iter().map(|(_, letter)| letter).eq(&query) {
            found.push(part[0].0.start..part[query.len() - 1].0.end);
            at += query.len();
        } else {
            at += 1;
        }
    }
    found
}

impl TimelineView {
    /// Shows another result of the search, or none.
    pub fn show_match(&mut self, found: Option<FindMatch>, cx: &mut Context<Self>) {
        self.texts.unmark(cx);
        self.mark += 1;
        if let Some(found) = &found {
            self.reveal(found.entry.clone(), cx);
        }
        self.matched = found;
        cx.notify();
    }

    /// Highlights the matches in a row on screen, once its text is parsed.
    pub(super) fn mark_row(
        &mut self,
        ix: usize,
        row: &TimelineRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(found) = self.matched.clone() else {
            return;
        };
        let is_drawn = self.texts.was_drawn(&row.key);
        if !row.is_entry(&found.entry) || self.texts.marked(&row.key) == self.mark {
            return;
        }
        if !is_drawn {
            window.request_animation_frame();
            return;
        }
        // The server counts through the message, which can span several rows.
        let first = ix.saturating_sub(row.key.part);
        let mut before = 0;
        for at in first..ix {
            let part = self.rows.items[at].clone();
            let state = self.texts.state(&part.key, part.text(), cx);
            let text = state.read(cx).rendered_text();
            before += occurrences(text.as_str(), &found.query).len();
        }
        let state = self.texts.state(&row.key, row.text(), cx);
        if state.read(cx).is_parsing() {
            return;
        }
        let colors = self.theme.components.search_match;
        let ranges = occurrences(state.read(cx).rendered_text().as_str(), &found.query);
        let active = found
            .occurrence
            .checked_sub(before)
            .and_then(|at| ranges.get(at).cloned());
        let highlights: Vec<RangeHighlight> = ranges
            .into_iter()
            .map(|range| {
                let (background, foreground) = if Some(&range) == active.as_ref() {
                    (colors.active_background, colors.active_foreground)
                } else {
                    (colors.background, colors.foreground)
                };
                RangeHighlight::new(range, background).with_foreground(foreground)
            })
            .collect();
        state.update(cx, |state, cx| {
            let marked = state.set_range_highlights(highlights, cx);
            if let (Ok(()), Some(active)) = (marked, active) {
                let _ = state.reveal_range(active, cx);
            }
        });
        self.texts.set_marked(&row.key, self.mark);
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn finds_words_in_any_case_without_overlaps() {
        assert_eq!(occurrences("Cache the CACHE", "cache"), [0..5, 10..15]);
        assert_eq!(occurrences("aaaa", "aa"), [0..2, 2..4]);
        // The lower case of İ is two letters long.
        assert_eq!(occurrences("İx É é", "é"), [4..6, 7..9]);
        assert_eq!(occurrences("text", ""), Vec::<Range<usize>>::new());
    }
}
