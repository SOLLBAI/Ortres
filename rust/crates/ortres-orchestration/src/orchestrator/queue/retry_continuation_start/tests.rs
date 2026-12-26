#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use serde_json::{Value, json};

use crate::effect_outbox::EffectOutboxV2Shape;
use crate::orchestrator::helpers::{spread, text};
use crate::orchestrator::world::{World, create, message};

/// Runs `message:<id>` as the continuation of `source`, and answers its run.
async fn continues(world: &World, id: &str, source: &Value) -> Value {
    let command = message("a", id, json!({}));
    world.dispatch(&command).await.unwrap();
    let run = world.run_of("a", id).await;
    let source = json!({"restartContinuationOfRunId": source["id"]});
    world.set_run(&run, source).await;
    world.run_of("a", id).await
}

/// Thread `a` whose run of `message:cut` a restart ended.
async fn cut() -> (World, Value) {
    let world = World::new().await;
    world.dispatch(&create("a", json!({}))).await.unwrap();
    let command = message("a", "cut", json!({}));
    world.dispatch(&command).await.unwrap();
    world.attached("a", 1, json!({})).await;
    world.running("a", 1).await;
    world.end("a", "cut", "cancelled").await;
    let cut = world.run("a", 1).await;
    (world, cut)
}

/// The request to continue `run` again, and in how many milliseconds.
async fn retry(world: &World, run: &Value) -> Option<(Value, i64)> {
    let id = format!("effect:restart-continuation:{}", text(run, "id").unwrap());
    let outbox = &world.sink.effect_outbox;
    let effect = outbox.get(id).await.unwrap()?;
    let available_at = ortres_store::payload_scalars::iso_millis(&effect.available_at);
    let delay = available_at.unwrap() - world.clock_millis();
    Some((json!(effect.request), delay))
}

async fn fails(world: &World, run: &Value, class: &str) {
    let failure = json!({"class": class, "code": null});
    let ordinal = run["ordinal"].as_i64().unwrap();
    world.failed("a", ordinal, failure).await;
}

#[tokio::test]
async fn backs_off_twice_from_a_continuation_the_provider_never_took_then_lets_it_fail() {
    let (world, cut) = cut().await;
    let counted = json!({
        "type": "provider-runtime.continue",
        "sourceRunId": cut["id"],
        "processLossCount": 2,
    });
    let of_cut = format!("effect:restart-continuation:{}", text(&cut, "id").unwrap());
    world.effect("a", &of_cut, counted).await;
    let first = continues(&world, "first", &cut).await;
    fails(&world, &first, "provider_error").await;
    // A start that failed is no crash, so the crashes counted so far stay as they are.
    let expected = |run: &Value| {
        json!({
            "type": "provider-runtime.continue",
            "sourceRunId": run["id"],
            "processLossCount": 2,
        })
    };
    assert_eq!(
        retry(&world, &first).await,
        Some((expected(&first), 60_000))
    );
    let second = continues(&world, "second", &first).await;
    fails(&world, &second, "provider_error").await;
    assert_eq!(
        retry(&world, &second).await,
        Some((expected(&second), 180_000))
    );
    let third = continues(&world, "third", &second).await;
    fails(&world, &third, "provider_error").await;
    assert_eq!(retry(&world, &third).await, None);
}

#[tokio::test]
async fn a_failure_that_repeats_is_not_retried() {
    for class in ["usage_limit", "permission_error", "validation_error"] {
        let (world, cut) = cut().await;
        let first = continues(&world, "first", &cut).await;
        fails(&world, &first, class).await;
        assert_eq!(retry(&world, &first).await, None, "{class}");
    }
}

/// Once the provider took the prompt, starting again would repeat the turn.
#[tokio::test]
async fn a_continuation_that_the_provider_took_is_not_repeated() {
    let (world, cut) = cut().await;
    let first = continues(&world, "first", &cut).await;
    world.running("a", 2).await;
    fails(&world, &first, "provider_error").await;
    assert_eq!(world.run_of("a", "first").await["status"], "failed");
    assert_eq!(retry(&world, &first).await, None);
}

#[tokio::test]
async fn a_run_that_continues_nothing_is_not_retried() {
    let (world, _) = cut().await;
    world
        .dispatch(&message("a", "plain", json!({})))
        .await
        .unwrap();
    let plain = world.run_of("a", "plain").await;
    fails(&world, &plain, "provider_error").await;
    assert_eq!(retry(&world, &plain).await, None);
}

/// A turn without an attempt took the prompt of a continuation without one.
#[tokio::test]
async fn a_turn_without_an_attempt_belongs_to_a_continuation_without_one() {
    for (attempt_id, retried) in [(Value::Null, false), (json!("attempt:other"), true)] {
        let (world, cut) = cut().await;
        let first = continues(&world, "first", &cut).await;
        world.running("a", 2).await;
        let turn = world.row("a", "providerTurns", &json!("turn:a:2")).await;
        let turn = json!({
            "type": "provider-turn.updated",
            "threadId": "a",
            "payload": spread(&turn, json!({"runAttemptId": attempt_id})),
        });
        world.write(vec![turn]).await;
        let failed = json!({
            "status": "failed",
            "activeAttemptId": null,
            "completedAt": world.iso(),
        });
        world.set_run(&first, failed).await;
        let retry = retry(&world, &first).await;
        assert_eq!(retry.is_some(), retried, "{attempt_id}");
    }
}
