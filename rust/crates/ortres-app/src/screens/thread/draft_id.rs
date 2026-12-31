//! The id a new thread has before it is sent, as the web's drafts do (`composerDraftStore.ts`).
//!
//! Terminals, files and diffs of New thread work under it, and the first message creates the
//! thread with it. There is one per machine, kept with the preferences so that it is the same
//! after a restart, and a new one once a thread was made of it.

use std::collections::HashSet;

use gpui_kit::{App, Global};
use ortres_client::thread_commands::uuid_v4;
use serde_json::{Map, Value};

use crate::live::{self, Live};

/// The preference that holds the ids by machine.
const KEY: &str = "draftThreadIds";

#[derive(Default)]
pub struct DraftIds {
    /// Ids that a first message was sent with, which another window must not use too.
    claimed: HashSet<String>,
}

impl Global for DraftIds {}

fn machine(cx: &App) -> String {
    let data = Live::get(cx).and_then(Live::data);
    data.and_then(|data| data.active_id()).unwrap_or_default()
}

fn stored(cx: &App) -> Map<String, Value> {
    let values = Live::get(cx).map(|live| live.preferences().values());
    let held = values.and_then(|values| values.get(KEY)?.as_object().cloned());
    held.unwrap_or_default()
}

fn keep(ids: Map<String, Value>, cx: &mut App) {
    // An id that could not be written is still this run's.
    let _ = live::save_preferences(cx, &[(KEY, Value::Object(ids))]);
    // Whoever shows the draft reads it again: this marks the global as changed.
    cx.default_global::<DraftIds>();
}

/// The id of this machine's draft, if it has one already.
pub fn peek(cx: &App) -> Option<String> {
    let ids = stored(cx);
    ids.get(&machine(cx))?.as_str().map(str::to_owned)
}

/// The id of this machine's draft, made when it has none.
pub fn current(cx: &mut App) -> Option<String> {
    if let Some(id) = peek(cx) {
        return Some(id);
    }
    // Without the preferences there is nowhere to keep one.
    Live::get(cx)?;
    let id = uuid_v4().ok()?;
    set(id.clone(), cx);
    Some(id)
}

/// Gives the draft the id that something was prepared for, such as a pull request's checkout.
pub fn set(id: String, cx: &mut App) {
    let mut ids = stored(cx);
    ids.insert(machine(cx), Value::String(id));
    keep(ids, cx);
}

/// The id to send a first message with. A second message that is under way at the same time gets
/// one of its own.
pub fn claim(cx: &mut App) -> Option<String> {
    let id = current(cx)?;
    if cx.default_global::<DraftIds>().claimed.insert(id.clone()) {
        Some(id)
    } else {
        uuid_v4().ok()
    }
}

/// The message that was sent with `id` will not be sent again, so the draft may use it.
pub fn release(id: &str, cx: &mut App) {
    cx.default_global::<DraftIds>().claimed.remove(id);
}

/// A thread was made of `id`, so the next draft needs another.
pub fn spend(id: &str, cx: &mut App) {
    cx.default_global::<DraftIds>().claimed.remove(id);
    let mut ids = stored(cx);
    let before = ids.len();
    ids.retain(|_, held| held.as_str() != Some(id));
    if ids.len() != before {
        keep(ids, cx);
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn a_draft_keeps_its_id_until_a_thread_is_made_of_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Live::offline());
            assert_eq!(peek(cx), None);
            let first = current(cx).unwrap();
            assert_eq!(current(cx), Some(first.clone()));
            // What is left after a restart is what the preferences hold.
            cx.remove_global::<DraftIds>();
            assert_eq!(current(cx), Some(first.clone()));
            spend("another", cx);
            assert_eq!(current(cx), Some(first.clone()));
            spend(&first, cx);
            assert_ne!(current(cx), Some(first));
        });
    }

    #[gpui_kit::test]
    fn two_messages_under_way_never_share_an_id(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Live::offline());
            let first = claim(cx).unwrap();
            assert_eq!(peek(cx), Some(first.clone()));
            assert_ne!(claim(cx), Some(first));
        });
    }

    #[gpui_kit::test]
    fn a_message_given_up_leaves_the_id_to_the_draft(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Live::offline());
            let first = claim(cx).unwrap();
            release(&first, cx);
            assert_eq!(claim(cx), Some(first));
        });
    }

    #[gpui_kit::test]
    fn a_prepared_checkout_gives_the_draft_its_id(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Live::offline());
            current(cx);
            set("prepared".to_owned(), cx);
            assert_eq!(claim(cx).as_deref(), Some("prepared"));
        });
    }
}
