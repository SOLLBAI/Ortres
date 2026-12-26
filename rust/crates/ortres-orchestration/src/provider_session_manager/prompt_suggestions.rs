//! The predicted next prompt of a thread: `promptSuggestionStore` and `subscribePromptSuggestion`.

use futures::stream::BoxStream;
use ortres_provider::adapter_event::PromptSuggestionUpdated;
use serde_json::Value;
use tokio::sync::watch;

use super::live_sessions::OrderedMap;
use super::manager::Manager;

/// `promptSuggestionStore`: `{ runId, text }` by thread, the least recently updated first.
#[derive(Default)]
pub(super) struct PromptSuggestions(watch::Sender<OrderedMap<Value>>);

impl PromptSuggestions {
    /// What the event pump does with `prompt_suggestion.updated`: keeps the newest
    /// `MAX_PROMPT_SUGGESTIONS` threads.
    pub(super) fn update(&self, event: &PromptSuggestionUpdated) {
        let _ = event;
        todo!("X198: prompt_suggestions_update")
    }
}

impl Manager {
    /// `promptSuggestionsEnabled`. Unreadable settings keep it off.
    pub(super) async fn prompt_suggestions_enabled(&self) -> bool {
        let Some(server_settings) = &self.services.server_settings else {
            return false;
        };
        let settings = server_settings.get_settings().await;
        settings.is_ok_and(|settings| {
            settings
                .get("promptSuggestionsEnabled")
                .and_then(Value::as_bool)
                == Some(true)
        })
    }

    /// `subscribePromptSuggestion`. Stored suggestions can outlive a deleted thread, so it checks
    /// the thread before serving one.
    pub(super) fn subscribe_prompt_suggestion(
        &self,
        thread_id: &str,
    ) -> BoxStream<'static, Option<Value>> {
        let _ = thread_id;
        todo!("X198: subscribe_prompt_suggestion")
    }
}
