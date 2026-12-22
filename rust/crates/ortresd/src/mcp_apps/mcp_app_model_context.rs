#![allow(dead_code)]
//! Port of `apps/server/src/mcpApps/McpAppModelContext.ts`.

use std::fmt;

use ortres_shared::js_text::js_trim;
use rusqlite::{Connection, params};

pub const MCP_APP_MODEL_CONTEXT_MAX_BYTES: usize = 16 * 1024;

#[derive(Debug)]
pub struct McpAppModelContextError {
    pub cause: rusqlite::Error,
}

impl fmt::Display for McpAppModelContextError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("McpAppModelContextError")
    }
}

impl std::error::Error for McpAppModelContextError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

impl From<rusqlite::Error> for McpAppModelContextError {
    fn from(cause: rusqlite::Error) -> Self {
        Self { cause }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpAppModelContextEntry {
    pub item_id: String,
    pub server: String,
    pub tool: String,
    pub text: String,
}

/// The input of `set`.
#[derive(Debug, Clone, Copy)]
pub struct McpAppModelContextInput<'a> {
    pub thread_id: &'a str,
    pub item_id: &'a str,
    pub server: &'a str,
    pub tool: &'a str,
    pub text: &'a str,
}

/// `McpAppModelContext`.
pub trait McpAppModelContext {
    /// Empty text removes the app's context.
    fn set(&self, input: McpAppModelContextInput<'_>) -> Result<(), McpAppModelContextError>;

    fn for_thread(
        &self,
        thread_id: &str,
    ) -> Result<Vec<McpAppModelContextEntry>, McpAppModelContextError>;
}

/// One note as a provider receives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderModelContext {
    pub key: String,
    pub text: String,
}

/// `forProvider`: the thread's notes as a provider turn or steer sends them; a failed read sends
/// none.
pub fn for_provider(
    model_context: &dyn McpAppModelContext,
    thread_id: &str,
) -> Vec<ProviderModelContext> {
    let entries = model_context.for_thread(thread_id).unwrap_or_else(|error| {
        tracing::warn!(cause = ?error, "Failed to read MCP app model context.");
        Vec::new()
    });
    entries
        .into_iter()
        .map(|entry| ProviderModelContext {
            // The item id alone is unique and needs no escaping; server and
            // tool names are free text that would break the tag Codex wraps
            // the context in.
            key: format!("mcp_app_{}", key_of(&entry.item_id)),
            text: entry.text,
        })
        .collect()
}

/// `itemId.replace(/[^\w.-]/g, "_")`, which counts UTF-16 units.
fn key_of(item_id: &str) -> String {
    let mut key = String::with_capacity(item_id.len());
    for character in item_id.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-') {
            key.push(character);
        } else {
            key.extend(std::iter::repeat_n('_', character.len_utf16()));
        }
    }
    key
}

/// `layer`.
pub struct Layer<'a> {
    sql: &'a Connection,
}

pub fn layer(sql: &Connection) -> Layer<'_> {
    Layer { sql }
}

fn now_iso() -> String {
    let now = jiff::Timestamp::now();
    now.strftime("%Y-%m-%dT%H:%M:%S.%3fZ").to_string()
}

