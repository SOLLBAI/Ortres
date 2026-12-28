#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_protocol::Session;
use ortres_protocol::message::Exit;
use ortres_store::migrations::{MIGRATION_ENTRIES, run_migration_module};
use pretty_assertions::assert_eq;

use super::*;
use crate::methods::is_local;
use crate::owned_tables::testing::{HEAD, TABLES, tables_expecting};

const STATUSES: &str =
    include_str!("../../../fixtures/golden/server.getDatabaseStorage/node.ndjson");
const RECLAIMS: &str =
    include_str!("../../../fixtures/golden/server.reclaimDatabaseSpace/node.ndjson");
const PAGE: i64 = 4096;

fn recorded(cases: &str, name: &str) -> Value {
    cases
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("no case {name}"))
}

fn exit(answer: Result<Value, Failure>) -> Value {
    match answer {
        // The recording client reads `null` as no value.
        Ok(Value::Null) => json!({}),
        Ok(value) => json!({ "ok": value }),
        Err(Failure::Fail(error)) => json!({
            "err": { "_id": "Cause", "reasons": [{ "_tag": "Fail", "error": error }] }
        }),
        Err(Failure::Die(defect)) => panic!("{defect}"),
    }
}

/// The maintenance of a database with the recorded one's pages, whose files are in `base`.
async fn storage_like(status: &Value, base: &Path) -> DatabaseStorage {
    std::fs::create_dir_all(base.join("userdata")).unwrap();
    let pages = |key: &str| status[key].as_i64().unwrap() / PAGE;
    let auto_vacuum = if status["incrementalVacuumEnabled"] == true {
        2
    } else {
        0
    };
    let answers = json!({
        "page_size": PAGE, "auto_vacuum": auto_vacuum,
        "page_count": pages("databaseBytes"), "freelist_count": pages("reclaimableBytes"),
    });
    let sql: SqlFn = Arc::new(move |sql| {
        let name = sql.trim_start_matches("PRAGMA ").to_owned();
        let row = json!({ &name: answers[&name] });
        async move { Ok(vec![row]) }.boxed()
    });
    let restart: ServerRestart = (status["canReclaim"] == true).then(|| {
        Arc::new(|| std::future::ready(()).boxed()) as Arc<dyn Fn() -> BoxFuture<()> + Send + Sync>
    });
    let command = status["compactCommand"].as_str().unwrap().to_owned();
    let path = |path: &Path| path.to_string_lossy().into_owned();
    let deps = DatabaseStorageDeps {
        sql,
        db_path: path(&base.join("userdata").join("statev2.sqlite")),
        base_dir: path(base),
        restart,
        runtime: Arc::new(TokioRuntime {
            started: Instant::now(),
        }),
        prune_event_store: Arc::new(|_| std::future::pending().boxed()),
        reclaim_disk_space: disk_space_reader(),
        log: Arc::new(log),
    };
    database_storage::make(deps, |_, _| command).await
}

/// The first status, as the recordings were taken.
async fn first_status(storage: &DatabaseStorage) -> Value {
    let mut statuses = status(storage);
    loop {
        let chunk = statuses.next().await.unwrap().unwrap();
        if chunk != [Value::Null] {
            return json!({ "ok": { "chunks": chunk } });
        }
    }
}

#[tokio::test]
async fn answers_like_node_in_the_recorded_cases() {
    for (status_name, reclaim_name) in [
        ("status.byHand", "reclaim.byHand"),
        ("status.desktop", "reclaim.shrinksOnItsOwn"),
        ("status.noAutomaticShrinking", "reclaim.accepted"),
    ] {
        let node = recorded(STATUSES, status_name);
        let base = tempfile::tempdir().unwrap();
        let storage = storage_like(&node["exit"]["ok"]["chunks"][0], base.path()).await;
        assert_eq!(first_status(&storage).await, node["exit"], "{status_name}");
        let answer = exit(request_reclaim(&storage).await);
        assert_eq!(
            answer,
            recorded(RECLAIMS, reclaim_name)["exit"],
            "{reclaim_name}"
        );
        let request = base.path().join("userdata").join("reclaim-requested");
        assert_eq!(request.exists(), reclaim_name == "reclaim.accepted");
    }
}

/// A database without automatic shrinking where `doctor --base-dir` looks for it.
fn database(base: &Path) -> (Arc<OwnedTables>, String) {
    std::fs::create_dir_all(base.join("userdata")).unwrap();
    let path = base.join("userdata").join("statev2.sqlite");
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch("PRAGMA auto_vacuum = 0; PRAGMA journal_mode = WAL;")
        .unwrap();
    connection.execute_batch(TABLES).unwrap();
    let owned = Arc::new(OwnedTables::default());
    owned.set_location(path.clone(), HEAD);
    (owned, path.to_string_lossy().into_owned())
}

