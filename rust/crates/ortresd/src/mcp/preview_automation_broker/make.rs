//! Port of `apps/server/src/mcp/PreviewAutomationBroker.ts` lines 365–737: connecting browser
//! hosts, routing a call to one of them and waiting for its answer.
#![allow(clippy::result_large_err)]

use std::pin::Pin;
use std::sync::{Arc, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::Stream;
use futures::future::FutureExt;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::{
    BrokerState, ClientConnection, EventQueue, HOST_RESPONSE_GRACE_MS, HostAssignment,
    PREVIEW_AUTOMATION_V1_OPERATIONS, PendingRequest, PreviewAutomationBroker,
    PreviewAutomationConnectOptions, PreviewAutomationError, PreviewAutomationErrorTag,
    PreviewAutomationHost, PreviewAutomationHostFocus, PreviewAutomationInvokeInput,
    PreviewAutomationRequest, PreviewAutomationRequestErrorContext, PreviewAutomationResponse,
    PreviewAutomationStreamEvent, SERVER_BROWSER_AUTOMATION_CLIENT_ID, Sleep,
    classify_response_error, host_assignment_key, read_result_tab_id, remove_connection_from_state,
    selector_diagnostics_from_input, supports_operation,
};
use crate::mcp::mcp_invocation_context::McpThreadInvocationScope;

type Answer = Result<Value, PreviewAutomationError>;

/// `make`.
pub fn make() -> Arc<PreviewAutomationBroker> {
    make_with_sleep(Arc::new(|duration| tokio::time::sleep(duration).boxed()))
}

/// `layer`.
pub fn layer() -> Arc<PreviewAutomationBroker> {
    make()
}

fn make_with_sleep(sleep: Sleep) -> Arc<PreviewAutomationBroker> {
    Arc::new(PreviewAutomationBroker {
        state: std::sync::Mutex::new(BrokerState::default()),
        sleep,
    })
}

fn close_requests(disconnected: Vec<PendingRequest>) {
    for PendingRequest {
        deferred, context, ..
    } in disconnected
    {
        // The caller may have stopped waiting.
        let _ = deferred.send(Err(PreviewAutomationError::new(
            PreviewAutomationErrorTag::PreviewAutomationClientDisconnectedError,
            &context,
        )));
    }
}

/// What a connected stream holds. Only the broker keeps its queue open, so the queue ends when the
/// broker drops the connection.
struct Connected {
    client_id: String,
    queue: mpsc::WeakUnboundedSender<PreviewAutomationStreamEvent>,
    events: mpsc::UnboundedReceiver<PreviewAutomationStreamEvent>,
}

/// The stream `connect` returns. The host is registered when it is first read and disconnected
/// when it is dropped.
pub struct PreviewAutomationStream {
    broker: Arc<PreviewAutomationBroker>,
    host: Option<(
        PreviewAutomationHost,
        Option<PreviewAutomationConnectOptions>,
    )>,
    connected: Option<Connected>,
}

impl Stream for PreviewAutomationStream {
    type Item = PreviewAutomationStreamEvent;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some((host, options)) = this.host.take() {
            this.connected = Some(this.broker.acquire_connection(host, options));
        }
        let Some(connected) = this.connected.as_mut() else {
            return Poll::Ready(None);
        };
        // A closed or replaced connection delivers nothing it still had queued.
        let current = connected.queue.upgrade().is_some_and(|queue| {
            this.broker
                .lock()
                .clients
                .get(&connected.client_id)
                .is_some_and(|client| client.queue.same_channel(&queue))
        });
        if !current {
            this.connected = None;
            return Poll::Ready(None);
        }
        connected.events.poll_recv(context)
    }
}

impl Drop for PreviewAutomationStream {
    fn drop(&mut self) {
        if let Some(connected) = self.connected.take()
            && let Some(queue) = connected.queue.upgrade()
        {
            self.broker.disconnect(&connected.client_id, &queue);
        }
    }
}

struct Route {
    connection: ClientConnection,
    context: PreviewAutomationRequestErrorContext,
    request_sequence: u64,
}

/// Removes the pending request when the call ends or is abandoned.
struct RemovePending<'a> {
    broker: &'a PreviewAutomationBroker,
    request_id: String,
}

impl Drop for RemovePending<'_> {
    fn drop(&mut self) {
        self.broker.lock().pending.remove(&self.request_id);
    }
}

