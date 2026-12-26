//! The database connection ortresd reads with, by the rules in SOLLBAI/Ortres#1021.

use ortres_db::Database;
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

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

    pub fn attachments_dir(&self) -> Option<PathBuf> {
        Some(self.path.parent()?.join("attachments"))
    }

    /// A connection of its own, for a long read that must not hold the shared one. `None`
    /// while Node's migrations have not reached the expected head.
    pub fn open_separate(&self) -> Option<Database> {
        Database::open(&self.path, self.migration_head).ok()
    }

    /// Runs `read` on the connection, opening it on first use. Node may print its
    /// listen line before its migrations finish, so a refused open is retried on
    /// the next call. `None` means Node answers.
    pub fn read<T>(&self, read: impl FnOnce(&Connection) -> Option<T>) -> Option<T> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if open.is_none() {
            *open = Database::open(&self.path, self.migration_head).ok();
        }
        read(open.as_ref()?.connection())
    }
}
