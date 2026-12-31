//! Keyed streaming subscriptions for data that is not kept in `ClientStore`: command output,
//! prompt suggestions and worktree setup. The latest chunk is cached per `(method, payload)` and
//! survives a new watcher; the task is cancelled when its [`StreamWatch`] drops.

use std::sync::{Arc, Mutex};

use ortres_client::connection::RpcStream;
use serde_json::Value;

use super::{Data, DataError, lock, map_rpc_error};

/// The cached state of one streaming subscription.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamWatchState {
    pub latest: Option<Value>,
    pub chunks: u64,
    pub error: Option<String>,
    pub running: bool,
}

/// A live stream. Dropping it interrupts the request on the server.
pub struct StreamWatch {
    cache: Arc<Mutex<StreamWatchState>>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl StreamWatch {
    pub fn state(&self) -> StreamWatchState {
        lock(&self.cache).clone()
    }

    pub fn latest(&self) -> Option<Value> {
        lock(&self.cache).latest.clone()
    }

    pub fn error(&self) -> Option<String> {
        lock(&self.cache).error.clone()
    }

    pub fn stop(&self) {
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
        lock(&self.cache).running = false;
    }
}

impl Drop for StreamWatch {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
    }
}

pub(super) async fn watch(
    data: &Data,
    environment_id: Option<&str>,
    method: &str,
    payload: Value,
) -> Result<StreamWatch, DataError> {
    let environment = data.environment(environment_id)?;
    environment.check_permission(method, &payload)?;
    let key = format!("{method}\u{0}{payload}");
    let cache = environment.cache_for(key);
    {
        let mut state = lock(&cache);
        state.error = None;
        state.running = true;
    }
    let stream = environment
        .transport
        .subscribe(method.to_owned(), payload)
        .await
        .map_err(|error| map_rpc_error(method, error))?;
    let on_change = Arc::clone(&data.on_change);
    let task_cache = Arc::clone(&cache);
    let task = data.runtime.spawn(async move {
        let mut stream = stream;
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(values) => {
                    let mut state = lock(&task_cache);
                    state.chunks += values.len() as u64;
                    if let Some(value) = values.into_iter().last() {
                        state.latest = Some(value);
                    }
                    drop(state);
                    (on_change)();
                }
                Err(error) => {
                    lock(&task_cache).error = Some(error.to_string());
                    break;
                }
            }
        }
        lock(&task_cache).running = false;
        (on_change)();
    });
    Ok(StreamWatch {
        cache,
        task: Mutex::new(Some(task)),
    })
}

/// The values of one streaming method in their order. Dropping it interrupts the request.
pub struct DataStream {
    method: String,
    stream: RpcStream,
}

impl DataStream {
    pub async fn next(&mut self) -> Option<Result<Vec<Value>, DataError>> {
        let chunk = self.stream.next().await?;
        Some(chunk.map_err(|error| map_rpc_error(&self.method, error)))
    }
}

pub(super) async fn subscribe(
    data: &Data,
    environment_id: Option<&str>,
    method: &str,
    payload: Value,
) -> Result<DataStream, DataError> {
    let environment = data.environment(environment_id)?;
    environment.check_permission(method, &payload)?;
    let stream = environment
        .transport
        .subscribe(method.to_owned(), payload)
        .await
        .map_err(|error| map_rpc_error(method, error))?;
    Ok(DataStream {
        method: method.to_owned(),
        stream,
    })
}
