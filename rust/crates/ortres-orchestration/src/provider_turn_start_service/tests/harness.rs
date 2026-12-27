//! `makeLocalCommandHarness`: one run that waits to start, on records in memory, and a provider
//! that notes what reaches it. Every call the service makes is a step, which a test can make wait,
//! fail or change the records under it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use futures::future::BoxFuture;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2TurnInput,
};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2EventStream, ProviderAdapterV2ForkThreadInput,
};
use ortres_provider::provider_options::ModelSelection;
use ortres_provider::server_handoff_budget::handoff_token_cap_config;
use ortres_store::control_reads::{ControlReadError, ProjectionStoreV2Error, ReadCause};
use ortres_store::thread_records::records::ThreadRecords;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::{OwnedMutexGuard, OwnedRwLockWriteGuard, RwLock, watch};

use super::super::*;
use crate::context_handoff_service::PrepareProviderHandoffInput;
use crate::event_sink::write_effect::WriteIfRunCurrentInput;
use crate::orchestrator::helpers::{find, spread};
use crate::run_execution_service::{Load, RunExecutionCause};
use crate::runtime_policy::RuntimePolicyThread;

pub(super) const AT: &str = "2026-09-04T12:00:00.000Z";
pub(super) const NOW: i64 = 1_788_523_200_000;
pub(super) const THREAD: &str = "thread-native-account-command";
pub(super) const RUN: &str = "run-native-account-command";
pub(super) const ROOT: &str = "root-native-account-command";
pub(super) const ATTEMPT: &str = "attempt-native-account-command";
pub(super) const PROVIDER_THREAD: &str = "new-provider-thread";
pub(super) const PROVIDER_SESSION: &str = "new-provider-session";
pub(super) const OLD_PROVIDER_THREAD: &str = "existing-native-provider-thread";
pub(super) const OLD_INSTANCE: &str = "antigravity-personal";
pub(super) const NEW_INSTANCE: &str = "codex-personal";
pub(super) const MESSAGE: &str = "message-native-account-command";
pub(super) const PARENT: &str = "side-chat-parent";
pub(super) const PREVIOUS_TURN: &str = "previous-provider-turn";
pub(super) const PROJECT_ROOT: &str = "/tmp/native-account-project";
const CWD: &str = "/tmp/native-account-command";
const SCOPE: &str = "scope-native-account-command";
const PARENT_PROVIDER_THREAD: &str = "side-chat-parent-provider-thread";
const PARENT_RUN: &str = "side-chat-parent-run";
const PARENT_ROLLED_BACK_RUN: &str = "side-chat-parent-rolled-back-run";

#[derive(Clone, Default)]
pub(super) struct PreviousTurn {
    pub(super) run_status: &'static str,
    pub(super) turn_status: &'static str,
    pub(super) different_thread: bool,
    pub(super) no_live_session: bool,
    pub(super) interrupt_failure: bool,
    pub(super) interrupt_current_run: bool,
    /// Puts the running turn on an attempt a steering restart superseded.
    pub(super) superseded_turn: bool,
}

/// A side chat whose context targets this run, an earlier run that failed or was cancelled before
/// the provider, or an earlier run that delivered it. `native_fork_from` plans a native fork of the
/// parent. `switched_provider` puts the earlier run and its context on another provider thread.
#[derive(Clone, Default)]
pub(super) struct SideChat {
    pub(super) context_run: &'static str,
    pub(super) unsent_resume: bool,
    pub(super) repeated_resume: bool,
    pub(super) accepted_resume: bool,
    pub(super) restarted_resume: bool,
    pub(super) native_fork_from: Option<&'static str>,
    pub(super) synthetic_source_boundary: bool,
    pub(super) source_rolled_back: bool,
    pub(super) switched_provider: bool,
    pub(super) thread_runtime_mode: Option<&'static str>,
}

