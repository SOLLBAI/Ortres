//! `ScheduledTaskService.webhook.test.ts`: dedupe, coalescing windows, the queue and recovery.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashSet;

use super::webhook::*;
use super::*;

const DAY: i64 = 24 * 60 * 60 * 1_000;

/// One tick of `webhook-coalescing` and the runs it started.
async fn drain(service: &ScheduledTaskService) {
    service.dispatch_pending_webhooks().await.unwrap();
    service.settle().await;
}

async fn rows(world: &World, table: &str) -> i64 {
    world
        .value(&format!("SELECT COUNT(*) FROM {table}"))
        .await
        .as_i64()
        .unwrap()
}

const PENDING: &str = "scheduled_task_webhook_pending";
const REPLAY_KEYS: &str = "scheduled_task_webhook_replay_keys";
const RELAY_CLAIMS: &str = "scheduled_task_webhook_relay_deliveries";

async fn outcome_counts(world: &World) -> Vec<(String, i64)> {
    world
        .sql
        .run(|connection| {
            connection
                .prepare(
                    "SELECT outcome, COUNT(*) AS count FROM scheduled_task_webhook_deliveries \
                     GROUP BY outcome ORDER BY outcome",
                )
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .await
        .unwrap()
}

async fn run_count(service: &ScheduledTaskService) -> i64 {
    service.list().await.unwrap().tasks[0].run_count
}

fn coalescing(coalesce_key: &str) -> Value {
    json!({
        "type": "webhook",
        "dedupe": {"coalesceKey": coalesce_key, "coalesceWindowSeconds": 10},
    })
}

fn replaying_window(replay_key: &str, coalesce_key: &str) -> Value {
    json!({
        "type": "webhook",
        "dedupe": {
            "replayKey": replay_key,
            "coalesceKey": coalesce_key,
            "coalesceWindowSeconds": 10,
        },
    })
}

const FAIL_COMPLETION: &str = "CREATE TRIGGER fail_completion BEFORE UPDATE ON scheduled_tasks \
     WHEN NEW.last_run_status = 'succeeded' \
     BEGIN SELECT RAISE(FAIL, 'completion unavailable'); END";

fn fail_next_launch(world: &World) {
    world
        .threads
        .launch_results
        .lock()
        .unwrap()
        .push_back(Err("injected start failure".to_owned()));
}

fn hold_launches(world: &World) -> Arc<Semaphore> {
    let gate = Arc::new(Semaphore::new(0));
    *world.threads.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));
    gate
}

