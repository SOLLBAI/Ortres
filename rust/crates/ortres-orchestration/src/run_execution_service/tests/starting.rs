use pretty_assertions::assert_eq;

use super::*;

/// A run whose provider reports nothing.
fn silent_world(key: &str, mocks: Mocks) -> Arc<World> {
    World::new(key, mocks, stream::pending().boxed())
}

fn entry(key: &str, text: &str, trusted: Option<bool>) -> ProviderAdapterV2AppContextEntry {
    ProviderAdapterV2AppContextEntry {
        key: key.to_owned(),
        text: text.to_owned(),
        trusted,
    }
}

/// A guard that answers its first question with `true` and the next with `then`, and how often it
/// was asked.
fn guard(
    then: fn() -> Result<bool, ProjectionStoreV2Error>,
) -> (
    Load<Result<bool, ProjectionStoreV2Error>>,
    Arc<Mutex<usize>>,
) {
    let calls = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&calls);
    let guard = answers(move || {
        let mut calls = counted.lock().unwrap();
        *calls += 1;
        if *calls == 1 { Ok(true) } else { then() }
    });
    (guard, calls)
}

#[tokio::test(start_paused = true)]
async fn rechecks_run_ownership_immediately_before_calling_the_provider() {
    let world = silent_world("start-guard", Mocks::default());
    let (should_start, guard_calls) = guard(|| Ok(false));
    let mut input = world.input();
    input.should_start_provider_turn = Some(should_start);

    let service = world.service();
    service.start_root_run(input).await.unwrap();

    assert_eq!(*guard_calls.lock().unwrap(), 2);
    assert_eq!(world.recorded().turns, []);
    // The consumer is gone by the time the start returns.
    assert!(world.closed.is_open());
    assert_eq!(world.final_events(), Vec::<Value>::new());
}

#[tokio::test(start_paused = true)]
async fn passes_the_threads_mcp_app_context_to_the_provider_under_a_safe_key() {
    let key = "mcp_app_turn-item_provider_codex_native-item_call-1";
    let mocks = Mocks {
        app_context: hook(move |()| async move { vec![entry(key, "2 overdue", None)] }),
        subscribes: false,
        ..Mocks::default()
    };
    let world = silent_world("app-context", mocks);

    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();

    let turns = world.recorded().turns.clone();
    assert_eq!(turns.len(), 1);
    let context = Some(vec![entry(key, "2 overdue", None)]);
    assert_eq!(turns[0].app_context, context);
    assert_eq!(turns[0].root_node_id, world.ids.root_node);
    assert_eq!(turns[0].run_ordinal, 1);
}

#[tokio::test(start_paused = true)]
async fn sends_the_threads_agent_profile_before_its_mcp_app_context_as_trusted_instructions() {
    let mocks = Mocks {
        app_context: hook(|()| async { vec![entry("mcp_app_call-1", "2 overdue", None)] }),
        agent_profile: hook(|profile_id: Option<String>| async move {
            assert_eq!(profile_id.as_deref(), Some("reviewer"));
            vec![entry("agent_profile", "Only flag real bugs.", Some(true))]
        }),
        ..Mocks::default()
    };
    let world = silent_world("agent-profile", mocks);
    let mut input = world.input();
    input.app_thread = with(input.app_thread, [("agentProfileId", json!("reviewer"))]);

    let service = world.service();
    service.start_root_run(input).await.unwrap();

    let context = world.recorded().turns[0].app_context.clone();
    assert_eq!(
        context,
        Some(vec![
            entry("agent_profile", "Only flag real bugs.", Some(true)),
            entry("mcp_app_call-1", "2 overdue", None),
        ])
    );
}

#[tokio::test(start_paused = true)]
async fn leaves_the_app_context_out_when_there_is_none() {
    let world = silent_world("no-app-context", Mocks::default());
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();
    assert_eq!(world.recorded().turns[0].app_context, None);
}

#[tokio::test(start_paused = true)]
async fn fails_the_run_when_its_ownership_check_cannot_be_read_before_calling_the_provider() {
    let world = silent_world("start-guard-read", Mocks::default());
    let (should_start, guard_calls) = guard(|| Err(store_unavailable()));
    let mut input = world.input();
    input.should_start_provider_turn = Some(should_start);
    input.should_finalize_run = Some(answers(|| Err(store_unavailable())));

    let service = world.service();
    service.start_root_run(input).await.unwrap();

    assert_eq!(*guard_calls.lock().unwrap(), 2);
    assert_eq!(world.recorded().turns, []);
    assert_eq!(world.statuses("run.updated", &world.ids.run), ["failed"]);
}