fn new_host() -> Host {
    Host {
        storage: OnceCell::const_new(),
    }
}

#[tokio::test]
async fn reads_the_real_database_and_asks_node_to_restart() {
    let base = tempfile::tempdir().unwrap();
    let (tables, db_path) = database(base.path());
    let node = Arc::new(NodeCalls::default());
    let mut requests = node.subscribe();
    let host = new_host();
    let activation = json!({
        "baseDir": base.path().to_string_lossy(), "dbPath": db_path,
        "compactCommand": "t3 doctor", "canRestart": true,
    });
    host.activate(&tables, &node, &activation).await.unwrap();
    // Node asks again when an answer was lost; the running maintenance stays.
    host.activate(&tables, &node, &activation).await.unwrap();

    let storage = host.get().unwrap();
    let status = first_status(&storage).await;
    let status = &status["ok"]["chunks"][0];
    assert!(status["databaseBytes"].as_i64().unwrap() > 0, "{status}");
    assert_eq!(status["incrementalVacuumEnabled"], false);
    assert_eq!(status["canReclaim"], true);

    assert_eq!(request_reclaim(&storage).await, Ok(Value::Null));
    let request = base.path().join("userdata").join("reclaim-requested");
    assert!(request.exists());
    let batch = requests.next().await.unwrap().unwrap();
    assert_eq!(batch[0]["tag"], RESTART);
    node.answer(batch[0]["id"].as_u64().unwrap(), Exit::Success(Value::Null));
}

#[tokio::test]
async fn returns_free_pages_of_a_real_database() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "PRAGMA auto_vacuum = 2; CREATE TABLE gone (value BLOB);
             INSERT INTO gone VALUES (zeroblob(65536)); DROP TABLE gone;",
        )
        .unwrap();
    let sql = sql_over(Arc::new(Mutex::new(connection)));
    let free = || async { sql("PRAGMA freelist_count".to_owned()).await.unwrap()[0].clone() };
    let before = free().await["freelist_count"].as_i64().unwrap();
    assert!(before > 1);
    sql("PRAGMA incremental_vacuum(1)".to_owned())
        .await
        .unwrap();
    assert_eq!(free().await, json!({ "freelist_count": before - 1 }));
    assert!(sql("PRAGMA nonsense(".to_owned()).await.is_err());
}

#[tokio::test]
async fn compacts_a_migrated_database_beside_the_runtime() {
    let connection = Connection::open_in_memory().unwrap();
    for (id, _) in MIGRATION_ENTRIES {
        run_migration_module(*id, &connection).unwrap();
    }
    let compact = prune_over(Arc::new(Mutex::new(connection)));
    let between_pages: BetweenPages =
        Arc::new(|| tokio::time::sleep(Duration::from_millis(1)).boxed());
    let pruned = compact(between_pages).await.unwrap();
    assert_eq!(
        (pruned.deleted_event_count, pruned.deleted_receipt_count),
        (0, 0)
    );
}

#[tokio::test]
async fn leaves_a_newer_database_to_node() {
    let tables = tables_expecting(HEAD - 1);
    let host = new_host();
    let activation = json!({
        "baseDir": "/b", "dbPath": "/b/userdata/statev2.sqlite", "compactCommand": "c",
        "canRestart": false,
    });
    let deferred = Failure::Die(json!({ "_tag": "OrtresdDefer", "reason": "db" }));
    let refused = host
        .activate(&tables.owned, &Arc::default(), &activation)
        .await;
    assert_eq!(refused, Err(deferred.clone()));
    assert_eq!(host.get().err(), Some(deferred));
}

#[test]
fn takes_only_object_payloads() {
    let session = Session::new(Arc::new(Router::new()), Vec::new());
    for tag in ["server.getDatabaseStorage", "server.reclaimDatabaseSpace"] {
        let takes = |payload: Value| {
            is_local(
                &json!({ "_tag": "Request", "id": "1", "tag": tag, "payload": payload, "headers": [] }),
                &session,
            )
        };
        assert!(takes(json!({})), "{tag}");
        for payload in [json!(null), json!([]), json!("x"), json!(1)] {
            assert!(!takes(payload.clone()), "{tag} {payload}");
        }
        assert!(crate::methods::may_hand_back(tag), "{tag}");
    }
}
