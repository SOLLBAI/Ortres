//! `ortresd model-text`, in debug builds only: the text and the handlers that a model sees, for
//! `evals/`. JSON lines: `{"id","op","input"}` is answered `{"id","result"}` or `{"id","error"}`.
//! An op that needs the eval's world writes `{"id","ask":{"call","method","payload"}}` and reads
//! `{"reply":call,"result"}` or `{"reply":call,"error"}`. Every op calls the function that the
//! server itself runs.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt as _;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

#[path = "model_text_agent.rs"]
mod agent;
#[path = "model_text_mcp.rs"]
mod mcp;
#[path = "model_text_texts.rs"]
mod texts;

pub const ARGUMENT: &str = "model-text";

type OpResult = Result<Value, String>;

/// What the eval answered to an ask: its `result`, or its `error`.
type Reply = Result<Value, Value>;

#[derive(Default)]
struct Asks {
    calls: AtomicU64,
    /// `None` once stdin closed: no answer can come.
    pending: Mutex<Option<HashMap<u64, oneshot::Sender<Reply>>>>,
}

/// The eval's world as one request reaches it.
#[derive(Clone)]
struct World {
    id: Value,
    asks: Arc<Asks>,
    out: mpsc::UnboundedSender<String>,
}

impl World {
    async fn ask(&self, method: &str, payload: Value) -> Reply {
        let closed = || json!("stdin closed before the answer");
        let call = self.asks.calls.fetch_add(1, Ordering::Relaxed) + 1;
        let (answer, answered) = oneshot::channel();
        match self.asks.pending().as_mut() {
            Some(pending) => pending.insert(call, answer),
            None => return Err(closed()),
        };
        let ask = json!({ "call": call, "method": method, "payload": payload });
        let _ = self
            .out
            .send(json!({ "id": self.id, "ask": ask }).to_string());
        answered.await.unwrap_or_else(|_| Err(closed()))
    }
}

impl Asks {
    fn pending(&self) -> std::sync::MutexGuard<'_, Option<HashMap<u64, oneshot::Sender<Reply>>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `input[name]`, which the op cannot do without.
fn field<T: DeserializeOwned>(input: &Value, name: &str) -> Result<T, String> {
    let value = input.get(name).cloned().unwrap_or_default();
    serde_json::from_value(value).map_err(|error| format!("input.{name}: {error}"))
}

/// `input[name]` when it is there.
fn optional<T: DeserializeOwned>(input: &Value, name: &str) -> Result<Option<T>, String> {
    field(input, name)
}

async fn run(op: &str, input: Value, world: World) -> OpResult {
    match op {
        "mcpTool" => mcp::call(input, world).await,
        "generateThreadTitle"
        | "generatePrContent"
        | "generateTranscriptionPostProcessing"
        | "buildTranscriptionPostProcessingPrompt"
        | "resolveThreadTitleLinks"
        | "formatThreadTitleContext"
        | "conventionalCommitsTextGenerationPolicy" => texts::run(op, input).await,
        _ => agent::run(op, input).await,
    }
}

async fn answer(op: String, input: Value, world: World) {
    let (id, out) = (world.id.clone(), world.out.clone());
    let done = std::panic::AssertUnwindSafe(run(&op, input, world))
        .catch_unwind()
        .await;
    let line = match done.unwrap_or_else(|_| Err(format!("op {op} panicked"))) {
        Ok(result) => json!({ "id": id, "result": result }),
        Err(error) => json!({ "id": id, "error": error }),
    };
    let _ = out.send(line.to_string());
}

/// Answers requests until `input` closes; what is still running then is dropped.
async fn serve(
    input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin + Send + 'static,
) -> std::io::Result<()> {
    let (out, mut lines) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(mut line) = lines.recv().await {
            line.push('\n');
            output.write_all(line.as_bytes()).await?;
            output.flush().await?;
        }
        std::io::Result::Ok(())
    });
    let asks = Arc::new(Asks {
        pending: Mutex::new(Some(HashMap::new())),
        ..Asks::default()
    });
    let mut running = JoinSet::new();
    let mut requests = input.lines();
    while let Some(line) = requests.next_line().await? {
        while running.try_join_next().is_some() {}
        if line.trim().is_empty() {
            continue;
        }
        let mut message: Value = match serde_json::from_str(&line) {
            Ok(message) => message,
            Err(error) => {
                let error = format!("not a JSON line: {error}");
                let _ = out.send(json!({ "id": null, "error": error }).to_string());
                continue;
            }
        };
        let mut take = |key: &str| message.as_object_mut()?.remove(key);
        if let Some(call) = take("reply").and_then(|call| call.as_u64()) {
            let answered = asks.pending().as_mut().and_then(|all| all.remove(&call));
            if let Some(answered) = answered {
                let reply = match take("error") {
                    Some(error) => Err(error),
                    None => Ok(take("result").unwrap_or_default()),
                };
                let _ = answered.send(reply);
            }
            continue;
        }
        let id = take("id").unwrap_or_default();
        let Some(Value::String(op)) = take("op") else {
            let error = "a request needs an op";
            let _ = out.send(json!({ "id": id, "error": error }).to_string());
            continue;
        };
        let world = World {
            id,
            asks: Arc::clone(&asks),
            out: out.clone(),
        };
        running.spawn(answer(op, take("input").unwrap_or_default(), world));
    }
    asks.pending().take();
    running.shutdown().await;
    drop(out);
    writer.await.unwrap_or(Ok(()))
}

/// The exit code of the subcommand.
pub fn main() -> i32 {
    let served = crate::runtime().and_then(|runtime| {
        let stdin = BufReader::new(tokio::io::stdin());
        let served = runtime.block_on(serve(stdin, tokio::io::stdout()));
        runtime.shutdown_background();
        served
    });
    match served {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("ortresd model-text: {error}");
            1
        }
    }
}

#[cfg(test)]
#[path = "model_text_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
