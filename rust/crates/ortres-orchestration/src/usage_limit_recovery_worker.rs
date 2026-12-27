#![allow(dead_code)]
//! Port of `apps/server/src/orchestration-v2/UsageLimitRecoveryWorker.ts`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::future::{self, BoxFuture};
use futures::stream::{BoxStream, StreamExt};
use ortres_shared::date_parse::date_parse;
use ortres_shared::due_hint::{self, DueHint};
use serde_json::{Map, Value, json};

use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::{AutoArmLimitRecovery, OrchestratorError, OrchestratorV2};
use crate::run_execution_service::RunExecutionServerSettings;
use crate::thread_management_inputs::ThreadDispatch;

pub const MAX_OVERDUE_ARM_MS: i64 = 24 * 60 * 60 * 1000;

/// `thread` is an encoded `ProjectionLimitRecoveryCandidate`.
pub fn limit_recovery_command(
    thread: &Value,
    auto_resume: bool,
    now_ms: i64,
    snooze: bool,
) -> Option<Value> {
    if thread["status"] != "failed"
        || thread["lastErrorClass"] != "usage_limit"
        || !thread["archivedAt"].is_null()
        || thread["settledOverride"] == "settled"
        || !thread["pendingRuntimeRequest"].is_null()
    {
        return None;
    }
    let filled = |key: &str| thread[key].as_str().filter(|text| !text.is_empty());
    let latest_run_id = filled("latestRunId")?;
    let reset_at = filled("usageLimitResetAt")?;
    let thread_id = thread["id"].as_str()?;
    let reset_ms = date_parse(reset_at)?;
    let failed_at = match &thread["latestRunCompletedAt"] {
        Value::Null => &thread["updatedAt"],
        completed_at => completed_at,
    };
    // An already-expired window reported with a fresh failure cannot start a retry loop.
    if reset_ms <= date_parse(failed_at.as_str()?)? {
        return None;
    }
    let identity = format!("{thread_id}:{latest_run_id}:{reset_ms}");
    let recovery = &thread["limitRecovery"];
    if recovery["runId"] != latest_run_id || recovery["resetAt"] != reset_at {
        if now_ms - reset_ms > MAX_OVERDUE_ARM_MS {
            return None;
        }
        if !auto_resume && (!snooze || reset_ms <= now_ms) {
            return None;
        }
        return Some(json!({
            "type": "thread.metadata.update",
            "commandId": format!("limit-arm:{identity}"),
            "threadId": thread_id,
            "limitRecovery": {
                "runId": latest_run_id,
                "resetAt": reset_at,
                "autoResume": auto_resume,
                "snooze": snooze && reset_ms > now_ms,
            },
        }));
    }
    let snoozed = thread["snoozedUntil"]
        .as_str()
        .and_then(date_parse)
        .is_some_and(|until| until > now_ms);
    if recovery["autoResume"] != true || reset_ms > now_ms || snoozed {
        return None;
    }
    let request_id = recovery.get("requestId");
    let delivery_identity = format!(
        "{identity}:{}",
        request_id.and_then(Value::as_str).unwrap_or("legacy")
    );
    let mut command = Map::new();
    let mut set = |key: &str, value: Value| command.insert(key.to_owned(), value);
    set("type", json!("message.dispatch"));
    set(
        "commandId",
        json!(format!("limit-resume:{delivery_identity}")),
    );
    set(
        "messageId",
        json!(format!("limit-resume:{delivery_identity}")),
    );
    set("threadId", json!(thread_id));
    set("usageLimitContinuationOfRunId", json!(latest_run_id));
    if let Some(request_id) = request_id {
        set("usageLimitRecoveryRequestId", request_id.clone());
    }
    set("text", json!("Continue where you left off."));
    set("attachments", json!([]));
    set("dispatchMode", json!({ "type": "start_immediately" }));
    set("createdBy", json!("agent"));
    set("creationSource", json!("server"));
    Some(Value::Object(command))
}

// Events that can make a thread a candidate or change its command; streaming items cannot.
fn affects_limit_recovery(event: &Value) -> bool {
    let kind = event["type"].as_str().unwrap_or_default();
    kind.starts_with("thread.")
        || kind == "run.created"
        || kind == "run.updated"
        || kind == "runtime-request.updated"
        || kind.starts_with("provider-session.")
        || (kind == "turn-item.updated" && event["payload"]["type"] == "error")
}

/// The two `ProjectionStoreV2` reads of the sweep. `now_ms` is its `now`.
pub trait LimitRecoveryProjections: Send + Sync {
    /// `getLimitRecoveryCandidates`: encoded `ProjectionLimitRecoveryCandidate`s.
    fn get_limit_recovery_candidates(
        &self,
        now_ms: i64,
        auto_resume: bool,
        snooze: bool,
    ) -> BoxFuture<'_, Result<Vec<Value>, WriteCause>>;