impl PreviewAutomationBroker {
    fn lock(&self) -> MutexGuard<'_, BrokerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn disconnect(&self, client_id: &str, queue: &EventQueue) {
        let disconnected = {
            let mut state = self.lock();
            let current = state
                .clients
                .get(client_id)
                .is_some_and(|client| client.queue.same_channel(queue));
            if !current {
                return;
            }
            remove_connection_from_state(&mut state, client_id, queue)
        };
        close_requests(disconnected);
    }

    fn acquire_connection(
        &self,
        host: PreviewAutomationHost,
        options: Option<PreviewAutomationConnectOptions>,
    ) -> Connected {
        let client_id = host.client_id;
        let (queue, events) = mpsc::unbounded_channel();
        let connection_id = uuid::Uuid::new_v4().to_string();
        // The receiver is held right here, so this cannot fail.
        let _ = queue.send(PreviewAutomationStreamEvent::Connected {
            connection_id: connection_id.clone(),
        });
        let connected = Connected {
            client_id: client_id.clone(),
            queue: queue.downgrade(),
            events,
        };
        let disconnected = {
            let mut state = self.lock();
            let previous = state
                .clients
                .get(&client_id)
                .map(|previous| previous.queue.clone());
            let disconnected = previous.map_or_else(Vec::new, |previous| {
                remove_connection_from_state(&mut state, &client_id, &previous)
            });
            state.focus_sequence += 1;
            let connection = ClientConnection {
                client_id: client_id.clone(),
                connection_id,
                environment_id: host.environment_id,
                supported_operations: host.supported_operations.map_or_else(
                    || PREVIEW_AUTOMATION_V1_OPERATIONS.into(),
                    |operations| operations.into_iter().collect(),
                ),
                focused: false,
                preferred: options.and_then(|options| options.preferred) == Some(true),
                live_tabs: Vec::new(),
                focus_order: state.focus_sequence,
                queue,
            };
            state.clients.insert(client_id, connection);
            disconnected
        };
        close_requests(disconnected);
        connected
    }

    pub fn connect(
        self: &Arc<Self>,
        host: PreviewAutomationHost,
        options: Option<PreviewAutomationConnectOptions>,
    ) -> PreviewAutomationStream {
        PreviewAutomationStream {
            broker: Arc::clone(self),
            host: Some((host, options)),
            connected: None,
        }
    }

    pub fn focus_host(&self, host: PreviewAutomationHostFocus) {
        let mut state = self.lock();
        let focus_sequence = state.focus_sequence + u64::from(host.focused);
        let Some(current) = state.clients.get_mut(&host.client_id) else {
            return;
        };
        if current.environment_id != host.environment_id
            || current.connection_id != host.connection_id
        {
            return;
        }
        current.focused = host.focused;
        if let Some(live_tabs) = host.live_tabs {
            current.live_tabs = live_tabs;
        }
        if host.focused {
            current.focus_order = focus_sequence;
        }
        state.focus_sequence = focus_sequence;
    }

    pub fn respond(&self, response: PreviewAutomationResponse) {
        let pending = {
            let mut state = self.lock();
            let from_owner = state
                .pending
                .get(&response.request_id)
                .is_some_and(|entry| {
                    entry.context.client_id == response.client_id
                        && entry.context.connection_id == response.connection_id
                });
            if !from_owner {
                return;
            }
            state.pending.remove(&response.request_id)
        };
        let Some(PendingRequest {
            deferred, context, ..
        }) = pending
        else {
            return;
        };
        let answer = if response.ok {
            Ok(response.result.unwrap_or(Value::Null))
        } else {
            Err(match &response.error {
                Some(error) => classify_response_error(&context, error),
                None => PreviewAutomationError::new(
                    PreviewAutomationErrorTag::PreviewAutomationMalformedResponseError,
                    &context,
                ),
            })
        };
        // The caller may have stopped waiting.
        let _ = deferred.send(answer);
    }

    /// Picks the host for a call, leases it to the caller and records the pending request.
    fn route(
        &self,
        input: &PreviewAutomationInvokeInput<'_>,
        deferred: oneshot::Sender<Answer>,
    ) -> Option<Route> {
        let scope = input.scope;
        let environment_id = &scope.scope.environment_id;
        let thread_id = &scope.thread.thread_id;
        let tab_id = input.tab_id.as_deref();
        let mut state = self.lock();
        let state = &mut *state;
        let clients = &state.clients;
        state.assignments.retain(|_, assignment| {
            clients.get(&assignment.client_id).is_some_and(|client| {
                client.connection_id == assignment.connection_id
                    && client.queue.same_channel(&assignment.queue)
            })
        });
        let assignment_key = host_assignment_key(scope);
        let assigned = state.assignments.get(&assignment_key).cloned();
        let assigned_connection = assigned
            .as_ref()
            .and_then(|assigned| clients.get(&assigned.client_id));
        let live_assignment =
            assigned_connection.filter(|client| client.environment_id == *environment_id);
        // Pin interactions to one desktop runtime so cookie/DOM state cannot jump between hosts.
        let owns_target_tab = |host: &ClientConnection, visible_only: bool| {
            host.live_tabs.iter().any(|tab| {
                tab.thread_id == *thread_id
                    && (!visible_only || tab.visible == Some(true))
                    && tab_id.is_none_or(|tab_id| tab.tab_id == tab_id)
            })
        };
        let connection = match live_assignment {
            Some(client) => {
                Some(client).filter(|client| supports_operation(client, input.operation))
            }
            None => clients
                .values()
                .filter(|host| {
                    host.environment_id == *environment_id
                        && supports_operation(host, input.operation)
                })
                .max_by_key(|host| {
                    (
                        tab_id.is_some() && owns_target_tab(host, false),
                        host.preferred,
                        owns_target_tab(host, true),
                        owns_target_tab(host, false),
                        host.focused,
                        host.focus_order,
                    )
                }),
        }
        .cloned();
        let Some(connection) = connection else {
            if live_assignment.is_none() {
                state.assignments.remove(&assignment_key);
            }
            return None;
        };
        // First open may install Chromium for ten minutes; keep it alive without replaying effects.
        let timeout_ms = input.timeout_ms.unwrap_or(
            if input.operation == super::PreviewAutomationOperation::Open && connection.preferred {
                660_000
            } else {
                15_000
            },
        );
        let reused = assigned.filter(|assigned| {
            assigned.connection_id == connection.connection_id
                && assigned.queue.same_channel(&connection.queue)
        });
        let assigned_tab = reused.as_ref().and_then(|assigned| assigned.tab_id.clone());
        state.assignments.insert(
            assignment_key,
            HostAssignment {
                client_id: connection.client_id.clone(),
                connection_id: connection.connection_id.clone(),
                queue: connection.queue.clone(),
                tab_id: assigned_tab.clone(),
                tab_sequence: reused.and_then(|assigned| assigned.tab_sequence),
            },
        );
        let request_sequence = state.request_sequence;
        state.request_sequence += 1;
        let request_id = format!("preview-{request_sequence}");
        let context = PreviewAutomationRequestErrorContext {
            operation: input.operation,
            environment_id: environment_id.clone(),
            thread_id: thread_id.clone(),
            provider_session_id: scope.thread.provider_session_id.clone(),
            provider_instance_id: scope.thread.provider_instance_id.clone(),
            client_id: connection.client_id.clone(),
            connection_id: connection.connection_id.clone(),
            request_id: request_id.clone(),
            tab_id: input.tab_id.clone().or(assigned_tab),
            timeout_ms,
            selector: selector_diagnostics_from_input(&input.input),
        };
        state.pending.insert(
            request_id,
            PendingRequest {
                queue: connection.queue.clone(),
                deferred,
                context: context.clone(),
            },
        );
        Some(Route {
            connection,
            context,
            request_sequence,
        })
    }

    /// Delivers the request and waits for the host's answer.
    async fn await_response(
        &self,
        input: &PreviewAutomationInvokeInput<'_>,
        route: &Route,
        mut deferred: oneshot::Receiver<Answer>,
    ) -> Answer {
        let Route {
            connection,
            context,
            ..
        } = route;
        let request = PreviewAutomationStreamEvent::Request {
            connection_id: connection.connection_id.clone(),
            request: PreviewAutomationRequest {
                request_id: context.request_id.clone(),
                thread_id: input.scope.thread.thread_id.clone(),
                tab_id: context.tab_id.clone(),
                tab_id_explicit: Some(input.tab_id.is_some()),
                agent_session_id: Some(host_assignment_key(input.scope)),
                operation: input.operation,
                input: input.input.clone(),
                timeout_ms: context.timeout_ms,
            },
        };
        let offered = {
            // Offer under the lock so it cannot race the queue's closure: routes can outlive an
            // eviction.
            let state = self.lock();
            state
                .clients
                .get(&connection.client_id)
                .is_some_and(|client| client.queue.same_channel(&connection.queue))
                && state.pending.contains_key(&context.request_id)
                && connection.queue.send(request).is_ok()
        };
        let closed = || {
            PreviewAutomationError::new(
                PreviewAutomationErrorTag::PreviewAutomationRequestQueueClosedError,
                context,
            )
        };
        if !offered {
            return deferred.try_recv().unwrap_or_else(|_| Err(closed()));
        }
        let background = input.update_current_tab == Some(false);
        // The browser timer starts on delivery; allow its timeout response before evicting the host.
        let grace = if background {
            0
        } else {
            HOST_RESPONSE_GRACE_MS
        };
        let deadline = (self.sleep)(Duration::from_millis(
            context.timeout_ms.saturating_add(grace),
        ));
        tokio::select! {
            biased;
            // The sender is only dropped unanswered along with the whole broker state.
            answer = &mut deferred => answer.unwrap_or_else(|_| Err(closed())),
            () = deadline => {
                // Never replay possibly applied actions; slow metadata reads must not evict the
                // host. The in-process server browser is shared by every thread and cannot hang
                // its stream.
                if !background && connection.client_id != SERVER_BROWSER_AUTOMATION_CLIENT_ID {
                    self.disconnect(&connection.client_id, &connection.queue);
                }
                Err(PreviewAutomationError::new(
                    PreviewAutomationErrorTag::PreviewAutomationTimeoutError,
                    context,
                ))
            }
        }
    }

    fn remember_current_tab(
        &self,
        assignment_key: &str,
        route: &Route,
        tab_id: Option<String>,
        replacing: Option<&str>,
    ) {
        let mut state = self.lock();
        let Some(assignment) = state.assignments.get_mut(assignment_key) else {
            return;
        };
        if assignment.connection_id != route.connection.connection_id
            || !assignment.queue.same_channel(&route.connection.queue)
            || assignment
                .tab_sequence
                .is_some_and(|sequence| sequence > route.request_sequence)
            || replacing.is_some_and(|replacing| assignment.tab_id.as_deref() != Some(replacing))
        {
            return;
        }
        assignment.tab_id = tab_id;
        assignment.tab_sequence = Some(route.request_sequence);
    }

    pub async fn invoke(
        &self,
        input: PreviewAutomationInvokeInput<'_>,
    ) -> Result<Value, PreviewAutomationError> {
        let (deferred, answered) = oneshot::channel();
        let scope: McpThreadInvocationScope<'_> = input.scope;
        let Some(route) = self.route(&input, deferred) else {
            return Err(PreviewAutomationError::unrouted(
                PreviewAutomationErrorTag::PreviewAutomationNoAvailableHostError,
                scope,
                input.operation,
            ));
        };
        if let Some(on_target_tab) = input.on_target_tab {
            on_target_tab(route.context.tab_id.as_deref());
        }
        let assignment_key = host_assignment_key(scope);
        let update_current_tab = input.update_current_tab != Some(false);
        let answer = {
            let _remove_pending = RemovePending {
                broker: self,
                request_id: route.context.request_id.clone(),
            };
            self.await_response(&input, &route, answered).await
        };
        let result = match answer {
            Ok(result) => result,
            Err(mut error) => {
                if error.tag == PreviewAutomationErrorTag::PreviewAutomationTabNotFoundError
                    && input.tab_id.is_none()
                    && let Some(stale) = error.tab_id.take()
                {
                    // The tab came from the assignment, so neither name it nor keep targeting it.
                    if update_current_tab {
                        self.remember_current_tab(&assignment_key, &route, None, Some(&stale));
                    }
                }
                return Err(error);
            }
        };
        if !update_current_tab {
            return Ok(result);
        }
        if input.operation == super::PreviewAutomationOperation::Close {
            // A closed tab never becomes current; closing the current one leaves none.
            if let Some(closed) = route.context.tab_id.as_deref() {
                self.remember_current_tab(&assignment_key, &route, None, Some(closed));
            }
            return Ok(result);
        }
        let result_tab_id = read_result_tab_id(&result).or_else(|| input.tab_id.clone().map(Some));
        if let Some(tab_id) = result_tab_id {
            self.remember_current_tab(&assignment_key, &route, tab_id, None);
        }
        Ok(result)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