#[tokio::test]
async fn preserves_omitted_dedupe_settings_releases_duplicate_claims_and_retains_coalesced_claims()
{
    let world = World::new();
    let service = world.service().await;
    let dedupe = json!({
        "replayKey": "{{headers.delivery-id}}",
        "coalesceKey": "{{body.group}}",
        "coalesceWindowSeconds": 10,
    });
    let task = save(
        &service,
        json!({"schedule": {"type": "webhook", "dedupe": dedupe}}),
    )
    .await;
    let updated = save(&service, json!({})).await;
    assert_eq!(
        serde_json::to_value(&updated.schedule).unwrap()["dedupe"],
        dedupe
    );
    let request = |id: &str, body: &str| {
        with_body(
            with_headers(request_for(&task), &[("delivery-id", id)]),
            body,
        )
    };
    trigger(&service, request("A", "{}")).await;
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    trigger(&service, request("B1", r#"{"group":"B"}"#)).await;
    for i in 0..5 {
        let duplicate = trigger(
            &service,
            with_relay(request("A", "{}"), &format!("duplicate-{i}")),
        )
        .await;
        assert_eq!(accepted(&duplicate), Some("duplicate"));
        let coalesced = trigger(
            &service,
            with_relay(
                request(&format!("B{}", i + 2), r#"{"group":"B"}"#),
                &format!("coalesced-{i}"),
            ),
        )
        .await;
        assert_eq!(accepted(&coalesced), Some("coalesced"));
    }
    let claims = world
        .value(
            "SELECT group_concat(relay_delivery_id) FROM (SELECT relay_delivery_id \
             FROM scheduled_task_webhook_relay_deliveries ORDER BY relay_delivery_id)",
        )
        .await;
    assert_eq!(
        claims,
        "coalesced-0,coalesced-1,coalesced-2,coalesced-3,coalesced-4"
    );
    assert!(
        outcomes(&deliveries(&service, &task.id, false).await)
            .iter()
            .all(|outcome| outcome != "duplicate" && outcome != "coalesced")
    );
    let fresh = trigger(&service, with_relay(request("C", "{}"), "duplicate-0")).await;
    assert_eq!(accepted(&fresh), Some("accepted"));
    service.settle().await;
    assert_eq!(world.launches().len(), 2);
    let cleared = save(
        &service,
        json!({"schedule": {"type": "webhook", "dedupe": {}}}),
    )
    .await;
    assert_eq!(
        serde_json::to_value(&cleared.schedule).unwrap()["dedupe"],
        json!({})
    );
}

#[tokio::test]
async fn dedupes_replay_keys_per_task_persists_them_and_expires_them_after_seven_days() {
    let world = World::new();
    let service = world.service().await;
    let schedule = json!({"type": "webhook", "dedupe": {"replayKey": "{{headers.delivery-id}}"}});
    let task = save(&service, json!({"schedule": schedule})).await;
    let request = with_headers(request_for(&task), &[("delivery-id", "A")]);
    let first = trigger(&service, request.clone()).await;
    assert_eq!(accepted(&first), Some("accepted"));
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    let replay = trigger(&service, request.clone()).await;
    assert_eq!(accepted(&replay), Some("duplicate"));
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    let other = save(
        &service,
        json!({"id": "scheduled-task:other", "schedule": schedule}),
    )
    .await;
    trigger(
        &service,
        with_headers(request_for(&other), &[("delivery-id", "A")]),
    )
    .await;
    service.settle().await;
    assert_eq!(world.launches().len(), 2);
    let restarted = world.service().await;
    let replay = trigger(&restarted, request.clone()).await;
    assert_eq!(accepted(&replay), Some("duplicate"));
    world.adjust(7 * DAY);
    let expired = trigger(&service, request).await;
    assert_eq!(accepted(&expired), Some("accepted"));
    service.settle().await;
    assert_eq!(world.launches().len(), 3);
    assert!(
        outcomes(&deliveries(&service, &task.id, true).await)
            .iter()
            .any(|outcome| outcome == "duplicate")
    );
}

#[tokio::test]
async fn coalesces_i_deliveries_into_one_run_with_the_latest_body_headers_and_query() {
    for count in [1_usize, 3] {
        let world = World::new();
        let service = world.service().await;
        let task = save(
            &service,
            json!({
                "prompt": "{{body.value}} {{headers.version}} {{query.version}}",
                "schedule": coalescing("{{body.key}}"),
            }),
        )
        .await;
        for value in 1..=count {
            let body = json!({"key": "B", "value": value}).to_string();
            let version = value.to_string();
            let mut request = with_body(
                with_headers(request_for(&task), &[("version", &version)]),
                &body,
            );
            request.request.query = format!("version={value}");
            trigger(&service, request).await;
            if value < count {
                world.adjust(2_000);
            }
        }
        let owner = deliveries(&service, &task.id, true)
            .await
            .into_iter()
            .find(|delivery| delivery["outcome"] == "accepted")
            .unwrap();
        assert_eq!(owner["pendingWindow"], true);
        let before = delivery(&service, id_of(&owner), true).await;
        assert_eq!(before["pendingWindow"], true);
        let expected = json!({"key": "B", "value": count}).to_string();
        assert_eq!(before["body"], expected.as_str());
        assert_eq!(before["headers"]["version"], count.to_string().as_str());
        assert_eq!(before["query"], format!("version={count}").as_str());
        assert_eq!(before["bodyBytes"], expected.len());
        assert_eq!(world.launches().len(), 0);
        drain(&service).await;
        assert_eq!(world.launches().len(), 0);
        world.adjust(if count == 1 { 10_000 } else { 6_000 });
        drain(&service).await;
        assert_eq!(world.launches().len(), 1);
        let marked = format!(">{count}<");
        assert_eq!(launch_text(&world, 0).matches(&marked).count(), 3);
        drain(&service).await;
        assert_eq!(world.launches().len(), 1);
        let logged = outcomes(&deliveries(&service, &task.id, true).await);
        let after = delivery(&service, id_of(&owner), true).await;
        assert_eq!(after["pendingWindow"], false);
        assert_eq!(after["body"], before["body"]);
        assert!(after["renderedPrompt"].as_str().unwrap().contains(&marked));
        assert_eq!(logged.iter().filter(|o| *o == "accepted").count(), 1);
        assert_eq!(
            logged.iter().filter(|o| *o == "coalesced").count(),
            count - 1
        );
    }
}

#[tokio::test]
async fn a_coalesced_window_dispatches_the_prompt_saved_after_it_opened() {
    let world = World::new();
    let service = world.service().await;
    let changes = |prompt: &str| json!({"prompt": prompt, "schedule": coalescing("{{body.id}}")});
    let task = save(&service, changes("Use the original instructions.")).await;
    let body = json!({"id": "review"}).to_string();
    trigger(&service, with_body(request_for(&task), &body)).await;
    save(&service, changes("Use the updated instructions.")).await;
    world.adjust(10_000);
    drain(&service).await;
    assert_eq!(launch_text(&world, 0), "Use the updated instructions.");
    let owner = deliveries(&service, &task.id, false).await;
    let detail = delivery(&service, id_of(&owner[0]), false).await;
    assert_eq!(detail["renderedPrompt"], "Use the updated instructions.");
}

#[tokio::test]
async fn retrying_a_running_window_keeps_the_prompt_it_was_dispatched_with() {
    let world = World::new();
    let service = world.service().await;
    let changes = |prompt: &str| json!({"prompt": prompt, "schedule": coalescing("{{body}}")});
    let task = save(&service, changes("Prompt when the window opened")).await;
    trigger(&service, request_for(&task)).await;
    save(&service, changes("Prompt at dispatch")).await;
    world.execute(FAIL_COMPLETION).await;
    world.adjust(10_000);
    drain(&service).await;
    assert_eq!(launch_text(&world, 0), "Prompt at dispatch");
    save(&service, changes("Prompt saved after dispatch")).await;
    world.execute("DROP TRIGGER fail_completion").await;
    drain(&service).await;
    assert_eq!(rows(&world, PENDING).await, 0);
    let owner = deliveries(&service, &task.id, false).await;
    let detail = delivery(&service, id_of(&owner[0]), false).await;
    assert_eq!(detail["renderedPrompt"], "Prompt at dispatch");
}

#[tokio::test]
async fn a_coalesced_window_fails_its_delivery_when_the_task_row_cannot_be_read() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({"schedule": coalescing("{{body}}")})).await;
    trigger(&service, request_for(&task)).await;
    world
        .execute("UPDATE scheduled_tasks SET model_selection_json = 'not json'")
        .await;
    world.adjust(10_000);
    drain(&service).await;
    assert_eq!(world.launches().len(), 0);
    assert_eq!(rows(&world, PENDING).await, 0);
    assert_eq!(
        world
            .value("SELECT outcome FROM scheduled_task_webhook_deliveries")
            .await,
        "dispatch_failed"
    );
    // Failing before dispatch means a later successful read cannot send the stale snapshot.
    assert_eq!(
        world
            .value("SELECT error FROM scheduled_task_webhook_deliveries")
            .await,
        "The pending webhook payload could not be prepared."
    );
}

#[tokio::test]
async fn recovers_a_persisted_coalescing_window_after_restarting_the_service() {
    let world = World::new();
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule": coalescing("{{headers.content-type}}")}),
    )
    .await;
    trigger(&service, request_for(&task)).await;
    world.adjust(4_000);
    let restarted = world.service().await;
    drain(&restarted).await;
    assert_eq!(world.launches().len(), 0);
    world.adjust(6_000);
    drain(&restarted).await;
    assert_eq!(world.launches().len(), 1);
    drain(&restarted).await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(rows(&world, PENDING).await, 0);
}