#[derive(Clone, Default)]
pub(super) struct Options {
    pub(super) text: String,
    pub(super) providers: Option<Vec<Value>>,
    pub(super) manual_continuation: bool,
    pub(super) native_resume_unsupported: bool,
    pub(super) steering_restart: bool,
    pub(super) native_goals: Option<bool>,
    pub(super) can_fork_while_source_running: Option<bool>,
    pub(super) exposes_native_turn_id: Option<bool>,
    pub(super) goal_driver: Option<&'static str>,
    pub(super) worktree_path: Option<&'static str>,
    /// The folder of the worktree is gone.
    pub(super) worktree_missing: bool,
    pub(super) recreated_before_dispatch: bool,
    /// Whether the project's setup script is `async`. Without it, the project has none.
    pub(super) setup_script: Option<bool>,
    pub(super) previous_native_session: bool,
    pub(super) previous_messages: &'static [&'static str],
    pub(super) created_by: Option<&'static str>,
    pub(super) scheduled_task_id: Option<&'static str>,
    /// The cause of the `ProviderSessionOpenError`.
    pub(super) open_failure: Option<Value>,
    /// The cause of the `ProviderAdapterEventStreamError`.
    pub(super) ensure_thread_failure: Option<Value>,
    pub(super) resume_failure: Option<ProviderAdapterV2Error>,
    pub(super) interrupt_open: bool,
    pub(super) interrupt_run_before_open_failure: bool,
    pub(super) write_failure: bool,
    pub(super) fail_reads_after_running: bool,
    pub(super) missing_provider_session: bool,
    pub(super) recovery_read_failure: bool,
    pub(super) previous_turn: Option<PreviousTurn>,
    pub(super) side_chat: Option<SideChat>,
    /// Not in TypeScript: what `getTurnStartHistory` answers when a resume failed.
    pub(super) history: Option<Vec<Value>>,
    /// Not in TypeScript: the run's execution starts its turn, as it does for a side chat.
    pub(super) runs_turns: bool,
}

/// What a step does after its hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Go {
    On,
    Fail,
    Interrupt,
}

/// Gets the world and which call of the step this is, from 1.
type Hook = Arc<dyn Fn(Arc<World>, usize) -> BoxFuture<'static, Go> + Send + Sync>;

/// Where a start is cut off: at its nth call, from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cut {
    Hold(usize),
    Fail(usize),
}

/// One call of the service, and whether it held the leases of its folder then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Call {
    pub(super) step: &'static str,
    pub(super) leased: bool,
}

/// The members of the input of `startRootRun` the tests look at.
#[derive(Clone)]
pub(super) struct RootRun {
    pub(super) app_thread: Value,
    pub(super) provider_thread: Value,
    pub(super) runtime_policy: ProviderAdapterV2RuntimePolicy,
    pub(super) resume: Option<bool>,
    pub(super) related_thread_ids: Vec<String>,
    pub(super) related_provider_thread_ids: Vec<String>,
    pub(super) should_start_provider_turn: Load<Result<bool, ProjectionStoreV2Error>>,
    pub(super) should_finalize_run: Load<Result<bool, ProjectionStoreV2Error>>,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) projection: ThreadRecords,
    pub(super) parent: ThreadRecords,
    pub(super) events: Vec<Value>,
    pub(super) calls: Vec<Call>,
    pub(super) cut: Option<Cut>,
    hooks: HashMap<&'static str, Hook>,
    pub(super) provider_busy: bool,
    pub(super) worktree_missing: bool,
    pub(super) recreated: Option<RecreatedWorktree>,
    pub(super) guarded_writes: Vec<WriteIfRunCurrentInput>,
    pub(super) opens: Vec<(ModelSelection, ProviderAdapterV2RuntimePolicy)>,
    pub(super) policies: Vec<RuntimePolicyThread>,
    pub(super) turns: Vec<ProviderAdapterV2TurnInput>,
    pub(super) forks: Vec<ProviderAdapterV2ForkThreadInput>,
    pub(super) handoffs: Vec<PrepareProviderHandoffInput>,
    pub(super) commands: Vec<TryHandlePromptCommandInput>,
    pub(super) setups: Vec<SetupScriptInput>,
    pub(super) root_runs: Vec<RootRun>,
    /// Runs the turns instead of the harness.
    pub(super) execution: Option<Arc<dyn ProviderTurnStartRunExecution>>,
    /// What `execution` failed with.
    pub(super) execution_errors: Vec<RunExecutionCause>,
    pub(super) session_events: Option<ProviderAdapterV2EventStream>,
}

/// `workspaceLease.ts`, which a harness shares with others that use the same folder.
#[derive(Default)]
pub(super) struct Leases {
    folders: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    reservations: Mutex<HashMap<String, Arc<RwLock<()>>>>,
}

impl Leases {
    pub(super) fn folder(&self, path: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut folders = locked(&self.folders);
        Arc::clone(folders.entry(path.to_owned()).or_default())
    }

    pub(super) fn reservation(&self, cwd: &str) -> Arc<RwLock<()>> {
        let mut reservations = locked(&self.reservations);
        Arc::clone(reservations.entry(cwd.to_owned()).or_default())
    }

    /// `withWorkspaceLease`, held until the answer is dropped.
    pub(super) async fn hold(&self, path: &str) -> OwnedMutexGuard<()> {
        self.folder(path).lock_owned().await
    }

