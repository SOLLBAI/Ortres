//! The one connection that writes the tables ortresd owns while it fronts Node (the ownership
//! rules are in SOLLBAI/Ortres#1021): the agent task tables, the team workspace tables and
//! `task_folders`. Node's `TaskService`, `TeamWorkspaceService` and `TaskFolderStore` send their
//! writes here over the internal listener, so a table has one writer and every write reaches every subscriber.
//!
//! Who owns the tables is decided once per run, by whether the database opens at the migration
//! this build knows. A newer build's database does not, and then Node keeps them for good: a
//! request is answered with `ServerOperationUnsupportedError`, and Node runs it on its own connection. Before that
//! decision a client's request is only handed back, since Node may still be migrating. Node asks
//! only after its migrations, so its first request decides.

use crate::methods::{Deferred, hand_back_because};
use ortres_db::{Database, OpenError, WritableDatabase};
use ortres_orchestration::sql_client::SqlClient;
use ortres_protocol::Failure;
use ortres_protocol::message::error_defect;
use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{OwnedMutexGuard, broadcast, watch};

/// Changes a slow subscriber may fall behind by before it is told only that it did.
const CHANGES_KEPT: usize = 1024;
/// How long a request of Node's waits for its own listen line to be read.
const LOCATION_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    /// A client's request, which Node can still answer.
    Client,
    /// A request of Node's own service, made after Node migrated the database.
    Node,
}

#[derive(Clone, Debug)]
struct Location {
    path: PathBuf,
    migration_head: i64,
}

enum Owner {
    Undecided,
    Ortresd(WritableDatabase),
    Node,
}

/// What a write did: its answer, and the project whose task list it changed.
pub struct Written<T> {
    pub value: T,
    pub changed_project: Option<String>,
}

impl<T> Written<T> {
    pub fn unchanged(value: T) -> Self {
        Self {
            value,
            changed_project: None,
        }
    }
}

pub struct OwnedTables {
    location: watch::Sender<Option<Location>>,
    owner: Arc<tokio::sync::Mutex<Owner>>,
    /// `TaskService`'s `changes`: the project of each committed task write.
    changes: broadcast::Sender<String>,
    /// One read-only connection for the services ortresd runs over its own tables.
    reader: OnceLock<SqlClient>,
}

impl Default for OwnedTables {
    fn default() -> Self {
        Self {
            location: watch::Sender::new(None),
            owner: Arc::new(tokio::sync::Mutex::new(Owner::Undecided)),
            changes: broadcast::Sender::new(CHANGES_KEPT),
            reader: OnceLock::new(),
        }
    }
}

/// The wall clock in milliseconds since 1970.
pub fn now_millis() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

pub fn now_iso() -> String {
    crate::iso::format(now_millis() as f64).unwrap_or_default()
}

fn defer() -> Failure {
    hand_back_because(Deferred::Db)
}

fn defect(message: &str) -> Failure {
    Failure::Die(error_defect("Error", message))
}

impl OwnedTables {
    /// Called once Node reported where its database is.
    pub fn set_location(&self, path: PathBuf, migration_head: i64) {
        self.location.send_replace(Some(Location {
            path,
            migration_head,
        }));
    }

