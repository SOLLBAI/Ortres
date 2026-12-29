//! Against what Node's service did (rust/fixtures/golden/work_without_node/node.json): restarts,
//! two servers over one database, and a clock that is changed.

use std::collections::HashMap;

use futures::future::join_all;
use pretty_assertions::assert_eq;
use rusqlite::params;
use serde_json::{Value, json};

use super::*;

const NODE: &str = include_str!("../../../../../../fixtures/golden/work_without_node/node.json");

async fn insert(world: &World, step: &Value) {
    let text = |key: &str| step[key].as_str().unwrap().to_owned();
    let (id, next, status) = (text("task"), text("next"), text("status"));
    let schedule = step["schedule"].to_string();
    let created_at = "2026-12-28T11:00:00.000Z";
    let last_run_at = (status == "running").then_some(created_at);
    let inserted = world.sql.run(|connection| {
        connection.execute(
            "INSERT INTO scheduled_tasks (
               task_id, title, prompt, enabled, schedule_json, project_id, thread_id,
               workspace_strategy_json, model_selection_json, runtime_mode, interaction_mode,
               created_by, creation_source, created_at, updated_at, next_run_at, last_run_at,
               last_run_status, last_run_error, run_count
             ) VALUES (
               ?1, ?1, 'Run the check.', 1, ?2, 'project-1', NULL, '{\"type\":\"root\"}',
               '{\"instanceId\":\"codex\",\"model\":\"gpt-5\"}', 'full-access', 'default',
               'user', 'web', ?3, ?3, ?4, ?5, ?6, NULL, 0
             )",
            params![id, schedule, created_at, next, last_run_at, status],
        )
    });
    inserted.await.unwrap();
}

async fn rows(world: &World) -> Value {
    let read = world.sql.read(|connection| {
        let mut statement = connection
            .prepare(
                "SELECT task_id, next_run_at, last_run_at, last_run_status, last_run_error,
                   run_count FROM scheduled_tasks ORDER BY task_id",
            )
            .unwrap();
        let rows = statement.query_map([], |row| {
            Ok(json!({
                "task_id": row.get::<_, String>(0)?,
                "next_run_at": row.get::<_, Option<String>>(1)?,
                "last_run_at": row.get::<_, Option<String>>(2)?,
                "last_run_status": row.get::<_, String>(3)?,
                "last_run_error": row.get::<_, Option<String>>(4)?,
                "run_count": row.get::<_, i64>(5)?,
            }))
        });
        rows.unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
    });
    Value::Array(read.await)
}

#[tokio::test]
async fn schedules_as_node_does_over_restarts_and_changed_clocks() {
    let recorded: Value = serde_json::from_str(NODE).unwrap();
    for scenario in recorded["schedules"].as_array().unwrap() {
        let world = World::new();
        let mut servers = HashMap::new();
        let mut launched = 0;
        for (index, step) in scenario["steps"].as_array().unwrap().iter().enumerate() {
            let at = format!("{}, step {index}", scenario["name"]);
            let name = |key: &str| step[key].as_str().map(str::to_owned);
            if step.get("task").is_some() {
                insert(&world, step).await;
            } else if let Some(name) = name("start") {
                servers.insert(name, world.service().await);
            } else if let Some(name) = name("stop") {
                servers.remove(&name).unwrap().close().await;
            } else if let Some(names) = step["tick"].as_array() {
                let ticks = names.iter().map(|name| {
                    let service = &servers[name.as_str().unwrap()];
                    async move {
                        service.run_due_tasks().await.unwrap();
                        service.settle().await;
                    }
                });
                join_all(ticks).await;
            } else if let Some(id) = name("runNow") {
                let service = &servers[step["on"].as_str().unwrap()];
                let refusal = service.run_now(&id).await.err().map(|error| error.message);
                service.settle().await;
                assert_eq!(json!(refusal), step["answer"], "{at}");
            } else if let Some(statement) = name("sql") {
                world.execute(&statement).await;
            } else {
                world.adjust(step["passes"].as_i64().unwrap());
            }
            let launches = world.launches();
            let mut new: Vec<String> = (launches[launched..].iter())
                .filter_map(|launch| launch.initial_message.as_ref()?.scheduled_task_id.clone())
                .collect();
            new.sort_unstable();
            launched = launches.len();
            assert_eq!(json!(new), step["launches"], "{at}");
            assert_eq!(rows(&world).await, step["rows"], "{at}");
        }
    }
}