    /// `getLimitRecoveryWakeAt`, in epoch milliseconds.
    fn get_limit_recovery_wake_at(
        &self,
        now_ms: i64,
    ) -> BoxFuture<'_, Result<Option<i64>, WriteCause>>;
}

/// `OrchestratorV2.autoArmLimitRecovery`.
pub trait LimitRecoveryArming: Send + Sync {
    fn auto_arm_limit_recovery<'a>(
        &'a self,
        input: &'a AutoArmLimitRecovery,
    ) -> BoxFuture<'a, Result<(), OrchestratorError>>;
}

impl LimitRecoveryArming for OrchestratorV2 {
    fn auto_arm_limit_recovery<'a>(
        &'a self,
        input: &'a AutoArmLimitRecovery,
    ) -> BoxFuture<'a, Result<(), OrchestratorError>> {
        Box::pin(OrchestratorV2::auto_arm_limit_recovery(self, input))
    }
}

pub type LimitRecoveryClock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// The caller parks `listen` and registers `sweep` as "usage-limit-recovery" with the scheduler.
pub struct UsageLimitRecoveryWorker {
    projections: Arc<dyn LimitRecoveryProjections>,
    threads: Arc<dyn ThreadDispatch>,
    orchestrator: Arc<dyn LimitRecoveryArming>,
    settings: Arc<dyn RunExecutionServerSettings>,
    clock: LimitRecoveryClock,
    due: Mutex<DueHint>,
}

impl UsageLimitRecoveryWorker {
    pub fn new(
        projections: Arc<dyn LimitRecoveryProjections>,
        threads: Arc<dyn ThreadDispatch>,
        orchestrator: Arc<dyn LimitRecoveryArming>,
        settings: Arc<dyn RunExecutionServerSettings>,
        clock: LimitRecoveryClock,
    ) -> Self {
        Self {
            projections,
            threads,
            orchestrator,
            settings,
            clock,
            due: Mutex::new(due_hint::make()),
        }
    }

    fn due(&self) -> MutexGuard<'_, DueHint> {
        self.due.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Invalidates the due hint for what either stream brings, until both end.
    pub async fn listen(
        &self,
        mut domain_events: BoxStream<'static, Result<Value, OrchestratorError>>,
        settings_changes: BoxStream<'static, ()>,
    ) {
        let events = async {
            while let Some(event) = domain_events.next().await {
                match event {
                    Ok(event) if affects_limit_recovery(&event) => self.due().invalidate(),
                    Ok(_) => {}
                    Err(cause) => {
                        tracing::warn!(%cause, "orchestration-v2.limit-recovery.listen-failed");
                        return;
                    }
                }
            }
        };
        let changes = settings_changes.for_each(|()| {
            self.due().invalidate();
            future::ready(())
        });
        future::join(events, changes).await;
    }

    pub async fn sweep(&self) -> Result<(), WriteCause> {
        let now_ms = (self.clock)();
        // Read before the settings and candidates, so a write during them is not recorded over.
        let read_version = {
            let due = self.due();
            if due.is_idle(now_ms) {
                return Ok(());
            }
            due.version()
        };
        let preferences = self.settings.get_settings().await?;
        let enabled = |key: &str| preferences.get(key).and_then(Value::as_bool) == Some(true);
        let auto_resume = enabled("autoResumeLimitedThreads");
        let snooze = enabled("snoozeLimitedThreads");
        let candidates = self
            .projections
            .get_limit_recovery_candidates(now_ms, auto_resume, snooze)
            .await?;
        let mut acted = false;
        for thread in &candidates {
            let Some(command) = limit_recovery_command(thread, auto_resume, now_ms, snooze) else {
                continue;
            };
            acted = true;
            if let Err(cause) = self.run_command(&command).await {
                tracing::warn!(
                    thread_id = thread["id"].as_str().unwrap_or_default(),
                    %cause,
                    "orchestration-v2.limit-recovery.dispatch-failed"
                );
            }
        }
        // A sweep that acted, or failed to, re-checks on the next tick.
        if acted {
            return Ok(());
        }
        let wake_at = self.projections.get_limit_recovery_wake_at(now_ms).await?;
        self.due()
            .record(read_version, wake_at.unwrap_or(i64::MAX), now_ms);
        Ok(())
    }

    async fn run_command(&self, command: &Value) -> Result<(), WriteCause> {
        if command["type"] == "thread.metadata.update" && !command["limitRecovery"].is_null() {
            let text = |key: &str| command[key].as_str().unwrap_or_default().to_owned();
            let input = AutoArmLimitRecovery {
                command_id: text("commandId"),
                thread_id: text("threadId"),
                limit_recovery: command["limitRecovery"].clone(),
            };
            self.orchestrator.auto_arm_limit_recovery(&input).await?;
        } else {
            self.threads.dispatch(command).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "usage_limit_recovery_worker_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