    /// `withCheckpointRestoreReservation`, held until the answer is dropped.
    pub(super) async fn restore(&self, cwd: &str) -> OwnedRwLockWriteGuard<()> {
        self.reservation(cwd).write_owned().await
    }

    pub(super) fn are_free(&self) -> bool {
        locked(&self.folders)
            .values()
            .all(|folder| folder.try_lock().is_ok())
            && (locked(&self.reservations).values())
                .all(|reservation| reservation.try_write().is_ok())
    }
}

pub(super) fn locked<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A `Deferred<void>`.
#[derive(Clone)]
pub(super) struct Latch(Arc<watch::Sender<bool>>);

impl Latch {
    pub(super) fn new() -> Self {
        Self(Arc::new(watch::Sender::new(false)))
    }

    pub(super) fn open(&self) {
        self.0.send_replace(true);
    }

    pub(super) fn is_open(&self) -> bool {
        *self.0.borrow()
    }

    pub(super) fn wait(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut opened = self.0.subscribe();
        async move {
            opened.wait_for(|open| *open).await.unwrap();
        }
    }
}

pub(super) struct World {
    pub(super) options: Options,
    pub(super) leases: Arc<Leases>,
    /// How the setup script ends.
    pub(super) setup_done: watch::Sender<Option<SetupScriptCompletion>>,
    pub(super) setup_observed: Latch,
    state: Mutex<State>,
    this: Weak<World>,
}

fn records(thread: Value) -> ThreadRecords {
    ThreadRecords {
        thread,
        ..ThreadRecords::default()
    }
}

fn strong_ref(driver: &str, native_id: &str) -> Value {
    json!({ "driver": driver, "nativeId": native_id, "strength": "strong" })
}

/// The records of the run and what came before it.
struct Rows {
    run: Value,
    provider_thread: Value,
    message: Value,
    attempt: Value,
    driver: &'static str,
}

impl Rows {
    fn new(options: &Options) -> Self {
        let driver = match options.native_goals {
            None => "codex",
            Some(_) => options.goal_driver.unwrap_or("opencode"),
        };
        let mut run = json!({
            "id": RUN,
            "threadId": THREAD,
            "ordinal": 2,
            "providerInstanceId": NEW_INSTANCE,
            "modelSelection": { "instanceId": NEW_INSTANCE, "model": "gpt-5.4" },
            "providerThreadId": PROVIDER_THREAD,
            "userMessageId": MESSAGE,
            "rootNodeId": ROOT,
            "activeAttemptId": ATTEMPT,
            "status": "starting",
            "requestedAt": AT,
            "startedAt": null,
            "completedAt": null,
            "checkpointId": null,
            "contextHandoffId": null,
        });
        if options.manual_continuation {
            run["manualContinuationOfRunId"] = json!("stopped-run");
        }
        let session = (!options.missing_provider_session).then_some(PROVIDER_SESSION);
        let mut message = json!({
            "id": MESSAGE,
            "threadId": THREAD,
            "runId": RUN,
            "nodeId": ROOT,
            "role": "user",
            "text": options.text,
            "attachments": [],
            "streaming": false,
            "createdBy": options.created_by.unwrap_or("user"),
            "creationSource": if options.created_by.is_none() { "web" } else { "mcp" },
            "createdAt": AT,
            "updatedAt": AT,
        });
        if let Some(task) = options.scheduled_task_id {
            message["scheduledTaskId"] = json!(task);
        }
        let reason = if options.steering_restart {
            "steering_restart"
        } else {
            "initial"
        };
        Self {
            run,
            provider_thread: json!({
                "id": PROVIDER_THREAD,
                "driver": driver,
                "providerInstanceId": NEW_INSTANCE,
                "providerSessionId": session,
                "appThreadId": THREAD,
                "ownerNodeId": null,
                "nativeThreadRef": null,
                "nativeConversationHeadRef": null,
                "status": "not_loaded",
                "firstRunOrdinal": 2,
                "lastRunOrdinal": 2,
                "handoffIds": [],
                "forkedFrom": null,
                "createdAt": AT,
                "updatedAt": AT,
            }),
            message,
            attempt: json!({
                "id": ATTEMPT,
                "runId": RUN,
                "rootNodeId": ROOT,
                "attemptOrdinal": 1,
                "providerInstanceId": NEW_INSTANCE,
                "providerThreadId": PROVIDER_THREAD,
                "providerTurnId": null,
                "reason": reason,
                "status": "pending",
                "startedAt": null,
                "completedAt": null,
            }),
            driver,
        }
    }