#[tokio::test]
async fn rolls_back_replay_and_pending_state_when_recording_a_delivery_fails() {
    let world = World::new();
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule":
            replaying_window("{{headers.content-type}}", "{{headers.content-type}}")}),
    )
    .await;
    world
        .execute(
            "CREATE TRIGGER fail_dedupe_log BEFORE INSERT ON scheduled_task_webhook_deliveries \
             BEGIN SELECT RAISE(FAIL, 'injected'); END",
        )
        .await;
    assert!(service.trigger_webhook(request_for(&task)).await.is_err());
    assert_eq!(rows(&world, PENDING).await, 0);
    assert_eq!(rows(&world, REPLAY_KEYS).await, 0);
    world.execute("DROP TRIGGER fail_dedupe_log").await;
    let retry = trigger(&service, request_for(&task)).await;
    assert_eq!(accepted(&retry), Some("accepted"));
    world.adjust(10_000);
    drain(&service).await;
    assert_eq!(world.launches().len(), 1);
}

#[tokio::test]
async fn queue_full_deliveries_release_replay_keys_so_a_later_retry_runs() {
    let world = World::new();
    let gate = hold_launches(&world);
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule":
            {"type": "webhook", "dedupe": {"replayKey": "{{headers.delivery-id}}"}}}),
    )
    .await;
    let request = |i: usize| {
        let id = i.to_string();
        with_headers(request_for(&task), &[("delivery-id", &id)])
    };
    for i in 0..20 {
        trigger(&service, request(i)).await;
    }
    launched(&world, 1).await;
    let full = trigger(&service, request(20)).await;
    assert_eq!(
        full,
        WebhookTriggerResult::RateLimited {
            outcome: "queue_full"
        }
    );
    gate.add_permits(1_000);
    service.settle().await;
    assert_eq!(world.launches().len(), 20);
    let retry = trigger(&service, request(20)).await;
    assert_eq!(accepted(&retry), Some("accepted"));
    service.settle().await;
    assert_eq!(world.launches().len(), 21);
}