#[tokio::test(start_paused = true)]
async fn dispatches_only_attachment_free_compact_commands_through_the_native_compaction_path() {
    let attachment = json!({
        "type": "file",
        "id": "compact-file-12345678-1234-1234-1234-123456789abc",
        "name": "notes.txt",
        "mimeType": "text/plain",
        "sizeBytes": 1,
    });
    for (index, (text, attachments, expected)) in [
        (" /compact ", vec![], "compact"),
        ("/compact", vec![attachment], "prompt"),
        ("Continue the work", vec![], "prompt"),
    ]
    .into_iter()
    .enumerate()
    {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let call = |name: &'static str| {
            let calls = Arc::clone(&calls);
            hook(move |_| {
                calls.lock().unwrap().push(name);
                async { Ok(()) }
            })
        };
        let mocks = Mocks {
            start_turn: call("prompt"),
            compact_thread: Some(call("compact")),
            ..Mocks::default()
        };
        let world = silent_world(&format!("compact-routing:{index}"), mocks);
        let mut input = world.input();
        input.message.text = text.to_owned();
        input.message.attachments = attachments;
        let service = world.service();
        service.start_root_run(input).await.unwrap();
        assert_eq!(*calls.lock().unwrap(), [expected], "{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn starts_the_provider_when_checkpoint_baseline_capture_fails() {
    let mocks = Mocks {
        capture_baseline: hook(|_| async {
            Err(Arc::new(std::io::Error::other("VCS process timed out")) as BoxError)
        }),
        ..Mocks::default()
    };
    let world = silent_world("baseline-failure", mocks);
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();
    assert_eq!(world.recorded().turns.len(), 1);
    assert_eq!(world.final_events(), Vec::<Value>::new());
}

#[tokio::test(start_paused = true)]
async fn captures_no_baseline_for_a_side_chat() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    for side_chat in [false, true] {
        let captures = Arc::clone(&captured);
        let mocks = Mocks {
            capture_baseline: hook(move |input: CaptureBaselineInput| {
                captures.lock().unwrap().push(input);
                async { Ok(()) }
            }),
            ..Mocks::default()
        };
        let world = silent_world("side-chat", mocks);
        let mut input = world.input();
        input.run = with(input.run, [("ordinal", json!(3))]);
        input.app_thread["lineage"]["sideChat"] = json!(side_chat);
        let service = world.service();
        service.start_root_run(input).await.unwrap();
    }
    let captured = captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].ordinal_within_scope, 2);
    assert_eq!(captured[0].scope["id"], "checkpoint-scope:side-chat");
    assert_eq!(captured[0].thread["id"], "thread:side-chat");
}

#[tokio::test(start_paused = true)]
async fn prompts_the_provider_only_after_a_forked_baseline_capture_finishes() {
    let order = Arc::new(Mutex::new(Vec::new()));
    let (captured, prompted) = (Arc::clone(&order), Arc::clone(&order));
    let mocks = Mocks {
        capture_baseline: hook(move |_| {
            let captured = Arc::clone(&captured);
            async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                captured.lock().unwrap().push("baseline");
                Ok(())
            }
        }),
        start_turn: hook(move |_| {
            prompted.lock().unwrap().push("prompt");
            async { Ok(()) }
        }),
        ..Mocks::default()
    };
    let world = silent_world("forked-baseline", mocks);
    let service = world.service();
    let mut input = world.input();
    input.baseline = Some(service.fork_baseline(RunBaselineInput {
        app_thread: input.app_thread.clone(),
        run: input.run.clone(),
        checkpoint_scope: input.checkpoint_scope.clone(),
    }));
    service.start_root_run(input).await.unwrap();
    assert_eq!(*order.lock().unwrap(), ["baseline", "prompt"]);
}

fn settings_failure() -> Mocks {
    Mocks {
        get_settings: hook(|()| async {
            Err(Arc::new(std::io::Error::other("settings read failed")) as BoxError)
        }),
        capture_baseline: hook(|_| async { panic!("not reached") }),
        ..Mocks::default()
    }
}

