//! Queries that led to opening a thread from the palette, kept newest first.

use serde_json::{Value, json};

use crate::live::{self, Live};

/// A short history, as the palette shows it when nothing is typed.
pub const MAX_RECENT_SEARCHES: usize = 5;
const PREFERENCE_KEY: &str = "commandPaletteRecentSearches";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecentSearches {
    entries: Vec<String>,
}

impl RecentSearches {
    pub fn read(cx: &gpui_kit::App) -> Self {
        let stored = Live::get(cx)
            .and_then(|live| live.preferences().values().get(PREFERENCE_KEY))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|query| !query.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut recent = Self::default();
        for query in stored {
            recent.remember(&query);
        }
        // Reading keeps the saved order rather than moving each entry to the front again.
        recent.entries.reverse();
        recent
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Moves `query` to the front, or adds it, keeping only `MAX_RECENT_SEARCHES`.
    pub fn remember(&mut self, query: &str) -> bool {
        let query = query.trim();
        if query.is_empty() {
            return false;
        }
        let query = query.to_owned();
        self.entries.retain(|held| held != &query);
        self.entries.insert(0, query);
        self.entries.truncate(MAX_RECENT_SEARCHES);
        true
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn save(&self, cx: &mut gpui_kit::App) {
        let _ = live::save_preferences(cx, &[(PREFERENCE_KEY, json!(self.entries))]);
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_RECENT_SEARCHES, RecentSearches};

    #[test]
    fn orders_dedupes_caps_and_clears() {
        let mut recent = RecentSearches::default();
        for query in ["one", "two", "one", "three", "four", "five", "six"] {
            assert!(recent.remember(query));
        }
        assert_eq!(recent.entries(), ["six", "five", "four", "three", "one"]);
        assert_eq!(recent.entries().len(), MAX_RECENT_SEARCHES);
        assert!(!recent.remember("   "));
        assert_eq!(recent.entries().len(), MAX_RECENT_SEARCHES);
        recent.clear();
        assert!(recent.entries().is_empty());
    }

    #[test]
    fn reading_keeps_the_saved_order_without_duplicates() {
        let mut recent = RecentSearches::default();
        recent.remember("first");
        recent.remember("second");
        recent.remember("first");
        assert_eq!(recent.entries(), ["first", "second"]);
    }
}
