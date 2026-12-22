#![allow(dead_code)]

//! The writer half of `packages/shared/src/nodeSqliteClient.ts`: one connection, one transaction at
//! a time. A statement outside the open transaction waits for it, so none can join it.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::Connection;

tokio::task_local! {
    /// How many transactions the current task has open, one inside another. Tasks a transaction
    /// spawns do not inherit it: they wait for the transaction, so it must not wait for them.
    static TRANSACTION_DEPTH: u32;
}

/// Milliseconds since the epoch, as `DateTime.now` reads them.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone)]
pub struct SqlClient {
    connection: Arc<Mutex<Connection>>,
    permit: Arc<tokio::sync::Mutex<()>>,
}

fn lock(connection: &Mutex<Connection>) -> MutexGuard<'_, Connection> {
    connection
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Rolls back unless it commits, also when the future that owns it is dropped.
struct OpenTransaction<'a> {
    connection: &'a Mutex<Connection>,
    depth: u32,
    open: bool,
}

impl<'a> OpenTransaction<'a> {
    fn begin(connection: &'a Mutex<Connection>, depth: u32) -> rusqlite::Result<Self> {
        // IMMEDIATE avoids read-then-write SQLITE_BUSY_SNAPSHOT, which busy_timeout cannot resolve.
        let begin = match depth {
            0 => "BEGIN IMMEDIATE".to_owned(),
            depth => format!("SAVEPOINT ortres_sql_{depth}"),
        };
        lock(connection).execute_batch(&begin)?;
        Ok(Self {
            connection,
            depth,
            open: true,
        })
    }

    fn commit(mut self) -> rusqlite::Result<()> {
        let commit = match self.depth {
            0 => "COMMIT".to_owned(),
            depth => format!("RELEASE ortres_sql_{depth}"),
        };
        lock(self.connection).execute_batch(&commit)?;
        self.open = false;
        Ok(())
    }
}

impl Drop for OpenTransaction<'_> {
    fn drop(&mut self) {
        if !self.open {
            return;
        }
        let rollback = match self.depth {
            0 => "ROLLBACK".to_owned(),
            depth => format!("ROLLBACK TO ortres_sql_{depth}; RELEASE ortres_sql_{depth}"),
        };
        if let Err(error) = lock(self.connection).execute_batch(&rollback) {
            // SQLite rolls back by itself after some failures, such as a full disk.
            tracing::debug!(%error, "Failed to roll back a transaction");
        }
    }
}

impl SqlClient {
    /// Takes over `connection`: every use of it must go through this client, or happen inside one
    /// of its transactions.
    pub fn new(connection: Connection) -> Self {
        Self {
            connection: Arc::new(Mutex::new(connection)),
            permit: Arc::default(),
        }
    }

    /// The connection, for code that runs inside a transaction of this client.
    pub fn connection(&self) -> Arc<Mutex<Connection>> {
        Arc::clone(&self.connection)
    }

    /// `sql.transactionService` is present.
    pub fn in_transaction() -> bool {
        TRANSACTION_DEPTH.try_with(|_| ()).is_ok()
    }

    /// Runs statements in the open transaction, or on their own once no transaction is open.
    pub async fn run<T>(&self, statements: impl FnOnce(&Connection) -> T) -> T {
        let _permit = if Self::in_transaction() {
            None
        } else {
            Some(self.permit.lock().await)
        };
        statements(&lock(&self.connection))
    }

    /// `sql.withTransaction`. A transaction inside another is a savepoint of it.
    pub async fn with_transaction<T, E: From<rusqlite::Error>>(
        &self,
        transaction: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        self.with_transaction_then(transaction, std::future::ready)
            .await
    }

    /// Runs `committed` after the commit and before any other transaction can begin, so what
    /// writers announce arrives in commit order. It gives the result back, and must not run SQL.
    pub async fn with_transaction_then<T, E: From<rusqlite::Error>, Committed>(
        &self,
        transaction: impl Future<Output = Result<T, E>>,
        committed: impl FnOnce(T) -> Committed,
    ) -> Result<T, E>
    where
        Committed: Future<Output = T>,
    {
        let depth = TRANSACTION_DEPTH.try_with(|depth| *depth).unwrap_or(0);
        let _permit = if depth == 0 {
            Some(self.permit.lock().await)
        } else {
            None
        };
        let open = OpenTransaction::begin(&self.connection, depth)?;
        let result = TRANSACTION_DEPTH.scope(depth + 1, transaction).await?;
        open.commit()?;
        Ok(committed(result).await)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn client() -> SqlClient {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch("CREATE TABLE written (value TEXT)")
            .unwrap();
        SqlClient::new(connection)
    }

    async fn write(client: &SqlClient, value: &str) {
        client
            .run(|connection| connection.execute("INSERT INTO written VALUES (?1)", [value]))
            .await
            .unwrap();
    }

    async fn written(client: &SqlClient) -> Vec<String> {
        client
            .run(|connection| {
                connection
                    .prepare("SELECT value FROM written ORDER BY rowid")?
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_failed_inner_transaction_undoes_only_its_own_writes() {
        let client = client();
        client
            .with_transaction(async {
                write(&client, "outer").await;
                let inner: Result<(), rusqlite::Error> = client
                    .with_transaction(async {
                        write(&client, "inner").await;
                        Err(rusqlite::Error::InvalidQuery)
                    })
                    .await;
                assert!(inner.is_err());
                write(&client, "after").await;
                Ok::<_, rusqlite::Error>(())
            })
            .await
            .unwrap();
        assert_eq!(written(&client).await, ["outer", "after"]);
    }

    #[tokio::test]
    async fn a_dropped_transaction_rolls_back_and_lets_the_next_one_in() {
        let client = client();
        let mut dropped = Box::pin(client.with_transaction(async {
            write(&client, "dropped").await;
            std::future::pending::<Result<(), rusqlite::Error>>().await
        }));
        assert!(futures::poll!(dropped.as_mut()).is_pending());
        let mut waiting = Box::pin(write(&client, "waiting"));
        assert!(futures::poll!(waiting.as_mut()).is_pending());
        drop(dropped);
        waiting.await;
        assert_eq!(written(&client).await, ["waiting"]);
    }
}
