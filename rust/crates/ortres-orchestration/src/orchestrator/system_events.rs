//! Writes that the orchestrator makes by itself, outside a command.

use ortres_provider::provider_core::server_id_allocator::allocate::EventInput;

use super::prelude::*;
use crate::event_sink::write_effect::WriteWithEffectsInput;

impl Orchestrator {
    /// `makeSystemEvent`: `event` is a domain event without its `id`.
    pub(crate) fn make_system_event(&self, mut event: Value) -> Value {
        let id = self.services.id_allocator.event(EventInput {
            thread_id: text(&event, "threadId"),
            ..EventInput::default()
        });
        event["id"] = Value::String(id);
        event
    }

    /// `writeSystemEvents(events, effects)`.
    pub(crate) async fn write_system_events(
        &self,
        events: Vec<Value>,
        effects: Effects,
    ) -> Result<(), WriteCause> {
        self.write_system_events_with(events, effects, false).await
    }

    /// `writeSystemEvents(events, effects, { updateDelegatedCompletionOnly })`.
    pub(crate) async fn write_system_events_with(
        &self,
        events: Vec<Value>,
        effects: Effects,
        update_delegated_completion_only: bool,
    ) -> Result<(), WriteCause> {
        let events = events
            .into_iter()
            .map(|event| self.make_system_event(event))
            .collect();
        self.services
            .event_sink
            .write_with_effects(WriteWithEffectsInput {
                update_delegated_completion_only,
                events,
                effects,
                ..WriteWithEffectsInput::default()
            })
            .await?;
        Ok(())
    }
}