impl McpAppModelContext for Layer<'_> {
    fn set(&self, input: McpAppModelContextInput<'_>) -> Result<(), McpAppModelContextError> {
        if js_trim(input.text).is_empty() {
            self.sql.execute(
                "DELETE FROM mcp_app_model_context
                 WHERE thread_id = ?1 AND item_id = ?2",
                [input.thread_id, input.item_id],
            )?;
            return Ok(());
        }
        self.sql.execute(
            "INSERT INTO mcp_app_model_context (thread_id, item_id, server, tool, text, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(thread_id, item_id) DO UPDATE SET text = excluded.text, updated_at = excluded.updated_at",
            params![
                input.thread_id,
                input.item_id,
                input.server,
                input.tool,
                input.text,
                now_iso()
            ],
        )?;
        Ok(())
    }

    fn for_thread(
        &self,
        thread_id: &str,
    ) -> Result<Vec<McpAppModelContextEntry>, McpAppModelContextError> {
        // Match by id across fork lineage; later source rollbacks leave the fork's copy intact,
        // while a started non-scheduled /clear (freshContext) run on this thread clears older notes.
        let mut statement = self.sql.prepare_cached(
            "WITH boundary AS (
               SELECT COALESCE(MAX(b.ordinal), 0) AS min_ordinal
               FROM orchestration_v2_projection_runs AS b
               WHERE b.thread_id = ?1
                 AND json_extract(b.payload_json, '$.freshContext') = 1
                 AND b.status <> 'queued'
                 AND NOT (
                   b.status = 'cancelled'
                   AND json_extract(b.payload_json, '$.startedAt') IS NULL
                   AND json_extract(b.payload_json, '$.restartContinuationOfRunId') IS NULL
                 )
                 -- Mirrors isScheduledFreshRun: the run's first prompt, else its userMessageId's row.
                 AND (
                   SELECT json_extract(ti.payload_json, '$.scheduledTaskId')
                   FROM orchestration_v2_projection_turn_items AS ti
                   WHERE ti.thread_id = b.thread_id
                     AND ti.type = 'user_message'
                     AND (
                       ti.run_id = b.run_id
                       OR json_extract(ti.payload_json, '$.messageId') = json_extract(b.payload_json, '$.userMessageId')
                     )
                   ORDER BY ti.run_id = b.run_id DESC, ti.ordinal
                   LIMIT 1
                 ) IS NULL
             )
             SELECT context.item_id AS \"itemId\", context.server, context.tool, context.text
             FROM mcp_app_model_context AS context
             CROSS JOIN boundary
             JOIN orchestration_v2_projection_turn_items AS item
               ON item.turn_item_id = context.item_id
             LEFT JOIN orchestration_v2_projection_runs AS run
               ON run.run_id = item.run_id
             WHERE context.thread_id = ?1
               AND (
                 run.status IS NULL
                 OR run.status <> 'rolled_back'
                 OR run.thread_id <> context.thread_id
               )
               AND (
                 boundary.min_ordinal = 0
                 OR (run.thread_id = context.thread_id AND run.ordinal >= boundary.min_ordinal)
               )
             ORDER BY context.updated_at, context.item_id",
        )?;
        let entries = statement.query_map([thread_id], |row| {
            Ok(McpAppModelContextEntry {
                item_id: row.get(0)?,
                server: row.get(1)?,
                tool: row.get(2)?,
                text: row.get(3)?,
            })
        })?;
        Ok(entries.collect::<Result<_, _>>()?)
    }
}

/// `layerEmpty`.
pub struct LayerEmpty;

impl McpAppModelContext for LayerEmpty {
    fn set(&self, _: McpAppModelContextInput<'_>) -> Result<(), McpAppModelContextError> {
        Ok(())
    }

    fn for_thread(&self, _: &str) -> Result<Vec<McpAppModelContextEntry>, McpAppModelContextError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const THREAD: &str = "thread-context";
    const FORK: &str = "thread-context-fork";

