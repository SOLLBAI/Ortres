//! The database connection ortresd reads with, by the rules in SOLLBAI/Ortres#1021.

use ortres_db::Database;
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::Mutex;

pub struct Store {
    path: PathBuf,
    migration_head: i64,
    open: Mutex<Option<Database>>,
}

impl Store {
    pub fn new(path: PathBuf, migration_head: i64) -> Self {
        Self {
            path,
            migration_head,
            open: Mutex::new(None),
        }
    }

    /// Runs `read` on the connection, opening it on first use. Node may print its
    /// listen line before its migrations finish, so a refused open is retried on
    /// the next call. `None` means Node answers.
    pub fn read<T>(&self, read: impl FnOnce(&Connection) -> Option<T>) -> Option<T> {
        let mut open = self.open.lock().ok()?;
        if open.is_none() {
            *open = Database::open(&self.path, self.migration_head).ok();
        }
        read(open.as_ref()?.connection())
    }
}
