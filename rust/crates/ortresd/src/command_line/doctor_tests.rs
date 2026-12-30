//! Against what Node's `t3 doctor` printed and changed
//! (rust/fixtures/golden/command_line/doctor.json). The service manager is the made-up machine of
//! `plan_for_unit::harness`.

use pretty_assertions::assert_eq;
use regex::Regex;
use serde_json::{Value, json};

use super::super::tests::{Machine, invocation, plain, refuses_as_node_does};
use super::*;
use crate::cloud::boot_service::plan_for_unit::harness::Harness;

const NODE: &str = include_str!("../../../../fixtures/golden/command_line/doctor.json");

fn golden() -> Value {
    serde_json::from_str(NODE).unwrap()
}

fn list(value: &Value) -> Vec<&str> {
    let items = value.as_array().into_iter().flatten();
    items.map(|item| item.as_str().unwrap()).collect()
}

fn change(path: &Path, sql: &[&str]) -> Connection {
    let connection = Connection::open(path).unwrap();
    for statement in sql {
        connection.execute_batch(statement).unwrap();
    }
    connection
}

fn auto_vacuum(path: &Path) -> i64 {
    let connection = Connection::open(path).unwrap();
    let mode = connection.query_row("PRAGMA auto_vacuum", [], |row| row.get(0));
    mode.unwrap()
}

/// As the recorder makes the texts of two runs alike.
fn alike(text: &str, machine: &Machine, is_whole: bool) -> String {
    let own = format!("process {}", std::process::id());
    let text = plain(text, &machine.root).replace(&own, "process <pid>");
    let times = Regex::new(r"\d+:\d\d([\]:])").unwrap();
    let text = times.replace_all(&text, "<elapsed>$1").into_owned();
    if !is_whole {
        return text;
    }
    let sizes = Regex::new(r"[\d.]+ [KMG]iB").unwrap();
    sizes.replace_all(&text, "<size>").into_owned()
}

/// What the command said, and the message of its error.
async fn answered(
    args: &[&str],
    home: &Home,
    service: &BootService,
    answers: Option<&[&str]>,
) -> (String, Option<String>) {
    let mut terminal = Terminal::answering(answers);
    let done = answer(&invocation(args), home, service, &mut terminal).await;
    let said = terminal.said.unwrap_or_default();
    let said: String = said.iter().map(|line| format!("{line}\n")).collect();
    match done {
        Ok(()) => (said, None),
        Err(Stop::Failed(Failure(message))) => (said, Some(message)),
        Err(Stop::Asked) => panic!("was asked to stop"),
    }
}

#[test]
fn reads_and_refuses_command_lines_as_node_does() {
    refuses_as_node_does(&golden()["parsed"]);
}

#[tokio::test]
async fn prints_and_changes_what_node_does() {
    let harness = Harness::linux();
    let service = harness.service().await;
    for case in golden()["cases"].as_array().unwrap() {
        let name = &case["name"];
        let machine = Machine::new().await;
        let (home, state) = (&machine.home, &machine.home.state_dir);
        let database = home.database();
        let legacy = state.join("state.sqlite");
        let is_whole = case["isWhole"] == true;
        if is_whole {
            home.prepare_database().await.unwrap();
        }
        let current = list(&case["current"]);
        let mut open = Vec::new();
        if !current.is_empty() {
            let connection = change(&database, &current);
            if case["isOpen"] == true {
                let read = "SELECT COUNT(*) FROM projection_projects";
                let count = connection.query_row(read, [], |row| row.get::<_, i64>(0));
                count.unwrap();
                open.push(connection);
            }
        } else if case["current"].is_array() {
            std::fs::write(&database, "Not a database").unwrap();
        }
        match &case["legacy"] {
            Value::Null => {}
            Value::String(text) => std::fs::write(&legacy, text).unwrap(),
            sql => drop(change(&legacy, &list(sql))),
        }
        if let Some(server) = case["server"].as_object() {
            let lock = state.join("server-owner.sqlite");
            open.push(change(&lock, &["BEGIN EXCLUSIVE"]));
            if let Some(service_managed) = server.get("serviceManaged") {
                let runtime = json!({
                    "version": 1,
                    "pid": std::process::id(),
                    "port": 1,
                    "origin": "http://127.0.0.1:1",
                    "startedAt": "2026-01-01T00:00:00.000Z",
                    "serviceManaged": service_managed,
                });
                std::fs::write(home.runtime_state(), runtime.to_string()).unwrap();
            }
        }

        let (said, message) = answered(&list(&case["args"]), home, &service, None).await;
        drop(open);
        assert_eq!(
            json!(alike(&said, &machine, is_whole)),
            case["stdout"],
            "{name}"
        );
        let message = message.map(|message| alike(&message, &machine, is_whole));
        assert_eq!(json!(message), case["message"], "{name}");
        let mode = (!current.is_empty()).then(|| auto_vacuum(&database));
        let left = json!({ "autoVacuum": mode, "legacy": legacy.exists() });
        assert_eq!(left, case["left"], "{name}");
    }
}

