#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! `spawnAcpConnection` of `packages/provider-acp/src/server/AcpSessionRuntime.ts` from the pipes
//! on, with the state types beside it: the agent process joined to its ACP client.

use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::task::AbortHandle;

use crate::acp_client_handlers::AcpConnectionClient;
use crate::acp_connection::{AcpConnectionOptions, read_stdout};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use crate::provider_acp::server_adapter::acp_session_scope::AcpScope;
use crate::provider_acp::server_adapter::node_status::AcpDeferred;
use crate::provider_acp::server_adapter::{
    AcpCallback, AcpIncomingRequest, AcpOutgoingResponseFailure,
};
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::AcpSessionRuntimeStartResult;
use crate::server_acp_session_router::{AcpError, AcpRoutedSession};
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;
use crate::server_acp_session_runtime::spawn::{
    AcpProcessHost, AcpSpawnedProcess, AcpStderrFailureFn, spawn_acp_process,
};

/// `AcpStartState`.
#[derive(Clone, Default)]
pub enum AcpStartState {
    #[default]
    NotStarted,
    Starting(AcpDeferred<Result<AcpSessionRuntimeStartResult, AcpError>>),
    Started(AcpSessionRuntimeStartResult),
}

/// `AcpInitializeState`; the result is an `InitializeResponse`.
#[derive(Clone, Default)]
pub enum AcpInitializeState {
    #[default]
    NotStarted,
    Starting(AcpDeferred<Result<Value, AcpError>>),
    Started(Value),
}

/// The sessions of one shared process hold the same one.
pub type AcpInitializeStateRef = Arc<Mutex<AcpInitializeState>>;

/// How a call ended; `None` when it was interrupted.
pub type AcpExit<T> = Option<Result<T, AcpError>>;

/// The `Fiber` of an ACP call. Dropping it does not end the call.
#[derive(Clone)]
pub struct AcpFiber<T: Clone> {
    abort: AbortHandle,
    exit: AcpDeferred<AcpExit<T>>,
}

pub type AcpPromptFiber = AcpFiber<Value>;

/// Reports an interrupt, which drops the call.
struct FiberEnd<T: Clone>(AcpDeferred<AcpExit<T>>);

impl<T: Clone> Drop for FiberEnd<T> {
    fn drop(&mut self) {
        self.0.succeed(None);
    }
}

impl<T: Clone + Send + Sync + 'static> AcpFiber<T> {
    fn run(
        call: impl Future<Output = Result<T, AcpError>> + Send + 'static,
        spawn: impl FnOnce(BoxFuture<'static, ()>) -> AbortHandle,
    ) -> Self {
        let exit = AcpDeferred::new();
        let end = FiberEnd(exit.clone());
        let abort = spawn(Box::pin(async move {
            let response = call.await;
            end.0.succeed(Some(response));
        }));
        Self { abort, exit }
    }

    pub fn fork(call: impl Future<Output = Result<T, AcpError>> + Send + 'static) -> Self {
        Self::run(call, |task| tokio::spawn(task).abort_handle())
    }

    /// `Effect.forkIn(scope)`: closing the scope interrupts the call.
    pub fn fork_in(
        scope: &AcpScope,
        call: impl Future<Output = Result<T, AcpError>> + Send + 'static,
    ) -> Self {
        Self::run(call, |task| scope.fork_in(task).abort_handle())
    }

    /// Whether both are the same fiber, as `===` tells in TypeScript.
    pub fn same_as(&self, other: &Self) -> bool {
        self.abort.id() == other.abort.id()
    }

    /// `Fiber.await`.
    pub async fn exit(&self) -> AcpExit<T> {
        self.exit.wait().await
    }

    /// `Fiber.interrupt`: returns once the call has ended.
    pub async fn interrupt(&self) {
        self.abort.abort();
        self.exit.wait().await;
    }
}

/// `AcpActivePrompt`.
#[derive(Clone)]
pub struct AcpActivePrompt {
    pub fiber: AcpPromptFiber,
    pub completed: AcpDeferred,
    /// Settles once the prompt is queued to the agent, or its call has ended without that.
    pub queued: AcpDeferred,
}

/// `awaitPromptQueued`. A call stopped before it began never settles `queued`, so its end counts
/// too.
pub async fn await_prompt_queued(prompt: &AcpActivePrompt) {
    tokio::select! {
        () = prompt.queued.wait() => {}
        _ = prompt.fiber.exit() => {}
    }
}

/// What the runtime asks of the agent process after the start.
pub trait AcpAgentProcess: Send + Sync {
    /// `enrichProcessExitWithStderr`.
    fn enrich_exit_error(&self, error: AcpError) -> BoxFuture<'_, AcpError>;
    /// `connection.kill`: stops the agent alone, which ends the connection.
    fn kill(&self) -> BoxFuture<'_, ()>;
    /// `terminateProcessGroup`.
    fn terminate_process_group(&self)
    -> BoxFuture<'_, Result<(), AcpProcessGroupTerminationError>>;
}

