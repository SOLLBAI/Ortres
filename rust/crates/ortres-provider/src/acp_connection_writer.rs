#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! The outgoing half of `packages/effect-acp/src/protocol.ts`, and the exit reason of
//! `packages/effect-acp/src/_internal/stdio.ts`.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::panic::AssertUnwindSafe;
use std::process::ExitStatus;
use std::sync::Arc;

use futures::FutureExt;
use serde_json::{Value, json};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot, watch};

use crate::acp_connection::{
    AcpConnection, AcpRpcError, AcpRpcId, Shared, Termination, interrupted_error, lock, stopped,
};
use crate::claude_session::exit_signal_name;
use crate::provider_acp::server_adapter::{AcpOutgoingResponseFailure, AcpProtocolLogEvent};
use crate::server_acp_session_router::{AcpError, AcpRequestContext};

type Acknowledgement = oneshot::Sender<Result<(), AcpError>>;

/// One item of the output queue.
pub(crate) enum Write {
    Frame {
        payload: String,
        acknowledgement: Option<Acknowledgement>,
    },
    End,
}

struct Batch {
    size: usize,
    responses: Vec<Value>,
}

/// The batches the agent sent that still wait for answers: they are answered in one line.
#[derive(Default)]
pub(crate) struct Batches {
    by_request: HashMap<String, u64>,
    open: HashMap<u64, Batch>,
    next: u64,
}

impl Batches {
    pub(crate) fn open(&mut self, request_ids: impl Iterator<Item = String>) {
        let batch = self.next;
        let mut size = 0;
        for id in request_ids {
            if self.by_request.insert(id, batch) != Some(batch) {
                size += 1;
            }
        }
        if size > 0 {
            self.next += 1;
            self.open.insert(
                batch,
                Batch {
                    size,
                    responses: Vec::with_capacity(size),
                },
            );
        }
    }

    /// The line to write for this answer; `None` while its batch is incomplete.
    fn answer(&mut self, request_id: &str, response: Value) -> Option<Value> {
        let Some(number) = self.by_request.remove(request_id) else {
            return Some(response);
        };
        let Some(batch) = self.open.get_mut(&number) else {
            return Some(response);
        };
        batch.responses.push(response);
        if batch.responses.len() < batch.size {
            return None;
        }
        self.open
            .remove(&number)
            .map(|batch| Value::Array(batch.responses))
    }
}

impl AcpConnection {
    /// `serverProtocol.send` with an answer: returns after the answer is written. Both outcomes
    /// also go to `on_outgoing_response` and `on_outgoing_response_failure`.
    pub async fn answer(
        &self,
        id: &AcpRpcId,
        response: Result<Value, AcpRpcError>,
    ) -> Result<(), AcpError> {
        let sent = self.shared.send_response(id, response).await;
        if let Err(error) = &sent
            && let Some(on_failure) = &self.shared.options.on_outgoing_response_failure
        {
            on_failure(AcpOutgoingResponseFailure {
                request_id: id.identity(),
                error: error.clone(),
            })
            .await;
        }
        sent
    }
}

impl Shared {
    pub(crate) async fn log_protocol(
        &self,
        direction: &'static str,
        stage: &'static str,
        payload: impl FnOnce() -> Value,
    ) {
        let logging = &self.options.protocol_logging;
        let enabled = if direction == "incoming" {
            logging.log_incoming
        } else {
            logging.log_outgoing
        };
        if enabled != Some(true) {
            return;
        }
        // Without a logger Node writes these at debug level, which is off.
        if let Some(logger) = &logging.logger {
            logger(AcpProtocolLogEvent {
                direction,
                stage,
                payload: payload(),
            })
            .await;
        }
    }

    pub(crate) async fn send_request(
        &self,
        id: u64,
        method: &str,
        params: Value,
    ) -> Result<(), AcpError> {
        self.ensure_active().await?;
        self.log_protocol("outgoing", "decoded", || {
            json!({ "_tag": "Request", "id": id, "tag": method, "payload": params, "headers": [] })
        })
        .await;
        let frame = json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": id });
        self.offer(&frame, None, "message").await
    }