    /// The columns the queries read, from the server's migrations.
    fn database() -> Connection {
        let sql = Connection::open_in_memory().unwrap();
        sql.execute_batch(
            "CREATE TABLE orchestration_v2_projection_runs (
               run_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, ordinal INTEGER NOT NULL,
               status TEXT NOT NULL, payload_json TEXT NOT NULL);
             CREATE TABLE orchestration_v2_projection_turn_items (
               turn_item_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, run_id TEXT,
               ordinal INTEGER NOT NULL, type TEXT NOT NULL, payload_json TEXT NOT NULL);
             CREATE TABLE mcp_app_model_context (
               thread_id TEXT NOT NULL, item_id TEXT NOT NULL, server TEXT NOT NULL,
               tool TEXT NOT NULL, text TEXT NOT NULL, updated_at TEXT NOT NULL,
               PRIMARY KEY (thread_id, item_id));",
        )
        .unwrap();
        sql
    }

    fn set(store: &Layer<'_>, thread_id: &str, item_id: &str, text: &str) {
        let input = McpAppModelContextInput {
            thread_id,
            item_id,
            server: "todos",
            tool: "list_todos",
            text,
        };
        store.set(input).unwrap();
        // Notes saved in the same millisecond sort by item id; the tests expect save order.
        let order: i64 = store
            .sql
            .query_row("SELECT count(*) FROM mcp_app_model_context", [], |row| {
                row.get(0)
            })
            .unwrap();
        store
            .sql
            .execute(
                "UPDATE mcp_app_model_context SET updated_at = ?1 WHERE thread_id = ?2 AND item_id = ?3",
                params![format!("{order:04}"), thread_id, item_id],
            )
            .unwrap();
    }

    fn texts(store: &Layer<'_>, thread_id: &str) -> Vec<String> {
        let entries = store.for_thread(thread_id).unwrap();
        entries.into_iter().map(|entry| entry.text).collect()
    }

    #[test]
    fn sends_only_apps_still_in_the_threads_history_including_a_forks() {
        let sql = database();
        sql.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs VALUES
               ('run-a', 'thread-context', 5, 'completed', '{}'),
               ('run-bb', 'thread-context', 6, 'rolled_back', '{}');
             INSERT INTO orchestration_v2_projection_turn_items VALUES
               ('item-kept', 'thread-context', 'run-a', 0, 'dynamic_tool', '{}'),
               ('item-rolled-back', 'thread-context', 'run-bb', 0, 'dynamic_tool', '{}');",
        )
        .unwrap();
        let store = layer(&sql);
        set(&store, THREAD, "item-kept", "kept");
        set(&store, THREAD, "item-rolled-back", "from a rolled-back run");
        set(&store, THREAD, "item-deleted", "from an item that is gone");

        set(&store, FORK, "item-kept", "from the fork");
        set(
            &store,
            FORK,
            "item-rolled-back",
            "inherited before the rollback",
        );

        assert_eq!(texts(&store, THREAD), ["kept"]);
        assert_eq!(
            texts(&store, FORK),
            ["from the fork", "inherited before the rollback"]
        );

        set(&store, THREAD, "item-kept", "");
        assert_eq!(texts(&store, THREAD), Vec::<String>::new());
    }

    #[test]
    fn drops_pre_clear_notes_but_not_for_a_restarted_scheduled_fresh_run() {
        let sql = database();
        sql.execute_batch(
            r#"INSERT INTO orchestration_v2_projection_runs VALUES
                 ('run-before-clear', 'cleared', 1, 'completed', '{"startedAt":"2026-01-01"}'),
                 ('run-clear', 'cleared', 2, 'completed', '{"freshContext":true,"startedAt":"2026-01-02","userMessageId":"msg-clear"}'),
                 ('run-after-clear', 'cleared', 3, 'completed', '{"startedAt":"2026-01-03"}'),
                 ('run-scheduled-fresh', 'cleared', 4, 'completed', '{"freshContext":true,"startedAt":"2026-01-04","userMessageId":"msg-restart"}');
               INSERT INTO orchestration_v2_projection_turn_items VALUES
                 ('item-before-clear', 'cleared', 'run-before-clear', 1, 'dynamic_tool', '{}'),
                 ('item-after-clear', 'cleared', 'run-after-clear', 2, 'dynamic_tool', '{}'),
                 ('item-scheduled-prompt', 'cleared', 'run-scheduled-fresh', 3, 'user_message', '{"messageId":"msg-scheduled","scheduledTaskId":"sched-1"}'),
                 ('item-restart-prompt', 'cleared', 'run-scheduled-fresh', 4, 'user_message', '{"messageId":"msg-restart"}');"#,
        )
        .unwrap();
        let store = layer(&sql);
        set(
            &store,
            "cleared",
            "item-before-clear",
            "stale pre-clear note",
        );
        set(
            &store,
            "cleared",
            "item-after-clear",
            "fresh post-clear note",
        );
        assert_eq!(texts(&store, "cleared"), ["fresh post-clear note"]);
    }

    #[test]
    fn a_provider_gets_safe_keys_and_nothing_after_a_failed_read() {
        struct One;
        impl McpAppModelContext for One {
            fn set(&self, _: McpAppModelContextInput<'_>) -> Result<(), McpAppModelContextError> {
                Ok(())
            }
            fn for_thread(
                &self,
                _: &str,
            ) -> Result<Vec<McpAppModelContextEntry>, McpAppModelContextError> {
                Ok(vec![McpAppModelContextEntry {
                    item_id: "item:1/é🚀_a.b-c".to_owned(),
                    server: "s".to_owned(),
                    tool: "t".to_owned(),
                    text: "note".to_owned(),
                }])
            }
        }
        assert_eq!(
            for_provider(&One, "thread"),
            [ProviderModelContext {
                key: "mcp_app_item_1_____a.b-c".to_owned(),
                text: "note".to_owned(),
            }]
        );
        let without_tables = Connection::open_in_memory().unwrap();
        assert_eq!(for_provider(&layer(&without_tables), "thread"), []);
        assert_eq!(for_provider(&LayerEmpty, "thread"), []);
    }

    #[test]
    fn saves_the_time_as_an_iso_string() {
        let now = now_iso();
        assert_eq!(now.len(), "2026-01-01T00:00:00.000Z".len());
        assert!(now.ends_with('Z'));
    }
}