#[tokio::test(start_paused = true)]
async fn handles_failure_before_the_provider_turn_starts() {
    let world = silent_world("settings-failure", settings_failure());
    let mut input = world.input();
    // Ownership is the guarded write's to decide.
    input.should_finalize_run = Some(answers(|| panic!("not asked")));
    let service = world.service();
    service.start_root_run(input).await.unwrap();

    assert_eq!(world.recorded().turns, []);
    let writes = world.recorded().guarded_writes.clone();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].thread_id, world.ids.thread);
    assert_eq!(writes[0].run_id, world.ids.run);
    assert_eq!(writes[0].active_attempt_id, world.ids.attempt);
    assert_eq!(writes[0].expected_status, "running");
    assert_eq!(writes[0].unless_interrupt_requested, None);
    assert_eq!(writes[0].effects, []);
    assert_eq!(world.observed(), ["run:failed", "pull-requests-refreshed"]);
    let ids = &world.ids;
    assert_eq!(
        world.statuses("run-attempt.updated", &ids.attempt),
        ["failed"]
    );
    assert_eq!(world.statuses("node.updated", &ids.root_node), ["failed"]);
    assert_eq!(world.failure_message(), "Run preparation failed.");
    let items = world.payloads("turn-item.updated");
    assert_eq!(items[0]["ordinal"], 101);
}

#[tokio::test(start_paused = true)]
async fn handles_a_stale_attempt_before_the_provider_turn_starts() {
    let mocks = Mocks {
        before_guarded_write: hook(|_| async { Ok(false) }),
        ..settings_failure()
    };
    let world = silent_world("settings-failure-stale", mocks);
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();

    assert_eq!(world.recorded().turns, []);
    assert_eq!(world.recorded().guarded_writes.len(), 1);
    assert_eq!(world.observed(), Vec::<String>::new());
    assert_eq!(world.final_events(), Vec::<Value>::new());
}

#[tokio::test(start_paused = true)]
async fn handles_a_start_guard_before_the_provider_turn_starts() {
    let world = silent_world("settings-start-guard", Mocks::default());
    let mut input = world.input();
    input.should_start_provider_turn = Some(answers(|| Ok(false)));
    let service = world.service();
    service.start_root_run(input).await.unwrap();

    assert_eq!(world.recorded().turns, []);
    assert_eq!(world.recorded().guarded_writes.len(), 0);
    assert_eq!(world.observed(), Vec::<String>::new());
    // Nothing was subscribed to.
    assert!(world.events.lock().unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn handles_interruption_before_the_provider_turn_starts() {
    let reading = Latch::new();
    let read = reading.clone();
    let mocks = Mocks {
        get_settings: hook(move |()| {
            read.open();
            std::future::pending()
        }),
        ..Mocks::default()
    };
    let world = silent_world("settings-interruption", mocks);
    let service = world.service();
    tokio::select! {
        started = service.start_root_run(world.input()) => panic!("{started:?}"),
        () = reading.wait() => {}
    }

    assert_eq!(world.recorded().turns, []);
    assert_eq!(world.recorded().guarded_writes.len(), 0);
    assert_eq!(world.observed(), Vec::<String>::new());
}

#[tokio::test(start_paused = true)]
async fn reports_a_run_it_can_neither_prepare_nor_settle() {
    let mocks = Mocks {
        before_guarded_write: hook(|_| async { Err(write_failed()) }),
        ..settings_failure()
    };
    let world = silent_world("settings-write-failure", mocks);
    let service = world.service();
    let started = service.start_root_run(world.input()).await;
    let Err(RunExecutionServiceV2Error::Start(error)) = started else {
        panic!("{started:?}");
    };
    assert_eq!(error.command_id, "command:settings-write-failure");
    assert_eq!(error.run_id, world.ids.run);
    assert_eq!(world.observed(), Vec::<String>::new());
}

fn write_failed() -> EventSinkWriteError {
    EventSinkWriteError {
        event_count: 1,
        command_id: None,
        cause: None,
    }
}

#[tokio::test(start_paused = true)]
async fn closes_the_subscription_when_inherited_items_cannot_be_loaded() {
    let world = silent_world("inherited-failure", Mocks::default());
    let mut input = world.input();
    input.load_inherited_background_turn_items = Some(answers(|| {
        Err(Arc::new(std::io::Error::other("no rows")) as BoxError)
    }));
    let service = world.service();
    let started = service.start_root_run(input).await;
    assert!(matches!(started, Err(RunExecutionServiceV2Error::Start(_))));
    assert_eq!(world.recorded().closes, 1);
    assert_eq!(world.recorded().turns, []);
    assert!(!world.is_active(&world.ids.thread));
}

#[tokio::test(start_paused = true)]
async fn closes_the_subscription_when_the_start_is_dropped_while_inherited_items_load() {
    let world = silent_world("inherited-dropped", Mocks::default());
    let loading = Latch::new();
    let loads = loading.clone();
    let mut input = world.input();
    input.load_inherited_background_turn_items = Some(load(move || {
        loads.open();
        std::future::pending()
    }));
    let service = world.service();
    tokio::select! {
        started = service.start_root_run(input) => panic!("{started:?}"),
        () = loading.wait() => {}
    }
    world.closed.wait().await;
    assert_eq!(world.recorded().closes, 1);
}

#[tokio::test(start_paused = true)]
async fn goes_on_consuming_when_the_start_is_dropped_before_the_provider_accepts() {
    let accepting = Latch::new();
    let dropped = Latch::new();
    let accepts = accepting.clone();
    let mocks = Mocks {
        start_turn: hook(move |_| {
            accepts.open();
            std::future::pending()
        }),
        ..Mocks::default()
    };
    let ids = scenario_ids("start-dropped");
    let provider_events = after(dropped.wait(), events([ids.terminal("completed")]));
    let world = World::new("start-dropped", mocks, provider_events);
    let service = world.service();
    tokio::select! {
        started = service.start_root_run(world.settling_input()) => panic!("{started:?}"),
        () = accepting.wait() => {}
    }
    assert!(world.is_active(&ids.thread));
    dropped.open();
    world.closed.wait().await;
    assert_eq!(
        world.observed(),
        ["run:completed", "pull-requests-refreshed"]
    );
    // No turn was accepted, so nothing keeps the credential.
    tokio::time::sleep(Duration::from_secs(3 * 60 * 60)).await;
    assert_eq!(world.recorded().touches, [0]);
}

#[tokio::test(start_paused = true)]
async fn keeps_the_mcp_credential_valid_until_the_events_are_consumed() {
    let release = Latch::new();
    let ids = scenario_ids("credential");
    let provider_events = after(release.wait_forever(), events([ids.terminal("completed")]));
    let world = World::new("credential", Mocks::default(), provider_events);
    let service = world.service();
    service.start_root_run(world.input()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(150 * 60)).await;
    let hour = 60 * 60 * 1000;
    assert_eq!(world.recorded().touches, [0, hour, 2 * hour]);

    release.open();
    world.closed.wait().await;
    tokio::time::sleep(Duration::from_secs(150 * 60)).await;
    assert_eq!(world.recorded().touches, [0, hour, 2 * hour]);
}

#[tokio::test(start_paused = true)]
async fn resumes_a_turn_with_its_message_id_alone() {
    let resumed = Arc::new(Mutex::new(Vec::new()));
    let resumes = Arc::clone(&resumed);
    let mocks = Mocks {
        resume_turn: Some(hook(move |input: ProviderAdapterV2ResumeTurnInput| {
            resumes.lock().unwrap().push(input);
            async { Ok(()) }
        })),
        ..Mocks::default()
    };
    let world = silent_world("resume", mocks);
    let mut input = world.input();
    input.resume = Some(true);
    input.message.text = "/compact".to_owned();
    input.run = with(
        input.run,
        [("restartContinuationOfRunId", json!("run:old"))],
    );
    let service = world.service();
    service.start_root_run(input).await.unwrap();

    assert_eq!(world.recorded().turns, []);
    let resumed = resumed.lock().unwrap();
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].message_id, "message:resume");
    let continued = resumed[0].restart_continuation_of_run_id.as_deref();
    assert_eq!(continued, Some("run:old"));
}

