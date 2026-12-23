#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/074_ExcludeAttachmentPlaceholdersFromSearch.ts`.

use rusqlite::Connection;

use super::m069_thread_message_search::recreate_message_search_triggers;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    // Legacy placeholders stay indexed until rebuild; FTS deletes can overflow last_insert_rowid at commit.
    recreate_message_search_triggers(conn).map_err(|error| error.to_string())
}