    async fn location(&self, caller: Caller) -> Result<Location, Failure> {
        let mut location = self.location.subscribe();
        if caller == Caller::Client {
            return location.borrow().clone().ok_or_else(defer);
        }
        let known = tokio::time::timeout(LOCATION_TIMEOUT, location.wait_for(Option::is_some))
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|location| location.clone());
        known.ok_or_else(|| defect("ortresd does not know the database yet"))
    }

    /// Runs `run` with the connection, holding the only writer until it returns. Requests queue
    /// before they take a blocking thread, and one that started finishes even when its caller
    /// went away, so a write that committed is always announced.
    async fn with_owner<T: Send + 'static>(
        &self,
        caller: Caller,
        run: impl FnOnce(&mut WritableDatabase) -> Result<T, Failure> + Send + 'static,
    ) -> Result<T, Failure> {
        let location = self.location(caller).await?;
        let mut owner: OwnedMutexGuard<Owner> = self.owner.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            if matches!(*owner, Owner::Undecided) {
                match WritableDatabase::open(&location.path, location.migration_head) {
                    Ok(database) => *owner = Owner::Ortresd(database),
                    Err(_) if caller == Caller::Client => return Err(defer()),
                    Err(OpenError::MigrationHead { .. }) => *owner = Owner::Node,
                    Err(error) => return Err(defect(&error.to_string())),
                }
            }
            match &mut *owner {
                Owner::Ortresd(database) => run(database),
                Owner::Node | Owner::Undecided => Err(defer()),
            }
        })
        .await
        .map_err(|join| defect(&join.to_string()))?
    }

    /// Reads beside the writer, on one connection for the server. `None` while the database is
    /// not there to open.
    pub async fn reader(&self) -> Option<SqlClient> {
        if let Some(reader) = self.reader.get() {
            return Some(reader.clone());
        }
        let location = self.location.borrow().clone()?;
        let opened = tokio::task::spawn_blocking(move || {
            Database::open(&location.path, location.migration_head).ok()
        });
        let database = opened.await.ok().flatten()?;
        let reader = (self.reader).get_or_init(|| SqlClient::new(database.into_connection()));
        Some(reader.clone())
    }

    /// Connections of its own for a service that writes tables of this process, asked for by
    /// Node. Fails with `ServerOperationUnsupportedError` when the database is Node's to write.
    pub async fn connect(&self) -> Result<SqlClient, Failure> {
        self.ensure_owned(Caller::Node).await?;
        let location = self.location(Caller::Node).await?;
        tokio::task::spawn_blocking(move || {
            let open = |error: OpenError| defect(&error.to_string());
            let writer = WritableDatabase::open(&location.path, location.migration_head);
            let reader = Database::open(&location.path, location.migration_head);
            Ok(SqlClient::new(writer.map_err(open)?.into_connection())
                .with_reader(reader.map_err(open)?.into_connection()))
        })
        .await
        .map_err(|join| defect(&join.to_string()))?
    }

    /// Fails with `ServerOperationUnsupportedError` unless these tables are ortresd's.
    pub async fn ensure_owned(&self, caller: Caller) -> Result<(), Failure> {
        self.with_owner(caller, |_| Ok(())).await
    }

    /// Runs `write` in one immediate transaction and commits it unless it fails. `sql_failure`
    /// is what beginning or committing the transaction fails with.
    pub async fn write<T: Send + 'static>(
        &self,
        caller: Caller,
        sql_failure: impl Fn(rusqlite::Error) -> Failure + Send + 'static,
        write: impl FnOnce(&Connection) -> Result<Written<T>, Failure> + Send + 'static,
    ) -> Result<T, Failure> {
        let changes = self.changes.clone();
        self.with_owner(caller, move |database| {
            let transaction = database.begin_immediate().map_err(&sql_failure)?;
            let written = write(&transaction)?;
            transaction.commit().map_err(&sql_failure)?;
            if let Some(project_id) = written.changed_project {
                // Nobody subscribed is not an error.
                let _ = changes.send(project_id);
            }
            Ok(written.value)
        })
        .await
    }

    pub fn subscribe(&self) -> Changes {
        Changes(self.changes.subscribe())
    }
}

pub struct Changes(broadcast::Receiver<String>);