    fn projection(&self, options: &Options) -> ThreadRecords {
        let mut projection = records(json!({
            "id": THREAD,
            "activeProviderThreadId": PROVIDER_THREAD,
            "projectId": "project-native-account-command",
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "branch": options.worktree_path.map(|_| "feature/restore"),
            "worktreePath": options.worktree_path,
            "lineage": {
                "parentThreadId": null, "relationshipToParent": null, "rootThreadId": THREAD,
            },
        }));
        if options.previous_native_session {
            projection.runs.push(spread(
                &self.run,
                json!({
                    "id": "previous-native-run",
                    "ordinal": 1,
                    "status": "completed",
                    "providerInstanceId": OLD_INSTANCE,
                    "providerThreadId": OLD_PROVIDER_THREAD,
                }),
            ));
            projection.provider_threads.push(spread(
                &self.provider_thread,
                json!({
                    "id": OLD_PROVIDER_THREAD,
                    "providerInstanceId": OLD_INSTANCE,
                    "driver": "antigravity",
                    "lastRunOrdinal": 1,
                    "nativeThreadRef": strong_ref("antigravity", "existing-session"),
                }),
            ));
        }
        projection.runs.push(self.run.clone());
        projection
            .provider_threads
            .push(self.provider_thread.clone());
        projection.attempts.push(self.attempt.clone());
        projection.nodes.push(json!({
            "id": ROOT,
            "threadId": THREAD,
            "runId": RUN,
            "parentNodeId": null,
            "rootNodeId": ROOT,
            "kind": "root_turn",
            "status": "pending",
            "countsForRun": true,
            "providerThreadId": PROVIDER_THREAD,
            "providerTurnId": null,
            "nativeItemRef": null,
            "runtimeRequestId": null,
            "checkpointScopeId": SCOPE,
            "startedAt": null,
            "completedAt": null,
        }));
        for (index, text) in options.previous_messages.iter().enumerate() {
            let earlier = json!({ "id": format!("previous-message-{index}"), "text": text });
            projection.messages.push(spread(&self.message, earlier));
        }
        projection.messages.push(self.message.clone());
        projection.checkpoint_scopes.push(json!({
            "id": SCOPE,
            "threadId": THREAD,
            "runId": RUN,
            "nodeId": ROOT,
            "parentScopeId": null,
            "providerThreadId": PROVIDER_THREAD,
            "kind": "root_run",
            "ordinalWithinParent": 0,
            "advancesAppRunCount": true,
            "cwd": CWD,
            "createdAt": AT,
        }));
        projection
    }

    /// The thread a side chat came from.
    fn parent(&self, projection: &ThreadRecords, side_chat: &SideChat) -> ThreadRecords {
        let mut parent = ThreadRecords {
            runs: Vec::new(),
            attempts: Vec::new(),
            turn_items: Vec::new(),
            thread: spread(&projection.thread, json!({ "id": PARENT })),
            provider_threads: vec![spread(
                &self.provider_thread,
                json!({
                    "id": PARENT_PROVIDER_THREAD,
                    "appThreadId": PARENT,
                    "nativeThreadRef": strong_ref(self.driver, "side-chat-parent-native"),
                }),
            )],
            ..projection.clone()
        };
        let source_status = if side_chat.source_rolled_back {
            "rolled_back"
        } else {
            "completed"
        };
        for (ordinal, run_id, status) in [
            (1, PARENT_RUN, source_status),
            (2, PARENT_ROLLED_BACK_RUN, "rolled_back"),
        ] {
            let attempt_id = format!("side-chat-parent-attempt-{ordinal}");
            let native_id = format!("side-chat-parent-native-turn-{ordinal}");
            let native_turn = !(ordinal == 1 && side_chat.synthetic_source_boundary);
            parent.attempts.push(spread(
                &self.attempt,
                json!({
                    "id": attempt_id,
                    "runId": run_id,
                    "providerThreadId": PARENT_PROVIDER_THREAD,
                    "status": "completed",
                }),
            ));
            parent.provider_turns.push(json!({
                "id": format!("side-chat-parent-turn-{ordinal}"),
                "providerThreadId": PARENT_PROVIDER_THREAD,
                "nodeId": ROOT,
                "runAttemptId": attempt_id,
                "nativeTurnRef": native_turn.then(|| strong_ref(self.driver, &native_id)),
                "ordinal": ordinal,
                "status": "completed",
                "startedAt": AT,
                "completedAt": AT,
            }));
            parent.runs.push(spread(
                &self.run,
                json!({
                    "id": run_id,
                    "threadId": PARENT,
                    "ordinal": ordinal,
                    "providerThreadId": PARENT_PROVIDER_THREAD,
                    "activeAttemptId": attempt_id,
                    "status": status,
                    "completedAt": AT,
                }),
            ));
        }
        if side_chat.native_fork_from == Some("busy") {
            parent.runs.push(spread(
                &self.run,
                json!({
                    "id": "side-chat-parent-busy-run",
                    "threadId": PARENT,
                    "ordinal": 3,
                    "providerThreadId": PARENT_PROVIDER_THREAD,
                    "status": "running",
                }),
            ));
        }
        parent
    }

