//! The predicted next prompt of a thread: `promptSuggestionStore` and `subscribePromptSuggestion`.

use std::sync::Arc;

use futures::stream::{self, BoxStream};
use ortres_provider::adapter_event::PromptSuggestionUpdated;
use ortres_provider::provider_adapter_input::PromptSuggestionsFlag;
use ortres_store::control_reads::single_records::get_thread;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::MAX_PROMPT_SUGGESTIONS;
use super::live_sessions::OrderedMap;
use super::manager::Manager;
use crate::sql_client::SqlClient;

/// `promptSuggestionStore`: `{ runId, text }` by thread, the least recently updated first.
#[derive(Default)]
pub(super) struct PromptSuggestions(watch::Sender<OrderedMap<Value>>);

impl PromptSuggestions {
    /// What the event pump does with `prompt_suggestion.updated`: keeps the newest
    /// `MAX_PROMPT_SUGGESTIONS` threads.
    pub(super) fn update(&self, event: &PromptSuggestionUpdated) {
        let suggestion = json!({ "runId": event.run_id, "text": event.text });
        self.0.send_modify(|suggestions| {
            suggestions.remove(&event.thread_id);
            suggestions.insert(&event.thread_id, suggestion);
            while suggestions.len() > MAX_PROMPT_SUGGESTIONS {
                let Some(oldest) = suggestions.keys().next().map(str::to_owned) else {
                    break;
                };
                suggestions.remove(&oldest);
            }
        });
    }
}

/// One reader of a thread's suggestions. It sees the newest one, so a slow reader can miss those
/// that were replaced meanwhile.
struct PromptSuggestionReader {
    suggestions: watch::Receiver<OrderedMap<Value>>,
    projection_store: SqlClient,
    thread_id: String,
    /// The last suggestion in the store, once it was read.
    stored: Option<Option<Value>>,
    served: Option<Option<Value>>,
}

impl PromptSuggestionReader {
    /// `None` once the service is gone.
    async fn next(&mut self) -> Option<Option<Value>> {
        loop {
            self.suggestions.changed().await.ok()?;
            let stored = (self.suggestions.borrow_and_update())
                .get(&self.thread_id)
                .cloned();
            if self.stored.as_ref() == Some(&stored) {
                continue;
            }
            self.stored = Some(stored.clone());
            let served = match stored {
                Some(suggestion) if self.is_thread_kept().await => Some(suggestion),
                _ => None,
            };
            if self.served.as_ref() != Some(&served) {
                self.served = Some(served.clone());
                return Some(served);
            }
        }
    }

    async fn is_thread_kept(&self) -> bool {
        let read = |connection: &_| get_thread(connection, &self.thread_id);
        let thread = self.projection_store.read(read).await;
        thread.is_ok_and(|thread| thread["deletedAt"].is_null())
    }
}

impl Manager {
    /// `promptSuggestionsEnabled`, for a session to read at every sample. Unreadable settings keep
    /// it off.
    pub(super) fn prompt_suggestions_flag(&self) -> PromptSuggestionsFlag {
        let server_settings = self.services.server_settings.clone();
        PromptSuggestionsFlag(Arc::new(move || {
            let server_settings = server_settings.clone();
            Box::pin(async move {
                let Some(server_settings) = server_settings else {
                    return false;
                };
                server_settings.get_settings().await.is_ok_and(|settings| {
                    settings
                        .get("promptSuggestionsEnabled")
                        .and_then(Value::as_bool)
                        == Some(true)
                })
            })
        }))
    }

    /// `subscribePromptSuggestion`. Stored suggestions can outlive a deleted thread, so it checks
    /// the thread before serving one.
    pub(super) fn subscribe_prompt_suggestion(
        &self,
        thread_id: &str,
    ) -> BoxStream<'static, Option<Value>> {
        let mut suggestions = self.prompt_suggestions.0.subscribe();
        suggestions.mark_changed();
        let reader = PromptSuggestionReader {
            suggestions,
            projection_store: self.services.projection_store.clone(),
            thread_id: thread_id.to_owned(),
            stored: None,
            served: None,
        };
        Box::pin(stream::unfold(reader, |mut reader| async move {
            let suggestion = reader.next().await?;
            Some((suggestion, reader))
        }))
    }
}
