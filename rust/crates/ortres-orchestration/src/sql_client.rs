#![allow(dead_code)]

//! `packages/shared/src/nodeSqliteClient.ts` over rusqlite: one connection that writes, one
//! transaction at a time, and optionally one that only reads. A statement of the writer outside the
//! open transaction waits for it, so none can join it.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::BoxFuture;
use rusqlite::{Connection, MAIN_DB};

tokio::task_local! {
    static TRANSACTION: Arc<TransactionScope>;
}

struct TransactionScope {
    parent: Option<Arc<Self>>,
    permit: Arc<tokio::sync::Mutex<()>>,
    depth: u32,
    publications: Mutex<Vec<BoxFuture<'static, ()>>>,
}

/// Milliseconds since the epoch, as `DateTime.now` reads them.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone)]
pub struct SqlClient {
    connection: Arc<Mutex<Connection>>,
    permit: Arc<tokio::sync::Mutex<()>>,
    reader: Option<Arc<Mutex<Connection>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A connection that can write would let a read change the database, and without WAL a reader's
/// shared lock blocks the writer's commits.
fn is_wal_reader(connection: &Connection) -> rusqlite::Result<bool> {
    let mode: String = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    Ok(connection.is_readonly(MAIN_DB)? && mode.eq_ignore_ascii_case("wal"))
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
            reader: None,
        }
    }

    /// Sends [`Self::read`] to `reader`, a read-only connection to the same database. When it
    /// cannot serve as one, reads stay on the writer.
    #[must_use]
    pub fn with_reader(mut self, reader: Connection) -> Self {
        match is_wal_reader(&reader) {
            Ok(true) => self.reader = Some(Arc::new(Mutex::new(reader))),
            Ok(false) => tracing::warn!("SQLite reader unavailable; reads use the writer"),
            Err(error) => {
                tracing::warn!(%error, "SQLite reader unavailable; reads use the writer");
            }
        }
        self
    }

    /// The connection, for code that runs inside a transaction of this client.
    pub fn connection(&self) -> Arc<Mutex<Connection>> {
        Arc::clone(&self.connection)
    }

    pub fn shares_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.permit, &other.permit)
    }

    fn transaction_in(
        &self,
        mut scope: Option<Arc<TransactionScope>>,
    ) -> Option<Arc<TransactionScope>> {
        while let Some(frame) = scope {
            if Arc::ptr_eq(&self.permit, &frame.permit) {
                return Some(frame);
            }
            scope = frame.parent.clone();
        }
        None
    }

    /// `sql.transactionService` is present for this connection.
    pub fn in_transaction(&self) -> bool {
        self.transaction_in(TRANSACTION.try_with(Arc::clone).ok())
            .is_some()
    }

    /// Runs statements in the open transaction, or on their own once no transaction is open.
    pub async fn run<T>(&self, statements: impl FnOnce(&Connection) -> T) -> T {
        let _permit = if self.in_transaction() {
            None
        } else {
            Some(self.permit.lock().await)
        };
        statements(&lock(&self.connection))
    }

    /// `NodeSqliteClient.readOnly`: does not wait for an open transaction and sees only what is
    /// committed. Inside a transaction it reads there, with the transaction's own changes.
    pub async fn read<T>(&self, statements: impl FnOnce(&Connection) -> T) -> T {
        match &self.reader {
            Some(reader) if !self.in_transaction() => statements(&lock(reader)),
            _ => self.run(statements).await,
        }
    }

    /// `sql.withTransaction`. A transaction inside another is a savepoint of it.
    pub async fn with_transaction<T, E: From<rusqlite::Error>>(
        &self,
        transaction: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        self.with_transaction_then(transaction, |_| None).await
    }

    /// Publishes in commit order, after the outermost transaction on this connection commits.
    /// The publication must not run SQL on this connection.
    pub async fn with_transaction_then<T, E: From<rusqlite::Error>>(
        &self,
        transaction: impl Future<Output = Result<T, E>>,
        committed: impl FnOnce(&T) -> Option<BoxFuture<'static, ()>>,
    ) -> Result<T, E> {
        let parent = TRANSACTION.try_with(Arc::clone).ok();
        let enclosing = self.transaction_in(parent.clone());
        let permit = if enclosing.is_none() {
            Some(self.permit.clone().lock_owned().await)
        } else {
            None
        };
        let depth = enclosing.as_ref().map_or(0, |scope| scope.depth + 1);
        let scope = Arc::new(TransactionScope {
            parent,
            permit: self.permit.clone(),
            depth,
            publications: Mutex::default(),
        });
        let open = OpenTransaction::begin(&self.connection, depth)?;
        let result = TRANSACTION.scope(scope.clone(), transaction).await?;
        open.commit()?;
        let mut publications = std::mem::take(&mut *lock(&scope.publications));
        publications.extend(committed(&result));
        if let Some(enclosing) = enclosing {
            lock(&enclosing.publications).extend(publications);
        } else if !publications.is_empty() {
            // Once COMMIT succeeds, delivery still belongs to the writer if its caller goes away.
            let delivery = tokio::spawn(async move {
                let _permit = permit;
                for publication in publications {
                    publication.await;
                }
            });
            if let Err(error) = delivery.await {
                tracing::error!(%error, "Could not publish committed orchestration changes");
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use super::*;
    use pretty_assertions::assert_eq;
    use rusqlite::OpenFlags;

    /// Holds one database file. Drop it after the clients: Windows keeps open files.
    pub(crate) struct DatabaseFolder(PathBuf);

    impl DatabaseFolder {
        pub(crate) fn new() -> Self {
            let id = ortres_provider::provider_core::server_random_uuid::random_uuid_v4();
            let folder = std::env::temp_dir().join(format!("ortres-sql-client-{id}"));
            std::fs::create_dir(&folder).unwrap();
            Self(folder)
        }

        pub(crate) fn writer(&self) -> Connection {
            Connection::open(self.0.join("state.sqlite")).unwrap()
        }

        pub(crate) fn reader(&self) -> Connection {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            Connection::open_with_flags(self.0.join("state.sqlite"), flags).unwrap()
        }
    }

    impl Drop for DatabaseFolder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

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

    async fn read(client: &SqlClient) -> Vec<String> {
        let read = client.read(|connection| {
            connection
                .prepare("SELECT value FROM written ORDER BY rowid")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()
        });
        read.await.unwrap()
    }

    #[tokio::test]
    async fn reads_pass_an_open_transaction_and_see_only_committed_rows() {
        let folder = DatabaseFolder::new();
        let writer = folder.writer();
        writer.pragma_update(None, "journal_mode", "wal").unwrap();
        writer
            .execute_batch("CREATE TABLE written (value TEXT)")
            .unwrap();
        let client = SqlClient::new(writer).with_reader(folder.reader());
        write(&client, "committed").await;
        let mut open = std::pin::pin!(client.with_transaction(async {
            write(&client, "open").await;
            assert_eq!(read(&client).await, ["committed", "open"]);
            std::future::pending::<Result<(), rusqlite::Error>>().await
        }));
        assert!(futures::poll!(open.as_mut()).is_pending());
        assert_eq!(read(&client).await, ["committed"]);
        let refused = client.read(|connection| connection.execute("DELETE FROM written", []));
        assert!(refused.await.is_err());
    }

    #[tokio::test]
    async fn a_connection_that_can_write_or_has_no_wal_is_no_reader() {
        let folder = DatabaseFolder::new();
        let writer = folder.writer();
        writer
            .execute_batch("CREATE TABLE written (value TEXT)")
            .unwrap();
        let client = SqlClient::new(writer).with_reader(folder.reader());
        assert!(client.reader.is_none());
        write(&client, "one").await;
        assert_eq!(read(&client).await, ["one"]);
        let wal = client.run(|writer| writer.pragma_update(None, "journal_mode", "wal"));
        wal.await.unwrap();
        assert!(client.with_reader(folder.writer()).reader.is_none());
    }

    #[tokio::test]
    async fn a_transaction_does_not_grant_access_to_a_different_connection() {
        let first = client();
        let second = client();
        let mut other = Box::pin(second.with_transaction(async {
            write(&second, "other").await;
            std::future::pending::<Result<(), rusqlite::Error>>().await
        }));
        assert!(futures::poll!(other.as_mut()).is_pending());
        first
            .with_transaction(async {
                let mut blocked = std::pin::pin!(write(&second, "waiting"));
                assert!(futures::poll!(blocked.as_mut()).is_pending());
                write(&first, "first").await;
                Ok::<_, rusqlite::Error>(())
            })
            .await
            .unwrap();
        drop(other);
        assert_eq!(written(&first).await, ["first"]);
        assert!(written(&second).await.is_empty());
    }

    #[tokio::test]
    async fn a_savepoint_publishes_only_after_the_outermost_commit() {
        let client = client();
        let events = Arc::new(Mutex::new(Vec::new()));
        let publish = |event| -> BoxFuture<'static, ()> {
            let events = events.clone();
            Box::pin(async move {
                lock(&events).push(event);
            })
        };
        let failed = client
            .with_transaction(async {
                client
                    .with_transaction_then(async { Ok::<_, rusqlite::Error>(()) }, |_| {
                        Some(publish("discarded"))
                    })
                    .await?;
                Err::<(), _>(rusqlite::Error::InvalidQuery)
            })
            .await;
        assert!(failed.is_err());
        assert!(lock(&events).is_empty());

        client
            .with_transaction_then(
                async {
                    client
                        .with_transaction_then(async { Ok::<_, rusqlite::Error>(()) }, |_| {
                            Some(publish("inner"))
                        })
                        .await?;
                    assert!(lock(&events).is_empty());
                    Ok::<_, rusqlite::Error>(())
                },
                |_| Some(publish("outer")),
            )
            .await
            .unwrap();
        assert_eq!(*lock(&events), ["inner", "outer"]);
    }

    #[tokio::test]
    async fn cancellation_after_commit_does_not_drop_publications() {
        let client = client();
        let (started, started_rx) = tokio::sync::oneshot::channel();
        let (release, release_rx) = tokio::sync::oneshot::channel();
        let (published, published_rx) = tokio::sync::oneshot::channel();
        let mut commit = Box::pin(client.with_transaction_then(
            async {
                write(&client, "committed").await;
                Ok::<_, rusqlite::Error>(())
            },
            |_| {
                Some(Box::pin(async {
                    let _ = started.send(());
                    let _ = release_rx.await;
                    let _ = published.send(());
                }))
            },
        ));
        assert!(futures::poll!(commit.as_mut()).is_pending());
        started_rx.await.unwrap();
        drop(commit);
        let mut next_write = Box::pin(write(&client, "next"));
        assert!(futures::poll!(next_write.as_mut()).is_pending());
        release.send(()).unwrap();
        published_rx.await.unwrap();
        next_write.await;
        assert_eq!(written(&client).await, ["committed", "next"]);
    }
}