#[tokio::test]
async fn removes_corrupt_pending_s_instead_of_retrying_forever() {
    for column in ["task_json", "request_json"] {
        let world = World::new();
        let service = world.service().await;
        let task = save(
            &service,
            json!({"schedule": replaying_window("{{body}}", "{{body}}")}),
        )
        .await;
        trigger(&service, request_for(&task)).await;
        world
            .execute(&format!(
                "UPDATE scheduled_task_webhook_pending SET {column} = 'broken'"
            ))
            .await;
        world.adjust(10_000);
        drain(&service).await;
        assert_eq!(rows(&world, PENDING).await, 0);
        assert_eq!(rows(&world, REPLAY_KEYS).await, 0);
        let logged = deliveries(&service, &task.id, false).await;
        assert_eq!(logged[0]["outcome"], "dispatch_failed");
        drain(&service).await;
    }
}

#[tokio::test]
async fn restarting_after_a_coalesced_launch_before_pending_deletion_does_not_launch_or_count_it_twice()
 {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({"schedule": coalescing("{{body}}")})).await;
    let first = trigger(&service, request_for(&task)).await;
    world
        .execute(
            "CREATE TRIGGER fail_pending_delete BEFORE DELETE ON scheduled_task_webhook_pending \
             BEGIN SELECT RAISE(FAIL,'crash after launch'); END",
        )
        .await;
    world.adjust(10_000);
    drain(&service).await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(
        world.launches()[0].command_id,
        format!("scheduled-task:{}:webhook:{}", task.id, delivery_id(&first))
    );
    assert_eq!(run_count(&service).await, 1);
    assert_eq!(
        world
            .value("SELECT COUNT(*) FROM scheduled_task_webhook_pending WHERE state = 'completed'")
            .await,
        1
    );
    world.execute("DROP TRIGGER fail_pending_delete").await;
    let restarted = world.service().await;
    drain(&restarted).await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(run_count(&restarted).await, 1);
    assert_eq!(rows(&world, PENDING).await, 0);
}

#[tokio::test]
async fn guards_bad_signature_floods_separately_from_valid_run_admission() {
    let world = World::new();
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule": {"type": "webhook", "signature":
            {"header": "signature", "encoding": "hex", "prefix": "", "secret": "secret"}}}),
    )
    .await;
    let mut tags = Vec::new();
    for _ in 0..75 {
        tags.push(tag(&trigger(&service, request_for(&task)).await));
    }
    assert_eq!(
        tags.iter().filter(|t| **t == "rejected_signature").count(),
        60
    );
    assert_eq!(tags.iter().filter(|t| **t == "rate_limited").count(), 15);
    assert_eq!(rows(&world, "scheduled_task_webhook_deliveries").await, 51);
}

#[tokio::test]
async fn start_failures_release_both_replay_keys_and_relay_claims_for_redelivery() {
    let world = World::new();
    fail_next_launch(&world);
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule": {"type": "webhook", "dedupe": {"replayKey": "{{body}}"}}}),
    )
    .await;
    let request = with_relay(request_for(&task), "failed-start");
    trigger(&service, request.clone()).await;
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(rows(&world, REPLAY_KEYS).await, 0);
    assert_eq!(rows(&world, RELAY_CLAIMS).await, 0);
    let listed = service.list().await.unwrap().tasks.remove(0);
    assert_eq!(
        listed.last_run_error.as_deref(),
        Some("injected start failure")
    );
    let retry = trigger(&service, request).await;
    service.settle().await;
    assert_eq!(accepted(&retry), Some("accepted"));
    assert_eq!(world.launches().len(), 2);
    let listed = service.list().await.unwrap().tasks.remove(0);
    assert_eq!(listed.last_run_status, RunStatus::Succeeded);
}

#[tokio::test]
async fn a_start_failure_releases_the_relay_claim_when_the_task_row_is_replaced_mid_run() {
    let world = World::new();
    let gate = hold_launches(&world);
    fail_next_launch(&world);
    let service = world.service().await;
    let task = save(&service, json!({})).await;
    let request = with_relay(request_for(&task), "replaced-mid-run");
    trigger(&service, request.clone()).await;
    launched(&world, 1).await;
    // A same-id recreate while the launch is out: the stored row is no longer this run's.
    world
        .execute("UPDATE scheduled_tasks SET last_run_status = 'never', last_run_at = NULL")
        .await;
    gate.add_permits(1_000);
    service.settle().await;
    let retry = trigger(&service, request).await;
    assert_eq!(accepted(&retry), Some("accepted"));
    service.settle().await;
    assert_eq!(world.launches().len(), 2);
}

