//! A start whose turn the real `RunExecutionService` runs.

use std::sync::Arc;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream;
use ortres_provider::adapter_event::ProviderAdapterV2Event;
use ortres_provider::provider_adapter_input::ProviderAdapterV2AppContextEntry;
use ortres_shared::server_settings::ServerSettings;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::harness::*;
use crate::orchestrator::helpers::spread;
use crate::provider_commit_batch::BoxError;
use crate::provider_event_ingestor::{
    ProviderEventIngestInput, ProviderEventIngestorV2Error, ProviderEventIngestorV2Shape,
};
use crate::run_execution_service::{
    self, CaptureBaselineInput, RunExecutionAgentProfiles, RunExecutionCause,
    RunExecutionCheckpoints, RunExecutionMcpAppModelContext, RunExecutionMcpSessions,
    RunExecutionPreviewAgentActivity, RunExecutionServerSettings, RunExecutionServiceV2,
    RunExecutionServices, RunExecutionTurnItemPositions,
};
use crate::run_finalization_service::RunFinalizationObserver;
use crate::thread_command_executor;
use crate::turn_item_position_store::TurnItemPositionStoreError;

/// The layers a run needs and this test does not look at.
struct Quiet;

impl RunExecutionCheckpoints for Quiet {
    fn capture_baseline(
        &self,
        _input: CaptureBaselineInput,
    ) -> BoxFuture<'_, Result<(), BoxError>> {
        Box::pin(async { Ok(()) })
    }
}

impl RunExecutionServerSettings for Quiet {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async { Ok(ServerSettings::default()) })
    }
}

impl RunExecutionMcpAppModelContext for Quiet {
    fn for_provider<'a>(
        &'a self,
        _thread_id: &'a str,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>> {
        Box::pin(async { Vec::new() })
    }
}

impl RunExecutionAgentProfiles for Quiet {
    fn agent_profile_model_context<'a>(
        &'a self,
        _profile_id: Option<&'a str>,
    ) -> BoxFuture<'a, Vec<ProviderAdapterV2AppContextEntry>> {
        Box::pin(async { Vec::new() })
    }
}

impl RunExecutionPreviewAgentActivity for Quiet {
    fn begin(&self, _thread_id: &str) -> Box<dyn FnOnce() + Send> {
        Box::new(|| {})
    }
}

impl RunExecutionMcpSessions for Quiet {
    fn touch_active_mcp_thread(&self, _thread_id: &str) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

impl RunFinalizationObserver for Quiet {
    fn refresh_after_turn<'a>(&'a self, _project_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

impl RunExecutionTurnItemPositions for Quiet {
    fn allocate<'a>(
        &'a self,
        _thread_id: &'a str,
        _turn_item_id: &'a str,
        _run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<i64, TurnItemPositionStoreError>> {
        panic!("not mocked")
    }
}

/// Stores the provider turn of the event, then opens `turn_ingested`.
struct TurnIngestor {
    world: Arc<World>,
    turn_ingested: Latch,
}

impl ProviderEventIngestorV2Shape for TurnIngestor {
    fn normalize(
        &self,
        _input: &ProviderEventIngestInput,
    ) -> BoxFuture<'static, Result<Vec<Value>, ProviderEventIngestorV2Error>> {
        panic!("not mocked")
    }

    fn ingest_normalized(
        &self,
        input: &ProviderEventIngestInput,
    ) -> BoxFuture<'static, Result<Vec<Value>, ProviderEventIngestorV2Error>> {
        self.world.state().projection.provider_turns = vec![input.event["providerTurn"].clone()];
        self.turn_ingested.open();
        Box::pin(async { Ok(Vec::new()) })
    }
}

fn execution(world: &Arc<World>, turn_ingested: &Latch) -> RunExecutionServiceV2 {
    let quiet = Arc::new(Quiet);
    run_execution_service::layer(RunExecutionServices {
        checkpoint_service: quiet.clone(),
        event_sink: world.clone(),
        provider_event_ingestor: Arc::new(TurnIngestor {
            world: Arc::clone(world),
            turn_ingested: turn_ingested.clone(),
        }),
        server_settings: quiet.clone(),
        mcp_app_model_context: quiet.clone(),
        agent_profiles: quiet.clone(),
        preview_agent_activity: quiet.clone(),
        mcp_sessions: quiet.clone(),
        turn_item_positions: quiet.clone(),
        finalization_observer: quiet,
        thread_commands: Arc::new(thread_command_executor::layer()),
        now: Arc::new(|| NOW),
    })
}

