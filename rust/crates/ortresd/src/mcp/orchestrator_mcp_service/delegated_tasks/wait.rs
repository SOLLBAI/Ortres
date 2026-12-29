//! `waitForTask` and `awaitTask`.

use super::*;

const DEFAULT_WAIT_TIMEOUT_MS: f64 = 30_000.0;
const MAX_WAIT_TIMEOUT_MS: f64 = 45_000.0;

/// `waitForTask`: the first read that ends the wait. `None` when the streams end first.
async fn wait_for_task<T: TaskThreads>(
    threads: &T,
    scope: McpThreadInvocationScope<'_>,
    task_id: &str,
) -> Result<Option<Value>> {
    let stream_error = |error: String| {
        failure(
            "orchestration_error",
            format!("Unable to watch delegated task {task_id}: {error}"),
        )
    };
    let thread_id = scope.thread.thread_id.as_str();
    // One global cursor before both reads captures later events from either thread.
    let after = threads
        .event_sequence(thread_id)
        .await
        .map_err(stream_error)?;
    let initial = read_task(threads, scope, task_id, Read::acknowledging()).await?;
    if ends_task_wait(&initial) {
        return Ok(Some(initial));
    }
    let child = field(&initial, "childThreadId");
    let mut wakes = vec![(thread_id, "subagent.updated", false)];
    if let Some(child) = child {
        wakes.extend(
            [
                "run.updated",
                "subagent.updated",
                "provider-thread.updated",
                "runtime-request.updated",
            ]
            .map(|event_type| (child, event_type, true)),
        );
    }
    // One stream per event type, so transcript events never fill a buffer.
    let streams = wakes.into_iter().map(|(thread, event_type, of_child)| {
        let events = threads.events(StreamInput {
            thread_id: Some(thread.to_owned()),
            after_sequence: Some(after),
            event_type: Some(event_type.to_owned()),
            ..StreamInput::default()
        });
        let task_id = task_id.to_owned();
        events
            .filter(move |stored| {
                let keep = of_child
                    || stored.as_ref().map_or(true, |stored| {
                        stored["event"]["type"] != "subagent.updated"
                            || stored["event"]["payload"]["id"] == task_id.as_str()
                    });
                std::future::ready(keep)
            })
            .boxed()
    });
    let mut events = stream::select_all(streams);
    while let Some(event) = events.next().await {
        event.map_err(stream_error)?;
        let read = read_task(threads, scope, task_id, Read::acknowledging()).await?;
        if ends_task_wait(&read) {
            return Ok(Some(read));
        }
    }
    Ok(None)
}

/// The `upgradeWake` of `awaitTask`. A wait that is dropped still sends it.
pub(super) struct UpgradeWake<T: TaskThreads> {
    threads: T,
    task_id: String,
    command: Mutex<Option<Value>>,
}

impl<T: TaskThreads> UpgradeWake<T> {
    pub fn new(
        threads: &T,
        scope: McpThreadInvocationScope<'_>,
        task_id: &str,
        request_key: &str,
    ) -> Self {
        let command_id =
            stable_command_id(scope.scope, request_key, "delegate-task-wake-policy", None);
        let command = json!({
            "type": "delegated_task.wake-policy",
            "commandId": command_id,
            "parentThreadId": scope.thread.thread_id,
            "taskId": task_id,
            "completionWake": "always",
        });
        Self {
            threads: threads.clone(),
            task_id: task_id.to_owned(),
            command: Mutex::new(Some(command)),
        }
    }

    fn take(&self) -> Option<Value> {
        let mut command = self.command.lock().unwrap_or_else(PoisonError::into_inner);
        command.take()
    }

    fn send(&self) -> Option<tokio::task::JoinHandle<()>> {
        let command = self.take()?;
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let dispatched = self.threads.dispatch(command);
        let task_id = self.task_id.clone();
        Some(runtime.spawn(async move {
            if let Err(error) = dispatched.await {
                tracing::warn!(%task_id, %error, "orchestrator-mcp.delegate-task.wake-policy-failed");
            }
        }))
    }
}

impl<T: TaskThreads> Drop for UpgradeWake<T> {
    fn drop(&mut self) {
        self.send();
    }
}

/// `awaitTask`: blocks for `mode=wait`. A wait that ends without a terminal result, including an
/// interrupted tools/call, upgrades the wake so a later result still reaches the parent.
pub(super) async fn await_task<T: TaskThreads>(
    threads: &T,
    scope: McpThreadInvocationScope<'_>,
    wake: UpgradeWake<T>,
    requested_timeout_ms: Option<f64>,
) -> Result<Value> {
    let timeout_ms = requested_timeout_ms
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
        .clamp(1.0, MAX_WAIT_TIMEOUT_MS);
    let task_id = wake.task_id.clone();
    let timeout = Duration::from_secs_f64(timeout_ms / 1000.0);
    let waited = tokio::time::timeout(timeout, wait_for_task(threads, scope, &task_id)).await;
    let delivered = matches!(
        &waited,
        Ok(Ok(Some(answer))) if is_terminal_task_status(text_of(answer, "status"))
    );
    if delivered {
        wake.take();
    } else if let Some(sent) = wake.send() {
        // The send task only logs; a defect in it must not fail the wait.
        sent.await.ok();
    }
    let waited = match waited {
        Ok(waited) => waited?,
        Err(_elapsed) => None,
    };
    if delivered && let Some(answer) = waited {
        return Ok(answer);
    }
    let read = Read {
        wait_timed_out: waited.is_none(),
        acknowledge_terminal: true,
    };
    read_task(threads, scope, &task_id, read).await
}
