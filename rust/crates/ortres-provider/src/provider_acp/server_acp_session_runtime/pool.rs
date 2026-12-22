use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::process::Command;
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use crate::acp_connection::{AcpConnection, AcpConnectionError, AcpIncoming, AcpRpcError};

use super::{AcpSession, AcpSessionOptions, AcpSessionRuntime, AcpStartupError, AcpStartupOptions};

const MAX_SESSIONS: usize = 200;
const ROUTE_CAPACITY: usize = 32;

#[derive(Default)]
struct Routes {
    sessions: HashMap<String, mpsc::Sender<AcpIncoming>>,
    early: VecDeque<(String, AcpIncoming)>,
}

struct SharedProcess {
    runtime: AcpSessionRuntime,
    routes: Arc<Mutex<Routes>>,
    directories: Mutex<HashMap<String, usize>>,
}

impl Drop for SharedProcess {
    fn drop(&mut self) {
        self.runtime.connection.request_shutdown();
    }
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct AcpSharedProcessPool {
    isolate_directories: bool,
    processes: AsyncMutex<HashMap<String, Vec<Weak<SharedProcess>>>>,
}

pub struct AcpSharedSession {
    pub session: AcpSession,
    pub incoming: mpsc::Receiver<AcpIncoming>,
    directory: String,
    shared: Arc<SharedProcess>,
}

impl Drop for AcpSharedSession {
    fn drop(&mut self) {
        lock(&self.shared.routes).sessions.remove(&self.session.id);
        release_directory(&self.shared, &self.directory);
    }
}

fn release_directory(shared: &SharedProcess, directory: &str) {
    let mut directories = lock(&shared.directories);
    if let Some(count) = directories.get_mut(directory) {
        *count -= 1;
        if *count == 0 {
            directories.remove(directory);
        }
    }
}

struct Reservation {
    shared: Arc<SharedProcess>,
    directory: String,
    committed: bool,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.committed {
            release_directory(&self.shared, &self.directory);
        }
    }
}

impl AcpSharedProcessPool {
    pub fn new(isolate_directories: bool) -> Self {
        Self {
            isolate_directories,
            processes: AsyncMutex::new(HashMap::new()),
        }
    }

    pub async fn acquire(
        &self,
        label: &str,
        command: &mut Command,
        startup: AcpStartupOptions,
        session: &AcpSessionOptions,
    ) -> Result<AcpSharedSession, AcpStartupError> {
        let key = launch_key(label, command, &startup);
        let directory = std::path::absolute(Path::new(&session.cwd))
            .map_err(AcpStartupError::Spawn)?
            .to_string_lossy()
            .to_lowercase();
        let mut reservation = {
            let mut processes = self.processes.lock().await;
            processes.retain(|_, entries| {
                entries.retain(|entry| entry.strong_count() != 0);
                !entries.is_empty()
            });
            let entries = processes.entry(key).or_default();
            let existing = entries.iter().filter_map(Weak::upgrade).find(|entry| {
                let directories = lock(&entry.directories);
                entry.runtime.connection.is_active()
                    && (!self.isolate_directories || !directories.contains_key(&directory))
                    && directories.values().sum::<usize>() < MAX_SESSIONS
            });
            let shared = if let Some(existing) = existing {
                existing
            } else {
                command.current_dir(std::env::temp_dir());
                let (runtime, incoming) = AcpSessionRuntime::start(command, startup).await?;
                let routes = Arc::new(Mutex::new(Routes::default()));
                tokio::spawn(dispatch(
                    incoming,
                    Arc::clone(&routes),
                    runtime.connection.clone(),
                ));
                let shared = Arc::new(SharedProcess {
                    runtime,
                    routes,
                    directories: Mutex::default(),
                });
                entries.push(Arc::downgrade(&shared));
                shared
            };
            *lock(&shared.directories)
                .entry(directory.clone())
                .or_default() += 1;
            Reservation {
                shared,
                directory,
                committed: false,
            }
        };
        let session = reservation.shared.runtime.open_session(session).await?;
        let incoming = register(&reservation.shared.routes, &session.id)?;
        reservation.committed = true;
        Ok(AcpSharedSession {
            session,
            incoming,
            directory: reservation.directory.clone(),
            shared: Arc::clone(&reservation.shared),
        })
    }
}