    fn add_side_chat(&self, projection: &mut ThreadRecords, side_chat: &SideChat) {
        let current = side_chat.context_run == "current";
        projection.thread = spread(
            &projection.thread,
            json!({
                "runtimeMode": side_chat.thread_runtime_mode.unwrap_or("full-access"),
                "lineage": {
                    "parentThreadId": PARENT,
                    "relationshipToParent": "fork",
                    "rootThreadId": PARENT,
                    "sideChat": true,
                },
            }),
        );
        let other_thread = if side_chat.switched_provider {
            OLD_PROVIDER_THREAD
        } else {
            PROVIDER_THREAD
        };
        let delivered = side_chat.context_run == "delivered";
        if !current {
            let earlier = json!({
                "id": "side-chat-earlier-run",
                "ordinal": 1,
                "userMessageId": "side-chat-earlier-message",
                "activeAttemptId": "side-chat-earlier-attempt",
                "providerThreadId": other_thread,
                "status": if delivered { "completed" } else { side_chat.context_run },
                "completedAt": AT,
            });
            projection.runs = vec![spread(&self.run, earlier), self.run.clone()];
        }
        if side_chat.native_fork_from.is_some() {
            projection.context_transfers = vec![json!({
                "id": "side-chat-fork",
                "type": "fork",
                "sourceThreadId": PARENT,
                "targetThreadId": THREAD,
                "sourcePoint": { "threadId": PARENT, "runId": PARENT_RUN },
                "basePoint": null,
                "sourceProviderInstanceId": NEW_INSTANCE,
                "targetProviderInstanceId": NEW_INSTANCE,
                "targetRunId": RUN,
                "status": "pending",
                "resolution": null,
                "createdBy": "user",
                "error": null,
                "createdAt": AT,
                "updatedAt": AT,
                "consumedAt": null,
            })];
        }
        let mut context = json!({
            "id": "side-chat-context",
            "transferId": "side-chat-fork",
            "threadId": THREAD,
            "targetRunId": if current { RUN } else { "side-chat-earlier-run" },
            "fromProviderThreadIds": [],
            "toProviderThreadId": other_thread,
            "coveredRunOrdinals": { "from": 1, "to": 1 },
            "strategy": "manual_context",
            "status": "ready",
            "summaryMessageId": null,
            "summaryText": "SIDE_CHAT_CONTEXT",
            "createdByProviderInstanceId": null,
            "createdAt": AT,
            "updatedAt": AT,
        });
        if delivered {
            context["delivery"] =
                json!({ "nativeThreadId": "side-chat-native", "status": "inline", "itemIds": [] });
        }
        projection.context_handoffs = vec![context];
        self.add_stopped_run(projection, side_chat);
    }

    /// The run a manual continuation resumes.
    fn add_stopped_run(&self, projection: &mut ThreadRecords, side_chat: &SideChat) {
        if side_chat.unsent_resume {
            let mut stopped = spread(
                &self.run,
                json!({
                    "id": "stopped-run",
                    "userMessageId": "original-unsent-message",
                    "status": "interrupted",
                    "ordinal": 1,
                }),
            );
            let fields = stopped.as_object_mut().unwrap();
            fields.shift_remove("manualContinuationOfRunId");
            projection.runs.insert(0, stopped);
            let original = json!({ "id": "original-unsent-message", "text": "Original request" });
            (projection.messages).insert(0, spread(&self.message, original));
        }
        if side_chat.repeated_resume {
            for run in &mut projection.runs {
                if run["id"] == RUN {
                    run["manualContinuationOfRunId"] = json!("stopped-resume");
                }
            }
            projection.runs.push(spread(
                &self.run,
                json!({
                    "id": "stopped-resume",
                    "manualContinuationOfRunId": "stopped-run",
                    "status": "interrupted",
                }),
            ));
        }
        if !side_chat.accepted_resume {
            return;
        }
        projection.attempts.push(spread(
            &self.attempt,
            json!({
                "id": "accepted-original",
                "runId": "stopped-run",
                "providerThreadId": OLD_PROVIDER_THREAD,
                "status": "interrupted",
            }),
        ));
        if side_chat.restarted_resume {
            projection.attempts.push(spread(
                &self.attempt,
                json!({
                    "id": "unaccepted-replacement",
                    "runId": "stopped-run",
                    "attemptOrdinal": 2,
                    "reason": "steering_restart",
                    "status": "interrupted",
                }),
            ));
        }
        projection.provider_turns.push(json!({
            "id": "accepted-original-turn",
            "runAttemptId": "accepted-original",
            "providerThreadId": OLD_PROVIDER_THREAD,
            "nodeId": ROOT,
            "ordinal": 1,
            "nativeTurnRef": null,
            "status": "interrupted",
            "startedAt": AT,
            "completedAt": AT,
        }));
    }

