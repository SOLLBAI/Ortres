#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;
use tempfile::TempDir;

use super::*;
use crate::without_node::new_database;

const MESSAGES: &str = "
    INSERT INTO orchestration_v2_projection_messages
      (message_id, thread_id, role, streaming, created_at, updated_at, payload_json)
    VALUES
      ('first', 't', 'user', 0, '2026-08-01T10:00:00.000Z', '2026-08-01T10:00:00.000Z', '{\"text\":\"gone\"}'),
      ('second', 't', 'user', 0, '2026-08-01T10:00:00.000Z', '2026-08-01T10:00:00.000Z', '{\"text\":\"quiet lantern\"}');
    DELETE FROM orchestration_v2_projection_messages WHERE message_id = 'first';";

fn write(path: &Path, sql: &str) {
    let database = open(path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    database.execute_batch(sql).unwrap();
    close_whole(database).unwrap();
}

/// A home whose database stopped at `head`, with a message whose rowid a compacting copy would
/// change.
fn home(head: i64) -> (TempDir, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("statev2.sqlite");
    let database = Connection::open(&path).unwrap();
    database
        .execute_batch("PRAGMA journal_mode = WAL;")
        .unwrap();
    let options = RunMigrationsOptions {
        to_migration_inclusive: Some(head),
    };
    run_migrations(&database, options, &run_migration_module, &mut |_| {}).unwrap();
    close_whole(database).unwrap();
    write(&path, MESSAGES);
    (home, path)
}

fn names(home: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(home.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn head(path: &Path) -> i64 {
    let database = open(path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    ledger(&database).unwrap().last().unwrap().0
}

fn text(path: &Path, sql: &str) -> String {
    let database = open(path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    database.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn ensure(path: &Path) -> anyhow::Result<Vec<String>> {
    let mut lines = Vec::new();
    new_database::ensure(path, &mut |line| lines.push(line))?;
    Ok(lines)
}

/// The one database that was kept.
fn kept(home: &TempDir) -> PathBuf {
    let names = names(home);
    let kept: Vec<&String> = names.iter().filter(|name| name.contains(KEPT)).collect();
    assert_eq!(kept.len(), 1, "{names:?}");
    home.path().join(kept[0])
}

const SEARCH: &str = "
    SELECT messages.message_id || ' ' || messages.rowid
    FROM orchestration_v2_message_search AS search
    JOIN orchestration_v2_projection_messages AS messages ON messages.rowid = search.rowid
    WHERE orchestration_v2_message_search MATCH 'lantern'";

#[test]
fn upgrades_a_copy_and_keeps_the_original() {
    let (home, path) = home(80);
    let before = std::fs::read(&path).unwrap();
    let lines = ensure(&path).unwrap();
    assert_eq!(head(&path), LATEST_MIGRATION_ID);
    assert_eq!(text(&path, SEARCH), "second 2");
    assert_eq!(text(&path, "PRAGMA journal_mode"), "wal");

    let kept = kept(&home);
    assert_eq!(std::fs::read(&kept).unwrap(), before);
    let name = kept.file_name().unwrap().to_str().unwrap().to_owned();
    assert!(
        name.starts_with("statev2.before-upgrade-80-20") && name.ends_with(".sqlite"),
        "{name}"
    );
    assert_eq!(names(&home), [name, "statev2.sqlite".to_owned()]);

    assert_eq!(lines[0], "Running database migrations");
    assert_eq!(lines[1], "Upgrading database: copying the database");
    assert_eq!(
        lines[2],
        format!(
            "Upgrading database: 81_InferenceRequests (1 of {})",
            MIGRATION_MANIFEST.iter().filter(|(id, _)| *id > 80).count()
        )
    );
    assert_eq!(lines.last().unwrap(), "Migrations ran successfully");

    assert_eq!(ensure(&path).unwrap(), Vec::<String>::new());
}

#[test]
fn upgrades_from_every_kind_of_head() {
    for (from, sql) in [
        (55, "INSERT INTO projection_state VALUES ('p', 1, 'now');"),
        (
            140,
            "INSERT INTO agent_tasks
               (task_id, project_id, title, description, status, priority, phase, sort_index,
                dependencies_json, artifacts_json, criteria_json, created_at, updated_at,
                created_by_json, updated_by_json)
             VALUES ('a', 'p', 't', 'd', 'backlog', 'p', 'p', 1, '[]', '[]', '[]', 'now', 'now', '{}', '{}'),
                    ('b', 'p', 't', 'd', 'todo', 'p', 'p', 2, '[]', '[]', '[]', 'now', 'now', '{}', '{}');",
        ),
        (143, ""),
    ] {
        let (home, path) = home(from);
        write(&path, sql);
        ensure(&path).unwrap();
        assert_eq!(head(&path), LATEST_MIGRATION_ID, "{from}");
        assert_eq!(head(&kept(&home)), from);
    }
}

#[test]
fn a_stop_after_any_step_leaves_one_whole_database() {
    for stop in [
        Step::Copied,
        Step::Migrated,
        Step::Checked,
        Step::Released,
        Step::Kept,
        Step::Swapped,
    ] {
        let (home, path) = home(80);
        let stopped = Upgrade {
            path: &path,
            folder: home.path(),
            free: None,
            log: &mut |_| {},
            reached: &mut |step| {
                if step == stop {
                    bail!("stopped");
                }
                Ok(())
            },
        }
        .run();
        assert_eq!(stopped.unwrap_err().to_string(), "stopped");

        let expected = if stop == Step::Swapped {
            LATEST_MIGRATION_ID
        } else {
            80
        };
        for suffix in SIDE_FILES {
            assert!(!beside(&path, suffix).exists(), "{stop:?}{suffix}");
        }
        assert_eq!(head(&path), expected, "{stop:?}");

        ensure(&path).unwrap();
        assert_eq!(head(&path), LATEST_MIGRATION_ID, "{stop:?}");
        assert_eq!(text(&path, SEARCH), "second 2");
        let kept = kept(&home);
        assert_eq!(head(&kept), 80, "{stop:?}");
        assert!(!is_same_file(&path, &kept).unwrap());
        assert_eq!(names(&home).len(), 2, "{stop:?}");
    }
}

/// The files of a server that was killed: the last rows are only in the log.
#[test]
fn takes_over_what_is_only_in_an_old_log() {
    let (home, path) = home(80);
    let database = open(&path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    database
        .execute_batch(
            "PRAGMA wal_autocheckpoint = 0;
             UPDATE orchestration_v2_projection_messages SET thread_id = 'from the log';",
        )
        .unwrap();
    let killed = tempfile::tempdir().unwrap();
    for name in ["statev2.sqlite", "statev2.sqlite-wal"] {
        std::fs::copy(home.path().join(name), killed.path().join(name)).unwrap();
    }
    drop(database);

    let path = killed.path().join("statev2.sqlite");
    ensure(&path).unwrap();
    let thread = "SELECT thread_id FROM orchestration_v2_projection_messages";
    assert_eq!(text(&path, thread), "from the log");
    assert_eq!(text(&kept(&killed), thread), "from the log");
    assert_eq!(names(&killed).len(), 2);
}

/// The CLI revokes a session without the ownership lock, and may do so once the copy is made.
#[test]
fn keeps_what_a_command_wrote_after_the_copy() {
    let (home, path) = home(80);
    let refused = Upgrade {
        path: &path,
        folder: home.path(),
        free: None,
        log: &mut |_| {},
        reached: &mut |step| {
            if step == Step::Kept {
                // Not within the clock's resolution of what the file system writes down.
                std::thread::sleep(std::time::Duration::from_millis(50));
                write(
                    &path,
                    "UPDATE orchestration_v2_projection_messages SET thread_id = 'later'",
                );
            }
            Ok(())
        },
    }
    .run()
    .unwrap_err()
    .to_string();
    assert!(refused.contains("another program wrote"), "{refused}");
    let thread = "SELECT thread_id FROM orchestration_v2_projection_messages";
    assert_eq!(text(&path, thread), "later");
    assert_eq!(head(&path), 80);

    ensure(&path).unwrap();
    assert_eq!(text(&path, thread), "later");
    assert_eq!(head(&kept(&home)), 80);
}

#[test]
fn needs_the_space_for_the_copy() {
    let (home, path) = home(80);
    let before = std::fs::read(&path).unwrap();
    let refused = Upgrade {
        path: &path,
        folder: home.path(),
        free: Some(5_000_000),
        log: &mut |_| {},
        reached: &mut |_| Ok(()),
    }
    .run()
    .unwrap_err()
    .to_string();
    let needed = megabytes(before.len() as u64 * 2 + SPARE_BYTES);
    assert!(
        refused.starts_with(&format!(
            "upgrading the database needs {needed} of free disk space, and 5 MB is free"
        )),
        "{refused}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(names(&home), ["statev2.sqlite"]);
}

#[test]
fn leaves_a_database_that_another_program_reads() {
    let (home, path) = home(80);
    let reader = open(&path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    // A reader of the state before the log's last entry keeps the log from being emptied.
    reader
        .execute_batch("BEGIN; SELECT * FROM effect_sql_migrations;")
        .unwrap();
    let writer = open(&path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    writer
        .execute_batch("UPDATE orchestration_v2_projection_messages SET thread_id = 'u'")
        .unwrap();
    drop(writer);
    let refused = format!("{:#}", ensure(&path).unwrap_err());
    assert!(refused.contains("another program is using"), "{refused}");
    drop(reader);
    assert_eq!(head(&path), 80);
    assert_eq!(names(&home), ["statev2.sqlite"]);
}

#[test]
fn refuses_a_copy_that_lost_a_row() {
    let (_home, path) = home(LATEST_MIGRATION_ID);
    let (_other, copy) = home(LATEST_MIGRATION_ID);
    let source = open(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    check(&source, &copy, LATEST_MIGRATION_ID).unwrap();
    write(&copy, "DELETE FROM orchestration_v2_projection_messages");
    let error = check(&source, &copy, LATEST_MIGRATION_ID).unwrap_err();
    assert_eq!(
        error.to_string(),
        "orchestration_v2_projection_messages has 0 rows instead of 1"
    );
}
