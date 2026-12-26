use super::interrupt_request_item;
use crate::orchestrator::prelude::*;

/// `command` is a `run.interrupt` or a `thread.stop`.
pub(crate) struct MarkStoppedRun<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub thread: &'a Value,
    pub run: &'a Value,
    pub now: &'a str,
}

impl Orchestrator {
    /// `markStoppedRun`.
    pub(crate) async fn mark_stopped_run(&self, input: MarkStoppedRun<'_>) -> Dispatched {
        let MarkStoppedRun {
            command,
            events,
            thread,
            run,
            now,
        } = input;
        if run["rootNodeId"].is_null() || run["providerThreadId"].is_null() {
            return Ok(());
        }
        let run_id = required(run, "id");
        let pending_items: Vec<Value> = events
            .iter()
            .filter(|event| text(event, "type") == Some("turn-item.updated"))
            .map(|event| event["payload"].clone())
            .collect();
        let marked = pending_items.iter().any(|item| {
            text(item, "runId") == Some(run_id)
                && text(item, "type") == Some("run_interrupt_request")
        });
        if marked
            || self
                .stop_reached_run(command, required(thread, "id"), run_id)
                .await?
        {
            return Ok(());
        }
        let ordinal = self
            .next_turn_item_ordinal(&ThreadRecords {
                thread: thread.clone(),
                turn_items: pending_items,
                ..ThreadRecords::default()
            })
            .await?;
        let item = interrupt_request_item(command, run, None, ordinal, now);
        let event = super::run_event(command, run, "turn-item.updated", now, item);
        self.emit(events, command, event);
        Ok(())
    }
}
