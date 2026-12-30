//! The threads of a database file, which holds the world of
//! `rust/fixtures/golden/thread_projection/`. Node's read of its thread `broken` fails.

use std::path::Path;

use ortres_store::migrations::LATEST_MIGRATION_ID;
use pretty_assertions::assert_eq;
use rusqlite::Connection;

use super::super::triage_host;
use super::*;
use crate::without_node::new_database;

const WORLD: &str = include_str!("../../../../fixtures/golden/thread_projection/world.sql");

/// Without the counts, which the triggers of a whole database keep themselves.
fn world() -> String {
    let lines = WORLD.lines();
    let kept: Vec<&str> = lines
        .filter(|line| !line.contains("_item_counts ("))
        .collect();
    kept.join("\n")
}

/// Where `triageHost` says the database is.
fn database(home: &Path) -> std::path::PathBuf {
    let host = triage_host(home, "1.2.3");
    let path = Path::new(host["dbPath"].as_str().unwrap()).to_owned();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    new_database::ensure(&path, &mut |_| {}).unwrap();
    path
}

fn stored(path: &Path) -> StoredThreads {
    let tables = OwnedTables::default();
    tables.set_location(path.to_owned(), LATEST_MIGRATION_ID);
    StoredThreads(Arc::new(tables))
}

async fn context(threads: &StoredThreads, thread_id: &str) -> ThreadContext {
    thread_context(threads, Some(thread_id), &[]).await
}

#[tokio::test]
async fn a_thread_that_cannot_be_read_gives_no_context() {
    let home = tempfile::tempdir().unwrap();
    let path = database(home.path());
    let connection = Connection::open(&path).unwrap();
    connection.execute_batch(&world()).unwrap();
    drop(connection);
    let threads = stored(&path);

    let read = context(&threads, "plain").await;
    assert!(read.history.unwrap().contains("hello"));
    let codex = ChangeProducer {
        model: "gpt-5".to_owned(),
        harness: Some("Codex".to_owned()),
    };
    assert_eq!(read.produced_by, Some(vec![codex]));
    assert_eq!(threads.runs("plain").await.len(), 3);

    for thread_id in ["broken", "missing"] {
        assert_eq!(threads.projection(thread_id).await, None, "{thread_id}");
        let unread = context(&threads, thread_id).await;
        assert_eq!(unread.history, None, "{thread_id}");
        assert_eq!(unread.produced_by, None, "{thread_id}");
    }
    // What the shell shows of it can still be read.
    let project = Some("project:one".to_owned());
    assert_eq!(threads.project_of("broken").await, project);
    assert_eq!(threads.project_of("missing").await, None);
    assert_eq!(threads.project_at("/nowhere").await, None);
}

#[tokio::test]
async fn a_database_of_another_version_gives_nothing() {
    let home = tempfile::tempdir().unwrap();
    let path = database(home.path());
    let connection = Connection::open(&path).unwrap();
    connection.execute_batch(&world()).unwrap();
    let newer = "INSERT INTO effect_sql_migrations (migration_id, name) VALUES (9999, 'Newer')";
    connection.execute_batch(newer).unwrap();
    drop(connection);
    let threads = stored(&path);
    assert_eq!(threads.projection("plain").await, None);
    assert_eq!(threads.project_of("plain").await, None);
    assert_eq!(threads.runs("plain").await, Vec::<Value>::new());
    assert_eq!(context(&threads, "plain").await.history, None);
}
