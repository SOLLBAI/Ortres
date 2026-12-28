use pretty_assertions::assert_eq;
use rusqlite::{Connection, named_params};
use serde_json::{Value, json};

use super::{CANDIDATES, get_limit_recovery_candidates, get_limit_recovery_wake_at};
use crate::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use crate::payload_scalars::iso_millis;

fn database() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    let options = RunMigrationsOptions {
        to_migration_inclusive: None,
    };
    run_migrations(&connection, options, &run_migration_module, &mut |_| {}).unwrap();
    connection
}

#[test]
fn reads_what_node_read() {
    let recording = include_str!("../../../fixtures/golden/limit_recovery/node.jsonl");
    let mut lines = recording
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let readings = lines.next().unwrap();
    let mut compared = 0;
    for scenario in lines {
        let connection = database();
        for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            for statement in step["statements"].as_array().unwrap() {
                connection
                    .execute_batch(statement.as_str().unwrap())
                    .unwrap();
            }
            let readings = readings["readings"].as_array().unwrap();
            for (reading, answer) in readings.iter().zip(step["answers"].as_array().unwrap()) {
                let now = iso_millis(reading["now"].as_str().unwrap()).unwrap();
                let candidates = get_limit_recovery_candidates(
                    &connection,
                    now,
                    reading["autoResume"] == true,
                    reading["snooze"] == true,
                );
                let found = json!({
                    "candidates": candidates.map_or(json!("error"), Value::Array),
                    "wakeAt": get_limit_recovery_wake_at(&connection, now).unwrap(),
                });
                assert_eq!(&found, answer, "{} {index} {reading}", scenario["name"]);
                compared += 1;
            }
        }
    }
    assert_eq!(compared, 270);
}

/// The sweep runs every tick, so it must not sort every run or walk the sessions of a provider.
#[test]
fn finds_the_failed_threads_and_their_session_by_index() {
    let connection = database();
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {CANDIDATES}"))
        .unwrap();
    let params = named_params! { ":now": "", ":autoResume": true, ":snooze": true };
    let plan: Vec<String> = statement
        .query_map(params, |row| row.get("detail"))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        plan.join("\n")
            .contains("orchestration_v2_projection_turn_items_usage_limit_idx")
    );
    let lookup = |prefix: &str| plan.iter().position(|step| step.starts_with(prefix));
    let binding = lookup("SEARCH binding ").unwrap();
    let session = lookup("SEARCH session ").unwrap();
    assert!(plan[binding].contains(
        "orchestration_v2_projection_provider_session_bindings_thread_idx (thread_id=?)"
    ));
    assert!(session > binding);
    assert!(plan[session].contains("(provider_session_id=?)"));
    let errors: Vec<_> = plan
        .iter()
        .filter(|step| step.starts_with("SEARCH item ") || step.starts_with("SEARCH error "))
        .filter(|step| !step.contains("(turn_item_id=?)"))
        .collect();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("turn_items_failed_error_idx"));
    assert!(errors[0].contains("(thread_id=? AND run_id=? AND node_id=?)"));
}