    fn add_previous_turn(&self, projection: &mut ThreadRecords, previous: &PreviousTurn) {
        let superseded = previous.superseded_turn;
        let provider_thread_id = if previous.different_thread {
            OLD_PROVIDER_THREAD
        } else {
            PROVIDER_THREAD
        };
        let attempt = |id: &str, ordinal: u8, root: &str, reason: &str, status: &str| {
            json!({
                "id": id,
                "runId": "previous-failed-run",
                "attemptOrdinal": ordinal,
                "rootNodeId": root,
                "providerInstanceId": NEW_INSTANCE,
                "providerThreadId": provider_thread_id,
                "providerTurnId": null,
                "reason": reason,
                "status": status,
                "startedAt": (ordinal == 1).then_some(AT),
                "completedAt": AT,
            })
        };
        let first = "previous-failed-attempt";
        let steered = "previous-steered-attempt";
        let first_status = if superseded {
            "superseded"
        } else {
            "interrupted"
        };
        let mut attempts = vec![attempt(first, 1, "previous-root", "initial", first_status)];
        let mut turns = Vec::new();
        let (mut active_attempt, mut active_root) = (first, "previous-root");
        if superseded {
            let root = "previous-steered-root";
            (active_attempt, active_root) = (steered, root);
            attempts.push(attempt(steered, 2, root, "steering_restart", "interrupted"));
            // The steered attempt reached the provider once; only the earlier attempt's turn is
            // still running when the run was interrupted.
            turns.push(json!({
                "id": "previous-steered-turn",
                "providerThreadId": provider_thread_id,
                "nodeId": root,
                "runAttemptId": steered,
                "ordinal": 0,
                "nativeTurnRef": null,
                "status": "interrupted",
                "startedAt": AT,
                "completedAt": AT,
            }));
        }
        turns.push(json!({
            "id": PREVIOUS_TURN,
            "providerThreadId": provider_thread_id,
            "nodeId": "previous-root",
            "runAttemptId": first,
            "ordinal": 1,
            "nativeTurnRef": null,
            "status": previous.turn_status,
            "startedAt": AT,
            "completedAt": (previous.turn_status != "running").then_some(AT),
        }));
        attempts.append(&mut projection.attempts);
        projection.attempts = attempts;
        projection.runs = vec![
            spread(
                &self.run,
                json!({
                    "id": "previous-failed-run",
                    "ordinal": 1,
                    "status": previous.run_status,
                    "rootNodeId": active_root,
                    "activeAttemptId": active_attempt,
                    "providerThreadId": provider_thread_id,
                    "completedAt": AT,
                }),
            ),
            self.run.clone(),
        ];
        projection.provider_threads = vec![spread(
            &self.provider_thread,
            json!({ "nativeThreadRef": strong_ref(self.driver, "existing-native-conversation") }),
        )];
        projection.provider_turns = turns;
    }
}

impl World {
    pub(super) fn new(options: Options) -> Arc<Self> {
        Self::on_leases(options, Arc::default())
    }

