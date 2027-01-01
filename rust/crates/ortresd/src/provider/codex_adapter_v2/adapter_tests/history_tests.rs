//! Rolling back and forking.

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::super::session::threads::{ForkBoundary, fork_boundary, rollback_turn_count};
use super::harness::{Entry, Setup, THREAD_ENV_KEY, exchange, preamble, thread_config};

fn provider_turn(id: &str, ordinal: u64, status: &str, provider_thread_id: &Value) -> Value {
    json!({
        "id": format!("provider-turn-{id}"),
        "providerThreadId": provider_thread_id,
        "nativeTurnRef": {
            "driver": "codex", "nativeId": format!("native-turn-{id}"), "strength": "strong",
        },
        "ordinal": ordinal,
        "status": status,
    })
}

fn without_native_id(mut turn: Value) -> Value {
    turn["nativeTurnRef"] = json!({ "driver": "codex", "nativeId": null, "strength": "none" });
    turn
}

fn rollback_to(provider_thread: &Value, turn: &Value, turns: &[&Value]) -> Value {
    json!({
        "providerThread": provider_thread,
        "target": {
            "type": "provider_turn",
            "checkpointId": "checkpoint",
            "appRunOrdinal": 1,
            "providerTurn": turn,
        },
        "providerThreadTurns": turns,
    })
}

fn fork_after(source: &Value, turn: &Value, turns: &[&Value]) -> Value {
    json!({
        "sourceProviderThread": source,
        "sourceProviderTurns": turns,
        "providerTurnId": turn["id"],
        "targetThreadId": "thread-fork-target",
    })
}

/// `codexReplayThreadResult`.
fn thread_result(native_thread_id: &str) -> Value {
    json!({
        "result": {
            "thread": {
                "id": native_thread_id,
                "createdAt": 1_782_622_440,
                "updatedAt": 1_782_622_440,
                "status": { "type": "idle" },
                "turns": [],
            },
        },
    })
}

fn read(id: u64, thread: Value) -> [Entry; 2] {
    exchange(
        id,
        "thread/read",
        json!({ "threadId": thread["id"], "includeTurns": false }),
        json!({ "result": { "thread": thread } }),
    )
}

/// Drops the last turn, which is `native-turn-second`.
fn revert(id: u64, native_thread_id: &str) -> [Entry; 4] {
    let [asked, listed] = exchange(
        id,
        "thread/turns/list",
        json!({
            "threadId": native_thread_id,
            "cursor": null,
            "limit": 1,
            "sortDirection": "desc",
            "itemsView": "summary",
        }),
        json!({ "result": { "data": [{ "id": "native-turn-second" }], "nextCursor": null } }),
    );
    let [reverts, reverted] = exchange(
        id + 1,
        "thread/revert",
        json!({ "threadId": native_thread_id, "beforeTurnId": "native-turn-second" }),
        thread_result(native_thread_id),
    );
    [asked, listed, reverts, reverted]
}

/// Drops the turn newer than `native-turn-first`, which is the turn the rollback keeps.
fn revert_after_kept(id: u64, native_thread_id: &str) -> [Entry; 4] {
    let [asked, listed] = exchange(
        id,
        "thread/turns/list",
        json!({
            "threadId": native_thread_id,
            "cursor": null,
            "limit": 2,
            "sortDirection": "desc",
            "itemsView": "summary",
        }),
        json!({
            "result": {
                "data": [{ "id": "native-turn-second" }, { "id": "native-turn-first" }],
                "nextCursor": null,
            },
        }),
    );
    let [reverts, reverted] = exchange(
        id + 1,
        "thread/revert",
        json!({ "threadId": native_thread_id, "beforeTurnId": "native-turn-second" }),
        thread_result(native_thread_id),
    );
    [asked, listed, reverts, reverted]
}

fn opened(native_thread_id: &str) -> Vec<Entry> {
    preamble(native_thread_id, "unused", "unused")[..5].to_vec()
}

fn archived(native_thread_id: &str) -> Value {
    let message = format!("session {native_thread_id} is archived");
    json!({ "error": { "code": -32600, "message": message } })
}

