#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_store::migrations::{MIGRATION_ENTRIES, run_migration_module};
use pretty_assertions::assert_eq;

use super::*;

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