    /// Shares `leases` with another harness.
    pub(super) fn on_leases(options: Options, leases: Arc<Leases>) -> Arc<Self> {
        let rows = Rows::new(&options);
        let mut projection = rows.projection(&options);
        let mut parent = ThreadRecords::default();
        if let Some(side_chat) = &options.side_chat {
            parent = rows.parent(&projection, side_chat);
            rows.add_side_chat(&mut projection, side_chat);
        }
        if options.resume_failure.is_some() || options.history.is_some() {
            for thread in &mut projection.provider_threads {
                if thread["id"] == PROVIDER_THREAD {
                    thread["nativeThreadRef"] = strong_ref(rows.driver, "native-resume-thread");
                }
            }
        }
        let mut provider_busy = false;
        if let Some(previous) = &options.previous_turn {
            rows.add_previous_turn(&mut projection, previous);
            provider_busy = matches!(previous.run_status, "failed" | "interrupted")
                && previous.turn_status == "running"
                && !previous.different_thread
                && !previous.no_live_session;
        }
        let recreated = (options.recreated_before_dispatch).then(|| recreated_worktree(&options));
        let state = State {
            projection,
            parent,
            provider_busy,
            worktree_missing: options.worktree_missing,
            recreated,
            ..State::default()
        };
        Arc::new_cyclic(|this| Self {
            options,
            leases,
            setup_done: watch::Sender::new(None),
            setup_observed: Latch::new(),
            state: Mutex::new(state),
            this: this.clone(),
        })
    }

    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    pub(super) fn this(&self) -> Arc<Self> {
        self.this.upgrade().unwrap()
    }

    /// Runs `hook` at every call of `step`, before the call does its work. A read has its answer
    /// already.
    pub(super) fn on<F>(
        &self,
        step: &'static str,
        hook: impl Fn(Arc<Self>, usize) -> F + Send + Sync + 'static,
    ) where
        F: Future<Output = Go> + Send + 'static,
    {
        let hook: Hook = Arc::new(move |world, nth| Box::pin(hook(world, nth)));
        self.state().hooks.insert(step, hook);
    }

    /// Fails the first `times` calls of `step`.
    pub(super) fn fail(&self, step: &'static str, times: usize) {
        self.on(step, move |_, nth| async move {
            if nth <= times { Go::Fail } else { Go::On }
        });
    }

    /// Notes a call of the service and does what the test wants done at it.
    pub(super) async fn step(&self, step: &'static str) -> Go {
        let leased = !self.leases.are_free();
        let (index, nth, cut, hook) = {
            let mut state = self.state();
            state.calls.push(Call { step, leased });
            let nth = (state.calls.iter())
                .filter(|call| call.step == step)
                .count();
            let hook = state.hooks.get(step).cloned();
            (state.calls.len() - 1, nth, state.cut, hook)
        };
        match cut {
            Some(Cut::Hold(at)) if at == index => std::future::pending().await,
            Some(Cut::Fail(at)) if at == index => return Go::Fail,
            _ => {}
        }
        match hook {
            Some(hook) => hook(self.this(), nth).await,
            None => Go::On,
        }
    }

    /// [`World::step`] for a call whose interrupt means nothing of its own.
    pub(super) async fn try_step<E>(
        &self,
        step: &'static str,
        error: impl FnOnce() -> E,
    ) -> Result<(), E> {
        match self.step(step).await {
            Go::On => Ok(()),
            Go::Fail => Err(error()),
            Go::Interrupt => panic!("{step} is not interrupted here"),
        }
    }

    pub(super) fn count(&self, step: &str) -> usize {
        (self.state().calls.iter())
            .filter(|call| call.step == step)
            .count()
    }

    pub(super) fn projection(&self) -> ThreadRecords {
        self.state().projection.clone()
    }

    pub(super) fn events(&self) -> Vec<Value> {
        self.state().events.clone()
    }

    pub(super) fn run(&self) -> Value {
        let state = self.state();
        find(&state.projection.runs, Some(RUN)).unwrap().clone()
    }

    pub(super) fn run_status(&self) -> String {
        text(&self.run(), "status").unwrap().to_owned()
    }

    /// Changes this run in the store, as another command would.
    pub(super) fn change_run(&self, changes: &Value) {
        for run in &mut self.state().projection.runs {
            if run["id"] == RUN {
                *run = spread(run, changes.clone());
            }
        }
    }

    pub(super) fn interrupt_run(&self) {
        self.change_run(&json!({ "status": "interrupted", "completedAt": AT }));
    }

    /// The texts that reached the provider.
    pub(super) fn sent(&self) -> Vec<String> {
        (self.state().turns.iter())
            .map(|turn| turn.message.text.clone())
            .collect()
    }

    pub(super) fn turn_items(&self) -> Vec<Value> {
        self.state().projection.turn_items.clone()
    }

    pub(super) fn root_run(&self) -> RootRun {
        self.state().root_runs[0].clone()
    }

    pub(super) fn driver(&self) -> String {
        let state = self.state();
        let thread = find(&state.projection.provider_threads, Some(PROVIDER_THREAD));
        text(thread.unwrap(), "driver").unwrap().to_owned()
    }

    /// The stored row of the run's provider thread as the test set it up.
    pub(super) fn provider_thread(&self) -> Value {
        Rows::new(&self.options).provider_thread
    }

