#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/122_TurnStartReadIndexes.ts`.

use rusqlite::Connection;

/// `DEFERRED_COMMAND_MESSAGE_CONDITION` in `orchestration-v2/deferredCommandMessage.ts`. A copy of the
/// one in `ortres-orchestration`, which depends on this crate.
pub(super) const DEFERRED_COMMAND_MESSAGE_CONDITION: &str = "role = 'user' AND trim(json_extract(payload_json, '$.text'), ' \t\n\r\u{b}\u{c}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}') GLOB '/*'";

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    [
        // A turn start finds these few rows of a long thread without reading the rest of its history.
        // The reads in ProjectionStore.getTurnStartContext must spell the same predicates.
        format!(
            "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_messages_deferred_command_idx
    ON orchestration_v2_projection_messages(thread_id, created_at, message_id)
    WHERE {DEFERRED_COMMAND_MESSAGE_CONDITION}
  "
        )
        .as_str(),
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_subagents_routable_idx
    ON orchestration_v2_projection_subagents(thread_id, subagent_id)
    WHERE origin = 'provider_native' AND status = 'completed'
  ",
        "
    CREATE INDEX IF NOT EXISTS orchestration_v2_projection_context_transfers_fork_idx
    ON orchestration_v2_projection_context_transfers(target_thread_id)
    WHERE type = 'fork'
  ",
    ]
    .into_iter()
    .try_for_each(|sql| conn.execute_batch(sql))
    .map_err(|error| error.to_string())
}
