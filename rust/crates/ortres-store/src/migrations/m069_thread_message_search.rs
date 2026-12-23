#![allow(dead_code)]

//! Port of `apps/server/src/persistence/Migrations/069_ThreadMessageSearch.ts`, with the trigger
//! functions of `orchestration-v2/messageSearchIndex.ts` that 074 and 103 share, and
//! `rebuildMessageSearch`.

use rusqlite::{Connection, Error};

use crate::thread_search::{folded_message_search_text, indexed_message_condition};

/// Trigrams match 3+ character substrings without a scan, ignoring case and accents.
/// Generated user-role notices would flood results and appear as "You".
/// VACUUM can change rowids, so `t3 doctor` must rebuild this contentless index afterward.
/// Index only finished messages, folding apostrophes as queries do; scan if the index is missing.
pub(super) fn run(conn: &Connection) -> Result<(), String> {
    steps(conn).map_err(|error| error.to_string())
}

fn steps(conn: &Connection) -> rusqlite::Result<()> {
    let created = conn.execute_batch(
        "
    CREATE VIRTUAL TABLE orchestration_v2_message_search USING fts5(
      text,
      content = '',
      contentless_delete = 1,
      tokenize = 'trigram remove_diacritics 1'
    )
  ",
    );
    match created {
        Err(error) if lacks_fts5_options(&error) => return Ok(()),
        created => created?,
    }
    create_message_search_triggers(conn)?;
    conn.execute_batch(&format!(
        "
    INSERT INTO orchestration_v2_message_search (rowid, text)
    SELECT messages.rowid, {}
    FROM orchestration_v2_projection_messages AS messages
    WHERE {}
      AND json_extract(messages.payload_json, '$.text') IS NOT NULL
  ",
        indexed_message_text("messages"),
        message_condition("messages"),
    ))
}

// Older system SQLite builds may lack these FTS5 options; search can scan messages instead.
// Only SQLITE_ERROR signals unsupported options. Disk and I/O failures must fail the migration
// so the next startup retries creating the index.
fn lacks_fts5_options(error: &Error) -> bool {
    const SQLITE_ERROR: i32 = 1;
    match error {
        Error::SqliteFailure(error, _) | Error::SqlInputError { error, .. } => {
            error.extended_code.get() == SQLITE_ERROR
        }
        _ => false,
    }
}

// The line breaks around the condition are in the text that Node stores in `sqlite_master`.
fn message_condition(row: &str) -> String {
    format!("\n  {}\n", indexed_message_condition(row))
}

/// `indexedMessageText`: a message's stored text with apostrophes folded.
fn indexed_message_text(row: &str) -> String {
    format!(
        "replace(replace(json_extract({row}.payload_json, '$.text'), '\u{2019}', ''''), '\u{2018}', '''')"
    )
}

fn has_message_search(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'orchestration_v2_message_search')",
        [],
        |row| row.get(0),
    )
}

/// `indexedText`. Migrations 69 and 74 run before `search_text` exists, so their triggers index the
/// stored text.
fn message_search_text(conn: &Connection) -> rusqlite::Result<fn(&str) -> String> {
    let readable =
        conn.column_exists(None, "orchestration_v2_projection_messages", "search_text")?;
    Ok(if readable {
        folded_message_search_text
    } else {
        indexed_message_text
    })
}

/// `createMessageSearchTriggers`
fn create_message_search_triggers(conn: &Connection) -> rusqlite::Result<()> {
    let text = message_search_text(conn)?;
    let (old_text, new_text) = (text("old"), text("new"));
    let condition = message_condition("new");
    conn.execute_batch(&format!(
        "
      CREATE TRIGGER orchestration_v2_message_search_insert
      AFTER INSERT ON orchestration_v2_projection_messages
      WHEN {condition}
      BEGIN
        INSERT INTO orchestration_v2_message_search (rowid, text)
        SELECT new.rowid, {new_text}
        WHERE json_extract(new.payload_json, '$.text') IS NOT NULL;
      END
    "
    ))?;
    // Streaming deltas rewrite the row many times a second; skip them until the message settles.
    // Upserts rewrite every column, so re-index only when what the index stores changed. Deleting
    // a rowid the index never held is a no-op.
    conn.execute_batch(&format!(
        "
      CREATE TRIGGER orchestration_v2_message_search_update
      AFTER UPDATE ON orchestration_v2_projection_messages
      WHEN (old.streaming = 0 OR new.streaming = 0)
        AND (
          old.streaming IS NOT new.streaming
          OR old.role IS NOT new.role
          OR {old_text} IS NOT {new_text}
          OR json_extract(old.payload_json, '$.createdBy')
            IS NOT json_extract(new.payload_json, '$.createdBy')
        )
      BEGIN
        DELETE FROM orchestration_v2_message_search WHERE rowid = old.rowid AND old.streaming = 0;
        INSERT INTO orchestration_v2_message_search (rowid, text)
        SELECT new.rowid, {new_text}
        WHERE {condition}
          AND json_extract(new.payload_json, '$.text') IS NOT NULL;
      END
    "
    ))?;
    conn.execute_batch(
        "
      CREATE TRIGGER orchestration_v2_message_search_delete
      AFTER DELETE ON orchestration_v2_projection_messages
      WHEN old.streaming = 0
      BEGIN
        DELETE FROM orchestration_v2_message_search WHERE rowid = old.rowid;
      END
    ",
    )
}

/// `recreateMessageSearchTriggers`: replaces the search triggers with their current definition,
/// where the index exists.
pub(super) fn recreate_message_search_triggers(conn: &Connection) -> rusqlite::Result<()> {
    if !has_message_search(conn)? {
        return Ok(());
    }
    conn.execute_batch("DROP TRIGGER orchestration_v2_message_search_insert")?;
    conn.execute_batch("DROP TRIGGER orchestration_v2_message_search_update")?;
    conn.execute_batch("DROP TRIGGER orchestration_v2_message_search_delete")?;
    create_message_search_triggers(conn)
}

/// `rebuildMessageSearch`: refills the search index from the messages table. The index is keyed by
/// message rowid, so anything that may renumber or copy rows (VACUUM, a dev database copy) rebuilds
/// it instead of trusting it.
pub(super) fn rebuild_message_search(conn: &Connection) -> rusqlite::Result<()> {
    if !has_message_search(conn)? {
        return Ok(());
    }
    let text = message_search_text(conn)?;
    // One transaction: an interrupt between clear and refill would leave an empty index that
    // nothing repairs, since search only checks the table exists.
    let transaction = conn.unchecked_transaction()?;
    transaction.execute_batch(
        "INSERT INTO orchestration_v2_message_search (orchestration_v2_message_search)
        VALUES ('delete-all')",
    )?;
    transaction.execute_batch(&format!(
        "INSERT INTO orchestration_v2_message_search (rowid, text)
        SELECT messages.rowid, {}
        FROM orchestration_v2_projection_messages AS messages
        WHERE {}
          AND json_extract(messages.payload_json, '$.text') IS NOT NULL",
        text("messages"),
        message_condition("messages"),
    ))?;
    transaction.commit()
}