    pub(super) async fn start(&self) -> Result<(), ProviderTurnStartExit> {
        self.start_with(false).await
    }

    pub(super) async fn start_with_retry(&self) -> Result<(), ProviderTurnStartExit> {
        self.start_with(true).await
    }

    pub(super) async fn start_with(&self, will_retry: bool) -> Result<(), ProviderTurnStartExit> {
        let input = ProviderTurnStartInput {
            thread_id: THREAD.to_owned(),
            run_id: RUN.to_owned(),
            will_retry,
        };
        layer(self.services()).start(input).await
    }

    fn services(&self) -> ProviderTurnStartServices {
        let world = self.this();
        ProviderTurnStartServices {
            event_sink: world.clone(),
            context_handoff_service: world.clone(),
            leases: world.clone(),
            projects: world.clone(),
            setup_scripts: world.clone(),
            provider_auth: world.clone(),
            projections: world.clone(),
            records: world.clone(),
            provider_sessions: world.clone(),
            run_execution: world.clone(),
            runtime_policy: world.clone(),
            server_settings: world.clone(),
            inference_servers: None,
            provider_registry: (self.options.providers.is_some())
                .then(|| world.clone() as Arc<dyn ProviderTurnStartProviders>),
            worktrees: world.clone(),
            turn_item_positions: world,
            project_composer_context_for_provider: Arc::new(|text, _| text.to_owned()),
            handoff_token_cap: handoff_token_cap_config(None),
            now: Arc::new(|| NOW),
        }
    }

    /// `OrchestrationEffectExecutorV2.execute` for `provider-turn.start`: the last start settles a
    /// run whose attempt it knows.
    pub(super) async fn start_effect(&self, will_retry: bool) -> Result<(), StartEffectError> {
        let exit = match self.start_with(will_retry).await {
            Ok(()) => return Ok(()),
            Err(exit) if will_retry => return Err(StartEffectError::Start(exit)),
            Err(exit) => exit,
        };
        let ProviderTurnStartExit::Failed(ProviderTurnStartError {
            attempt_id: Some(attempt_id),
            root_node_id: Some(root_node_id),
            ..
        }) = exit
        else {
            return Err(StartEffectError::Start(exit));
        };
        self.fail_starting_run(attempt_id, root_node_id)
            .await
            .map_err(StartEffectError::Settle)
    }

    pub(super) async fn fail_starting_run(
        &self,
        attempt_id: String,
        root_node_id: String,
    ) -> Result<(), FailStartingRunError> {
        let input = FailStartingRunInput {
            thread_id: THREAD.to_owned(),
            run_id: RUN.to_owned(),
            attempt_id,
            root_node_id,
        };
        layer(self.services()).fail_starting_run(input).await
    }
}

/// How the start effect fails.
#[derive(Debug, PartialEq)]
pub(super) enum StartEffectError {
    Start(ProviderTurnStartExit),
    Settle(FailStartingRunError),
}

pub(super) fn recreated_worktree(options: &Options) -> RecreatedWorktree {
    RecreatedWorktree {
        project: json!({ "id": "project-native-account-command", "workspaceRoot": PROJECT_ROOT }),
        worktree_path: options.worktree_path.unwrap().to_owned(),
    }
}

/// `ProjectionStoreReadError`
pub(super) fn unavailable(thread_id: &str) -> ProjectionStoreV2Error {
    let busy = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY);
    let cause = rusqlite::Error::SqliteFailure(busy, Some("database unavailable".to_owned()));
    ControlReadError::read(thread_id, ReadCause::Sql(cause)).into()
}

/// `toMatchObject`: whether `actual` has everything `expected` has. Arrays must be as long.
pub(super) fn matches(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            (expected.iter()).all(|(key, expected)| {
                actual
                    .get(key)
                    .is_some_and(|actual| matches(actual, expected))
            })
        }
        (Value::Array(actual), Value::Array(expected)) => {
            actual.len() == expected.len()
                && (actual.iter().zip(expected)).all(|(actual, expected)| matches(actual, expected))
        }
        _ => actual == expected,
    }
}

#[track_caller]
pub(super) fn assert_matches(actual: &Value, expected: &Value) {
    if !matches(actual, expected) {
        assert_eq!(actual, expected, "does not match");
    }
}

/// The run, its attempt and its root node.
#[track_caller]
pub(super) fn assert_never_started(world: &World, status: &str) {
    let projection = world.projection();
    let expected = json!({ "status": status, "startedAt": null });
    assert_matches(&world.run(), &expected);
    assert_matches(projection.attempts.last().unwrap(), &expected);
    assert_matches(&projection.nodes[0], &expected);
}
