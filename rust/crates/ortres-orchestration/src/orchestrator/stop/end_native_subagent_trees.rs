use std::collections::VecDeque;

use ortres_provider::provider_core::server_subagent_projection::result_of_run::{
    end_orphaned_native_subagent, end_runless_root_turns,
};
use ortres_store::control_reads::ControlReadError;

use super::ACTIVE_STATUSES;
use crate::orchestrator::prelude::*;

/// `dying` are `DyingNativeSubagent` records.
pub(crate) struct EndNativeSubagentTrees<'a> {
    pub command: &'a Value,
    pub events: &'a mut Events,
    pub dying: &'a [Value],
    pub child_thread_ids: &'a mut Vec<String>,
    pub now: &'a str,
}

/// A `DyingNativeSubagent`. `subagent` is a [`native_subagent_ref`] or a `subagent` turn item. Of
/// the projection it keeps the records of this subagent, which is all that ending it reads.
pub(super) fn dying_native_subagent(projection: &ThreadRecords, subagent: &Value) -> Value {
    let id = text(subagent, "subagentId");
    let item = projection.turn_items.iter().find(|item| {
        text(item, "type") == Some("subagent") && id.is_some() && text(item, "subagentId") == id
    });
    json!({
        "projection": {
            "nodes": Vec::from_iter(find(&projection.nodes, id)),
            "subagents": Vec::from_iter(find(&projection.subagents, id)),
            "turnItems": Vec::from_iter(item),
        },
        "subagent": subagent,
    })
}

impl Orchestrator {
    /// `endNativeSubagentTrees`: ends each native subagent's record, its own thread's runless root
    /// turns, and the subagents it started there, which a provider can record on that thread rather
    /// than its parent's.
    pub(crate) async fn end_native_subagent_trees(
        &self,
        input: EndNativeSubagentTrees<'_>,
    ) -> Dispatched {
        use ProjectionRecordField as Field;
        let EndNativeSubagentTrees {
            command,
            events,
            child_thread_ids,
            now,
            ..
        } = input;
        let allocate_event_id = || Ok::<_, OrchestratorError>(self.allocate_event_id(command));
        let mut dying: VecDeque<Value> = input.dying.iter().cloned().collect();
        while let Some(next) = dying.pop_front() {
            let subagent = &next["subagent"];
            let ended = end_orphaned_native_subagent(
                &next["projection"],
                required(subagent, "subagentId"),
                "interrupted",
                None,
                None,
                now,
                events,
                allocate_event_id,
            )?;
            events.extend(ended);
            let Some(child_thread_id) = text(subagent, "childThreadId") else {
                continue;
            };
            if text(subagent, "origin") != Some("provider_native")
                || child_thread_ids.iter().any(|id| id == child_thread_id)
            {
                continue;
            }
            child_thread_ids.push(child_thread_id.to_owned());
            let child = self
                .projection_store
                .get_thread_records(
                    child_thread_id,
                    &[
                        Field::Nodes,
                        Field::ProviderTurns,
                        Field::Subagents,
                        Field::TurnItems,
                    ],
                    // Runless items are the subagent's; any run there is the user's own.
                    ProjectionRecordFilter {
                        turn_item_run_ids: Some(vec![None]),
                        turn_item_statuses: strings(&ACTIVE_STATUSES),
                        ..ProjectionRecordFilter::default()
                    },
                )
                .await;
            let child = match child {
                Ok(child) => child,
                Err(ControlReadError::ThreadNotFound(_)) => continue,
                Err(cause) => return Err(map_dispatch_error(command)(cause)),
            };
            let ended = end_runless_root_turns(
                child_thread_id,
                required(subagent, "providerInstanceId"),
                &projection_value(&child),
                "interrupted",
                None,
                now,
                events,
                allocate_event_id,
            )?;
            events.extend(ended);
            for nested in &child.turn_items {
                if text(nested, "type") == Some("subagent") {
                    dying.push_back(dying_native_subagent(&child, nested));
                }
            }
            for nested in &child.subagents {
                if text(nested, "origin") == Some("provider_native") && nested["runId"].is_null() {
                    dying.push_back(dying_native_subagent(&child, &native_subagent_ref(nested)));
                }
            }
        }
        Ok(())
    }
}
