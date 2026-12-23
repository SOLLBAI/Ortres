use rusqlite::Connection;

use super::sql_steps::{execute, has_column};

pub fn run(conn: &Connection) -> Result<(), String> {
    if !has_column(conn, "projection_thread_messages", "context_json")? {
        execute(
            conn,
            r"
      ALTER TABLE projection_thread_messages
      ADD COLUMN context_json TEXT
    ",
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::fixture_001_065::{database_at, migrate_to, rows};
    use pretty_assertions::assert_eq;

    #[test]
    fn accepts_context_added_by_an_earlier_development_migration() {
        let conn = database_at(50);
        conn.execute_batch(
            r"
        ALTER TABLE projection_thread_messages
        ADD COLUMN context_json TEXT
      ",
        )
        .unwrap();
        migrate_to(&conn, 51);
        let columns = rows(
            &conn,
            r"
        PRAGMA table_info(projection_thread_messages)
      ",
        );
        let context = columns
            .iter()
            .find(|column| column["name"] == "context_json")
            .unwrap();
        assert_eq!(context["notnull"], 0);
        assert_eq!(
            rows(
                &conn,
                r"
        SELECT migration_id
        FROM effect_sql_migrations
        WHERE migration_id = 51
      "
            )
            .len(),
            1
        );
    }
}