impl AcpAgentProcess for AcpSpawnedProcess {
    fn enrich_exit_error(&self, error: AcpError) -> BoxFuture<'_, AcpError> {
        AcpSpawnedProcess::enrich_exit_error(self, error).boxed()
    }

    fn kill(&self) -> BoxFuture<'_, ()> {
        AcpSpawnedProcess::kill(self).boxed()
    }

    fn terminate_process_group(
        &self,
    ) -> BoxFuture<'_, Result<(), AcpProcessGroupTerminationError>> {
        AcpSpawnedProcess::terminate_process_group(self).boxed()
    }
}

/// `AcpConnection` of the runtime. Clones share the process; its scope stops it.
#[derive(Clone)]
pub struct AcpRuntimeConnection {
    pub acp: Arc<AcpConnectionClient>,
    pub process: Arc<dyn AcpAgentProcess>,
    /// Settles when the stderr handler refused what the agent wrote.
    pub stderr_failure: AcpDeferred<AcpError>,
    /// Present on a pooled connection: routes agent traffic to this session.
    pub route: Option<Arc<AcpRoutedSession>>,
    pub shared_process_key: Option<String>,
    pub initialize_state: Option<AcpInitializeStateRef>,
}

/// `AcpConnectionHooks`.
pub struct AcpConnectionHooks {
    /// Owns the process: closing it stops the agent, and the agent exiting closes it. It must be
    /// closed when the connection is no longer used.
    pub scope: AcpScope,
    pub on_stderr_failure: AcpStderrFailureFn,
    /// Called once, and not for a close on purpose.
    pub on_termination: AcpCallback<AcpError>,
    pub on_incoming_request: Option<AcpCallback<AcpIncomingRequest>>,
    pub on_outgoing_response_failure: Option<AcpCallback<AcpOutgoingResponseFailure>>,
    pub on_outgoing_response: Option<AcpCallback<String>>,
}

/// `Effect.ensuring(Scope.close(scope).pipe(Effect.forkDetach))`.
pub(crate) struct CloseDetached(pub(crate) AcpScope);

impl Drop for CloseDetached {
    fn drop(&mut self) {
        if let Ok(runtime) = Handle::try_current() {
            let scope = self.0.clone();
            runtime.spawn(async move { scope.close().await });
        }
    }
}

/// `spawnAcpConnection`: spawns the agent and opens its ACP connection.
pub async fn spawn_acp_connection(
    options: &AcpSessionRuntimeOptions,
    host: &AcpProcessHost,
    hooks: AcpConnectionHooks,
) -> Result<AcpRuntimeConnection, AcpError> {
    let stderr_failure = AcpDeferred::new();
    let refused = stderr_failure.clone();
    let on_stderr_failure = hooks.on_stderr_failure;
    let mut process = spawn_acp_process(
        options,
        host,
        Arc::new(move |error| {
            let reported = on_stderr_failure(error.clone());
            let refused = refused.clone();
            Box::pin(async move {
                reported.await;
                refused.succeed(error);
            })
        }),
    )
    .await?;
    let (Some(stdin), Some(stdout)) = (process.stdin.take(), process.stdout.take()) else {
        process.close().await;
        return Err(AcpError::spawn(
            Some(&options.spawn.command),
            "the process has no stdin or stdout pipe",
        ));
    };
    let stdout = read_stdout(stdout);
    let stdout = match &options.transform_stdout {
        Some(transform) => transform(stdout),
        None => stdout,
    };

    let process = Arc::new(process);
    let exited = Arc::clone(&process);
    let ended = Arc::clone(&process);
    let scope = hooks.scope.clone();
    let on_termination = hooks.on_termination;
    let acp = Arc::new(AcpConnectionClient::make(
        stdout,
        stdin,
        AcpConnectionOptions {
            termination_error: Some(Arc::new(move || exited.termination_error().boxed())),
            protocol_logging: options.protocol_logging.clone().unwrap_or_default(),
            transform_session_update: options.transform_session_update.clone(),
            on_incoming_request: hooks.on_incoming_request,
            on_outgoing_response_failure: hooks.on_outgoing_response_failure,
            on_outgoing_response: hooks.on_outgoing_response,
            on_termination: Some(Arc::new(move |error| {
                let closing = CloseDetached(scope.clone());
                let process = Arc::clone(&ended);
                let on_termination = Arc::clone(&on_termination);
                Box::pin(async move {
                    let _closing = closing;
                    let error = process.enrich_exit_error(error).await;
                    on_termination(error).await;
                })
            })),
            ..AcpConnectionOptions::default()
        },
    ));

    let client = Arc::clone(&acp);
    let owned = Arc::clone(&process);
    hooks
        .scope
        .add_finalizer(async move {
            // The connection goes first, so the end of the process is not taken for a crash.
            client.close().await;
            owned.close().await;
        })
        .await;
    Ok(AcpRuntimeConnection {
        acp,
        process,
        stderr_failure,
        route: None,
        shared_process_key: None,
        initialize_state: None,
    })
}

#[cfg(test)]
#[path = "connection_tests.rs"]
mod tests;