/// A home whose old database has nothing of its own, and which a repair can shrink.
async fn home_with_both() -> Machine {
    let machine = Machine::new().await;
    machine.home.prepare_database().await.unwrap();
    let database = machine.home.database();
    drop(change(&database, &["PRAGMA auto_vacuum = 0; VACUUM"]));
    let old = [
        "PRAGMA journal_mode = WAL",
        "CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, deleted_at TEXT)",
        "CREATE TABLE projection_threads (thread_id TEXT PRIMARY KEY, deleted_at TEXT)",
    ];
    drop(change(&machine.home.state_dir.join("state.sqlite"), &old));
    machine
}

/// Node shows a picker for this, which a recording cannot answer.
#[tokio::test]
async fn deletes_the_old_database_only_when_somebody_picks_it() {
    let machine = home_with_both().await;
    let service = Harness::linux().service().await;
    let (home, legacy) = (&machine.home, machine.home.state_dir.join("state.sqlite"));
    for leaves in [&["q"][..], &["1", ""], &[]] {
        let (said, message) = answered(&["doctor"], home, &service, Some(leaves)).await;
        assert_eq!(message, None);
        assert!(said.ends_with("No repairs selected; nothing changed.\n"));
        assert!(legacy.exists());
        assert_eq!(auto_vacuum(&home.database()), 0);
    }

    let only_old = Some(&["1", "2", ""][..]);
    let other = change(&legacy, &["SELECT COUNT(*) FROM projection_projects"]);
    let (_, message) = answered(&["doctor"], home, &service, only_old).await;
    let in_use = DatabaseInUseError::new("", "").message();
    assert_eq!(message, Some(in_use));
    drop(other);
    assert!(legacy.exists());

    let (said, message) = answered(&["doctor"], home, &service, only_old).await;
    assert_eq!(message, None);
    assert!(said.ends_with("\nDeleted the database from before 0.1.0.\n"));
    assert!(!legacy.exists());
    assert_eq!(auto_vacuum(&home.database()), 0);
}

#[tokio::test]
async fn keeps_an_old_database_that_got_more_since_it_was_shown() {
    let machine = home_with_both().await;
    let legacy = machine.home.state_dir.join("state.sqlite");
    let more = "INSERT INTO projection_threads VALUES ('new', NULL)";
    drop(change(&legacy, &[more]));
    let refused = remove_legacy(&machine.home.database()).unwrap_err();
    let expected = LegacyDatabaseHasUnmigratedRecordsError {
        projects: 0,
        threads: 1,
    };
    assert_eq!(
        refused,
        DatabaseMaintenanceError::LegacyUnmigrated(expected)
    );
    assert!(legacy.exists());
}

#[tokio::test]
async fn stops_the_service_of_this_home_while_it_repairs() {
    let harness = Harness::linux();
    let service = harness.service().await;
    service.installed().await;
    harness.clear_commands();
    let home = Home::at(Path::new(&harness.base_dir));
    home.make_folders().await.unwrap();
    home.prepare_database().await.unwrap();
    let database = home.database();
    drop(change(&database, &["PRAGMA auto_vacuum = 0; VACUUM"]));
    let (_, message) = answered(&["doctor", "--fix"], &home, &service, None).await;
    assert_eq!(message, None);
    let ran = harness.manager_commands();
    let at = |verb: &str| ran.iter().position(|line| line.contains(verb));
    assert!(at(" stop ").is_some(), "{ran:?}");
    assert!(at(" stop ") < at("start "), "{ran:?}");
    assert_eq!(auto_vacuum(&database), 2);
}

/// The sizes are what Node's `formatBytes` gave.
#[test]
fn rounds_sizes_as_node_does() {
    for (bytes, expected) in [
        (0, "0 KiB"),
        (1, "1 KiB"),
        (1_047_552, "1023 KiB"),
        (1_047_553, "1.0 MiB"),
        (1_310_720, "1.3 MiB"),
        (1_073_689_395, "1023.9 MiB"),
        (1_073_689_396, "1.00 GiB"),
        (1_079_110_533, "1.00 GiB"),
        (1_079_110_534, "1.01 GiB"),
        (5_905_580_032, "5.50 GiB"),
    ] {
        assert_eq!(format_bytes(bytes), expected, "{bytes}");
    }
}
