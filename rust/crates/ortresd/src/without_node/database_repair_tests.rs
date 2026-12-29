#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_store::database_maintenance::reclaim_files;
use ortres_store::migrations::{MIGRATION_ENTRIES, run_migration_module};
use pretty_assertions::assert_eq;
use serde::Deserialize;

use super::*;

const NODE: &str = include_str!("../../../../fixtures/golden/event_pruning/node.json");

#[derive(Deserialize)]
struct Golden {
    /// Each answers one text.
    reads: Vec<String>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    repair: bool,
    seed: Vec<String>,
    deleted_event_count: i64,
    deleted_receipt_count: i64,
    after: Vec<String>,
}

fn golden() -> Golden {
    serde_json::from_str(NODE).unwrap()
}

/// `<25h>` stands for the time 25 hours ago.
fn timed(connection: &Connection, sql: &str) -> String {
    let mut timed = sql.to_owned();
    for hours in [0, 1, 23, 25, 30, 40, 48] {
        let at: String = connection
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
                [format!("-{hours} hours")],
                |row| row.get(0),
            )
            .unwrap();
        timed = timed.replace(&format!("<{hours}h>"), &at);
    }
    timed
}

/// A database that does not shrink on its own, with the rows of a case.
fn seeded(path: &Path, seed: &[String]) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch("PRAGMA auto_vacuum = 0; PRAGMA journal_mode = WAL;")
        .unwrap();
    for (id, _) in MIGRATION_ENTRIES {
        run_migration_module(*id, &connection).unwrap();
    }
    for statement in seed {
        connection
            .execute_batch(&timed(&connection, statement))
            .unwrap();
    }
    connection
}

fn read(connection: &Connection, sql: &str) -> String {
    let sql = timed(connection, sql);
    connection.query_row(&sql, [], |row| row.get(0)).unwrap()
}

fn auto_vacuum(path: &Path) -> i64 {
    let connection = Connection::open(path).unwrap();
    let mode = connection.query_row("PRAGMA auto_vacuum", [], |row| row.get(0));
    mode.unwrap()
}

#[tokio::test]
async fn deletes_what_node_deletes() {
    let home = tempfile::tempdir().unwrap();
    let golden = golden();
    for (index, case) in golden.cases.iter().enumerate() {
        let path = home.path().join(format!("{index}.sqlite"));
        let connection = seeded(&path, &case.seed);
        let deleted = if case.repair {
            drop(connection);
            let repaired = compact_once(&path, &|_| std::future::ready(()).boxed()).await;
            let repaired = repaired.unwrap();
            (repaired.deleted_event_count, repaired.deleted_receipt_count)
        } else {
            let pruned = prune(&connection, &mut || {}).unwrap();
            (pruned.deleted_event_count, pruned.deleted_receipt_count)
        };
        let expected = (case.deleted_event_count, case.deleted_receipt_count);
        assert_eq!(deleted, expected, "{}", case.name);
        let connection = Connection::open(&path).unwrap();
        let after: Vec<String> = (golden.reads.iter())
            .map(|sql| read(&connection, sql))
            .collect();
        assert_eq!(after, case.after, "{}", case.name);
    }
}

#[test]
fn a_pass_cut_off_at_any_page_leaves_a_whole_database_that_the_next_one_finishes() {
    let home = tempfile::tempdir().unwrap();
    let golden = golden();
    let case = golden
        .cases
        .iter()
        .find(|case| case.name == "several pages");
    let case = case.unwrap();
    let path = home.path().join("statev2.sqlite");
    let connection = seeded(&path, &case.seed);
    let mut copies = Vec::new();
    // What a killed process would leave: the file and its log, without what is only in memory.
    let mut copy = || {
        let to = home.path().join(format!("cut-{}.sqlite", copies.len()));
        std::fs::copy(&path, &to).unwrap();
        std::fs::copy(
            home.path().join("statev2.sqlite-wal"),
            to.with_extension("sqlite-wal"),
        )
        .unwrap();
        copies.push(to);
    };
    prune(&connection, &mut copy).unwrap();
    assert!(copies.len() > 5, "{}", copies.len());

    let events = &golden.reads[0];
    let mut unfinished = 0;
    for copy in copies {
        let connection = Connection::open(&copy).unwrap();
        let checked = "SELECT json_group_array(integrity_check) FROM pragma_integrity_check";
        assert_eq!(read(&connection, checked), r#"["ok"]"#);
        unfinished += usize::from(read(&connection, events) != case.after[0]);
        prune(&connection, &mut || {}).unwrap();
        assert_eq!(read(&connection, events), case.after[0]);
    }
    assert!(unfinished > 1);
}

#[tokio::test(start_paused = true)]
async fn repairs_once_when_asked_and_only_a_database_that_nothing_has_open() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("statev2.sqlite");
    let (request, failure) = reclaim_files(&path.to_string_lossy());
    let other = seeded(&path, &[]);
    run_requested(&path).await;
    assert!(!Path::new(&failure).exists());

    std::fs::write(&request, "1").unwrap();
    run_requested(&path).await;
    assert!(!Path::new(&request).exists());
    assert_eq!(
        std::fs::read_to_string(&failure).unwrap(),
        "Another program kept the database open. Close other Ortres apps and t3 commands on this machine, then try again."
    );
    drop(other);
    assert_eq!(auto_vacuum(&path), 0);

    std::fs::write(&request, "1").unwrap();
    run_requested(&path).await;
    assert!(!Path::new(&request).exists());
    assert!(!Path::new(&failure).exists());
    assert_eq!(auto_vacuum(&path), 2);
}

#[tokio::test]
async fn repairs_by_hand_only_the_home_it_was_given() {
    let home = tempfile::tempdir().unwrap();
    let base_dir = home.path().to_str().unwrap().to_owned();
    let run = |arguments: &[&str]| {
        let arguments: Vec<String> = arguments.iter().map(|it| (*it).to_owned()).collect();
        doctor(arguments.into_iter())
    };
    let refused = run(&[]).await.unwrap_err().to_string();
    assert!(refused.starts_with("usage: "), "{refused}");
    let refused = run(&["--base-dir", &base_dir]).await.unwrap_err();
    assert!(refused.to_string().contains("no database"), "{refused}");
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);

    let state_dir = home.path().join("userdata");
    std::fs::create_dir(&state_dir).unwrap();
    let path = state_dir.join("statev2.sqlite");
    drop(seeded(&path, &[]));
    run(&["--base-dir", &base_dir]).await.unwrap();
    assert_eq!(auto_vacuum(&path), 2);
}

#[test]
fn names_a_command_that_this_machine_has() {
    assert_eq!(
        command("win32", r"C:\Program Files\ortresd.exe", r"C:\home"),
        r#"& "C:\Program Files\ortresd.exe" --without-node doctor --base-dir "C:\home""#
    );
    assert_eq!(
        command("linux", "/opt/my app/ortresd", "/srv/a home"),
        "'/opt/my app/ortresd' --without-node doctor --base-dir '/srv/a home'"
    );
}
