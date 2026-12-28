#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex as StdMutex;

use super::*;
use pretty_assertions::assert_eq;
use rusqlite::Connection;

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
    fn request(&self, migration_head: i64) -> Value {
        json!({ "databasePath": self.database, "migrationHead": migration_head })
    }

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

#[tokio::test]
async fn refuses_without_touching_a_file_while_it_cannot_run_threads() {
    let home = home();
    let before = home.files();
    let takeover = Takeover::new(None);
    let answer = takeover.take_over(&home.request(3)).await.unwrap();
    assert_eq!(answer["owner"], json!("node"));
    assert!(takeover.begin(Value::Null).await.is_err());
    assert_eq!(home.files(), before);
}

#[tokio::test]
async fn writes_only_after_node_confirmed_and_starts_once() {
    let home = home();
    let (run, held) = writing(Ok(()));
    let takeover = Takeover::new(Some(run));
    assert!(takeover.begin(Value::Null).await.is_err());
    let answer = takeover.take_over(&home.request(3)).await.unwrap();
    assert_eq!(answer["owner"], json!("ortresd"));
    assert!(PathBuf::from(answer["backup"].as_str().unwrap()).is_file());
    // Asked again, as after a lost socket, it makes no second backup.
    assert_eq!(takeover.take_over(&home.request(3)).await.unwrap(), answer);
    assert_eq!(home.threads(), 0);

    assert_eq!(takeover.begin(Value::Null).await.unwrap(), Value::Null);
    assert_eq!((home.threads(), held.lock().unwrap().len()), (1, 1));
    assert!(takeover.begin(Value::Null).await.is_err());
    assert!(takeover.take_over(&home.request(3)).await.is_err());
    assert_eq!(home.threads(), 1);
    held.lock().unwrap().clear();
}

#[tokio::test]
async fn a_refusal_stands_for_the_whole_run() {
    let home = home();
    let (run, held) = writing(Ok(()));
    let takeover = Takeover::new(Some(run));
    let refused = takeover.take_over(&home.request(4)).await.unwrap();
    assert_eq!(refused["owner"], json!("node"));
    // What was wrong is fixed, but Node writes by now.
    assert_eq!(takeover.take_over(&home.request(3)).await.unwrap(), refused);
    assert!(takeover.begin(Value::Null).await.is_err());
    assert!(held.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_second_ortresd_is_refused_until_the_first_ended() {
    let home = home();
    let (run, held) = writing(Ok(()));
    let first = Takeover::new(Some(run));
    first.take_over(&home.request(3)).await.unwrap();
    first.begin(Value::Null).await.unwrap();
    let (run, _) = writing(Ok(()));
    let second = Takeover::new(Some(Arc::clone(&run)));
    let refused = second.take_over(&home.request(3)).await.unwrap();
    assert_eq!(refused["owner"], json!("node"));
    held.lock().unwrap().clear();
    let third = Takeover::new(Some(run));
    let granted = third.take_over(&home.request(3)).await.unwrap();
    assert_eq!(granted["owner"], json!("ortresd"));
}

#[tokio::test]
async fn a_failed_start_is_not_tried_again_nor_given_back() {
    let home = home();
    let (run, held) = writing(Err("no agents".to_owned()));
    let takeover = Takeover::new(Some(run));
    takeover.take_over(&home.request(3)).await.unwrap();
    assert!(takeover.begin(Value::Null).await.is_err());
    assert!(takeover.begin(Value::Null).await.is_err());
    assert!(takeover.take_over(&home.request(3)).await.is_err());
    assert_eq!(home.threads(), 1);
    held.lock().unwrap().clear();
}
