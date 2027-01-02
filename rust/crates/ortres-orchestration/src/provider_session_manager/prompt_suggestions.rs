//! The predicted next prompt of a thread: `promptSuggestionStore` and `subscribePromptSuggestion`.

use std::sync::Arc;

use futures::stream::{self, BoxStream};
use ortres_provider::adapter_event::PromptSuggestionUpdated;
use ortres_provider::provider_adapter_input::PromptSuggestionsFlag;
use ortres_store::control_reads::single_records::get_thread;
use rusqlite::OptionalExtension as _;
use rusqlite::params;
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

    /// A new turn replaces whatever the last one offered.
    pub(super) fn clear(&self, thread_id: &str) {
        self.0.send_modify(|suggestions| {
            suggestions.remove(thread_id);
        });
    }
}

const UPSERT_SUGGESTION: &str = "
  INSERT INTO prompt_suggestions (thread_id, run_id, text, updated_seq)
  VALUES (
    ?1,
    ?2,
    ?3,
    COALESCE((SELECT MAX(updated_seq) FROM prompt_suggestions), 0) + 1
  )
  ON CONFLICT(thread_id) DO UPDATE SET
    run_id = excluded.run_id,
    text = excluded.text,
    updated_seq = excluded.updated_seq
";

fn save_prompt_suggestion(
    connection: &rusqlite::Connection,
    thread_id: &str,
    run_id: &str,
    text: &str,
) -> rusqlite::Result<()> {
    connection.execute(UPSERT_SUGGESTION, params![thread_id, run_id, text])?;
    connection.execute(
        "DELETE FROM prompt_suggestions
         WHERE thread_id NOT IN (
           SELECT thread_id FROM prompt_suggestions
           ORDER BY updated_seq DESC
           LIMIT ?1
         )",
        params![MAX_PROMPT_SUGGESTIONS as i64],
    )?;
    Ok(())
}

fn load_prompt_suggestion(
    connection: &rusqlite::Connection,
    thread_id: &str,
) -> rusqlite::Result<Option<Value>> {
    let row = connection
        .query_row(
            "SELECT run_id, text FROM prompt_suggestions WHERE thread_id = ?1",
            params![thread_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    Ok(row.map(|(run_id, text)| json!({ "runId": run_id, "text": text })))
}

fn delete_prompt_suggestion(
    connection: &rusqlite::Connection,
    thread_id: &str,
) -> rusqlite::Result<()> {
    connection.execute(
        "DELETE FROM prompt_suggestions WHERE thread_id = ?1",
        params![thread_id],
    )?;
    Ok(())
}

/// One reader of a thread's suggestions. It sees the newest one, so a slow reader can miss those
/// that were replaced meanwhile.
struct PromptSuggestionReader {
    suggestions: watch::Receiver<OrderedMap<Value>>,
    sender: watch::Sender<OrderedMap<Value>>,
    projection_store: SqlClient,
    thread_id: String,
    /// Whether the stored suggestion was loaded from the database.
    loaded: bool,
    /// The last suggestion in the store, once it was read.
    stored: Option<Option<Value>>,
    served: Option<Option<Value>>,
}

impl PromptSuggestionReader {
    /// `None` once the service is gone.
    async fn next(&mut self) -> Option<Option<Value>> {
        if !self.loaded {
            self.loaded = true;
            let thread_id = self.thread_id.clone();
            let stored = self
                .projection_store
                .read(move |connection| load_prompt_suggestion(connection, &thread_id))
                .await;
            if let Ok(Some(suggestion)) = stored {
                let thread_id = self.thread_id.as_str();
                self.sender.send_modify(|suggestions| {
                    if !suggestions.contains(thread_id) {
                        suggestions.insert(thread_id, suggestion);
                    }
                });
                self.suggestions.borrow_and_update();
            }
        }
        loop {
            let stored = (self.suggestions.borrow_and_update())
                .get(&self.thread_id)
                .cloned();
            if self.stored.as_ref() == Some(&stored) {
                self.suggestions.changed().await.ok()?;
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

    /// `prompt_suggestion.updated`: keeps the newest suggestions in memory and in the database.
    pub(super) async fn record_prompt_suggestion(&self, event: &PromptSuggestionUpdated) {
        self.prompt_suggestions.update(event);
        let (thread_id, run_id, text) = (
            event.thread_id.clone(),
            event.run_id.clone(),
            event.text.clone(),
        );
        let _ = self
            .services
            .projection_store
            .run(move |connection| save_prompt_suggestion(connection, &thread_id, &run_id, &text))
            .await;
    }

    /// A new turn clears the suggestion its thread still offered.
    pub(super) async fn clear_prompt_suggestion(&self, thread_id: &str) {
        self.prompt_suggestions.clear(thread_id);
        let thread_id = thread_id.to_owned();
        let _ = self
            .services
            .projection_store
            .run(move |connection| delete_prompt_suggestion(connection, &thread_id))
            .await;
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
            sender: self.prompt_suggestions.0.clone(),
            suggestions,
            projection_store: self.services.projection_store.clone(),
            thread_id: thread_id.to_owned(),
            loaded: false,
            stored: None,
            served: None,
        };
        Box::pin(stream::unfold(reader, |mut reader| async move {
            let suggestion = reader.next().await?;
            Some((suggestion, reader))
        }))
    }
}
