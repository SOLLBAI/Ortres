#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/103_ProjectionMessageSearchText.ts`.

use rusqlite::{Connection, params};

use super::m069_thread_message_search::recreate_message_search_triggers;
use crate::message_search_index::readable_search_text;

const PAGE_SIZE: usize = 500;

pub(super) fn run(conn: &Connection) -> Result<(), String> {
    steps(conn).map_err(|error| error.to_string())
}

fn steps(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "ALTER TABLE orchestration_v2_projection_messages ADD COLUMN search_text TEXT",
    )?;

    // Migration 74's triggers index the stored text, where a quote's words are
    // percent-encoded. Recreated now that search_text exists, they index it, and
    // the backfill below re-indexes every message that reads differently.
    recreate_message_search_triggers(conn)?;

    // Only messages holding a citation link read differently. The raw check
    // first skips parsing the JSON of every other message.
    let mut read_page = conn.prepare(
        "
      SELECT message_id, json_extract(payload_json, '$.text') AS text
      FROM orchestration_v2_projection_messages
      WHERE message_id > ?1
        AND payload_json LIKE '%t3-citation://%'
        AND json_type(payload_json, '$.text') = 'text'
      ORDER BY message_id
      LIMIT ?2
    ",
    )?;
    let mut write = conn.prepare(
        "
        UPDATE orchestration_v2_projection_messages
        SET search_text = ?1
        WHERE message_id = ?2
      ",
    )?;
    let mut after_message_id = String::new();
    loop {
        let rows = read_page
            .query_map(params![after_message_id, PAGE_SIZE as i64], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<Vec<(String, String)>>>()?;
        for (message_id, text) in &rows {
            if let Some(search_text) = readable_search_text(text) {
                write.execute(params![search_text, message_id])?;
            }
        }
        let full = rows.len() == PAGE_SIZE;
        match rows.into_iter().next_back() {
            Some((message_id, _)) if full => after_message_id = message_id,
            _ => return Ok(()),
        }
    }
}
