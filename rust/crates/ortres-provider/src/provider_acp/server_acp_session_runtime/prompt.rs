#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! `prompt`, `cancel` and `drainEvents` of `make` in
//! `packages/provider-acp/src/server/AcpSessionRuntime.ts`.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{Map, Value, json};
use tokio::runtime::Handle;
use tokio::sync::OwnedMutexGuard;
use tokio::time::timeout;

use super::connection::{AcpActivePrompt, AcpExit, AcpPromptFiber, await_prompt_queued};
use super::events::AcpSessionUpdateState;
use super::state::{AcpRuntimeCore, AcpRuntimeState};
use crate::provider_acp::server_adapter::acp_runtime::{AcpPromptOptions, AcpSessionRuntimeEvent};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpCancelBehavior;
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::provider_acp::server_adapter::node_status::AcpDeferred;
use crate::server_acp_session_router::AcpError;
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;

const DEFAULT_CANCEL_TIMEOUT: Duration = Duration::from_secs(15);

fn prompt_stopped_error() -> AcpError {
    AcpError::transport_operation(
        None,
        Some("session/prompt"),
        Some("The ACP prompt stopped before the agent confirmed completion."),
        None,
        "",
    )
}

/// Settles when dropped, so a prompt call that ends without being queued settles it too.
struct QueuedAtLast(AcpDeferred);

impl Drop for QueuedAtLast {
    fn drop(&mut self) {
        self.0.succeed(());
    }
}

/// The prompt that holds the session. Dropping it before `finish` means its caller was
/// interrupted: the release then goes on in a task, which keeps the next prompt waiting.
struct RunningPrompt {
    state: AcpRuntimeState,
    prompt: AcpActivePrompt,
    permit: Option<OwnedMutexGuard<()>>,
    finished: bool,
}

impl RunningPrompt {
    fn finish(&mut self) {
        self.finished = true;
        clear_active_prompt(&self.state.core, &self.prompt);
        self.permit = None;
    }
}

impl Drop for RunningPrompt {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let Ok(runtime) = Handle::try_current() else {
            clear_active_prompt(&self.state.core, &self.prompt);
            return;
        };
        let state = self.state.clone();
        let prompt = self.prompt.clone();
        let permit = self.permit.take();
        runtime.spawn(async move {
            let _permit = permit;
            state.stop_prompt(&prompt).await;
            clear_active_prompt(&state.core, &prompt);
        });
    }
}

fn clear_active_prompt(core: &AcpRuntimeCore, prompt: &AcpActivePrompt) {
    *lock(&core.active_prompt) = None;
    prompt.completed.succeed(());
}

impl AcpRuntimeCore {
    /// `drainEvents`: returns once the reader of the events took every earlier one.
    pub async fn drain_events(&self) {
        if self.is_stopping() {
            return;
        }
        let acknowledge = AcpDeferred::new();
        {
            let _permit = self.take_notification_permit().await;
            let idle = lock(&self.active_prompt).is_none();
            if idle {
                self.assistant_updates_open.store(false, Ordering::SeqCst);
                self.project(AcpSessionUpdateState::close_active_assistant_segment);
            }
            self.offer_event(AcpSessionRuntimeEvent::EventStreamBarrier {
                acknowledge: acknowledge.clone(),
            });
        }
        tokio::select! {
            () = acknowledge.wait() => {}
            () = self.runtime_closed.wait() => {}
        }
    }

    fn waits_for_prompt(&self) -> bool {
        self.options.cancel_behavior == Some(AcpCancelBehavior::WaitForPrompt)
    }
}

impl AcpRuntimeState {
    /// `retireRuntime`.
    pub async fn retire_runtime(&self, error: AcpError) {
        self.core.record_termination(error).await;
        self.connection.process.kill().await;
    }

    /// The release of an interrupted prompt.
    async fn stop_prompt(&self, prompt: &AcpActivePrompt) {
        if self.core.waits_for_prompt() {
            self.retire_runtime(prompt_stopped_error()).await;
        }
        prompt.fiber.interrupt().await;
    }

    /// `joinPrompt`.
    fn joined_prompt(&self, exit: AcpExit<Value>) -> Result<Value, AcpError> {
        match exit {
            Some(answer) => answer,
            None if self.core.waits_for_prompt() => Err(prompt_stopped_error()),
            None => Ok(json!({ "stopReason": "cancelled" })),
        }
    }

