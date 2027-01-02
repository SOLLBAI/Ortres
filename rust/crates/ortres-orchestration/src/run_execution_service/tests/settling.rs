use pretty_assertions::assert_eq;

use super::*;

const SETTLED: [&str; 2] = ["run:failed", "pull-requests-refreshed"];
const NOTHING: [&str; 0] = [];

/// `captureRootRunTermination`: a run that is this attempt's to settle, once its events are
/// consumed.
async fn terminate(
    key: &str,
    mocks: Mocks,
    provider_events: ProviderAdapterV2EventStream,
) -> Arc<World> {
    let world = World::new(key, mocks, provider_events);
    world.run(world.settling_input()).await;
    world
}

/// [`terminate`] on a run that ends interrupted, with a changed input.
async fn interrupt(
    key: &str,
    mocks: Mocks,
    change: impl FnOnce(&mut RunExecutionServiceV2StartRootRunInput),
) -> Arc<World> {
    let ids = scenario_ids(key);
    let provider_events = events([
        subagent_updated(&ids.run_owned_subagent()),
        node_updated(&ids.run_owned_subagent_node()),
        turn_item_updated(&ids.run_owned_subagent_item()),
        ids.terminal("interrupted"),
    ]);
    let world = World::new(key, mocks, provider_events);
    let mut input = world.settling_input();
    change(&mut input);
    world.run(input).await;
    world
}

fn effect_types(effects: &[PendingOrchestrationEffectV2]) -> Vec<String> {
    (effects.iter())
        .map(|effect| serde_json::to_value(&effect.request).unwrap())
        .map(|request| field(&request, "type").to_owned())
        .collect()
}

fn refusing_writes() -> Mocks {
    Mocks {
        before_guarded_write: hook(|_| async { Ok(false) }),
        ..Mocks::default()
    }
}

#[tokio::test(start_paused = true)]
async fn omits_interrupt_results_and_subagent_cascade_for_a_superseded_attempt() {
    let world = interrupt("superseded", Mocks::default(), |input| {
        input.should_finalize_run = Some(answers(|| Ok(false)));
    })
    .await;
    assert_eq!(world.final_events(), Vec::<Value>::new());
    assert_eq!(world.observed(), NOTHING);
}

#[tokio::test(start_paused = true)]
async fn emits_run_interrupt_result_when_superseded_attempt_still_has_a_hard_stop_request() {
    let world = interrupt("stop-then-steer", Mocks::default(), |input| {
        input.should_finalize_run = Some(answers(|| Ok(false)));
        input.has_unpaired_run_interrupt_request = Some(answers(|| true));
    })
    .await;
    assert_eq!(world.written_item_types(), ["run_interrupt_result"]);
    assert_eq!(world.observed(), ["pull-requests-refreshed"]);
    let request_id =
        ortres_provider::provider_core::server_id_allocator::derive::run_signal_turn_item(
            &world.ids.run,
            "interrupt-request",
        );
    let item = &world.payloads("turn-item.updated")[0];
    assert_eq!(item["parentItemId"], request_id);
}

#[tokio::test(start_paused = true)]
async fn keeps_a_stop_that_commits_while_a_workspace_handoff_completes_the_run() {
    // Stop commits after the handoff is detected and before the terminal write.
    let stop = Latch::new();
    let committed = stop.clone();
    let mocks = Mocks {
        // The sink refuses a guarded write once the Stop request is stored.
        before_guarded_write: hook(move |input: WriteIfRunCurrentInput| {
            let refused = stop.is_open() && input.unless_interrupt_requested.is_some();
            async move { Ok(!refused) }
        }),
        ..Mocks::default()
    };
    let world = interrupt("stop-races-handoff", mocks, |input| {
        input.has_workspace_moved = Some(answers(move || {
            committed.open();
            true
        }));
    })
    .await;
    let ids = &world.ids;
    assert_eq!(world.statuses("run.updated", &ids.run), ["interrupted"]);
    assert_eq!(
        world.statuses("run-attempt.updated", &ids.attempt),
        ["interrupted"]
    );
    assert_eq!(
        world.written_item_types(),
        ["subagent", "run_interrupt_result"]
    );
    let effects = world.recorded().committed_effects.clone();
    assert_eq!(effect_types(&effects), ["checkpoint.capture"]);
}

#[tokio::test(start_paused = true)]
async fn does_not_overwrite_stop_when_ownership_changes_after_the_finalization_read() {
    let world = interrupt("stop-wins", refusing_writes(), |_| {}).await;
    assert_eq!(world.final_events(), Vec::<Value>::new());
    assert_eq!(world.observed(), NOTHING);
    let submitted = world.recorded().submitted_effects.clone();
    assert_eq!(effect_types(&submitted), ["checkpoint.capture"]);
    assert_eq!(world.recorded().committed_effects, []);
}

