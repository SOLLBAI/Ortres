use rusqlite::Connection;

use super::sql_steps::execute;

pub fn run(conn: &Connection) -> Result<(), String> {
    execute(
        conn,
        r"
    CREATE TABLE IF NOT EXISTS pull_request_review_guides (
      host TEXT NOT NULL,
      repository TEXT NOT NULL,
      number INTEGER NOT NULL,
      guide_json TEXT NOT NULL,
      PRIMARY KEY (host, repository, number)
    ) WITHOUT ROWID
  ",
    )?;
    Ok(())
}