    pub(crate) async fn send_notification(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(), AcpError> {
        self.ensure_active().await?;
        self.log_protocol(
            "outgoing",
            "decoded",
            || json!({ "_tag": "Notification", "tag": method, "payload": params }),
        )
        .await;
        // Agents drop a notification that carries an `id`.
        let frame = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        self.offer(&frame, None, "notification").await
    }

    pub(crate) async fn send_response(
        &self,
        id: &AcpRpcId,
        response: Result<Value, AcpRpcError>,
    ) -> Result<(), AcpError> {
        self.ensure_active().await?;
        self.log_protocol("outgoing", "decoded", || {
            let exit = match &response {
                Ok(value) => json!({ "_tag": "Success", "value": value }),
                Err(error) => {
                    json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": error }] })
                }
            };
            json!({ "_tag": "Exit", "requestId": id, "exit": exit })
        })
        .await;
        let frame = match response {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        };
        let request_id = id.identity();
        let Some(frame) = lock(&self.state).batches.answer(&request_id, frame) else {
            return Ok(());
        };
        let (acknowledgement, written) = oneshot::channel();
        self.offer(&frame, Some(acknowledgement), "message").await?;
        match written.await {
            Ok(written) => written?,
            Err(_) => return Err(self.closed_error().await),
        }
        if let Some(on_response) = &self.options.on_outgoing_response {
            on_response(request_id).await;
        }
        Ok(())
    }

    async fn offer(
        &self,
        frame: &Value,
        acknowledgement: Option<Acknowledgement>,
        noun: &str,
    ) -> Result<(), AcpError> {
        let payload = format!("{frame}\n");
        self.log_protocol("outgoing", "raw", || Value::String(payload.clone()))
            .await;
        // The check and the queueing share the lock, so nothing is queued behind a closed writer.
        {
            let state = lock(&self.state);
            if let Some(error) = &state.writer_error
                && !state.terminating
            {
                return Err(error.clone());
            }
            if !state.terminating {
                let queued = !state.output_ended
                    && self
                        .outgoing
                        .send(Write::Frame {
                            payload,
                            acknowledgement,
                        })
                        .is_ok();
                return if queued {
                    Ok(())
                } else {
                    Err(AcpError::transport(
                        &format!("The ACP output queue was closed before accepting a {noun}"),
                        "Output queue closed",
                    ))
                };
            }
        }
        Err(self.closed_error().await)
    }

    pub(crate) fn end_output(&self) {
        let mut state = lock(&self.state);
        if !state.output_ended {
            state.output_ended = true;
            let _ = self.outgoing.send(Write::End);
        }
    }

    pub(crate) async fn handle_ext_request(
        &self,
        id: AcpRpcId,
        method: String,
        params: Value,
    ) -> Result<(), AcpError> {
        let response = match &self.options.on_ext_request {
            None => Err(AcpError::method_not_found(&method)),
            Some(on_ext_request) => {
                let context = AcpRequestContext {
                    request_id: id.identity(),
                    method: method.clone(),
                };
                let name = method.clone();
                let handled =
                    AssertUnwindSafe(async { on_ext_request(name, params, context).await })
                        .catch_unwind()
                        .await;
                match handled {
                    Ok(response) => response
                        .map_err(|error| AcpError::from_extension_handler_error(error, &method)),
                    Err(_) => {
                        self.log_warning(
                            &format!("ACP extension request handler failed for '{method}'"),
                            json!({}),
                        );
                        Err(AcpError::from_extension_handler_error(
                            AcpError::transport("The handler panicked", "panic"),
                            &method,
                        ))
                    }
                }
            }
        };
        self.send_response(&id, response.map_err(|error| error.to_protocol_error()))
            .await
    }
}

async fn write_frames(
    output: &mut (impl AsyncWrite + Unpin),
    writes: &mut mpsc::UnboundedReceiver<Write>,
    current: &mut Option<Acknowledgement>,
) -> io::Result<()> {
    while let Some(write) = writes.recv().await {
        let Write::Frame {
            payload,
            acknowledgement,
        } = write
        else {
            break;
        };
        *current = acknowledgement;
        output.write_all(payload.as_bytes()).await?;
        output.flush().await?;
        if let Some(acknowledgement) = current.take() {
            let _ = acknowledgement.send(Ok(()));
        }
    }
    Ok(())
}

pub(crate) async fn run_writer(
    shared: Arc<Shared>,
    mut output: impl AsyncWrite + Unpin,
    mut writes: mpsc::UnboundedReceiver<Write>,
    stopping: watch::Receiver<bool>,
) {
    let mut current = None;
    let written = tokio::select! {
        () = stopped(stopping.clone()) => None,
        written = write_frames(&mut output, &mut writes, &mut current) => Some(written),
    };
    let error = match &written {
        Some(Ok(())) => {
            let _ = output.shutdown().await;
            return;
        }
        Some(Err(error)) => {
            AcpError::transport("Failed to write an outgoing ACP message", error.to_string())
        }
        None => interrupted_error(),
    };
    lock(&shared.state).writer_error = Some(error.clone());
    writes.close();
    if let Some(acknowledgement) = current.take() {
        let _ = acknowledgement.send(Err(error.clone()));
    }
    while let Ok(write) = writes.try_recv() {
        if let Write::Frame {
            acknowledgement: Some(acknowledgement),
            ..
        } = write
        {
            let _ = acknowledgement.send(Err(error.clone()));
        }
    }
    if written.is_none() {
        shared.interrupt();
        return;
    }
    tokio::select! {
        () = stopped(stopping) => shared.interrupt(),
        () = shared.terminate(Termination::WriteFailed(error)) => {}
    }
}

/// How the agent process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpProcessExit {
    pub code: Option<i64>,
    pub signal: Option<String>,
}

impl From<ExitStatus> for AcpProcessExit {
    fn from(status: ExitStatus) -> Self {
        #[cfg(windows)]
        // Node reads a Windows exit code as unsigned.
        let code = status.code().map(|code| i64::from(code as u32));
        #[cfg(not(windows))]
        let code = status.code().map(i64::from);
        Self {
            code,
            signal: exit_signal_name(status),
        }
    }
}

/// `makeTerminationError`.
pub async fn make_termination_error(
    pid: Option<i64>,
    exit: impl Future<Output = io::Result<AcpProcessExit>>,
) -> AcpError {
    match exit.await {
        Ok(exit) => AcpError::process_exited(exit.code, exit.signal, pid, None),
        Err(error) => AcpError::transport_operation(
            Some("read-process-exit-status"),
            None,
            None,
            pid,
            error.to_string(),
        ),
    }
}

#[cfg(test)]
#[path = "acp_connection_writer_tests.rs"]
mod tests;