#[tokio::test(start_paused = true)]
async fn emits_run_interrupt_result_with_the_reason_when_finalizing_the_active_attempt() {
    let hook_reason = "preCompact hook (project): Save a checkpoint.";
    for (provider_reason, request_reason, expected) in [
        (None, None, "Stopped by the provider"),
        (Some(hook_reason), None, hook_reason),
        (
            Some(hook_reason),
            Some("Stopped by the user"),
            "Stopped by the user",
        ),
    ] {
        let ids = scenario_ids("hard-stop");
        let mut terminal = ids.terminal("interrupted");
        if let Some(reason) = provider_reason {
            terminal["reason"] = json!(reason);
        }
        let world = World::new("hard-stop", Mocks::default(), events([terminal]));
        let mut input = world.settling_input();
        input.load_run_interrupt_reason = Some(answers(move || request_reason.map(str::to_owned)));
        world.run(input).await;

        assert_eq!(world.written_item_types(), ["run_interrupt_result"]);
        assert_eq!(
            world.observed(),
            ["run:interrupted", "pull-requests-refreshed"]
        );
        assert_eq!(world.payloads("turn-item.updated")[0]["message"], expected);
        let effects = world.recorded().committed_effects.clone();
        assert_eq!(effect_types(&effects), ["checkpoint.capture"]);
    }
}

#[tokio::test(start_paused = true)]
async fn keeps_a_providers_stop_reason_on_a_completed_run() {
    let reason = "sessionStart hook (user): Plugin guard blocked this session.";
    let terminal = with(
        scenario_ids("stop-reason").terminal("completed"),
        [("reason", json!(reason))],
    );
    let world = terminate("stop-reason", Mocks::default(), events([terminal])).await;
    assert_eq!(world.written_item_types(), ["system_notice"]);
    let notice = &world.payloads("turn-item.updated")[0];
    assert_eq!(notice["message"], reason);
    assert_eq!(notice["ordinal"], 198);
}

#[tokio::test(start_paused = true)]
async fn records_a_finished_run_as_failed_when_its_ownership_check_cannot_be_read() {
    let ids = scenario_ids("finalize-guard");
    let provider_events = events([ids.terminal("completed")]);
    let world = World::new("finalize-guard", Mocks::default(), provider_events);
    let mut input = world.settling_input();
    input.should_finalize_run = Some(answers(|| Err(store_unavailable())));
    world.run(input).await;
    assert_eq!(world.observed(), SETTLED);
}

#[tokio::test(start_paused = true)]
async fn does_not_refresh_pull_requests_for_auxiliary_or_stale_provider_terminals() {
    let ids = scenario_ids("auxiliary");
    let provider_events = events([
        ids.terminal_of("turn:child", "completed"),
        ids.terminal_of("turn:previous", "interrupted"),
        ids.terminal("cancelled"),
    ]);
    let world = terminate("auxiliary", Mocks::default(), provider_events).await;
    assert_eq!(
        world.observed(),
        ["run:cancelled", "pull-requests-refreshed"]
    );
}

#[tokio::test(start_paused = true)]
async fn refreshes_pull_requests_after_a_provider_stream_exits_with_an_error() {
    let world = terminate("stream-error", Mocks::default(), process_exited()).await;
    assert_eq!(world.observed(), SETTLED);
    assert_eq!(world.written_item_types(), ["error"]);
    let message = world.failure_message();
    assert!(
        message.contains("provider event stream closed unexpectedly"),
        "{message}"
    );
}

#[tokio::test(start_paused = true)]
async fn records_a_providers_input_rejection_at_turn_start_in_the_terminal_error() {
    let rejection = "goal objective must be at most 4000 characters";
    let mocks = Mocks {
        start_turn: hook(move |input: ProviderAdapterV2TurnInput| async move {
            Err(ProviderAdapterV2Error::TurnStart {
                driver: DRIVER.to_owned(),
                thread_id: input.thread_id,
                provider_thread_id: field(&input.provider_thread, "id").to_owned(),
                run_id: input.run_id,
                cause: Some(Box::new(json!({
                    "_tag": "CodexAppServerRequestError",
                    "message": rejection,
                    "code": -32600,
                    "errorMessage": rejection,
                    "method": "thread/goal/set",
                }))),
                refused_before_prompt: None,
            })
        }),
        ..Mocks::default()
    };
    let world = terminate("input-rejected", mocks, stream::pending().boxed()).await;
    assert_eq!(world.observed(), SETTLED);
    let message = world.failure_message();
    assert!(message.contains(rejection), "{message}");
    let items = world.payloads("turn-item.updated");
    assert_eq!(items[0]["failure"]["class"], "provider_error");
}

#[tokio::test(start_paused = true)]
async fn tells_the_user_why_compact_failed_on_a_provider_without_compaction() {
    let world = World::new(
        "compact-unsupported",
        Mocks::default(),
        stream::pending().boxed(),
    );
    let mut input = world.settling_input();
    input.message.text = "/compact".to_owned();
    world.run(input).await;
    let message = world.failure_message();
    assert!(message.contains("does not support /compact"), "{message}");
}

fn cannot_open_database() -> ProviderEventIngestorV2Error {
    publish_error(json!({
        "_tag": "EventSinkWriteError",
        "message": "Failed to write 1 orchestration V2 event(s).",
        "cause": { "message": "unable to open database file", "errcode": 14 },
    }))
}

