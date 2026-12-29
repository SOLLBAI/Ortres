//! `noname-acp` (`packages/provider-noname/src/bridge.ts`): the ACP agent on stdio that No Name
//! threads start. The turns are `provider_noname::server_bridge`; this is the connection under it,
//! as much of `packages/effect-acp/src/agent.ts` as that needs.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use ortres_provider::provider_noname::bridge::run_no_name_acp_bridge_cli;
use ortres_provider::provider_noname::server_bridge::{
    AcpAgent, AcpAgentClient, AcpAgentHandler, AcpRequestError,
};
use ortres_provider::provider_noname::server_status::MakeNoNameClient;
use serde_json::{Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncWrite, AsyncWriteExt as _, BufReader,
};
use tokio::sync::{mpsc, oneshot};

/// The first argument that selects this agent.
pub const ARGUMENT: &str = "noname-acp";

const CANCEL: &str = "session/cancel";

/// Some ACP libraries read a larger id as a negative number.
const FIRST_REQUEST_ID: u64 = 1 << 30;

type Answer = Result<Value, AcpRequestError>;

fn failure(code: i64, message: String) -> AcpRequestError {
    AcpRequestError {
        code,
        error_message: message,
        data: None,
    }
}

fn closed() -> AcpRequestError {
    failure(-32603, "The ACP connection is closed.".to_owned())
}

/// The side that started this agent.
struct Peer {
    lines: mpsc::UnboundedSender<String>,
    /// How many requests were sent, and those without an answer.
    asked: Mutex<(u64, HashMap<u64, oneshot::Sender<Answer>>)>,
}

impl Peer {
    fn asked(&self) -> MutexGuard<'_, (u64, HashMap<u64, oneshot::Sender<Answer>>)> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, message: &Value) -> Result<(), AcpRequestError> {
        let sent = self.lines.send(format!("{message}\n"));
        sent.map_err(|_| closed())
    }

    async fn ask(&self, method: &str, params: Value) -> Answer {
        let (answer, answered) = oneshot::channel();
        let id = {
            let mut asked = self.asked();
            let id = FIRST_REQUEST_ID + asked.0;
            asked.0 += 1;
            asked.1.insert(id, answer);
            id
        };
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        answered.await.unwrap_or_else(|_| Err(closed()))
    }

    fn settle(&self, message: &Value) {
        let id = message.get("id").and_then(Value::as_u64);
        let Some(answer) = id.and_then(|id| self.asked().1.remove(&id)) else {
            return;
        };
        let _ = answer.send(match message.get("error") {
            Some(error) => Err(AcpRequestError {
                code: error["code"].as_i64().unwrap_or(-32603),
                error_message: error["message"].as_str().unwrap_or_default().to_owned(),
                data: error.get("data").cloned(),
            }),
            None => Ok(message.get("result").cloned().unwrap_or_default()),
        });
    }
}

impl AcpAgentClient for Peer {
    fn session_update(&self, notification: Value) -> BoxFuture<'_, Result<(), AcpRequestError>> {
        let method = "session/update";
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": notification });
        ready(self.send(&message)).boxed()
    }

    fn request_permission(&self, request: Value) -> BoxFuture<'_, Answer> {
        self.ask("session/request_permission", request).boxed()
    }

    fn elicit(&self, request: Value) -> BoxFuture<'_, Answer> {
        self.ask("elicitation/create", request).boxed()
    }
}

struct StdioAgent {
    handlers: Mutex<HashMap<&'static str, AcpAgentHandler>>,
    peer: Arc<Peer>,
}