#[tokio::test(start_paused = true)]
async fn fails_the_run_when_the_provider_cannot_resume() {
    let world = silent_world("resume-unsupported", Mocks::default());
    let mut input = world.settling_input();
    input.resume = Some(true);
    let service = world.service();
    service.start_root_run(input).await.unwrap();
    assert!(world.closed.is_open());
    assert_eq!(world.recorded().turns, []);
    assert_eq!(world.observed(), ["run:failed", "pull-requests-refreshed"]);
}

#[tokio::test(start_paused = true)]
async fn reports_both_failures_when_a_failed_start_cannot_be_settled() {
    let mocks = Mocks {
        start_turn: hook(|input: ProviderAdapterV2TurnInput| async move {
            Err(ProviderAdapterV2Error::TurnStart {
                driver: DRIVER.to_owned(),
                thread_id: input.thread_id,
                provider_thread_id: "provider-thread:a".to_owned(),
                run_id: input.run_id,
                cause: None,
                refused_before_prompt: None,
            })
        }),
        before_guarded_write: hook(|_| async { Err(write_failed()) }),
        ..Mocks::default()
    };
    let world = silent_world("start-write-failure", mocks);
    let service = world.service();
    let started = service.start_root_run(world.settling_input()).await;
    let Err(RunExecutionServiceV2Error::Start(error)) = started else {
        panic!("{started:?}");
    };
    let RunExecutionCause(cause) = error.cause.expect("a cause");
    assert_eq!(cause["start"]["_tag"], "ProviderAdapterTurnStartError");
    assert_eq!(cause["write"]["_tag"], "EventSinkWriteError");
}