#[tokio::test]
async fn main_retention_keeps_fifty_runs_and_preserves_filtered_and_dedupe_buckets() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({})).await;
    trigger(&service, request_for(&task)).await;
    service.settle().await;
    for outcome in ["filtered", "duplicate"] {
        world
            .execute(&format!(
                "WITH RECURSIVE n(value) AS (SELECT 1 UNION ALL SELECT value + 1 FROM n \
                   WHERE value < 20)
                 INSERT INTO scheduled_task_webhook_deliveries
                 SELECT '{outcome}' || n.value, d.task_id, d.received_at, d.method, d.query,
                   d.headers_json, d.body, d.body_bytes, d.body_truncated, '{outcome}',
                   d.signature_verified, d.missing_fields_json, d.rendered_prompt, d.error
                 FROM n CROSS JOIN (SELECT * FROM scheduled_task_webhook_deliveries
                   WHERE outcome = 'accepted' LIMIT 1) d"
            ))
            .await;
    }
    for _ in 0..59 {
        assert_eq!(
            tag(&trigger(&service, request_for(&task)).await),
            "accepted"
        );
        service.settle().await;
    }
    assert_eq!(world.launches().len(), 60);
    assert_eq!(
        outcome_counts(&world).await,
        [
            ("accepted".to_owned(), 50),
            ("duplicate".to_owned(), 20),
            ("filtered".to_owned(), 20),
        ]
    );
}

#[tokio::test]
async fn keeps_replay_keys_when_dispatch_succeeds_but_completion_bookkeeping_fails() {
    let world = World::new();
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule": {"type": "webhook", "dedupe": {"replayKey": "{{body}}"}}}),
    )
    .await;
    world.execute(FAIL_COMPLETION).await;
    trigger(&service, request_for(&task)).await;
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(rows(&world, REPLAY_KEYS).await, 1);
    world.execute("DROP TRIGGER fail_completion").await;
    let retry = trigger(&service, request_for(&task)).await;
    assert_eq!(accepted(&retry), Some("duplicate"));
    service.settle().await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(run_count(&service).await, 1);
}

fn long_prompt() -> String {
    format!("{{{{body.absent}}}}{}{{{{body.text}}}}", " ".repeat(10_000))
}

fn long_body(length: usize) -> String {
    json!({"group": "B", "text": "x".repeat(length)}).to_string()
}

#[tokio::test]
async fn bounds_coalesced_prompt_logs_and_checks_trimmed_length_for_i_body_characters() {
    for length in [119_000_usize, 120_000] {
        let world = World::new();
        let service = world.service().await;
        let task = save(
            &service,
            json!({"prompt": long_prompt(), "schedule": coalescing("{{body.group}}")}),
        )
        .await;
        let first = trigger(&service, with_body(request_for(&task), &long_body(length))).await;
        assert_eq!(tag(&first), "accepted");
        world.adjust(10_000);
        drain(&service).await;
        let logged = deliveries(&service, &task.id, false).await;
        if length == 119_000 {
            assert_eq!(world.launches().len(), 1);
            assert!(launch_text(&world, 0).encode_utf16().count() > 120_000);
            assert_eq!(logged[0]["outcome"], "accepted");
            let detail = delivery(&service, id_of(&logged[0]), false).await;
            let prompt = detail["renderedPrompt"].as_str().unwrap();
            assert_eq!(prompt.encode_utf16().count(), 64 * 1024);
        } else {
            assert_eq!(world.launches().len(), 0);
            assert_eq!(logged[0]["outcome"], "dispatch_failed");
            assert_eq!(logged[0]["error"], "The filled-in prompt is too long.");
        }
    }
}

#[tokio::test]
async fn oversized_coalesced_windows_stay_within_the_suppression_buckets_limit() {
    let world = World::new();
    let service = world.service().await;
    let task = save(
        &service,
        json!({"prompt": long_prompt(), "schedule": coalescing("{{body.group}}")}),
    )
    .await;
    let body = long_body(120_000);
    for _ in 0..21 {
        let result = trigger(&service, with_body(request_for(&task), &body)).await;
        assert_eq!(accepted(&result), Some("accepted"));
        world.adjust(10_000);
        drain(&service).await;
    }
    assert_eq!(world.launches().len(), 0);
    assert_eq!(
        outcome_counts(&world).await,
        [("dispatch_failed".to_owned(), 20)]
    );
}

#[tokio::test]
async fn keeps_relay_claims_for_i_coalesced_updates_after_their_window_closes() {
    for count in [1_usize, 11] {
        let world = World::new();
        let service = world.service().await;
        let task = save(
            &service,
            json!({"prompt": "{{body.value}}", "schedule": coalescing("{{body.group}}")}),
        )
        .await;
        let request = |value: usize| {
            let body = json!({"group": "B", "value": value}).to_string();
            with_body(
                with_relay(request_for(&task), &format!("coalesced-relay-{value}")),
                &body,
            )
        };
        trigger(&service, request(0)).await;
        for i in 1..=count {
            let result = trigger(&service, request(i)).await;
            assert_eq!(accepted(&result), Some("coalesced"));
        }
        assert_eq!(rows(&world, RELAY_CLAIMS).await, count as i64 + 1);
        world.adjust(10_000);
        drain(&service).await;
        assert!(launch_text(&world, 0).contains(&format!(">{count}<")));
        let retry = trigger(&service, request(count)).await;
        assert_eq!(accepted(&retry), Some("duplicate"));
        assert_eq!(rows(&world, PENDING).await, 0);
        assert_eq!(run_count(&service).await, 1);
        service.settle().await;
        assert_eq!(world.launches().len(), 1);
    }
}