    async fn dispatch_prompt(
        &self,
        payload: Value,
        dispatched: Option<&AcpDeferred>,
        permit: OwnedMutexGuard<()>,
    ) -> Result<RunningPrompt, AcpError> {
        let core = &self.core;
        let _dispatch = core.prompt_dispatch_permit.take().await;
        let _notifications = core.take_notification_permit().await;
        let started = core.get_started_state()?;
        core.project(AcpSessionUpdateState::close_active_assistant_segment);
        core.assistant_updates_open.store(true, Ordering::SeqCst);
        let mut request = Map::new();
        request.insert("sessionId".to_owned(), Value::String(started.session_id));
        if let Value::Object(members) = payload {
            request.extend(members);
        }
        let request = Value::Object(request);
        let queued = AcpDeferred::new();
        let at_last = QueuedAtLast(queued.clone());
        let state = self.clone();
        let fiber = AcpPromptFiber::fork_in(&self.runtime_scope, async move {
            let agent = state.connection.acp.agent();
            let payload = request.clone();
            let call = async move {
                let call = agent.start_prompt(payload).await?;
                drop(at_last);
                call.wait().await
            };
            state
                .run_logged_request("session/prompt", &request, call)
                .await
        });
        let prompt = AcpActivePrompt {
            fiber,
            completed: AcpDeferred::new(),
            queued,
        };
        *lock(&core.active_prompt) = Some(prompt.clone());
        if let Some(dispatched) = dispatched {
            dispatched.succeed(());
        }
        Ok(RunningPrompt {
            state: self.clone(),
            prompt,
            permit: Some(permit),
            finished: false,
        })
    }

    /// `prompt`. `payload` is a `PromptRequest` without `sessionId`.
    pub async fn prompt(
        &self,
        payload: Value,
        options: AcpPromptOptions,
    ) -> Result<Value, AcpError> {
        let permit = self.core.prompt_serialization_permit.take().await;
        let mut running = self
            .dispatch_prompt(payload, options.dispatched.as_ref(), permit)
            .await?;
        let fiber = running.prompt.fiber.clone();
        let released = async {
            match &options.released {
                Some(released) => released.wait().await,
                None => std::future::pending().await,
            }
        };
        let exit = tokio::select! {
            biased;
            exit = fiber.exit() => exit,
            () = released => {
                running.finish();
                return self.joined_prompt(fiber.exit().await);
            }
        };
        if exit.is_none() && self.core.waits_for_prompt() {
            self.stop_prompt(&running.prompt).await;
        }
        let answer = self.joined_prompt(exit);
        if answer.is_ok() {
            self.core
                .project(AcpSessionUpdateState::close_active_assistant_segment);
        }
        running.finish();
        answer
    }

    /// `cancel`. A cancel that waits for its prompt holds the dispatch permit, so a next prompt
    /// cannot reach the agent ahead of it and take the cancel meant for the prompt before.
    pub async fn cancel(&self) -> Result<(), AcpError> {
        let waits = self.core.waits_for_prompt()
            || self.core.options.interrupt_prompt_on_cancel == Some(false);
        let _dispatch = if waits {
            Some(self.core.prompt_dispatch_permit.take().await)
        } else {
            None
        };
        self.cancel_active_prompt().await
    }

    async fn cancel_active_prompt(&self) -> Result<(), AcpError> {
        let options = &self.core.options;
        let agent = self.connection.acp.agent();
        let started = self.core.get_started_state()?;
        let active = lock(&self.core.active_prompt).clone();
        let mut payload = json!({ "sessionId": started.session_id });
        if let Some(meta) = &options.cancel_meta {
            payload["_meta"] = meta.clone();
        }
        let cancel_timeout = options.cancel_timeout.unwrap_or(DEFAULT_CANCEL_TIMEOUT);
        // An agent drops a cancel that reaches it before the prompt it targets, so the cancel
        // waits until the prompt is queued, for at most the cancel timeout.
        let prompt_queued = async {
            if let Some(active) = &active {
                let _ = timeout(cancel_timeout, await_prompt_queued(active)).await;
            }
        };
        if !self.core.waits_for_prompt() {
            if options.interrupt_prompt_on_cancel == Some(false) {
                prompt_queued.await;
                return agent.cancel(payload).await;
            }
            if let Some(active) = &active {
                active.fiber.interrupt().await;
            }
            // Write cancel before a replacement prompt can reach the agent.
            let _ = agent.cancel(payload).await;
            return Ok(());
        }

        prompt_queued.await;
        agent.cancel(payload).await?;
        let Some(active) = &active else {
            return Ok(());
        };
        let completed = timeout(cancel_timeout, async {
            let exit = active.fiber.exit().await;
            active.completed.wait().await;
            if self.core.termination_error().is_none() {
                self.core.drain_events().await;
            }
            exit
        })
        .await;
        let Ok(exit) = completed else {
            let error = AcpError::transport_operation(
                Some("call-rpc"),
                Some("session/cancel"),
                Some("The ACP agent did not finish cancellation. Its process was stopped."),
                None,
                "",
            );
            self.retire_runtime(error.clone()).await;
            return Err(error);
        };
        self.joined_prompt(exit).map(drop)
    }

    /// `terminateProcessGroup`. A shared process outlives this session, so the session cannot
    /// stop its process group.
    pub fn terminate_process_group(
        &self,
    ) -> Option<BoxFuture<'static, Result<(), AcpProcessGroupTerminationError>>> {
        if self.core.options.own_detached_process_group != Some(true)
            || self.connection.shared_process_key.is_some()
        {
            return None;
        }
        let process = Arc::clone(&self.connection.process);
        Some(Box::pin(
            async move { process.terminate_process_group().await },
        ))
    }
}

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod tests;