// CodexAdapterV2.test.ts:473
#[test]
fn derives_the_rollback_count_from_durable_provider_turns() {
    let thread = json!({ "id": "provider-thread" });
    let first = provider_turn("first", 1, "completed", &thread["id"]);
    let second = provider_turn("second", 2, "completed", &thread["id"]);
    let running = provider_turn("running", 3, "running", &thread["id"]);
    let interrupted = provider_turn("interrupted", 4, "interrupted", &thread["id"]);
    let mut goal = provider_turn("goal-command", 5, "completed", &thread["id"]);
    goal["nativeTurnRef"] = Value::Null;
    let turns = [&goal, &interrupted, &running, &second, &first];
    let input = serde_json::from_value(rollback_to(&thread, &first, &turns)).unwrap();
    assert_eq!(rollback_turn_count(&input).unwrap(), 2);
}

// CodexAdapterV2.test.ts:585, 605
#[test]
fn resolves_where_a_fork_ends() {
    let thread = json!({ "id": "provider-thread" });
    let first = provider_turn("first", 1, "completed", &thread["id"]);
    let second = provider_turn("second", 2, "completed", &thread["id"]);
    let boundary = |first: &Value| {
        let input = fork_after(&thread, first, &[first, &second]);
        fork_boundary(&serde_json::from_value(input).unwrap()).unwrap()
    };
    assert_eq!(
        boundary(&first),
        ForkBoundary {
            last_turn_id: Some("native-turn-first".to_owned()),
            rollback_turns: 0,
        }
    );
    assert_eq!(
        boundary(&without_native_id(first)),
        ForkBoundary {
            last_turn_id: None,
            rollback_turns: 1,
        }
    );
}

// CodexAdapterV2.test.ts:11913
#[tokio::test]
async fn refuses_to_roll_back_a_thread_with_legacy_history() {
    let native_thread_id = "legacy-rollback-thread";
    let mut entries = opened(native_thread_id);
    entries.extend(read(
        3,
        json!({ "id": native_thread_id, "historyMode": "legacy" }),
    ));
    let harness = Setup::new("codex-legacy-rollback", entries).start().await;
    let thread = &harness.provider_thread;
    let first = provider_turn("first", 1, "completed", &thread["id"]);
    let second = provider_turn("second", 2, "completed", &thread["id"]);
    let input = rollback_to(thread, &first, &[&first, &second]);
    let error = harness
        .session
        .rollback_thread(serde_json::from_value(input).unwrap())
        .await
        .unwrap_err()
        .to_cause();
    assert_eq!(error["_tag"], "ProviderAdapterRollbackThreadError");
    assert!(error["cause"].to_string().contains("legacy"));
    assert_eq!(harness.seen.params_of("thread/revert"), Vec::<Value>::new());
}

// CodexAdapterV2.test.ts:12006
#[tokio::test]
async fn unarchives_an_unloaded_thread_before_rolling_it_back() {
    let native_thread_id = "archived-rollback-thread";
    let resume = json!({
        "threadId": native_thread_id,
        "excludeTurns": true,
        "config": thread_config(),
    });
    let mut entries = opened(native_thread_id);
    entries.extend(read(
        3,
        json!({
            "id": native_thread_id,
            "historyMode": "paginated",
            "status": { "type": "notLoaded" },
        }),
    ));
    entries.extend(exchange(
        4,
        "thread/resume",
        resume.clone(),
        archived(native_thread_id),
    ));
    entries.extend(exchange(
        5,
        "thread/unarchive",
        json!({ "threadId": native_thread_id }),
        thread_result(native_thread_id),
    ));
    entries.extend(exchange(
        6,
        "thread/resume",
        resume,
        thread_result(native_thread_id),
    ));
    entries.extend(revert_after_kept(7, native_thread_id));
    let harness = Setup::new("codex-archived-rollback", entries).start().await;
    let thread = &harness.provider_thread;
    let first = provider_turn("first", 1, "completed", &thread["id"]);
    let second = provider_turn("second", 2, "completed", &thread["id"]);
    let input = rollback_to(thread, &first, &[&first, &second]);
    let snapshot = harness
        .session
        .rollback_thread(serde_json::from_value(input).unwrap())
        .await
        .unwrap();
    let rolled_back = &snapshot.provider_thread;
    assert_eq!(rolled_back["nativeThreadRef"]["nativeId"], native_thread_id);
    assert_eq!(
        rolled_back["nativeConversationHeadRef"],
        first["nativeTurnRef"]
    );
}

