//! SQLite persistence for session history, so `session/load` can resume.
//! One connection in WAL mode shared by all sessions; calls run on the
//! blocking pool.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, params};

use crate::llm::Message;

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Debug, Clone)]
pub struct SessionRow {
    pub cwd: String,
    pub messages: Vec<Message>,
}

impl Store {
    pub fn open(path: &Path) -> anyhow::Result<Store> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> anyhow::Result<Store> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Store> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;
             PRAGMA cache_size=-2048;
             CREATE TABLE IF NOT EXISTS sessions (
               id TEXT PRIMARY KEY,
               cwd TEXT NOT NULL,
               created_at INTEGER NOT NULL DEFAULT (unixepoch()),
               updated_at INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS messages (
               session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
               seq INTEGER NOT NULL,
               body TEXT NOT NULL,
               PRIMARY KEY (session_id, seq)
             ) WITHOUT ROWID;",
        )?;
        Ok(Store {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    async fn with<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let conn = self.conn.clone();
        Ok(tokio::task::spawn_blocking(move || {
            let mut c = conn.lock().unwrap_or_else(|p| p.into_inner());
            f(&mut c)
        })
        .await??)
    }

    pub async fn create_session(&self, id: String, cwd: String) -> anyhow::Result<()> {
        self.with(move |c| {
            c.execute(
                "INSERT INTO sessions (id, cwd) VALUES (?1, ?2)
                 ON CONFLICT(id) DO UPDATE SET cwd = excluded.cwd, updated_at = unixepoch()",
                params![id, cwd],
            )
            .map(|_| ())
        })
        .await
    }

    /// Append messages starting at sequence number `first_seq`.
    pub async fn append(
        &self,
        id: String,
        first_seq: usize,
        msgs: Vec<Message>,
    ) -> anyhow::Result<()> {
        if msgs.is_empty() {
            return Ok(());
        }
        let bodies: Vec<String> = msgs
            .iter()
            .map(|m| serde_json::to_string(m).unwrap_or_default())
            .collect();
        self.with(move |c| {
            let tx = c.transaction()?;
            {
                let mut st = tx.prepare_cached(
                    "INSERT OR REPLACE INTO messages (session_id, seq, body) VALUES (?1, ?2, ?3)",
                )?;
                for (i, b) in bodies.iter().enumerate() {
                    st.execute(params![id, (first_seq + i) as i64, b])?;
                }
            }
            tx.execute(
                "UPDATE sessions SET updated_at = unixepoch() WHERE id = ?1",
                params![id],
            )?;
            tx.commit()
        })
        .await
    }

    /// Replace the whole history (after compaction).
    pub async fn replace_all(&self, id: String, msgs: Vec<Message>) -> anyhow::Result<()> {
        let bodies: Vec<String> = msgs
            .iter()
            .map(|m| serde_json::to_string(m).unwrap_or_default())
            .collect();
        self.with(move |c| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM messages WHERE session_id = ?1", params![id])?;
            {
                let mut st = tx.prepare_cached(
                    "INSERT INTO messages (session_id, seq, body) VALUES (?1, ?2, ?3)",
                )?;
                for (i, b) in bodies.iter().enumerate() {
                    st.execute(params![id, i as i64, b])?;
                }
            }
            tx.commit()
        })
        .await
    }

    pub async fn load(&self, id: String) -> anyhow::Result<Option<SessionRow>> {
        self.with(move |c| {
            let cwd: Option<String> = c
                .query_row("SELECT cwd FROM sessions WHERE id = ?1", params![id], |r| {
                    r.get(0)
                })
                .optional()?;
            let Some(cwd) = cwd else { return Ok(None) };
            let mut st =
                c.prepare_cached("SELECT body FROM messages WHERE session_id = ?1 ORDER BY seq")?;
            let messages = st
                .query_map(params![id], |r| r.get::<_, String>(0))?
                .filter_map(|b| b.ok().and_then(|b| serde_json::from_str(&b).ok()))
                .collect();
            Ok(Some(SessionRow { cwd, messages }))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn roundtrip_and_replace() {
        let s = Store::open_in_memory().unwrap();
        s.create_session("a".into(), "/w".into()).await.unwrap();
        s.append(
            "a".into(),
            0,
            vec![Message::user("1"), Message::assistant("2", vec![])],
        )
        .await
        .unwrap();
        s.append("a".into(), 2, vec![Message::user("3")])
            .await
            .unwrap();
        let row = s.load("a".into()).await.unwrap().unwrap();
        assert_eq!(row.cwd, "/w");
        assert_eq!(row.messages.len(), 3);
        s.replace_all("a".into(), vec![Message::user("summary")])
            .await
            .unwrap();
        assert_eq!(
            s.load("a".into()).await.unwrap().unwrap().messages,
            vec![Message::user("summary")]
        );
        assert!(s.load("missing".into()).await.unwrap().is_none());
    }
}