#[tokio::test]
async fn failed_windows_release_every_members_replay_key_and_relay_claim() {
    let world = World::new();
    fail_next_launch(&world);
    let service = world.service().await;
    let task = save(
        &service,
        json!({
            "prompt": "{{body.value}}",
            "schedule": replaying_window("{{headers.delivery-id}}", "{{body.group}}"),
        }),
    )
    .await;
    let request = |id: &str| {
        let body = json!({"group": "same", "value": id}).to_string();
        with_body(
            with_relay(with_headers(request_for(&task), &[("delivery-id", id)]), id),
            &body,
        )
    };
    trigger(&service, request("A")).await;
    for i in 0..12 {
        trigger(&service, request(&format!("B{i}"))).await;
    }
    assert_eq!(rows(&world, RELAY_CLAIMS).await, 13);
    world.adjust(10_000);
    drain(&service).await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(rows(&world, REPLAY_KEYS).await, 0);
    assert_eq!(rows(&world, RELAY_CLAIMS).await, 0);
    let retry = trigger(&service, request("B11")).await;
    assert_eq!(accepted(&retry), Some("accepted"));
    world.adjust(10_000);
    drain(&service).await;
    assert!(launch_text(&world, 1).contains("B11"));
    assert_eq!(run_count(&service).await, 2);
}

#[tokio::test]
async fn recovery_finishes_failed_window_claim_cleanup_without_counting_the_attempt_twice() {
    let world = World::new();
    fail_next_launch(&world);
    let service = world.service().await;
    let task = save(
        &service,
        json!({"schedule": replaying_window("{{headers.delivery-id}}", "{{body}}")}),
    )
    .await;
    let request =
        |id: &str| with_relay(with_headers(request_for(&task), &[("delivery-id", id)]), id);
    trigger(&service, request("A")).await;
    trigger(&service, request("B")).await;
    world
        .execute(
            "CREATE TRIGGER fail_claim_cleanup BEFORE DELETE \
             ON scheduled_task_webhook_relay_deliveries \
             BEGIN SELECT RAISE(FAIL, 'cleanup unavailable'); END",
        )
        .await;
    world.adjust(10_000);
    drain(&service).await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(run_count(&service).await, 1);
    assert_eq!(
        world
            .value("SELECT state FROM scheduled_task_webhook_pending")
            .await,
        "failed"
    );
    world.execute("DROP TRIGGER fail_claim_cleanup").await;
    let restarted = world.service().await;
    drain(&restarted).await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(run_count(&restarted).await, 1);
    assert_eq!(rows(&world, PENDING).await, 0);
    assert_eq!(rows(&world, REPLAY_KEYS).await, 0);
    assert_eq!(rows(&world, RELAY_CLAIMS).await, 0);
    let retry = trigger(&restarted, request("B")).await;
    assert_eq!(accepted(&retry), Some("accepted"));
    world.adjust(10_000);
    drain(&restarted).await;
    assert_eq!(world.launches().len(), 2);
    assert_eq!(run_count(&restarted).await, 2);
}

#[tokio::test]
async fn dispatches_an_overdue_window_exactly_once_after_its_deadline_passed_while_stopped() {
    let world = World::new();
    let service = world.service().await;
    let task = save(&service, json!({"schedule": coalescing("{{body}}")})).await;
    trigger(&service, request_for(&task)).await;
    assert_eq!(world.launches().len(), 0);
    // The first service is dropped before the deadline advances.
    drop(service);
    world.adjust(30_000);
    let restarted = world.service().await;
    drain(&restarted).await;
    assert_eq!(world.launches().len(), 1);
    for _ in 0..3 {
        drain(&restarted).await;
    }
    assert_eq!(world.launches().len(), 1);
    assert_eq!(run_count(&restarted).await, 1);
    assert_eq!(rows(&world, PENDING).await, 0);
    drop(restarted);
    let again = world.service().await;
    drain(&again).await;
    assert_eq!(world.launches().len(), 1);
    assert_eq!(run_count(&again).await, 1);
}