impl Changes {
    /// Waits for the next write to `project_id`'s tasks. A subscriber that fell too far behind
    /// is told at once, since what it missed may be its project's. `false` when none can follow.
    pub async fn next(&mut self, project_id: &str) -> bool {
        loop {
            match self.0.recv().await {
                Ok(changed) if changed == project_id => return true,
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => return true,
                Err(broadcast::error::RecvError::Closed) => return false,
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
pub mod testing {
    use super::*;
    use serde_json::Value;

    /// Migrations 139 to 144 in apps/server/src/persistence/Migrations, at head 144.
    pub const TABLES: &str = "
        CREATE TABLE effect_sql_migrations (
          migration_id INTEGER PRIMARY KEY NOT NULL,
          created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP, name VARCHAR(255) NOT NULL
        );
        INSERT INTO effect_sql_migrations (migration_id, name) VALUES (144, 'TeamWorkspaceLeases');
        CREATE TABLE agent_tasks (
          task_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, title TEXT NOT NULL,
          description TEXT NOT NULL, status TEXT NOT NULL, priority TEXT NOT NULL,
          phase TEXT NOT NULL, sort_index INTEGER NOT NULL, parent_task_id TEXT,
          assigned_agent TEXT, thread_id TEXT, dependencies_json TEXT NOT NULL,
          artifacts_json TEXT NOT NULL, criteria_json TEXT NOT NULL, expected_output TEXT,
          blocked_reason TEXT, progress INTEGER, due_at TEXT, created_at TEXT NOT NULL,
          started_at TEXT, completed_at TEXT, updated_at TEXT NOT NULL,
          created_by_json TEXT NOT NULL, updated_by_json TEXT NOT NULL
        );
        CREATE INDEX idx_agent_tasks_parent ON agent_tasks(parent_task_id, sort_index)
          WHERE parent_task_id IS NOT NULL;
        CREATE TABLE agent_task_dependencies (
          task_id TEXT NOT NULL, depends_on_task_id TEXT NOT NULL,
          PRIMARY KEY (task_id, depends_on_task_id)
        );
        CREATE TABLE agent_task_updates (
          update_id TEXT PRIMARY KEY, task_id TEXT NOT NULL, at TEXT NOT NULL,
          actor_json TEXT NOT NULL, kind TEXT NOT NULL, message TEXT NOT NULL,
          status TEXT, progress INTEGER
        );
        ALTER TABLE agent_tasks ADD COLUMN scheduled_start TEXT;
        ALTER TABLE agent_tasks ADD COLUMN scheduled_end TEXT;
        ALTER TABLE agent_tasks ADD COLUMN timezone TEXT;
        ALTER TABLE agent_tasks ADD COLUMN scheduling_type TEXT NOT NULL DEFAULT 'unscheduled';
        ALTER TABLE agent_tasks ADD COLUMN team_id TEXT;
        ALTER TABLE agent_tasks ADD COLUMN requires_confirmation INTEGER NOT NULL DEFAULT 0;
        ALTER TABLE agent_tasks ADD COLUMN confirmed_at TEXT;
        ALTER TABLE agent_tasks ADD COLUMN needs_user INTEGER NOT NULL DEFAULT 0;
        CREATE TABLE agent_team_workspaces (
          project_id TEXT PRIMARY KEY, state_json TEXT NOT NULL, updated_at TEXT NOT NULL
        );
        CREATE TABLE agent_team_request_claims (
          project_id TEXT NOT NULL, request_id TEXT NOT NULL, owner_id TEXT NOT NULL,
          lease_expires_at INTEGER NOT NULL, settled_at INTEGER,
          PRIMARY KEY (project_id, request_id)
        );";
    pub const HEAD: i64 = 144;
    /// Migration 130's table and index.
    pub const TASK_FOLDERS: &str = "
        CREATE TABLE task_folders (
          root TEXT PRIMARY KEY, real_root TEXT NOT NULL, project_id TEXT NOT NULL,
          project_root TEXT NOT NULL, anchor TEXT NOT NULL, project_path TEXT NOT NULL,
          project_is_worktree INTEGER NOT NULL, repositories_json TEXT NOT NULL DEFAULT '[]',
          created_at TEXT NOT NULL
        );
        CREATE INDEX idx_task_folders_real_root ON task_folders (real_root);";
    const PROJECTS: &str = "
        CREATE TABLE projection_projects (
          project_id TEXT PRIMARY KEY, title TEXT NOT NULL,
          has_custom_title INTEGER NOT NULL DEFAULT 0, workspace_root TEXT NOT NULL,
          default_model_selection_json TEXT, default_thread_env_mode TEXT,
          auto_pull INTEGER NOT NULL DEFAULT 0, favicon_path TEXT, project_icon_json TEXT,
          scripts_json TEXT NOT NULL DEFAULT '[]', tracked_folders_json TEXT NOT NULL DEFAULT '[]',
          pinned_at TEXT, archived_at TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
          deleted_at TEXT
        );";

    pub struct TestTables {
        pub owned: Arc<OwnedTables>,
        pub path: PathBuf,
        _dir: tempfile::TempDir,
    }

    impl TestTables {
        /// Adds Node's project table, with an active project at each root.
        pub fn with_projects(self, projects: &[(&str, &str)]) -> Self {
            self.node().execute_batch(PROJECTS).expect("projects");
            for (project_id, workspace_root) in projects {
                self.add_project(project_id, workspace_root);
            }
            self
        }

        pub fn add_project(&self, project_id: &str, workspace_root: &str) {
            let add = "INSERT INTO projection_projects
                 (project_id, title, workspace_root, created_at, updated_at)
               VALUES (?1, ?1, ?2, '2026-06-21T00:00:00.000Z', '2026-06-21T00:00:00.000Z')";
            let added = self.node().execute(add, [project_id, workspace_root]);
            added.expect("project");
        }

        /// A connection of its own, as Node holds one.
        pub fn node(&self) -> Connection {
            let connection = Connection::open(&self.path).expect("open");
            connection
                .execute_batch("PRAGMA busy_timeout = 5000;")
                .expect("timeout");
            connection
        }

        pub fn store(&self) -> Arc<crate::db::Store> {
            Arc::new(crate::db::Store::new(self.path.clone(), HEAD))
        }
    }

    /// A migrated database file whose tables no one owns yet, for a build expecting `head`.
    pub fn tables_expecting(head: i64) -> TestTables {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("statev2.sqlite");
        let connection = Connection::open(&path).expect("open");
        connection
            .execute_batch("PRAGMA journal_mode = WAL;")
            .expect("wal");
        connection.execute_batch(TABLES).expect("tables");
        let owned = Arc::new(OwnedTables::default());
        owned.set_location(path.clone(), head);
        TestTables {
            owned,
            path,
            _dir: dir,
        }
    }

    pub fn tables() -> TestTables {
        tables_expecting(HEAD)
    }

    /// `text` without the clock's times and generated ids: the times `cases` holds stay.
    fn masked(text: &str, cases: &str) -> String {
        const UPDATE_ID: &str = "task-update:";
        let mut out = String::new();
        let mut rest = text;
        while let Some(next) = rest.chars().next() {
            let time = rest.get(..24).filter(|time| {
                time.ends_with('Z') && time.as_bytes()[10] == b'T' && time.as_bytes()[19] == b'.'
            });
            if time.is_some_and(|time| !cases.contains(time)) {
                out.push_str("<now>");
                rest = &rest[24..];
            } else if let Some(id) = rest.strip_prefix(UPDATE_ID) {
                out.push_str("<update>");
                rest = &id[36..];
            } else {
                out.push(next);
                rest = &rest[next.len_utf8()..];
            }
        }
        out
    }

    /// Runs the recorded requests in order and compares each whole answer with Node's.
    pub async fn replay<F: Future<Output = Result<Value, Failure>>>(
        cases: &str,
        recorded: &str,
        answer: impl Fn(String, Value) -> F,
    ) {
        let requests: Vec<Value> = serde_json::from_str(cases).expect("cases");
        assert_eq!(requests.len(), recorded.lines().count());
        for (request, line) in requests.into_iter().zip(recorded.lines()) {
            let node: Value = serde_json::from_str(line).expect("recording");
            assert_eq!(node["payload"], request["payload"]);
            let method = request["method"].as_str().expect("method").to_string();
            let ours = match answer(method, request["payload"].clone()).await {
                Ok(value) => serde_json::json!({ "ok": value }),
                Err(Failure::Fail(error)) => serde_json::json!({
                    "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] }
                }),
                Err(other) => panic!("{}: {other:?}", request["name"]),
            };
            pretty_assertions::assert_eq!(
                masked(&ours.to_string(), cases),
                masked(&node["exit"].to_string(), cases),
                "{}",
                request["name"]
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::testing::{HEAD, tables, tables_expecting};
    use super::*;
    use pretty_assertions::assert_eq;
    use serde_json::json;

    fn deferred() -> Failure {
        Failure::Fail(json!({ "_tag": "ServerOperationUnsupportedError", "reason": "db" }))
    }

    fn sql(error: rusqlite::Error) -> Failure {
        Failure::Die(json!(error.to_string()))
    }

    fn insert(connection: &Connection) -> Result<Written<()>, Failure> {
        connection
            .execute(
                "INSERT INTO agent_team_workspaces VALUES ('p', '{}', 'now')",
                [],
            )
            .map_err(sql)?;
        Ok(Written {
            value: (),
            changed_project: Some("p".into()),
        })
    }

    #[tokio::test]
    async fn announces_a_write_after_it_committed() {
        let tables = tables();
        let mut changes = tables.owned.subscribe();
        tables
            .owned
            .write(Caller::Client, sql, insert)
            .await
            .expect("written");
        assert!(changes.next("p").await);
        let rows: i64 = tables
            .node()
            .query_row("SELECT COUNT(*) FROM agent_team_workspaces", [], |row| {
                row.get(0)
            })
            .expect("count");
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn a_failed_write_leaves_nothing_and_announces_nothing() {
        let tables = tables();
        let mut changes = tables.owned.subscribe();
        let failed = tables
            .owned
            .write(Caller::Client, sql, |connection| {
                insert(connection)?;
                Err::<Written<()>, _>(Failure::Fail(json!("no")))
            })
            .await;
        assert_eq!(failed, Err(Failure::Fail(json!("no"))));
        assert!(matches!(
            changes.0.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        tables
            .owned
            .write(Caller::Client, sql, insert)
            .await
            .expect("the same key is still free");
    }

    #[tokio::test]
    async fn a_newer_database_stays_nodes_once_node_asked() {
        let tables = tables_expecting(HEAD - 1);
        // A client's request is only handed back: Node may still be migrating.
        assert_eq!(
            tables.owned.ensure_owned(Caller::Client).await,
            Err(deferred())
        );
        assert!(matches!(*tables.owned.owner.lock().await, Owner::Undecided));
        assert_eq!(
            tables.owned.ensure_owned(Caller::Node).await,
            Err(deferred())
        );
        // Decided: even a database that would open now has its one writer already.
        tables.owned.set_location(tables.path.clone(), HEAD);
        for caller in [Caller::Client, Caller::Node] {
            assert_eq!(tables.owned.ensure_owned(caller).await, Err(deferred()));
        }
    }

    #[tokio::test]
    async fn a_database_node_has_and_ortresd_cannot_open_is_an_error() {
        let owned = OwnedTables::default();
        assert_eq!(owned.ensure_owned(Caller::Client).await, Err(deferred()));
        let dir = tempfile::tempdir().expect("dir");
        owned.set_location(dir.path().join("missing.sqlite"), HEAD);
        assert_eq!(owned.ensure_owned(Caller::Client).await, Err(deferred()));
        // Not a deferral, which would make Node a second writer.
        match owned.ensure_owned(Caller::Node).await {
            Err(Failure::Die(defect)) => assert_eq!(defect.get("_tag"), None),
            other => panic!("expected a defect, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn node_may_ask_before_ortresd_read_its_listen_line() {
        let tables = tables();
        let owned = Arc::new(OwnedTables::default());
        let asked = tokio::spawn({
            let owned = owned.clone();
            async move { owned.ensure_owned(Caller::Node).await }
        });
        tokio::task::yield_now().await;
        owned.set_location(tables.path.clone(), HEAD);
        assert_eq!(asked.await.expect("joined"), Ok(()));
    }

    #[tokio::test]
    async fn a_subscriber_that_fell_behind_is_told() {
        let tables = tables();
        let mut changes = tables.owned.subscribe();
        for _ in 0..=CHANGES_KEPT {
            let _ = tables.owned.changes.send("other".into());
        }
        assert!(changes.next("mine").await);
    }
}