// CodexAdapterV2.test.ts:12307
#[tokio::test]
async fn does_not_revert_the_kept_turn_when_a_rollback_is_retried() {
    let native_thread_id = "retried-rollback-thread";
    let mut entries = opened(native_thread_id);
    entries.extend(read(
        3,
        json!({ "id": native_thread_id, "historyMode": "paginated" }),
    ));
    entries.extend(exchange(
        4,
        "thread/turns/list",
        json!({
            "threadId": native_thread_id,
            "cursor": null,
            "limit": 100,
            "sortDirection": "desc",
            "itemsView": "summary",
        }),
        json!({ "result": { "data": [{ "id": "native-turn-1" }], "nextCursor": null } }),
    ));
    entries.extend(read(
        5,
        json!({
            "id": native_thread_id,
            "createdAt": 1_782_622_440,
            "updatedAt": 1_782_622_440,
            "status": { "type": "idle" },
            "turns": [],
        }),
    ));
    let harness = Setup::new("codex-retried-rollback", entries).start().await;
    let thread = &harness.provider_thread;
    let kept_turn = provider_turn("1", 1, "completed", &thread["id"]);
    let turns: Vec<Value> = (1_u64..=101)
        .map(|ordinal| provider_turn(&ordinal.to_string(), ordinal, "completed", &thread["id"]))
        .collect();
    // A failed file restore retries after the first attempt already reverted every newer turn.
    // 100 newer turns hit the page-size cap, so a count-based revert sends this same request.
    let turn_refs: Vec<&Value> = turns.iter().collect();
    let input = rollback_to(thread, &kept_turn, &turn_refs);
    let snapshot = harness
        .session
        .rollback_thread(serde_json::from_value(input).unwrap())
        .await
        .unwrap();
    assert_eq!(
        snapshot.provider_thread["nativeConversationHeadRef"],
        kept_turn["nativeTurnRef"]
    );
    assert_eq!(harness.seen.params_of("thread/revert"), Vec::<Value>::new());
}

// CodexAdapterV2.test.ts:12121
#[tokio::test]
async fn reverts_the_fork_when_the_source_turn_has_no_native_reference() {
    let source = "fallback-source-thread";
    let fork = "fallback-fork-thread";
    let mut entries = opened(source);
    entries.extend(exchange(
        3,
        "thread/fork",
        json!({ "threadId": source, "excludeTurns": true, "config": thread_config() }),
        thread_result(fork),
    ));
    entries.extend(read(4, json!({ "id": fork, "historyMode": "paginated" })));
    entries.extend(revert(5, fork));
    let harness = Setup::new("codex-fork-fallback", entries).start().await;
    let thread = &harness.provider_thread;
    let first = without_native_id(provider_turn("first", 1, "completed", &thread["id"]));
    let second = provider_turn("second", 2, "completed", &thread["id"]);
    let input = fork_after(thread, &first, &[&first, &second]);
    let forked = harness
        .session
        .fork_thread(serde_json::from_value(input).unwrap())
        .await
        .unwrap();
    assert_eq!(forked["nativeThreadRef"]["nativeId"], fork);
    assert!(forked["id"] != thread["id"]);
    assert_eq!(forked["forkedFrom"]["providerTurnId"], first["id"]);
    assert_eq!(harness.seen.params_of("thread/revert").len(), 1);
    let forks = harness.seen.params_of("thread/fork");
    assert_eq!(forks[0]["config"][THREAD_ENV_KEY], "thread-fork-target");
}

// CodexAdapterV2.test.ts:12277
#[tokio::test]
async fn unarchives_the_source_of_a_fork() {
    let source = "archived-fork-source";
    let fork = "archived-fork-target";
    let params = json!({
        "threadId": source,
        "lastTurnId": "native-turn-first",
        "excludeTurns": true,
        "config": thread_config(),
    });
    let mut entries = opened(source);
    entries.extend(exchange(3, "thread/fork", params.clone(), archived(source)));
    entries.extend(exchange(
        4,
        "thread/unarchive",
        json!({ "threadId": source }),
        thread_result(source),
    ));
    entries.extend(exchange(5, "thread/fork", params, thread_result(fork)));
    let harness = Setup::new("codex-archived-fork", entries).start().await;
    let thread = &harness.provider_thread;
    let first = provider_turn("first", 1, "completed", &thread["id"]);
    let input = fork_after(thread, &first, &[&first]);
    let forked = harness
        .session
        .fork_thread(serde_json::from_value(input).unwrap())
        .await
        .unwrap();
    assert_eq!(forked["nativeThreadRef"]["nativeId"], fork);
    assert_eq!(forked["forkedFrom"]["providerTurnId"], first["id"]);
}