// TypeScript makes the render throw on a body nested 20,000 deep, which serde refuses to parse
// instead. A stored request that cannot be read is the Rust window that cannot be prepared.
#[tokio::test]
async fn removes_a_window_with_a_render_defect_and_dispatches_the_tasks_next_window() {
    let world = World::new();
    let service = world.service().await;
    let task = save(
        &service,
        json!({
            "prompt": "{{body.deep}}",
            "schedule": replaying_window("{{headers.delivery-id}}", "{{headers.group}}"),
        }),
    )
    .await;
    let request = |id: &str, body: &str| {
        with_body(
            with_relay(
                with_headers(request_for(&task), &[("delivery-id", id), ("group", id)]),
                id,
            ),
            body,
        )
    };
    let first = trigger(&service, request("bad-render", r#"{"deep":"first"}"#)).await;
    assert_eq!(tag(&first), "accepted");
    world
        .execute("UPDATE scheduled_task_webhook_pending SET request_json = 'broken'")
        .await;
    trigger(
        &service,
        request("good-render", r#"{"deep":"next window"}"#),
    )
    .await;
    world.adjust(10_000);
    drain(&service).await;
    assert!(launch_text(&world, 0).contains("next window"));
    assert_eq!(world.launches().len(), 1);
    assert_eq!(rows(&world, PENDING).await, 0);
    assert_eq!(
        world
            .value(
                "SELECT COUNT(*) FROM scheduled_task_webhook_replay_keys \
                 WHERE delivery_id = 'delivery:relay:bad-render'",
            )
            .await,
        0
    );
    assert_eq!(
        world
            .value(
                "SELECT COUNT(*) FROM scheduled_task_webhook_relay_deliveries \
                 WHERE relay_delivery_id = 'bad-render'",
            )
            .await,
        0
    );
    let failed = delivery(&service, "delivery:relay:bad-render", true).await;
    assert_eq!(failed["outcome"], "dispatch_failed");
    assert_eq!(
        failed["error"],
        "The pending webhook payload could not be prepared."
    );
    drain(&service).await;
    assert_eq!(run_count(&service).await, 1);
}

/// `completedLaunches` and `gateForTask`: a command already launched answers without launching
/// again, and the launch of the immediate delivery never ends.
struct ResumingThreads {
    fake: Arc<FakeThreads>,
    completed: Mutex<HashSet<String>>,
    held: Semaphore,
}

impl ScheduledTaskThreads for ResumingThreads {
    fn launch(&self, input: ThreadLaunchInput) -> BoxFuture<'_, Result<String, String>> {
        async move {
            let command_id = input.command_id.clone();
            if !self.completed.lock().unwrap().insert(command_id) {
                return Ok("thread-1".to_owned());
            }
            let held = input
                .initial_message
                .as_ref()
                .is_some_and(|message| message.text.contains(">immediate<"));
            let launched = self.fake.launch(input).await;
            if held {
                self.held.acquire().await.unwrap().forget();
            }
            launched
        }
        .boxed()
    }

    fn is_non_git_project<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        self.fake.is_non_git_project(project_id)
    }

    fn send_to_thread(
        &self,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'_, Result<(), SendFailure>> {
        self.fake.send_to_thread(input)
    }

    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, String>> {
        self.fake.get_thread_shell(thread_id)
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        self.fake.get_thread_records(thread_id, fields, filter)
    }

    fn get_project_thread_records<'a>(
        &'a self,
        project_id: &'a str,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        self.fake
            .get_project_thread_records(project_id, thread_id, fields, filter)
    }

    fn wait_for_thread(
        &self,
        input: ThreadManagementWaitInput,
    ) -> BoxFuture<'_, Result<Option<Value>, String>> {
        self.fake.wait_for_thread(input)
    }
}

async fn resuming_service(world: &World, threads: &Arc<ResumingThreads>) -> ScheduledTaskService {
    let now = Arc::clone(&world.now);
    let clock: Clock = Arc::new(move || now.load(Ordering::SeqCst));
    ScheduledTaskService::layer(ScheduledTaskServices {
        sql: world.sql.clone(),
        threads: Arc::clone(threads) as Arc<dyn ScheduledTaskThreads>,
        folders: Arc::clone(&world.folders) as Arc<dyn ScheduledTaskFolders>,
        secrets: Arc::clone(&world.secrets) as Arc<dyn ScheduledTaskSecrets>,
        scheduler: None,
        policy: world.managed_policy(),
        webhook_origin: Arc::new(|| async { None }.boxed()),
        clock,
        time_zone: world.time_zone.clone(),
    })
    .await
}