fn launch_key(label: &str, command: &Command, options: &AcpStartupOptions) -> String {
    let command = command.as_std();
    let env: Vec<_> = command.get_envs().collect();
    let args: Vec<_> = command.get_args().collect();
    let params = json!([
        label,
        command.get_program(),
        args,
        env,
        options.client_info,
        options.client_capabilities,
        options.initialize_meta,
        options.eager_auth_method,
    ]);
    format!("{:x}", Sha256::digest(params.to_string()))
}

fn register(
    routes: &Mutex<Routes>,
    id: &str,
) -> Result<mpsc::Receiver<AcpIncoming>, AcpConnectionError> {
    let mut routes = lock(routes);
    if routes.sessions.contains_key(id) {
        return Err(AcpConnectionError::Protocol(
            "ACP session is already attached".to_owned(),
        ));
    }
    let (sender, receiver) = mpsc::channel(ROUTE_CAPACITY);
    let early = std::mem::take(&mut routes.early);
    for (session_id, event) in early {
        if session_id == id {
            sender
                .try_send(event)
                .map_err(|_| AcpConnectionError::IncomingQueueFull)?;
        } else {
            routes.early.push_back((session_id, event));
        }
    }
    routes.sessions.insert(id.to_owned(), sender);
    Ok(receiver)
}

async fn dispatch(
    mut incoming: mpsc::Receiver<AcpIncoming>,
    routes: Arc<Mutex<Routes>>,
    connection: AcpConnection,
) {
    while let Some(event) = incoming.recv().await {
        let unrouted = route_event(&routes, event);
        if let Some(AcpIncoming::Request { id, .. }) = unrouted
            && connection
                .respond(
                    id,
                    Err(AcpRpcError {
                        code: -32603,
                        message: "ACP session cannot receive this request".to_owned(),
                        data: None,
                    }),
                )
                .await
                .is_err()
        {
            break;
        }
    }
    lock(&routes).sessions.clear();
}

fn route_event(routes: &Mutex<Routes>, event: AcpIncoming) -> Option<AcpIncoming> {
    let params = match &event {
        AcpIncoming::Request { params, .. } | AcpIncoming::Notification { params, .. } => params,
    };
    let Some(id) = params["sessionId"].as_str() else {
        return Some(event);
    };
    let mut routes = lock(routes);
    if let Some(sender) = routes.sessions.get(id) {
        return sender
            .try_send(event)
            .err()
            .map(mpsc::error::TrySendError::into_inner);
    }
    if matches!(event, AcpIncoming::Notification { .. }) && routes.early.len() < ROUTE_CAPACITY {
        routes.early.push_back((id.to_owned(), event));
        None
    } else {
        Some(event)
    }
}

impl AcpSharedSession {
    pub async fn respond(
        &self,
        id: crate::acp_connection::AcpRpcId,
        response: Result<serde_json::Value, crate::acp_connection::AcpRpcError>,
    ) -> Result<(), AcpConnectionError> {
        self.shared.runtime.connection.respond(id, response).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp_connection::AcpConnection;
    use std::{error::Error, time::Duration};
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn shared_transport_routes_to_the_matching_session() -> Result<(), Box<dyn Error>> {
        let (client, mut agent) = tokio::io::duplex(4096);
        let (reader, writer) = tokio::io::split(client);
        let (connection, incoming) = AcpConnection::connect(reader, writer);
        let routes = Arc::new(Mutex::new(Routes::default()));
        let mut first = register(&routes, "first")?;
        let mut second = register(&routes, "second")?;
        let dispatcher = tokio::spawn(dispatch(incoming, routes, connection));
        for id in ["second", "first"] {
            let frame = json!({"jsonrpc":"2.0","method":"_event","params":{"sessionId":id}});
            agent.write_all(format!("{frame}\n").as_bytes()).await?;
        }
        agent.shutdown().await?;
        tokio::time::timeout(Duration::from_secs(5), async {
            assert_eq!(
                first.recv().await,
                Some(AcpIncoming::Notification {
                    method: "_event".to_owned(),
                    params: json!({"sessionId":"first"}),
                })
            );
            assert_eq!(
                second.recv().await,
                Some(AcpIncoming::Notification {
                    method: "_event".to_owned(),
                    params: json!({"sessionId":"second"}),
                })
            );
            dispatcher.await
        })
        .await??;
        Ok(())
    }
}
