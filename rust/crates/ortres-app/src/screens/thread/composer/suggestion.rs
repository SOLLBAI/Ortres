//! The provider's guess at the next prompt, shown as the placeholder and taken with Tab, from
//! `usePromptSuggestion.ts`.

use std::collections::HashSet;

use gpui_kit::*;
use serde_json::Value;

use super::state::{BoxId, Composer};
use super::strings as copy;
use crate::data::StreamWatch;
use crate::screens::thread::banners::state::latest_executed_run;

#[derive(Default)]
pub struct Suggestion {
    watch: Option<StreamWatch>,
    asked: bool,
    /// The runs whose guess Escape closed.
    dismissed: HashSet<String>,
}

/// The guess while the run it was made after is the thread's latest one, and has completed.
fn offered(guess: &Value, run_id: &str, status: &str) -> Option<String> {
    let text = guess.get("text")?.as_str()?;
    let is_current = guess.get("runId")?.as_str()? == run_id && status == "completed";
    is_current.then(|| text.to_owned())
}

impl Composer {
    /// Asks for the guesses of a thread that has run, where the server has them switched on.
    pub(super) fn follow_suggestion(&mut self, cx: &mut Context<Self>) {
        let config = self.config(cx);
        let is_enabled = config.as_deref().and_then(|config| {
            let settings = config.get("settings")?;
            settings.get("promptSuggestionsEnabled")?.as_bool()
        }) == Some(true);
        let has_run = self.seen.as_ref().is_some_and(|state| {
            let projection = state.projection.as_ref();
            projection.is_some_and(|projection| latest_executed_run(projection).is_some())
        });
        let Some(thread_id) = self.thread_id().map(str::to_owned) else {
            return;
        };
        if self.suggestion.asked || !is_enabled || !has_run || !self.is_connected(cx) {
            return;
        }
        self.suggestion.asked = true;
        self.ask(
            cx,
            |data| async move { Ok(data.subscribe_prompt_suggestion(None, &thread_id).await?) },
            |this, result, _, cx| {
                this.suggestion.asked = result.is_ok();
                this.suggestion.watch = result.ok();
                cx.notify();
            },
        );
    }

    /// Its run and words, offered only where the usual placeholder would show.
    fn guess(&self) -> Option<(String, String)> {
        let draft = self.drafts.get(&BoxId::Thread);
        let is_taken = self.info.running
            || draft.is_some_and(|draft| {
                draft.fresh_session || draft.sending.is_some() || !draft.contexts.is_empty()
            });
        if is_taken || self.active_box() != BoxId::Thread || self.request_placeholder().is_some() {
            return None;
        }
        let projection = self.seen.as_ref()?.projection.as_ref()?;
        let run = latest_executed_run(projection)?;
        if self.suggestion.dismissed.contains(run.id()) {
            return None;
        }
        let guess = self.suggestion.watch.as_ref()?.latest()?;
        let status = ortres_client::thread_workflows::run_status(run);
        offered(&guess, run.id(), status).map(|text| (run.id().to_owned(), text))
    }

    pub(super) fn suggestion_placeholder(&self) -> Option<String> {
        let (_, text) = self.guess()?;
        Some(format!("{text}  {}", copy::SUGGESTION_KEY))
    }

    fn box_is_empty(&self, cx: &App) -> bool {
        let draft = self.active_draft();
        draft.is_some_and(|draft| draft.text(cx).is_empty())
    }

    /// Whether Tab wrote the guess into the empty box.
    pub(super) fn accept_suggestion(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((_, text)) = self.guess().filter(|_| self.box_is_empty(cx)) else {
            return false;
        };
        self.insert(&text, window, cx);
        true
    }

    /// Whether Escape closed a guess that was showing.
    pub(super) fn dismiss_suggestion(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((run_id, _)) = self.guess().filter(|_| self.box_is_empty(cx)) else {
            return false;
        };
        self.suggestion.dismissed.insert(run_id);
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_guess_shows_only_after_the_run_it_was_made_for() {
        let guess = json!({"runId": "r2", "text": "Add a test"});
        let shown = offered(&guess, "r2", "completed");
        assert_eq!(shown.as_deref(), Some("Add a test"));
        assert_eq!(offered(&guess, "r3", "completed"), None);
        assert_eq!(offered(&guess, "r2", "failed"), None);
        assert_eq!(offered(&Value::Null, "r2", "completed"), None);
    }
}