#[tokio::test]
async fn counts_an_interrupted_immediate_run_beside_an_unrelated_running_window_corrupt_task_s() {
    for corrupt in [false, true] {
        let world = World::new();
        let threads = Arc::new(ResumingThreads {
            fake: Arc::clone(&world.threads),
            completed: Mutex::default(),
            held: Semaphore::new(0),
        });
        let service = resuming_service(&world, &threads).await;
        let task = save(
            &service,
            json!({"prompt": "{{body.value}}", "schedule": coalescing("{{headers.group}}")}),
        )
        .await;
        let mut old = with_headers(request_for(&task), &[("group", "old")]);
        old.request.body_text = r#"{"value":"old"}"#.to_owned();
        let window = trigger(&service, old).await;
        world
            .execute(
                "CREATE TRIGGER fail_old_completion BEFORE UPDATE ON scheduled_tasks \
                 WHEN NEW.last_run_status = 'succeeded' \
                 BEGIN SELECT RAISE(FAIL, 'completion unavailable'); END",
            )
            .await;
        world.adjust(10_000);
        drain(&service).await;
        assert_eq!(world.launches().len(), 1);
        world.execute("DROP TRIGGER fail_old_completion").await;
        assert_eq!(
            world
                .value(
                    "SELECT COUNT(*) FROM scheduled_task_webhook_pending WHERE state = 'running'"
                )
                .await,
            1
        );
        let mut immediate = request_for(&task);
        immediate.request.body_text = r#"{"value":"immediate"}"#.to_owned();
        let immediate = trigger(&service, immediate).await;
        launched(&world, 2).await;
        let last_delivery = world
            .value("SELECT last_run_webhook_delivery_id FROM scheduled_tasks")
            .await;
        let model_selection = world
            .value("SELECT model_selection_json FROM scheduled_tasks")
            .await;
        assert_eq!(last_delivery, delivery_id(&immediate).as_str());
        assert_ne!(last_delivery, delivery_id(&window).as_str());
        assert_eq!(
            world.value("SELECT run_count FROM scheduled_tasks").await,
            0
        );
        if corrupt {
            world
                .execute("UPDATE scheduled_tasks SET model_selection_json = 'broken'")
                .await;
        }
        let restarted = resuming_service(&world, &threads).await;
        assert_eq!(
            world.value("SELECT run_count FROM scheduled_tasks").await,
            1
        );
        assert_eq!(
            world
                .value("SELECT last_run_status FROM scheduled_tasks")
                .await,
            "failed"
        );
        if corrupt {
            let stored = model_selection.as_str().unwrap().to_owned();
            world
                .sql
                .run(|connection| {
                    connection.execute(
                        "UPDATE scheduled_tasks SET model_selection_json = ?1",
                        [&stored],
                    )
                })
                .await
                .unwrap();
        }
        drain(&restarted).await;
        assert_eq!(world.launches().len(), 2);
        assert_eq!(run_count(&restarted).await, 2);
        assert_eq!(rows(&world, PENDING).await, 0);
        drain(&restarted).await;
        assert_eq!(run_count(&restarted).await, 2);
    }
}

#[tokio::test]
async fn filters_run_before_replay_and_coalescing_without_claiming_ignored_deliveries() {
    let world = World::new();
    let service = world.service().await;
    let mut schedule = replaying_window("{{headers.delivery-id}}", "{{body.group}}");
    schedule["filters"] = json!([{"path": "body.run", "op": "equals", "value": "true"}]);
    let task = save(
        &service,
        json!({"prompt": "{{body.value}}", "schedule": schedule}),
    )
    .await;
    let request = |id: &str, run: bool, value: &str| {
        let body = json!({"run": run, "group": "B", "value": value}).to_string();
        with_body(
            with_relay(with_headers(request_for(&task), &[("delivery-id", id)]), id),
            &body,
        )
    };
    let ignored = trigger(&service, request("A", false, "ignored")).await;
    assert_eq!(accepted(&ignored), Some("filtered"));
    assert_eq!(rows(&world, REPLAY_KEYS).await, 0);
    assert_eq!(rows(&world, PENDING).await, 0);
    assert_eq!(rows(&world, RELAY_CLAIMS).await, 0);
    let filtered_id = delivery_id(&ignored);
    let old_client = service
        .get_webhook_delivery(&task.id, &filtered_id, false)
        .await;
    assert!(old_client.is_err());
    let current = delivery(&service, &filtered_id, true).await;
    assert_eq!(current["outcome"], "filtered");
    assert_eq!(
        accepted(&trigger(&service, request("A", true, "first")).await),
        Some("accepted")
    );
    let replayed = with_relay(request("A", false, "ignored replay"), "ignored-replay");
    assert_eq!(
        accepted(&trigger(&service, replayed).await),
        Some("filtered")
    );
    assert_eq!(
        accepted(&trigger(&service, request("B", false, "ignored update")).await),
        Some("filtered")
    );
    assert_eq!(
        accepted(&trigger(&service, request("B", true, "latest")).await),
        Some("coalesced")
    );
    world.adjust(10_000);
    drain(&service).await;
    assert!(launch_text(&world, 0).contains("latest"));
    assert_eq!(world.launches().len(), 1);
}
