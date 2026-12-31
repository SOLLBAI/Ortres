#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex as StdMutex;

use super::*;
use crate::provider::provider_auth_service::{
    ProviderAuthInstance, ProviderAuthInstances, make_auth_service_before_sessions,
};
use futures::FutureExt as _;
use ortres_provider::provider_core::server_provider_continuation_requests;
use ortres_provider::server_acp_session_runtime::acp_session_runtime_layer;
use ortres_provider::server_mcp_provider_sessions;
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::sync::broadcast;

struct Home {
    database: PathBuf,
    _folder: tempfile::TempDir,
}

fn home() -> Home {
    let folder = tempfile::tempdir().unwrap();
    let database = folder.path().join("statev2.sqlite");
    Connection::open(&database)
        .unwrap()
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE effect_sql_migrations (migration_id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO effect_sql_migrations VALUES (3, 'm');
             CREATE TABLE threads (id TEXT);",
        )
        .unwrap();
    Home {
        database,
        _folder: folder,
    }
}

impl Home {
    fn threads(&self) -> i64 {
        Connection::open(&self.database)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))
            .unwrap()
    }

    fn files(&self) -> Vec<String> {
        let folder = self.database.parent().unwrap();
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

/// Writes one row when it starts, and keeps the ownership in the returned place.
fn writing(outcome: Result<(), String>) -> (RunThreads, Arc<StdMutex<Vec<Granted>>>) {
    let held = Arc::new(StdMutex::new(Vec::new()));
    let kept = Arc::clone(&held);
    let run: RunThreads = Arc::new(move |mut granted: Granted| {
        let (kept, outcome) = (Arc::clone(&kept), outcome.clone());
        async move {
            let transaction = granted.database.begin_immediate().unwrap();
            transaction
                .execute("INSERT INTO threads VALUES ('one')", [])
                .unwrap();
            transaction.commit().unwrap();
            kept.lock().unwrap().push(granted);
            outcome
        }
        .boxed()
    });
    (run, held)
}

struct NoAccounts;

impl ProviderAuthInstances for NoAccounts {
    fn get_instance(&self, _instance_id: &str) -> Option<ProviderAuthInstance> {
        None
    }

    fn list_instances(&self) -> Vec<ProviderAuthInstance> {
        Vec::new()
    }

    fn subscribe_changes(&self) -> broadcast::Receiver<()> {
        broadcast::channel(1).1
    }
}

fn alone() -> Alone {
    Alone {
        mcp_sessions: server_mcp_provider_sessions::make(),
        continuation_requests: server_provider_continuation_requests::layer(),
        auth: make_auth_service_before_sessions(Arc::new(NoAccounts)),
        session_runtimes: Arc::new(acp_session_runtime_layer),
    }
}

#[tokio::test]
async fn owns_the_threads_alone_once_and_with_a_backup() {
    let home = home();
    let (run, held) = writing(Ok(()));
    let takeover = Takeover::new(Some(run));
    let own = || takeover.own_alone(&home.database, 3, json!({ "a": 1 }), alone());
    own().await.unwrap();
    {
        let held = held.lock().unwrap();
        assert_eq!((home.threads(), held.len()), (1, 1));
        assert_eq!(held[0].server, json!({ "a": 1 }));
        assert!(held[0].alone.is_some());
    }
    assert!(home.files().len() > 1);
    assert!(own().await.is_err());
    assert_eq!(home.threads(), 1);
    held.lock().unwrap().clear();
}

#[tokio::test]
async fn a_failed_start_is_not_tried_again() {
    let home = home();
    let (run, held) = writing(Err("no agents".to_owned()));
    let takeover = Takeover::new(Some(run));
    let own = || takeover.own_alone(&home.database, 3, Value::Null, alone());
    assert!(own().await.is_err());
    assert!(own().await.is_err());
    assert_eq!(home.threads(), 1);
    held.lock().unwrap().clear();
}

#[tokio::test]
async fn alone_it_waits_for_the_one_before_it() {
    let home = home();
    let (run, held) = writing(Ok(()));
    let first = Takeover::new(Some(Arc::clone(&run)));
    let start = |takeover: Takeover| {
        let database = home.database.clone();
        async move { takeover.own_alone(&database, 3, Value::Null, alone()).await }
    };
    start(first).await.unwrap();
    let ended = async { held.lock().unwrap().clear() };
    let (second, ()) = tokio::join!(start(Takeover::new(Some(run))), ended);
    second.unwrap();
    assert_eq!(home.threads(), 2);
    held.lock().unwrap().clear();
}

#[tokio::test]
async fn alone_it_writes_nothing_into_a_database_of_another_version() {
    let home = home();
    let (run, held) = writing(Ok(()));
    let takeover = Takeover::new(Some(run));
    let started = takeover.own_alone(&home.database, 4, Value::Null, alone());
    assert!(started.await.is_err());
    assert!(held.lock().unwrap().is_empty());
    assert_eq!(home.threads(), 0);
}
