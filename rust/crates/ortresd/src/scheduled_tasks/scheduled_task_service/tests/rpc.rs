use futures::StreamExt;
use ortres_protocol::Failure;
use serde_json::{Value, json};

use super::super::rpc;
use super::*;

fn failed(result: Result<Value, Failure>) -> Value {
    match result {
        Err(Failure::Fail(error)) => error,
        _ => panic!("expected a failure"),
    }
}

async fn webhook_task(service: &ScheduledTaskService) -> Value {
    let input = rpc::read_upsert(&payload(json!({"schedule": {"type": "webhook"}}))).unwrap();
    rpc::upsert(service, input).await.unwrap()["task"].clone()
}

#[test]
fn reads_the_payloads_node_accepts() {
    assert_eq!(
        rpc::read_id(&json!({"id": " task-1 "})),
        Some("task-1".into())
    );
    assert_eq!(rpc::read_id(&json!({"id": "  "})), None);
    assert_eq!(rpc::read_id(&json!({})), None);
    assert_eq!(
        rpc::read_set_enabled(&json!({"id": "task-1", "enabled": false})),
        Some(("task-1".into(), false))
    );
    assert_eq!(rpc::read_set_enabled(&json!({"id": "task-1"})), None);
    assert!(rpc::read_upsert(&json!({"title": "No schedule"})).is_none());
}

#[tokio::test]
async fn answers_each_change_with_the_task_it_leaves() {
    let world = World::new();
    let service = world.service().await;
    let task = webhook_task(&service).await;
    let id = task["id"].as_str().unwrap().to_owned();

    let paused = rpc::set_enabled(&service, id.clone(), false).await.unwrap();
    assert_eq!(paused["task"]["enabled"], false);
    let rotated = rpc::rotate_webhook_token(&service, id.clone())
        .await
        .unwrap();
    assert!(rotated["task"]["webhook"]["path"] != task["webhook"]["path"]);
    assert_eq!(
        rpc::delete(&service, id.clone()).await.unwrap(),
        json!({"id": id})
    );
}

#[tokio::test]
async fn words_a_refusal_as_a_scheduled_task_error() {
    let world = World::new();
    let service = world.service().await;

    let error = failed(rpc::run_now(&service, "scheduled-task:none".into()).await);

    assert_eq!(
        error,
        json!({
            "_tag": "ScheduledTaskError",
            "message": "Schedule task not found.",
            "taskId": "scheduled-task:none",
        })
    );
}

#[tokio::test]
async fn shows_webhook_urls_only_to_a_session_that_may_operate() {
    let world = World::new();
    let service = world.service().await;
    webhook_task(&service).await;

    let mut operator = rpc::subscribe(&service, true);
    let mut reader = rpc::subscribe(&service, false);

    let seen = operator.next().await.unwrap().unwrap();
    assert!(seen["tasks"][0]["webhook"].is_object());
    let hidden = reader.next().await.unwrap().unwrap();
    assert_eq!(hidden["tasks"][0].get("webhook"), None);
    assert_eq!(hidden["timeZone"], "UTC");

    service
        .upsert(input(json!({"title": "Second"})))
        .await
        .unwrap();
    let next = reader.next().await.unwrap().unwrap();
    assert_eq!(next["tasks"].as_array().unwrap().len(), 2);
}