/// Steering commits a new attempt while the original start still owns the lane.
fn steer(world: &World) {
    let initial = World::new(Options {
        text: "Continue".to_owned(),
        ..Options::default()
    });
    let initial = initial.projection();
    let projection = &mut world.state().projection;
    let ids = json!({ "id": "replacement-before-settlement", "rootNodeId": "replacement-root" });
    let restart = json!({ "attemptOrdinal": 2, "reason": "steering_restart" });
    let replacement = spread(&spread(&initial.attempts[0], ids), restart);
    projection.runs = vec![spread(
        &projection.runs[0],
        json!({
            "status": "starting",
            "activeAttemptId": "replacement-before-settlement",
            "rootNodeId": "replacement-root",
        }),
    )];
    let superseded = json!({ "status": "superseded", "completedAt": AT });
    projection.attempts = vec![spread(&projection.attempts[0], superseded), replacement];
    let interrupted = json!({ "status": "interrupted", "completedAt": AT });
    let root = json!({ "id": "replacement-root", "rootNodeId": "replacement-root" });
    projection.nodes = vec![
        spread(&projection.nodes[0], interrupted),
        spread(&initial.nodes[0], root),
    ];
}

#[tokio::test]
async fn preserves_a_replacement_committed_before_exhausted_start_settlement_reads() {
    let world = World::new(Options {
        text: "Continue".to_owned(),
        runs_turns: true,
        ..Options::default()
    });
    world.fail("open", 1);
    let turn_ingested = Latch::new();
    let provider_turn = json!({
        "id": "old-start-provider-turn",
        "providerThreadId": PROVIDER_THREAD,
        "nodeId": ROOT,
        "runAttemptId": ATTEMPT,
        "nativeTurnRef": null,
        "ordinal": 1,
        "status": "running",
        "startedAt": AT,
        "completedAt": null,
    });
    let updated: ProviderAdapterV2Event = serde_json::from_value(json!({
        "type": "provider_turn.updated",
        "driver": "codex",
        "threadId": THREAD,
        "providerTurn": provider_turn,
    }))
    .unwrap();
    let execution = Arc::new(execution(&world, &turn_ingested));
    {
        let mut state = world.state();
        let events = stream::iter([Ok(updated)]).chain(stream::pending());
        state.session_events = Some(events.boxed());
        state.execution = Some(execution);
    }
    world.on("writeIfRunCurrent", |world, _| async move {
        let state = world.state();
        let write = state.guarded_writes.last().unwrap();
        if write.expected_status == "running" {
            Go::Fail
        } else {
            Go::On
        }
    });
    let steered = Arc::new(std::sync::Mutex::new(None));
    world.on("startTurn", {
        let steered = Arc::clone(&steered);
        move |world, _| {
            let (ingested, steered) = (turn_ingested.wait(), Arc::clone(&steered));
            async move {
                ingested.await;
                assert_eq!(world.run_status(), "running");
                steer(&world);
                *steered.lock().unwrap() = Some(world.projection());
                Go::Fail
            }
        }
    });

    let first = world.start_effect(true).await;
    assert!(
        matches!(first, Err(StartEffectError::Start(_))),
        "{first:?}"
    );
    assert_eq!(world.start_effect(false).await, Ok(()));

    let errors = world.state().execution_errors.clone();
    assert_eq!(errors.len(), 1);
    let RunExecutionCause(cause) = &errors[0];
    let expected =
        json!({ "write": { "_tag": "EventSinkWriteError", "cause": "storage unavailable" } });
    assert_matches(cause, &expected);
    assert_eq!(world.sent().len(), 1);
    let protected = steered.lock().unwrap().take().unwrap();
    assert_eq!(world.projection(), protected);
}