#[tokio::test(start_paused = true)]
async fn stops_the_live_provider_and_background_work_before_settling_an_ingestion_failure() {
    for mode in ["failure", "interrupt-failure", "ownership-lost"] {
        let key = format!("ingestion:{mode}");
        let ids = scenario_ids(&key);
        let (started, stopped) = (Latch::new(), Latch::new());
        let (starts, stops) = (started.clone(), stopped.clone());
        let mocks = Mocks {
            start_turn: hook(move |_| {
                starts.open();
                let stopped = stopped.wait();
                async move {
                    stopped.await;
                    Ok(())
                }
            }),
            ingest: hook(|_| async { Err(cannot_open_database()) }),
            interrupt_turn: hook(move |input: ProviderAdapterV2InterruptInput| {
                stops.open();
                async move {
                    if mode == "interrupt-failure" {
                        return Err(interrupt_failed(&input));
                    }
                    Ok(())
                }
            }),
            before_guarded_write: hook(move |_| async move { Ok(mode != "ownership-lost") }),
            ..Mocks::default()
        };
        let provider_events = after(started.wait(), events([ids.root_turn("running", None)]));
        let world = World::new(&key, mocks, provider_events);
        let mut input = world.settling_input();
        input.attempt = with(input.attempt, [("providerTurnId", json!(null))]);
        world.run(input).await;

        let interrupts = world.recorded().interrupts.clone();
        assert_eq!(interrupts.len(), 1, "{mode}");
        assert_eq!(interrupts[0].provider_turn_id, ids.root_turn);
        assert_eq!(interrupts[0].provider_thread["id"], ids.provider_thread);
        assert_eq!(interrupts[0].request_runtime_restart, Some(true));
        if mode == "ownership-lost" {
            assert_eq!(world.final_events(), Vec::<Value>::new());
            assert_eq!(world.observed(), NOTHING);
            continue;
        }
        assert_eq!(world.observed(), SETTLED);
        let message = world.failure_message();
        assert!(message.contains("(SQLITE_CANTOPEN)"), "{message}");
        let repaired = world.payloads("provider-turn.updated");
        if mode == "interrupt-failure" {
            assert_eq!(repaired, Vec::<Value>::new());
        } else {
            assert_eq!(repaired.len(), 1);
            assert_eq!(repaired[0]["id"], ids.root_turn);
            assert_eq!(repaired[0]["status"], "interrupted");
            assert!(repaired[0]["completedAt"].is_string());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn tells_sqlites_own_reason_when_a_write_fails_inside_a_batch() {
    let ids = scenario_ids("batched-failure");
    let commits = Arc::new(Mutex::new(0));
    let committing = Arc::clone(&commits);
    let coordinator = crate::provider_commit_batch::make(
        Arc::new(move |work| {
            *committing.lock().unwrap() += 1;
            work()
        }),
        true,
        None,
        None,
    );
    let mocks = Mocks {
        coordinator: Some(coordinator),
        ingest: hook(|_| async { Err(cannot_open_database()) }),
        ..Mocks::default()
    };
    let text = with(
        ids.linked_child_item("assistant_message"),
        [
            ("threadId", json!(ids.thread)),
            ("runId", json!(ids.run)),
            ("streaming", json!(false)),
        ],
    );
    let provider_events = events([turn_item_updated(&text)])
        .chain(stream::pending())
        .boxed();
    let world = terminate("batched-failure", mocks, provider_events).await;
    assert_eq!(*commits.lock().unwrap(), 1);
    assert_eq!(world.observed(), SETTLED);
    let message = world.failure_message();
    assert!(message.contains("(SQLITE_CANTOPEN)"), "{message}");
}

#[tokio::test(start_paused = true)]
async fn stores_an_ended_root_turn_snapshot_after_a_failure_only_if_the_interrupt_succeeds() {
    let ended_at = "2026-07-21T11:59:59.000Z";
    for (status, failure, interrupt_fails) in [
        ("completed", "later-stream", false),
        ("failed", "later-stream", false),
        ("completed", "terminal-ingest", false),
        ("completed", "terminal-ingest", true),
    ] {
        let key = format!("terminal-snapshot:{status}:{failure}:{interrupt_fails}");
        let ids = scenario_ids(&key);
        let turns = events([
            ids.root_turn("running", None),
            ids.root_turn(status, Some(ended_at)),
        ]);
        let provider_events = if failure == "later-stream" {
            turns.chain(process_exited()).boxed()
        } else {
            turns
        };
        let durable = Arc::new(Mutex::new(Value::Null));
        let (ingested, settled) = (Arc::clone(&durable), Arc::clone(&durable));
        let mocks = Mocks {
            ingest: hook(move |input: ProviderEventIngestInput| {
                let turn = &input.event["providerTurn"];
                let refused = failure == "terminal-ingest" && turn["status"] != "running";
                if !refused {
                    *ingested.lock().unwrap() = turn.clone();
                }
                async move { if refused { Err(disk_full()) } else { Ok(0) } }
            }),
            interrupt_turn: hook(move |input: ProviderAdapterV2InterruptInput| async move {
                if interrupt_fails {
                    return Err(interrupt_failed(&input));
                }
                Ok(())
            }),
            before_guarded_write: hook(move |input: WriteIfRunCurrentInput| {
                for event in &input.events {
                    if event["type"] == "provider-turn.updated" {
                        *settled.lock().unwrap() = event["payload"].clone();
                    }
                }
                async { Ok(true) }
            }),
            ..Mocks::default()
        };
        let world = terminate(&key, mocks, provider_events).await;

        let interrupts = world.recorded().interrupts.clone();
        assert_eq!(interrupts.len(), 1, "{key}");
        assert_eq!(interrupts[0].request_runtime_restart, Some(true));
        assert_eq!(world.observed(), SETTLED);
        // A failed interrupt keeps the stored turn running for the next start to retry.
        let durable = durable.lock().unwrap();
        let (status, ended_at) = if interrupt_fails {
            ("running", None)
        } else {
            (status, Some(ended_at))
        };
        assert_eq!(durable["status"], status, "{key}");
        assert_eq!(durable["completedAt"], json!(ended_at), "{key}");
    }
}

#[tokio::test(start_paused = true)]
async fn does_not_interrupt_an_ended_provider_when_its_terminal_write_fails() {
    let ids = scenario_ids("terminal-write-failure");
    let mocks = failing_writes(1);
    let provider_events = events([ids.terminal("completed")]);
    let world = terminate("terminal-write-failure", mocks, provider_events).await;
    assert_eq!(world.recorded().interrupts, []);
    assert_eq!(world.observed(), SETTLED);
}

fn transient_write_error() -> EventSinkWriteError {
    EventSinkWriteError {
        event_count: 1,
        command_id: None,
        cause: Some(json!({
            "message": "database or disk is full",
            "errcode": 13,
            "errstr": "database or disk is full",
        })),
    }
}

#[tokio::test(start_paused = true)]
async fn retries_a_terminal_write_that_fails_once_with_a_storage_error() {
    let ids = scenario_ids("terminal-write-retry");
    let attempts = Arc::new(Mutex::new(0));
    let writing = Arc::clone(&attempts);
    let mocks = Mocks {
        ingest: hook(move |input: ProviderEventIngestInput| {
            let fails = input.event["type"] == "turn.terminal" && {
                let mut attempts = writing.lock().unwrap();
                *attempts += 1;
                *attempts == 1
            };
            async move {
                if fails {
                    return Err(disk_full());
                }
                Ok(0)
            }
        }),
        ..Mocks::default()
    };
    let world = terminate(
        "terminal-write-retry",
        mocks,
        events([ids.terminal("completed")]),
    )
    .await;
    assert_eq!(*attempts.lock().unwrap(), 2);
    assert_eq!(
        world.observed(),
        ["run:completed", "pull-requests-refreshed"]
    );
}

#[tokio::test(start_paused = true)]
async fn retries_a_finalization_write_that_fails_once_with_a_storage_error() {
    let ids = scenario_ids("finalization-write-retry");
    let writes = Arc::new(Mutex::new(0));
    let mocks = Mocks {
        before_guarded_write: hook(move |_| {
            let mut writes = writes.lock().unwrap();
            *writes += 1;
            let fails = *writes == 1;
            async move {
                if fails {
                    return Err(transient_write_error());
                }
                Ok(true)
            }
        }),
        ..Mocks::default()
    };
    let world = terminate(
        "finalization-write-retry",
        mocks,
        events([ids.terminal("completed")]),
    )
    .await;
    assert_eq!(world.recorded().guarded_writes.len(), 2);
    assert_eq!(world.elapsed(), 1000);
    assert_eq!(
        world.observed(),
        ["run:completed", "pull-requests-refreshed"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_permanent_terminal_write_error_fails_the_run_with_its_reason() {
    let ids = scenario_ids("finalization-write-permanent");
    let writes = Arc::new(Mutex::new(0));
    let mocks = Mocks {
        before_guarded_write: hook(move |_| {
            let mut writes = writes.lock().unwrap();
            *writes += 1;
            let fails = *writes == 1;
            async move {
                if fails {
                    return Err(EventSinkWriteError {
                        event_count: 1,
                        command_id: None,
                        cause: Some(json!({
                            "message": "database disk image is malformed",
                            "errcode": 11,
                            "errstr": "database disk image is malformed",
                        })),
                    });
                }
                Ok(true)
            }
        }),
        ..Mocks::default()
    };
    let world = terminate(
        "finalization-write-permanent",
        mocks,
        events([ids.terminal("completed")]),
    )
    .await;
    assert_eq!(world.recorded().guarded_writes.len(), 2);
    assert_eq!(world.observed(), SETTLED);
    let message = world.failure_message();
    assert!(message.contains("appears damaged"), "{message}");
}

fn start_failed(input: ProviderAdapterV2TurnInput) -> ProviderAdapterV2Error {
    ProviderAdapterV2Error::TurnStart {
        driver: DRIVER.to_owned(),
        thread_id: input.thread_id,
        provider_thread_id: field(&input.provider_thread, "id").to_owned(),
        run_id: input.run_id,
        cause: None,
        refused_before_prompt: None,
    }
}

/// The first `count` guarded writes fail.
fn failing_writes(count: usize) -> Mocks {
    let writes = Arc::new(Mutex::new(0));
    Mocks {
        before_guarded_write: hook(move |_| {
            let mut writes = writes.lock().unwrap();
            *writes += 1;
            let fails = *writes <= count;
            async move {
                if fails {
                    return Err(EventSinkWriteError {
                        event_count: 1,
                        command_id: None,
                        cause: None,
                    });
                }
                Ok(true)
            }
        }),
        ..Mocks::default()
    }
}

#[tokio::test(start_paused = true)]
async fn ends_a_running_root_command_when_the_provider_stream_fails_mid_turn() {
    let ids = scenario_ids("running-command");
    let provider_events = events([
        ids.root_turn("running", None),
        ids.background_item("command_execution", "running", 1),
    ])
    .chain(process_exited());
    // The dead process cannot take the interrupt either.
    let mocks = Mocks {
        interrupt_turn: hook(|input: ProviderAdapterV2InterruptInput| async move {
            Err(interrupt_failed(&input))
        }),
        ..Mocks::default()
    };
    let world = terminate("running-command", mocks, provider_events.boxed()).await;
    assert_eq!(world.observed(), SETTLED);
    assert_eq!(
        world.statuses("turn-item.updated", &ids.item),
        ["interrupted"]
    );
}

#[tokio::test(start_paused = true)]
async fn fails_the_run_when_a_released_sessions_interrupt_exits_interrupted() {
    let ids = scenario_ids("released-session");
    let provider_events = events([ids.root_turn("running", None)])
        .chain(failed_stream(None, Some(true)))
        .boxed();
    // A session that is already closing refuses the interrupt.
    let mocks = Mocks {
        interrupt_turn: hook(|input: ProviderAdapterV2InterruptInput| async move {
            Err(interrupt_failed(&input))
        }),
        ..Mocks::default()
    };
    let world = terminate("released-session", mocks, provider_events).await;
    assert_eq!(world.observed(), SETTLED);
}

#[tokio::test(start_paused = true)]
async fn keeps_a_running_root_command_open_when_a_write_fails_under_a_live_provider() {
    let ids = scenario_ids("write-error");
    let first = ids.background_item("command_execution", "running", 1);
    let second = changed(&first, "turnItem", [("id", json!("turn-item:second"))]);
    let mocks = Mocks {
        ingest: hook(|input: ProviderEventIngestInput| async move {
            if input.event["turnItem"]["id"] == "turn-item:second" {
                return Err(disk_full());
            }
            Ok(0)
        }),
        ..Mocks::default()
    };
    let world = terminate("write-error", mocks, events([first, second])).await;
    assert_eq!(world.observed(), SETTLED);
    assert_eq!(world.statuses("turn-item.updated", &ids.item), NOTHING);
}

/// `(event type, status)` of the run, its subagents and its items, in the order written.
fn settled_work(world: &World) -> Vec<String> {
    (world.final_events().iter())
        .filter(|event| {
            matches!(
                field(event, "type"),
                "run.updated" | "subagent.updated" | "turn-item.updated"
            )
        })
        .map(|event| format!("{}:{}", field(event, "type"), status(&event["payload"])))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn ends_a_subagent_that_outlived_its_root_when_the_provider_stream_fails() {
    let ended = [
        "run.updated:completed",
        "subagent.updated:failed",
        "turn-item.updated:failed",
    ];
    let stopped: fn(UnsettledWork) -> UnsettledWork = |work| {
        let stop = |rows: Vec<Value>| {
            (rows.into_iter())
                .map(|row| with(row, [("status", json!("interrupted"))]))
                .collect()
        };
        UnsettledWork {
            subagents: stop(work.subagents),
            nodes: work.nodes,
            turn_items: stop(work.turn_items),
        }
    };
    for (name, raised_by_t3, settle_stored, expected) in [
        ("ended", None, None, &ended[..]),
        // T3 ending the stream proves no dead runtime; Stop settles the work it releases.
        ("raised by T3", Some(true), None, &ended[..1]),
        // A Stop that already settled the subagent keeps its result.
        ("stopped", None, Some(stopped), &ended[..1]),
    ] {
        let ids = scenario_ids("outlived-subagent");
        let provider_events = events([
            subagent_updated(&ids.run_owned_subagent()),
            turn_item_updated(&ids.run_owned_subagent_item()),
            ids.terminal("completed"),
        ])
        .chain(failed_stream(None, raised_by_t3));
        let mut mocks = Mocks::default();
        if let Some(settle_stored) = settle_stored {
            mocks.settle_stored = settle_stored;
        }
        let world = terminate("outlived-subagent", mocks, provider_events.boxed()).await;
        assert_eq!(settled_work(&world), expected, "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn restores_dropped_inline_handoffs_when_ingestion_fails_before_the_terminal() {
    let ids = scenario_ids("dropped-turn");
    let dropped = [("status", json!("failed")), ("promptDropped", json!(true))];
    let provider_events = events([changed(
        &ids.root_turn("failed", None),
        "providerTurn",
        dropped,
    )]);
    let mocks = Mocks {
        ingest: hook(|_| async { Err(disk_full()) }),
        ..Mocks::default()
    };
    let world = World::new("dropped-turn", mocks, provider_events);
    let mut input = world.settling_input();
    input.load_dropped_inline_handoffs = Some(answers(|| vec![json!({ "id": "handoff:dropped" })]));
    world.run(input).await;
    let handoffs = world.payloads("context-handoff.updated");
    assert_eq!(handoffs.len(), 1);
    assert_eq!(handoffs[0]["id"], "handoff:dropped");
    assert!(handoffs[0]["updatedAt"].is_string());
}

#[tokio::test(start_paused = true)]
async fn restores_dropped_inline_handoffs_when_the_run_is_no_longer_current() {
    let terminal = with(
        scenario_ids("dropped-stale").terminal("interrupted"),
        [("promptDropped", json!(true))],
    );
    let world = World::new("dropped-stale", refusing_writes(), events([terminal]));
    let mut input = world.settling_input();
    input.load_dropped_inline_handoffs = Some(answers(|| vec![json!({ "id": "handoff:dropped" })]));
    world.run(input).await;
    // The refused write leaves no effect; the restored handoffs are a write of their own.
    assert_eq!(world.recorded().committed_effects, []);
    assert_eq!(world.payloads("context-handoff.updated").len(), 1);
    assert_eq!(world.observed(), ["pull-requests-refreshed"]);
}

#[tokio::test(start_paused = true)]
async fn does_not_interrupt_a_provider_when_ingestion_fails_before_the_root_turn_is_known() {
    let world = World::new("unknown-turn", Mocks::default(), process_exited());
    let mut input = world.settling_input();
    input.attempt = with(input.attempt, [("providerTurnId", json!(null))]);
    world.run(input).await;
    assert_eq!(world.recorded().interrupts, []);
    assert_eq!(world.observed(), SETTLED);
}

#[tokio::test(start_paused = true)]
async fn interrupts_a_provider_turn_that_starts_after_stop_settled_its_attempt() {
    let ids = scenario_ids("turn-after-stop");
    let stopped = Latch::new();
    let interrupted = Latch::new();
    // Stop commits while the provider accepts the prompt.
    let (stops, interrupts) = (stopped.clone(), interrupted.clone());
    let mocks = Mocks {
        start_turn: hook(move |_| {
            stops.open();
            async { Ok(()) }
        }),
        interrupt_turn: hook(move |_| {
            interrupts.open();
            async { Ok(()) }
        }),
        ..Mocks::default()
    };
    let provider_events = after(stopped.wait(), events([ids.root_turn("running", None)])).chain(
        after(interrupted.wait(), events([ids.terminal("interrupted")])),
    );
    let world = World::new("turn-after-stop", mocks, provider_events.boxed());
    let mut input = world.settling_input();
    input.attempt = with(input.attempt, [("providerTurnId", json!(null))]);
    let (starts, settles) = (stopped.clone(), stopped);
    input.should_start_provider_turn = Some(answers(move || Ok(!starts.is_open())));
    input.should_finalize_run = Some(answers(move || Ok(!settles.is_open())));
    world.run(input).await;
    let interrupts = world.recorded().interrupts.clone();
    assert_eq!(interrupts.len(), 1);
    assert_eq!(interrupts[0].provider_turn_id, ids.root_turn);
    assert_eq!(interrupts[0].provider_thread["id"], ids.provider_thread);
    assert_eq!(interrupts[0].request_runtime_restart, None);
}

#[tokio::test(start_paused = true)]
async fn stores_the_first_root_turn_only_after_a_stop_that_is_being_planned() {
    let ids = scenario_ids("turn-during-stop");
    let mocks = Mocks {
        interrupt_turn: hook(|input: ProviderAdapterV2InterruptInput| async move {
            Err(interrupt_failed(&input))
        }),
        ..Mocks::default()
    };
    let provider_events = events([ids.root_turn("running", None), ids.terminal("interrupted")]);
    let world = World::new("turn-during-stop", mocks, provider_events);
    let stopped = Latch::new();
    let mut input = world.input();
    let starts = stopped.clone();
    input.should_start_provider_turn = Some(answers(move || Ok(!starts.is_open())));
    let service = world.service();

    let plan_stop = async {
        service.start_root_run(input).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(world.recorded().ingested.len(), 0);
        stopped.open();
    };
    (world.thread_commands)
        .with_lock(ids.thread.clone(), plan_stop)
        .await;
    world.closed.wait().await;
    assert_eq!(world.recorded().interrupts.len(), 1);
}

/// The server browser keeps an agent's tab focused for exactly this span.
#[tokio::test(start_paused = true)]
async fn reports_the_thread_executing_until_its_runs_event_consumer_ends() {
    for outcome in ["completed", "failed"] {
        let key = format!("preview-activity:{outcome}");
        let ids = scenario_ids(&key);
        let gate = Latch::new();
        let last = if outcome == "completed" {
            events([ids.terminal("completed")])
        } else {
            process_exited()
        };
        let world = World::new(&key, Mocks::default(), after(gate.wait(), last));
        let service = world.service();
        service
            .start_root_run(world.settling_input())
            .await
            .unwrap();
        assert!(world.is_active(&ids.thread));
        gate.open();
        world.closed.wait().await;
        assert!(!world.is_active(&ids.thread));
    }
}

/// Background commands keep the consumer alive for the whole session; only the agent's own turn and
/// the children it drives should hold the browser tab focused.
#[tokio::test(start_paused = true)]
async fn preview_activity_ends_once_the_root_turn_finishes_unless_a_run_owned_subagent_continues() {
    for open_subagent in [false, true] {
        let key = format!("preview-activity:background:{open_subagent}");
        let ids = scenario_ids(&key);
        let (waiting, release) = (Latch::new(), Latch::new());
        let mut provider_events = vec![ids.terminal("completed")];
        if open_subagent {
            provider_events.insert(0, subagent_updated(&ids.run_owned_subagent()));
        }
        let (waits, released) = (waiting.clone(), release.wait());
        let end = async move {
            waits.open();
            released.await;
        };
        let provider_events = events(provider_events).chain(after(end, events([])));
        let mocks = Mocks {
            pending_background_work: Some(hook(|_| async { true })),
            ..Mocks::default()
        };
        let world = World::new(&key, mocks, provider_events.boxed());
        let service = world.service();
        service
            .start_root_run(world.settling_input())
            .await
            .unwrap();
        waiting.wait().await;
        assert!(!world.closed.is_open());
        assert_eq!(world.is_active(&ids.thread), open_subagent);
        release.open();
        world.closed.wait().await;
        assert!(!world.is_active(&ids.thread));
    }
}

#[tokio::test(start_paused = true)]
async fn fails_the_run_when_its_event_stream_ends_without_a_root_terminal() {
    let world = terminate("stream-end", Mocks::default(), events([])).await;
    assert_eq!(world.observed(), SETTLED);
    let provider_thread = &world.ids.provider_thread;
    assert_eq!(
        world.statuses("provider-thread.updated", provider_thread),
        ["idle"]
    );
}

#[tokio::test(start_paused = true)]
async fn leaves_the_run_to_restart_recovery_when_shutdown_interrupts_its_event_stream() {
    let mocks = Mocks {
        consumed: Some(crate::provider_commit_batch::interrupt_error()),
        ..Mocks::default()
    };
    let world = terminate("shutdown", mocks, events([])).await;
    assert_eq!(world.final_events(), Vec::<Value>::new());
    assert_eq!(world.observed(), NOTHING);
    assert!(!world.is_active(&world.ids.thread));
}

/// How the session manager ends a subscription at shutdown.
#[tokio::test(start_paused = true)]
async fn leaves_the_run_to_restart_recovery_when_its_session_interrupts_the_subscription() {
    let ids = scenario_ids("shutdown-subscription");
    let interrupted = stream::iter([Err(ProviderAdapterV2Error::Interrupted)]);
    let provider_events = events([ids.root_turn("running", None)])
        .chain(interrupted)
        .boxed();
    let world = terminate("shutdown-subscription", Mocks::default(), provider_events).await;
    assert_eq!(world.final_events(), Vec::<Value>::new());
    assert_eq!(world.observed(), NOTHING);
}

#[tokio::test(start_paused = true)]
async fn does_not_start_a_turn_whose_run_settled_during_the_app_context_read() {
    let (reading, failed) = (Latch::new(), Latch::new());
    let (reads, fails) = (reading.clone(), failed.clone());
    let run_failed = failed.clone();
    let mocks = Mocks {
        app_context: hook(move |()| {
            reads.open();
            let run_failed = run_failed.wait();
            async move {
                run_failed.await;
                Vec::new()
            }
        }),
        refresh_after_turn: hook(move |()| {
            fails.open();
            async {}
        }),
        ..Mocks::default()
    };
    let world = World::new("context-read", mocks, after(reading.wait(), events([])));
    let mut input = world.settling_input();
    let (starts, settles) = (failed.clone(), failed);
    input.should_start_provider_turn = Some(answers(move || Ok(!starts.is_open())));
    input.should_finalize_run = Some(answers(move || Ok(!settles.is_open())));
    world.run(input).await;
    assert_eq!(world.observed(), SETTLED);
    assert_eq!(world.recorded().turns, []);
}

#[tokio::test(start_paused = true)]
async fn persists_a_background_task_roster_clear_that_arrives_after_the_turn() {
    for status in ["completed", "failed"] {
        let key = format!("roster-clear-{status}");
        let ids = scenario_ids(&key);
        let roster = |tasks: Value| {
            json!({
                "type": "provider_thread.updated",
                "driver": DRIVER,
                "providerThread": {
                    "id": ids.provider_thread,
                    "driver": DRIVER,
                    "appThreadId": ids.thread,
                    "pendingBackgroundTasks": tasks,
                },
            })
        };
        // The adapter clears its live roster before ingestion reaches the queued clear.
        let cleared = Latch::new();
        let clears = cleared.clone();
        let mocks = Mocks {
            pending_background_work: Some(hook(move |_| {
                let pending = !cleared.is_open();
                async move { pending }
            })),
            before_guarded_write: hook(move |_| {
                clears.open();
                async { Ok(true) }
            }),
            ingest: hook(|input: ProviderEventIngestInput| async move {
                Ok(usize::from(
                    input.event["type"] == "provider_thread.updated",
                ))
            }),
            ..Mocks::default()
        };
        let running_build = json!([{ "taskId": "running-build", "kind": "command" }]);
        let provider_events = events([
            roster(running_build),
            ids.terminal(status),
            roster(json!([])),
        ]);
        let world = terminate(&key, mocks, provider_events).await;
        let ingested = world.recorded().ingested.clone();
        let rosters: Vec<_> = (ingested.iter())
            .map(|input| &input.event["providerThread"]["pendingBackgroundTasks"])
            .filter(|tasks| !tasks.is_null())
            .collect();
        assert_eq!(
            rosters.last(),
            Some(&&json!([])),
            "an ended task must leave the persisted roster"
        );
        // Before the root terminal the attempt guards the write; afterwards the thread's owner.
        let guards = |input: &ProviderEventIngestInput| {
            (
                input.write_if_run_current.is_some(),
                input.write_if_provider_thread_owner.is_some(),
            )
        };
        assert_eq!(guards(&ingested[0]), (true, false));
        assert_eq!(guards(&ingested[2]), (false, true));
    }
}

/// A session closed because its thread moved to another workspace.
async fn detached_session(key: &str, mocks: Mocks, moved: bool) -> Arc<World> {
    let ids = scenario_ids(key);
    let provider_events = events([
        ids.root_turn("running", None),
        ids.background_item("command_execution", "running", 1),
    ])
    .chain(failed_stream(Some(&ids.thread), Some(true)));
    let world = World::new(key, mocks, provider_events.boxed());
    let mut input = world.settling_input();
    input.has_workspace_moved = Some(answers(move || moved));
    world.run(input).await;
    world
}

#[tokio::test(start_paused = true)]
async fn completes_a_run_whose_exclusive_session_closed_with_its_workspace_handoff() {
    let world = detached_session("detached", Mocks::default(), true).await;
    let ids = &world.ids;
    assert_eq!(world.recorded().interrupts, []);
    assert_eq!(
        world.observed(),
        ["run:completed", "pull-requests-refreshed"]
    );
    assert_eq!(
        world.statuses("provider-turn.updated", &ids.root_turn),
        ["interrupted"]
    );
    // The handoff's own tool call died with the process.
    assert_eq!(
        world.statuses("turn-item.updated", &ids.item),
        ["interrupted"]
    );

    let world = detached_session("detached-not-moved", Mocks::default(), false).await;
    assert_eq!(world.recorded().interrupts.len(), 1);
    assert_eq!(world.observed(), SETTLED);
}

#[tokio::test(start_paused = true)]
async fn settles_a_failed_run_once_its_store_takes_writes_again() {
    let world = terminate("store-recovers", failing_writes(7), process_exited()).await;
    assert_eq!(world.recorded().guarded_writes.len(), 8);
    // Waits of 1, 2, 4, 8, 16 and then at most 30 seconds.
    assert_eq!(world.elapsed(), (31 + 30 + 30) * 1000);
    assert_eq!(world.observed(), SETTLED);
    // Every try is the same write.
    let attempts = world.recorded().guarded_writes.clone();
    let ended_at = |input: &WriteIfRunCurrentInput| input.events[0]["occurredAt"].clone();
    assert_eq!(ended_at(&attempts[0]), ended_at(&attempts[7]));
}

#[tokio::test(start_paused = true)]
async fn settles_a_failed_run_after_a_failed_start_ended_its_consumer() {
    // The consumer's first recovery write fails, then the start fails and ends the consumer. The
    // start's own write fails too; only the recovery is left to settle the run.
    let writing = Latch::new();
    let writes = writing.clone();
    let failing = failing_writes(2);
    let fail = Arc::clone(&failing.before_guarded_write);
    let mocks = Mocks {
        before_guarded_write: hook(move |input| {
            writes.open();
            fail(input)
        }),
        start_turn: hook(move |input: ProviderAdapterV2TurnInput| {
            let writing = writing.wait();
            async move {
                writing.await;
                Err(start_failed(input))
            }
        }),
        ..Mocks::default()
    };
    let world = World::new("start-and-stream-fail", mocks, process_exited());
    let service = world.service();
    let started = service.start_root_run(world.settling_input()).await;
    assert!(started.is_err());
    assert!(world.closed.is_open());
    assert_eq!(world.observed(), NOTHING);

    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(world.observed(), SETTLED);
}

#[tokio::test(start_paused = true)]
async fn refreshes_pull_requests_once_when_stream_and_start_both_fail_the_run() {
    let refreshed = Latch::new();
    let refreshes = refreshed.clone();
    let mocks = Mocks {
        refresh_after_turn: hook(move |()| {
            refreshes.open();
            async {}
        }),
        start_turn: hook(move |input: ProviderAdapterV2TurnInput| {
            let refreshed = refreshed.wait();
            async move {
                refreshed.await;
                Err(start_failed(input))
            }
        }),
        ..Mocks::default()
    };
    let world = terminate("both-fail", mocks, process_exited()).await;
    assert_eq!(
        world.observed(),
        ["run:failed", "pull-requests-refreshed", "run:failed"]
    );
}

#[tokio::test(start_paused = true)]
async fn gives_up_settling_a_failed_run_when_the_service_ends() {
    let world = World::new("service-ends", failing_writes(usize::MAX), process_exited());
    let service = world.service();
    service
        .start_root_run(world.settling_input())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let writes = world.recorded().guarded_writes.len();
    assert_eq!(writes, 2);
    assert!(!world.closed.is_open());

    drop(service);
    world.closed.wait().await;
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(world.recorded().guarded_writes.len(), writes);
    assert_eq!(world.observed(), NOTHING);
}