impl StdioAgent {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<String>) {
        let (lines, written) = mpsc::unbounded_channel();
        let peer = Arc::new(Peer {
            lines,
            asked: Mutex::default(),
        });
        let handlers = Mutex::default();
        (Arc::new(Self { handlers, peer }), written)
    }

    fn handlers(&self) -> MutexGuard<'_, HashMap<&'static str, AcpAgentHandler>> {
        self.handlers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn keep(&self, method: &'static str, handler: AcpAgentHandler) {
        self.handlers().insert(method, handler);
    }

    async fn receive(&self, message: Value) {
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            self.peer.settle(&message);
            return;
        };
        let handler = self.handlers().get(method).cloned();
        let params = message.get("params").cloned().unwrap_or_default();
        let Some(id) = message.get("id").cloned() else {
            // In place, so that a prompt that follows is not cancelled with the turn before it.
            if let Some(handler) = handler.filter(|_| method == CANCEL) {
                let _ = handler(params).await;
            }
            return;
        };
        let Some(handler) = handler.filter(|_| method != CANCEL) else {
            let error = failure(-32601, format!("Method not found: {method}"));
            respond(&self.peer, &id, Err(error));
            return;
        };
        let peer = Arc::clone(&self.peer);
        tokio::spawn(async move { respond(&peer, &id, handler(params).await) });
    }

    /// Until the input ends, or holds a line that is no JSON.
    async fn read(&self, input: impl AsyncRead + Unpin) -> Result<(), String> {
        let mut lines = BufReader::new(input);
        let mut line = Vec::new();
        while read_line(&mut lines, &mut line).await? {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let messages = match serde_json::from_slice(&line) {
                Ok(Value::Array(messages)) => messages,
                Ok(message) => vec![message],
                Err(error) => return Err(format!("A line on stdin is no JSON: {error}")),
            };
            for message in messages {
                self.receive(message).await;
            }
        }
        Ok(())
    }
}

/// `false` at the end of the input.
async fn read_line(
    input: &mut (impl AsyncBufRead + Unpin),
    line: &mut Vec<u8>,
) -> Result<bool, String> {
    line.clear();
    let read = input.read_until(b'\n', line).await;
    read.map(|count| count > 0)
        .map_err(|error| error.to_string())
}

fn respond(peer: &Peer, id: &Value, answer: Answer) {
    let message = match answer {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => {
            let mut fields = json!({ "code": error.code, "message": error.error_message });
            if let Some(data) = error.data {
                fields["data"] = data;
            }
            json!({ "jsonrpc": "2.0", "id": id, "error": fields })
        }
    };
    // Nobody is left to tell when the connection is closed.
    let _ = peer.send(&message);
}

impl AcpAgent for StdioAgent {
    fn handle_initialize(&self, handler: AcpAgentHandler) {
        self.keep("initialize", handler);
    }

    fn handle_create_session(&self, handler: AcpAgentHandler) {
        self.keep("session/new", handler);
    }

    fn handle_resume_session(&self, handler: AcpAgentHandler) {
        self.keep("session/resume", handler);
    }

    fn handle_set_session_config_option(&self, handler: AcpAgentHandler) {
        self.keep("session/set_config_option", handler);
    }

    fn handle_cancel(&self, handler: AcpAgentHandler) {
        self.keep(CANCEL, handler);
    }

    fn handle_prompt(&self, handler: AcpAgentHandler) {
        self.keep("session/prompt", handler);
    }

    fn client(&self) -> Arc<dyn AcpAgentClient> {
        Arc::clone(&self.peer) as _
    }
}

async fn write(
    mut lines: mpsc::UnboundedReceiver<String>,
    mut output: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    while let Some(line) = lines.recv().await {
        output.write_all(line.as_bytes()).await?;
        output.flush().await?;
    }
    Ok(())
}

async fn serve(
    make_client: MakeNoNameClient,
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin,
) -> Result<(), String> {
    let (agent, lines) = StdioAgent::new();
    tokio::select! {
        // The handlers are there before the first line is read.
        biased;
        ended = run_no_name_acp_bridge_cli(make_client, Arc::clone(&agent)) => match ended {
            Ok(never) => match never {},
            Err(error) => Err(error.error_message),
        },
        written = write(lines, output) => written.map_err(|error| error.to_string()),
        read = agent.read(input) => read,
    }
}

/// Returns the exit code.
pub fn run() -> i32 {
    // The server is this machine's or the user's own, and is reached without a proxy.
    let http = ortres_provider::outbound_client::trusting(reqwest::Client::builder())
        .no_proxy()
        .build();
    let (runtime, http) = match (crate::runtime(), http) {
        (Ok(runtime), Ok(http)) => (runtime, http),
        (Err(error), _) => return failed(&error),
        (_, Err(error)) => return failed(&error),
    };
    let client = super::no_name_client::make(http);
    let ended = runtime.block_on(serve(client, tokio::io::stdin(), tokio::io::stdout()));
    // A read of stdin that is still waiting must not keep this process.
    runtime.shutdown_background();
    match ended {
        Ok(()) => 0,
        Err(reason) => failed(&reason),
    }
}

fn failed(reason: &dyn std::fmt::Display) -> i32 {
    eprintln!("The No Name agent stopped: {reason}");
    1
}

#[cfg(test)]
#[path = "no_name_agent_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
