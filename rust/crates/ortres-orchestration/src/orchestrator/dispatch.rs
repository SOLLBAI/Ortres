//! `dispatchWithReceipt`: the locks a command takes, outermost first.
//!
//! 1. `awaitLatestRunCapture` of a fork's or merge's source, outside every lock.
//! 2. The message intake of the thread.
//! 3. The deletion lock.
//! 4. The delegating parent, or the source of a fork.
//! 5. The command's own thread.
//! 6. Its live side chats.

use super::command_fields::refuse_undeclared_fields;
use super::prelude::*;

impl Orchestrator {
    /// `threadDispatch.withLock`.
    pub(crate) async fn with_thread_lock<T>(
        &self,
        thread_id: &str,
        effect: impl Future<Output = T>,
    ) -> T {
        self.services
            .thread_dispatch
            .with_lock(thread_id.to_owned(), effect)
            .await
    }

    /// `withSubagentParentLock`. Follow-up intake and Stop serialize on the parent before taking
    /// the child lock.
    async fn with_subagent_parent_lock<T>(
        &self,
        thread_id: &str,
        dispatch: impl Future<Output = Dispatched<T>>,
    ) -> Dispatched<T> {
        let parent_thread_id = self
            .app_owned_subagent_parent_thread_id(thread_id)
            .await
            .map_err(projection_error(thread_id))?;
        match parent_thread_id {
            None => dispatch.await,
            Some(parent_thread_id) => self.with_thread_lock(&parent_thread_id, dispatch).await,
        }
    }

    /// `dispatchWithReceipt`: the `dispatch` of the service.
    pub(crate) fn dispatch_with_receipt<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Dispatched<OrchestratorV2DispatchResult>> {
        Box::pin(async move {
            refuse_undeclared_fields(command)?;
            let kind = command_type(command);
            // The latest stable run is the one with a checkpoint. Wait for a just-completed run's
            // capture, outside the locks its commit takes, so a fork right after a turn starts from
            // that turn.
            if matches!(kind, "thread.fork" | "thread.merge_back")
                && text(&command["sourcePoint"], "type") == Some("latest_stable")
            {
                self.await_latest_run_capture(required(command, "sourceThreadId"))
                    .await;
            }
            if matches!(
                kind,
                "thread.delete" | "thread.archive" | "thread.unarchive"
            ) {
                let cascade = self.dispatch_cascade(command);
                return if kind == "thread.delete" {
                    self.services
                        .thread_dispatch
                        .with_deletion_lock(cascade)
                        .await
                } else {
                    cascade.await
                };
            }
            let dispatch = self.with_thread_lock(
                thread_id(command),
                self.dispatch_with_receipt_effect(command, &[], None),
            );
            if kind == "thread.fork" && command["sourceThreadId"] != command["targetThreadId"] {
                return if self.skips_source_lock(command).await? {
                    dispatch.await
                } else {
                    self.with_thread_lock(required(command, "sourceThreadId"), dispatch)
                        .await
                };
            }
            // Taken before the lineage read, so a message whose read yields keeps its place ahead
            // of later messages to the same thread.
            let continuation = (kind == "thread.metadata.update")
                .then(|| metadata_update_continuation(command))
                .flatten();
            let message = continuation
                .as_ref()
                .or((kind == "message.dispatch").then_some(command));
            if let Some(message) = message {
                let thread_id = required(message, "threadId");
                let intake = async {
                    if may_start_subagent_followup(message) {
                        self.with_subagent_parent_lock(thread_id, dispatch).await
                    } else {
                        dispatch.await
                    }
                };
                return self
                    .message_intake
                    .with_lock(thread_id.to_owned(), intake)
                    .await;
            }
            // Answering a message-mode question can also start a follow-up.
            if kind == "runtime-request.respond" {
                self.with_subagent_parent_lock(required(command, "threadId"), dispatch)
                    .await
            } else {
                dispatch.await
            }
        })
    }

    /// A fork holds its source's lock, so a source deletion and its fork never interleave. A
    /// parent's lock comes before its side chats' locks. A side chat fork from a side chat or a fork
    /// onto an existing thread would invert that order; dispatch rejects both, so they skip it.
    async fn skips_source_lock(&self, command: &Value) -> Dispatched<bool> {
        let source = self
            .find_thread(required(command, "sourceThreadId"))
            .await?;
        let target = self
            .find_thread(required(command, "targetThreadId"))
            .await?;
        Ok(target.is_some()
            || source.is_none_or(|source| {
                command["sideChat"] == true && source["lineage"]["sideChat"] == true
            }))
    }

    /// A delete, archive or unarchive, under the locks of the thread and its live side chats.
    async fn dispatch_cascade(&self, command: &Value) -> Dispatched<OrchestratorV2DispatchResult> {
        let thread_id = required(command, "threadId");
        let cascade = async {
            let side_chat_ids = self.live_side_chat_ids(thread_id).await?;
            let mut locked = self.dispatch_with_receipt_effect(command, &side_chat_ids, None);
            for side_chat_id in &side_chat_ids {
                locked = Box::pin(self.with_thread_lock(side_chat_id, locked));
            }
            locked.await
        };
        self.with_thread_lock(thread_id, cascade).await
    }
}

#[cfg(test)]
mod tests;
