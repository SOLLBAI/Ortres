#![allow(dead_code)]
//! Port of `packages/provider-acp/src/server/mcpOverAcpBridge.ts`.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::io::Cursor;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::join_all;
use ortres_shared::mcp_response_payloads::response_payloads;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex as AsyncMutex, watch};

use crate::outbound_client::client_builder_direct_to_this_machine;

pub const MAX_CONNECTIONS: usize = 16;
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
pub const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(5);

const ERROR_DEFAULT: &str = "The MCP server returned an error.";

/// `JsonRpcEnvelope`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct JsonRpcEnvelope {
    pub id: Option<Value>,
    pub method: Option<Value>,
    pub error: Option<Value>,
    pub result: Option<Value>,
}

/// `Connection`.
#[derive(Debug)]
pub struct Connection {
    negotiation: AsyncMutex<()>,
    session_id: Mutex<Option<String>>,
    protocol_version: Mutex<Option<String>>,
    next_request_id: AtomicU64,
}

impl Default for Connection {
    fn default() -> Self {
        Self {
            negotiation: AsyncMutex::new(()),
            session_id: Mutex::new(None),
            protocol_version: Mutex::new(None),
            next_request_id: AtomicU64::new(0),
        }
    }
}

impl Connection {
    fn session_id(&self) -> Option<String> {
        self.session_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_session_id(&self, value: String) {
        *self
            .session_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(value);
    }

    fn protocol_version(&self) -> Option<String> {
        self.protocol_version
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_protocol_version(&self, value: String) {
        *self
            .protocol_version
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(value);
    }

    fn next_request_id(&self) -> u64 {
        self.next_request_id.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// `AcpMcpOverAcpError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpMcpOverAcpError {
    pub message: String,
    pub cause: Option<String>,
}

impl AcpMcpOverAcpError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cause: None,
        }
    }
}

impl fmt::Display for AcpMcpOverAcpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for AcpMcpOverAcpError {}

/// `isAcpMcpOverAcpError`.
pub fn is_acp_mcp_over_acp_error(_error: &AcpMcpOverAcpError) -> bool {
    true
}

/// `bridgeError`.
pub fn bridge_error(cause: AcpMcpOverAcpError) -> AcpMcpOverAcpError {
    cause
}

/// `asEnvelope`.
pub fn as_envelope(value: &Value) -> Option<JsonRpcEnvelope> {
    let object = value.as_object()?;
    Some(JsonRpcEnvelope {
        id: object.get("id").cloned(),
        method: object.get("method").cloned(),
        error: object.get("error").cloned(),
        result: object.get("result").cloned(),
    })
}

/// `protocolVersionOf`.
pub fn protocol_version_of(payload: &Value) -> Option<String> {
    let result = as_envelope(payload)?.result?;
    let object = result.as_object()?;
    let protocol_version = object.get("protocolVersion")?.as_str()?;
    if protocol_version.is_empty() {
        None
    } else {
        Some(protocol_version.to_owned())
    }
}

/// `errorMessage`.
pub fn error_message(error: &Value) -> String {
    let Some(object) = error.as_object() else {
        return ERROR_DEFAULT.to_owned();
    };
    match object.get("message").and_then(Value::as_str) {
        Some(message) if !message.is_empty() => message.to_owned(),
        _ => ERROR_DEFAULT.to_owned(),
    }
}

/// The Rust equivalent of one `fetch(url, init)` call.
#[derive(Debug, Clone, PartialEq)]
pub struct FetchRequest {
    pub url: String,
    pub method: String,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
}

/// The Rust equivalent of `Response` (body already collected, headers keyed lower-case).
#[derive(Debug, Clone, PartialEq)]
pub struct FetchResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
}

pub type FetchFuture =
    Pin<Box<dyn Future<Output = Result<FetchResponse, AcpMcpOverAcpError>> + Send>>;
pub type FetchImplementation = Arc<dyn Fn(FetchRequest) -> FetchFuture + Send + Sync>;

/// `AcpMcpOverAcpBridgeOptions`.
pub struct AcpMcpOverAcpBridgeOptions {
    pub endpoint: String,
    pub authorization: String,
    pub allocate_connection_id: Arc<dyn Fn() -> String + Send + Sync>,
    pub fetch_implementation: Option<FetchImplementation>,
}

fn reqwest_fetch() -> FetchImplementation {
    Arc::new(|request: FetchRequest| -> FetchFuture {
        Box::pin(async move {
            let method = reqwest::Method::from_bytes(request.method.as_bytes())
                .map_err(|error| AcpMcpOverAcpError::new(error.to_string()))?;
            let client = client_builder_direct_to_this_machine();
            let client = client
                .build()
                .map_err(|error| AcpMcpOverAcpError::new(error.to_string()))?;
            let mut builder = client.request(method, &request.url);
            for (key, value) in &request.headers {
                builder = builder.header(key, value);
            }
            if let Some(body) = request.body {
                builder = builder.body(body);
            }
            let response = builder
                .send()
                .await
                .map_err(|error| AcpMcpOverAcpError::new(error.to_string()))?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .filter_map(|(key, value)| {
                    value
                        .to_str()
                        .ok()
                        .map(|value| (key.as_str().to_ascii_lowercase(), value.to_owned()))
                })
                .collect();
            let body = if status == 202 || status == 204 {
                Vec::new()
            } else {
                response
                    .bytes()
                    .await
                    .map_err(|error| AcpMcpOverAcpError::new(error.to_string()))?
                    .to_vec()
            };
            Ok(FetchResponse {
                status,
                headers,
                body: Some(body),
            })
        })
    })
}

/// `AcpMcpOverAcpBridge`.
#[derive(Clone)]
pub struct AcpMcpOverAcpBridge {
    endpoint: String,
    authorization: String,
    allocate_connection_id: Arc<dyn Fn() -> String + Send + Sync>,
    fetch_implementation: FetchImplementation,
    connections: Arc<Mutex<HashMap<String, Arc<Connection>>>>,
    calls_stopped: watch::Sender<u64>,
    disconnect_timeout: Duration,
}

/// `makeAcpMcpOverAcpBridge`.
pub fn make_acp_mcp_over_acp_bridge(options: AcpMcpOverAcpBridgeOptions) -> AcpMcpOverAcpBridge {
    make_with_timeout(options, DISCONNECT_TIMEOUT)
}

fn make_with_timeout(
    options: AcpMcpOverAcpBridgeOptions,
    disconnect_timeout: Duration,
) -> AcpMcpOverAcpBridge {
    let (calls_stopped, _) = watch::channel(0u64);
    AcpMcpOverAcpBridge {
        endpoint: options.endpoint,
        authorization: options.authorization,
        allocate_connection_id: options.allocate_connection_id,
        fetch_implementation: options.fetch_implementation.unwrap_or_else(reqwest_fetch),
        connections: Arc::new(Mutex::new(HashMap::new())),
        calls_stopped,
        disconnect_timeout,
    }
}

impl AcpMcpOverAcpBridge {
    fn connection_for(&self, connection_id: &str) -> Result<Arc<Connection>, AcpMcpOverAcpError> {
        self.connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(connection_id)
            .cloned()
            .ok_or_else(|| {
                AcpMcpOverAcpError::new(format!(
                    "Unknown MCP-over-ACP connection \"{connection_id}\"."
                ))
            })
    }

    async fn send_now(
        &self,
        connection: &Arc<Connection>,
        message: &Value,
    ) -> Result<Vec<Value>, AcpMcpOverAcpError> {
        if connection.protocol_version().is_none() {
            let _permit = connection.negotiation.lock().await;
            self.send_now_inner(connection, message).await
        } else {
            self.send_now_inner(connection, message).await
        }
    }

    async fn send_now_inner(
        &self,
        connection: &Arc<Connection>,
        message: &Value,
    ) -> Result<Vec<Value>, AcpMcpOverAcpError> {
        let body = serde_json::to_string(message)
            .map_err(|error| AcpMcpOverAcpError::new(error.to_string()))?;
        if body.len() > MAX_MESSAGE_BYTES {
            return Err(AcpMcpOverAcpError::new(
                "MCP-over-ACP message exceeds 8 MiB.",
            ));
        }
        let mut headers = HashMap::new();
        headers.insert("content-type".to_owned(), "application/json".to_owned());
        headers.insert(
            "accept".to_owned(),
            "application/json, text/event-stream".to_owned(),
        );
        headers.insert("authorization".to_owned(), self.authorization.clone());
        if let Some(session_id) = connection.session_id() {
            headers.insert("mcp-session-id".to_owned(), session_id);
        }
        if let Some(protocol_version) = connection.protocol_version() {
            headers.insert("mcp-protocol-version".to_owned(), protocol_version);
        }
        let request = FetchRequest {
            url: self.endpoint.clone(),
            method: "POST".to_owned(),
            headers,
            body: Some(body.into_bytes()),
        };
        let response = (self.fetch_implementation)(request)
            .await
            .map_err(bridge_error)?;
        if let Some(session_id) = response.headers.get("mcp-session-id") {
            connection.set_session_id(session_id.clone());
        }
        if !(200..300).contains(&response.status) {
            return Err(AcpMcpOverAcpError::new(format!(
                "Ortres MCP endpoint responded with HTTP {}.",
                response.status
            )));
        }
        let content_type = response.headers.get("content-type").cloned();
        let mut payloads = Vec::new();
        for item in response_payloads::<Cursor<Vec<u8>>, _, AcpMcpOverAcpError>(
            response.status,
            content_type.as_deref(),
            response.body.map(Cursor::new),
            AcpMcpOverAcpError::new,
        ) {
            payloads.push(item?);
        }
        for payload in &payloads {
            if let Some(version) = protocol_version_of(payload) {
                connection.set_protocol_version(version);
            }
        }
        Ok(payloads)
    }

    async fn send(
        &self,
        connection: &Arc<Connection>,
        message: &Value,
    ) -> Result<Vec<Value>, AcpMcpOverAcpError> {
        let mut stop_rx = self.calls_stopped.subscribe();
        let stop_generation = *stop_rx.borrow();
        let send_now = self.send_now(connection, message);
        tokio::pin!(send_now);
        let stopped = async {
            loop {
                if stop_rx.changed().await.is_err() {
                    return;
                }
                if *stop_rx.borrow() != stop_generation {
                    return;
                }
            }
        };
        tokio::select! {
            result = &mut send_now => result,
            _ = stopped => Err(AcpMcpOverAcpError::new("The MCP call was stopped.")),
        }
    }

    /// `connect`.
    pub fn connect(&self, request: &Value) -> Result<Value, AcpMcpOverAcpError> {
        let server_id = request
            .get("serverId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if server_id != "t3-code" {
            return Err(AcpMcpOverAcpError::new(format!(
                "Unknown ACP MCP server \"{server_id}\"."
            )));
        }
        if self
            .connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
            >= MAX_CONNECTIONS
        {
            return Err(AcpMcpOverAcpError::new(
                "Too many MCP-over-ACP connections.",
            ));
        }
        let connection_id = (self.allocate_connection_id)();
        self.connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(connection_id.clone(), Arc::new(Connection::default()));
        Ok(json!({ "connectionId": connection_id }))
    }

    /// `message`.
    pub async fn message(&self, request: &Value) -> Result<Value, AcpMcpOverAcpError> {
        let connection_id = request
            .get("connectionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let connection = self.connection_for(connection_id)?;
        let id = connection.next_request_id();
        let mut body = Map::new();
        body.insert("jsonrpc".to_owned(), json!("2.0"));
        body.insert("id".to_owned(), json!(id));
        body.insert(
            "method".to_owned(),
            request.get("method").cloned().unwrap_or(Value::Null),
        );
        if let Some(params) = request.get("params").filter(|params| !params.is_null()) {
            body.insert("params".to_owned(), params.clone());
        }
        let payloads = self.send(&connection, &Value::Object(body)).await?;
        let id_value = json!(id);
        let response = payloads.iter().find(|payload| {
            as_envelope(payload).is_some_and(|envelope| envelope.id == Some(id_value.clone()))
        });
        let Some(envelope) = response.and_then(as_envelope) else {
            return Err(AcpMcpOverAcpError::new(
                "MCP server did not return a matching response.",
            ));
        };
        if let Some(error) = envelope.error {
            return Err(AcpMcpOverAcpError::new(error_message(&error)));
        }
        Ok(envelope.result.unwrap_or(Value::Null))
    }

    /// `notification`.
    pub async fn notification(&self, request: &Value) -> Result<(), AcpMcpOverAcpError> {
        let connection_id = request
            .get("connectionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        let connection = self.connection_for(connection_id)?;
        let mut body = Map::new();
        body.insert("jsonrpc".to_owned(), json!("2.0"));
        body.insert(
            "method".to_owned(),
            request.get("method").cloned().unwrap_or(Value::Null),
        );
        if let Some(params) = request.get("params").filter(|params| !params.is_null()) {
            body.insert("params".to_owned(), params.clone());
        }
        let _ = self.send(&connection, &Value::Object(body)).await?;
        Ok(())
    }

    /// `disconnect`.
    pub async fn disconnect(&self, request: &Value) -> Result<Value, AcpMcpOverAcpError> {
        let connection_id = request
            .get("connectionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let connection = self.connection_for(&connection_id)?;
        self.connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&connection_id);
        let session_id = connection.session_id();
        if let Some(session_id) = session_id {
            let mut headers = HashMap::new();
            headers.insert("authorization".to_owned(), self.authorization.clone());
            headers.insert("mcp-session-id".to_owned(), session_id);
            if let Some(protocol_version) = connection.protocol_version() {
                headers.insert("mcp-protocol-version".to_owned(), protocol_version);
            }
            let request = FetchRequest {
                url: self.endpoint.clone(),
                method: "DELETE".to_owned(),
                headers,
                body: None,
            };
            let fetch = (self.fetch_implementation)(request);
            let outcome = tokio::time::timeout(self.disconnect_timeout, fetch).await;
            let error = match outcome {
                Ok(Ok(response))
                    if response.status == 404 || (200..300).contains(&response.status) =>
                {
                    return Ok(json!({}));
                }
                Ok(Ok(response)) => Some(AcpMcpOverAcpError::new(format!(
                    "Ortres MCP endpoint rejected disconnect with HTTP {}.",
                    response.status
                ))),
                Ok(Err(error)) => Some(error),
                Err(_) => Some(AcpMcpOverAcpError::new(
                    "Ortres MCP endpoint did not answer disconnect.",
                )),
            };
            self.connections
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(connection_id, connection);
            if let Some(error) = error {
                return Err(error);
            }
        }
        Ok(json!({}))
    }

    /// `stopCalls`: fails every call in flight, so Stop releases their HTTP responses.
    pub fn stop_calls(&self) {
        self.calls_stopped
            .send_modify(|generation| *generation += 1);
    }

    /// `dispose`: closes all sessions concurrently, ignoring each failure.
    pub async fn dispose(&self) {
        let keys: Vec<String> = self
            .connections
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect();
        join_all(keys.into_iter().map(|connection_id| async move {
            let _ = self
                .disconnect(&json!({ "connectionId": connection_id }))
                .await;
        }))
        .await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use tokio::sync::{Semaphore, mpsc};

    use super::*;
    use crate::outbound_client::tests::{BEHIND_A_PROXY, connections_to_a_proxy, one_answer};

    #[tokio::test]
    async fn a_proxy_in_the_environment_sees_no_mcp_request() {
        if std::env::var_os(BEHIND_A_PROXY).is_none() {
            let name = "a_proxy_in_the_environment_sees_no_mcp_request";
            assert_eq!(connections_to_a_proxy(module_path!(), name, &[]), 0);
            // Also when Node was told to use the proxy.
            let asked = [("NODE_USE_ENV_PROXY", "1")];
            assert_eq!(connections_to_a_proxy(module_path!(), name, &asked), 0);
            return;
        }
        let request = FetchRequest {
            url: one_answer(),
            method: "POST".to_owned(),
            headers: HashMap::from([("authorization".to_owned(), "Bearer test".to_owned())]),
            body: Some(b"{}".to_vec()),
        };
        let answered = tokio::time::timeout(Duration::from_secs(30), reqwest_fetch()(request));
        assert_eq!(answered.await.unwrap().unwrap().status, 200);
    }

    fn encode_response(
        status: u16,
        content_type: Option<&str>,
        body: &str,
        headers: &[(&str, &str)],
    ) -> FetchResponse {
        let mut response_headers = HashMap::new();
        if let Some(content_type) = content_type {
            response_headers.insert("content-type".to_owned(), content_type.to_owned());
        }
        for (key, value) in headers {
            response_headers.insert((*key).to_owned(), (*value).to_owned());
        }
        FetchResponse {
            status,
            headers: response_headers,
            body: Some(body.as_bytes().to_vec()),
        }
    }

    fn json_response(id: Value, result: Value) -> FetchResponse {
        encode_response(
            200,
            Some("application/json"),
            &json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
            &[("mcp-session-id", "session-42")],
        )
    }

    fn request_body(request: &FetchRequest) -> Option<Value> {
        request
            .body
            .as_ref()
            .and_then(|body| serde_json::from_slice(body).ok())
    }

    fn fixed_allocator(id: &'static str) -> Arc<dyn Fn() -> String + Send + Sync> {
        Arc::new(move || id.to_owned())
    }

    async fn wait_permit(semaphore: &Arc<Semaphore>) {
        semaphore.acquire().await.expect("permit").forget();
    }

    #[derive(Clone)]
    struct RecordedRequest {
        method: String,
        headers: HashMap<String, String>,
        body: Option<Value>,
    }

    #[tokio::test]
    async fn forwards_authenticated_mcp_requests_and_closes_the_negotiated_session() {
        let initialize_started = Arc::new(Semaphore::new(0));
        let initialize_response = Arc::new(Semaphore::new(0));
        let list_queued = Arc::new(Semaphore::new(0));
        let delete_started = Arc::new(Semaphore::new(0));
        let delete_response = Arc::new(Semaphore::new(0));
        let requests = Arc::new(Mutex::new(Vec::<RecordedRequest>::new()));
        let deletes = Arc::new(AtomicUsize::new(0));

        let fetch_requests = Arc::clone(&requests);
        let fetch_deletes = Arc::clone(&deletes);
        let fetch_initialize_started = Arc::clone(&initialize_started);
        let fetch_initialize_response = Arc::clone(&initialize_response);
        let fetch_delete_started = Arc::clone(&delete_started);
        let fetch_delete_response = Arc::clone(&delete_response);
        let fetch: FetchImplementation = Arc::new(move |request: FetchRequest| {
            let requests = Arc::clone(&fetch_requests);
            let deletes = Arc::clone(&fetch_deletes);
            let initialize_started = Arc::clone(&fetch_initialize_started);
            let initialize_response = Arc::clone(&fetch_initialize_response);
            let delete_started = Arc::clone(&fetch_delete_started);
            let delete_response = Arc::clone(&fetch_delete_response);
            Box::pin(async move {
                let body = request_body(&request);
                requests.lock().unwrap().push(RecordedRequest {
                    method: request.method.clone(),
                    headers: request.headers.clone(),
                    body: body.clone(),
                });
                if request.method == "DELETE" {
                    if deletes.fetch_add(1, Ordering::SeqCst) + 1 > 1 {
                        return Ok(encode_response(204, None, "", &[]));
                    }
                    delete_started.add_permits(1);
                    delete_response.acquire().await.unwrap().forget();
                    return Ok(encode_response(503, None, "", &[]));
                }
                let Some(body) = body else {
                    return Ok(encode_response(202, None, "", &[]));
                };
                let method = body.get("method").and_then(Value::as_str).unwrap_or("");
                if method == "initialize" {
                    initialize_started.add_permits(1);
                    initialize_response.acquire().await.unwrap().forget();
                }
                if method == "notifications/initialized" {
                    return Ok(encode_response(202, None, "", &[]));
                }
                let id = body.get("id").cloned().unwrap_or(Value::Null);
                let result = if method == "initialize" {
                    json!({"protocolVersion": "2025-06-18", "capabilities": {}, "serverInfo": {}})
                } else {
                    json!({"tools": []})
                };
                Ok(json_response(id, result))
            })
        });

        let bridge = Arc::new(make_acp_mcp_over_acp_bridge(AcpMcpOverAcpBridgeOptions {
            endpoint: "http://127.0.0.1:1/mcp".to_owned(),
            authorization: "Bearer bridge-test".to_owned(),
            allocate_connection_id: fixed_allocator("connection-1"),
            fetch_implementation: Some(fetch),
        }));

        let connected = bridge.connect(&json!({"serverId": "t3-code"})).unwrap();
        assert_eq!(connected, json!({"connectionId": "connection-1"}));

        let initialize_bridge = Arc::clone(&bridge);
        let initialize = tokio::spawn(async move {
            initialize_bridge
                .message(&json!({"connectionId": "connection-1", "method": "initialize"}))
                .await
        });
        wait_permit(&initialize_started).await;

        let list_bridge = Arc::clone(&bridge);
        let list_queued_signal = Arc::clone(&list_queued);
        let list = tokio::spawn(async move {
            list_queued_signal.add_permits(1);
            list_bridge
                .message(&json!({"connectionId": "connection-1", "method": "tools/list"}))
                .await
        });
        wait_permit(&list_queued).await;
        initialize_response.add_permits(1);

        let initialize_result = initialize.await.unwrap().unwrap();
        assert_eq!(initialize_result["protocolVersion"], json!("2025-06-18"));
        assert_eq!(list.await.unwrap().unwrap(), json!({"tools": []}));
        bridge
            .notification(&json!({
                "connectionId": "connection-1",
                "method": "notifications/initialized"
            }))
            .await
            .unwrap();

        let disconnect_bridge = Arc::clone(&bridge);
        let rejected = tokio::spawn(async move {
            disconnect_bridge
                .disconnect(&json!({"connectionId": "connection-1"}))
                .await
        });
        wait_permit(&delete_started).await;
        let closing = bridge
            .message(&json!({"connectionId": "connection-1", "method": "tools/list"}))
            .await
            .unwrap_err();
        assert!(closing.message.contains("Unknown MCP-over-ACP connection"));
        delete_response.add_permits(1);
        let rejected = rejected.await.unwrap().unwrap_err();
        assert!(rejected.message.contains("HTTP 503"));
        bridge
            .disconnect(&json!({"connectionId": "connection-1"}))
            .await
            .unwrap();
        assert_eq!(deletes.load(Ordering::SeqCst), 2);

        let requests = requests.lock().unwrap();
        assert_eq!(requests[0].method, "POST");
        assert_eq!(
            requests[0].headers.get("authorization").map(String::as_str),
            Some("Bearer bridge-test")
        );
        assert_eq!(
            requests[1]
                .headers
                .get("mcp-session-id")
                .map(String::as_str),
            Some("session-42")
        );
        assert_eq!(
            requests[1]
                .headers
                .get("mcp-protocol-version")
                .map(String::as_str),
            Some("2025-06-18")
        );
        let last = requests.last().unwrap();
        assert_eq!(last.method, "DELETE");
        assert_eq!(
            last.headers.get("mcp-session-id").map(String::as_str),
            Some("session-42")
        );
    }

    struct AbortOnDrop(Arc<AtomicBool>);

    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct AbortCountOnDrop(Arc<AtomicUsize>);

    impl Drop for AbortCountOnDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn aborts_an_in_flight_http_request_when_the_acp_call_is_interrupted() {
        let started = Arc::new(Semaphore::new(0));
        let aborted = Arc::new(AtomicBool::new(false));
        let fetch_started = Arc::clone(&started);
        let fetch_aborted = Arc::clone(&aborted);
        let fetch: FetchImplementation = Arc::new(move |_request: FetchRequest| {
            let started = Arc::clone(&fetch_started);
            let aborted = Arc::clone(&fetch_aborted);
            Box::pin(async move {
                let _guard = AbortOnDrop(aborted);
                started.add_permits(1);
                let response: Result<FetchResponse, AcpMcpOverAcpError> =
                    std::future::pending().await;
                response
            })
        });
        let bridge = make_acp_mcp_over_acp_bridge(AcpMcpOverAcpBridgeOptions {
            endpoint: "http://127.0.0.1:1/mcp".to_owned(),
            authorization: "Bearer bridge-test".to_owned(),
            allocate_connection_id: fixed_allocator("connection-1"),
            fetch_implementation: Some(fetch),
        });
        let connected = bridge.connect(&json!({"serverId": "t3-code"})).unwrap();
        let connection_id = connected["connectionId"].as_str().unwrap().to_owned();
        let request = tokio::spawn(async move {
            bridge
                .message(&json!({"connectionId": connection_id, "method": "tools/list"}))
                .await
        });
        wait_permit(&started).await;
        request.abort();
        let _ = request.await;
        for _ in 0..100 {
            if aborted.load(Ordering::SeqCst) {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(aborted.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn answers_a_call_while_a_long_call_on_the_same_connection_is_pending() {
        let wait_started = Arc::new(Semaphore::new(0));
        let wait_response = Arc::new(Semaphore::new(0));
        let fetch_wait_started = Arc::clone(&wait_started);
        let fetch_wait_response = Arc::clone(&wait_response);
        let fetch: FetchImplementation = Arc::new(move |request: FetchRequest| {
            let wait_started = Arc::clone(&fetch_wait_started);
            let wait_response = Arc::clone(&fetch_wait_response);
            Box::pin(async move {
                let body = request_body(&request).unwrap_or(Value::Null);
                let id = body.get("id").cloned().unwrap_or(Value::Null);
                let method = body.get("method").and_then(Value::as_str).unwrap_or("");
                if method == "initialize" {
                    return Ok(json_response(id, json!({"protocolVersion": "2025-06-18"})));
                }
                if method == "tools/call" {
                    wait_started.add_permits(1);
                    wait_response.acquire().await.unwrap().forget();
                    return Ok(json_response(id, json!({"content": []})));
                }
                Ok(json_response(id, json!({"tools": []})))
            })
        });
        let bridge = Arc::new(make_acp_mcp_over_acp_bridge(AcpMcpOverAcpBridgeOptions {
            endpoint: "http://127.0.0.1:1/mcp".to_owned(),
            authorization: "Bearer bridge-test".to_owned(),
            allocate_connection_id: fixed_allocator("connection-1"),
            fetch_implementation: Some(fetch),
        }));
        let connected = bridge.connect(&json!({"serverId": "t3-code"})).unwrap();
        let connection_id = connected["connectionId"].as_str().unwrap().to_owned();
        bridge
            .message(&json!({"connectionId": connection_id, "method": "initialize"}))
            .await
            .unwrap();

        let wait_bridge = Arc::clone(&bridge);
        let wait_connection_id = connection_id.clone();
        let wait = tokio::spawn(async move {
            wait_bridge
                .message(&json!({
                    "connectionId": wait_connection_id,
                    "method": "tools/call",
                    "params": {"name": "t3_thread_wait"}
                }))
                .await
        });
        wait_permit(&wait_started).await;
        let list = tokio::time::timeout(
            Duration::from_secs(1),
            bridge.message(&json!({"connectionId": connection_id, "method": "tools/list"})),
        )
        .await
        .expect("tools/list must not wait for tools/call")
        .unwrap();
        assert_eq!(list, json!({"tools": []}));
        wait_response.add_permits(1);
        assert_eq!(wait.await.unwrap().unwrap(), json!({"content": []}));
    }

    #[tokio::test]
    async fn closes_all_mcp_sessions_within_one_disconnect_timeout_during_runtime_cleanup() {
        let (started_tx, mut started_rx) = mpsc::unbounded_channel::<()>();
        let aborted = Arc::new(AtomicUsize::new(0));
        let fetch_aborted = Arc::clone(&aborted);
        let fetch: FetchImplementation = Arc::new(move |request: FetchRequest| {
            let started_tx = started_tx.clone();
            let aborted = Arc::clone(&fetch_aborted);
            Box::pin(async move {
                if request.method == "DELETE" {
                    let _guard = AbortCountOnDrop(aborted);
                    let _ = started_tx.send(());
                    let response: Result<FetchResponse, AcpMcpOverAcpError> =
                        std::future::pending().await;
                    return response;
                }
                let body = request_body(&request).unwrap_or(Value::Null);
                let id = body.get("id").cloned().unwrap_or(Value::Null);
                Ok(json_response(id, json!({"protocolVersion": "2025-06-18"})))
            })
        });
        let next_id = Arc::new(AtomicUsize::new(1));
        let allocator_counter = Arc::clone(&next_id);
        let bridge = make_acp_mcp_over_acp_bridge_with_timeout_for_test(
            AcpMcpOverAcpBridgeOptions {
                endpoint: "http://127.0.0.1:1/mcp".to_owned(),
                authorization: "Bearer bridge-test".to_owned(),
                allocate_connection_id: Arc::new(move || {
                    format!(
                        "connection-{}",
                        allocator_counter.fetch_add(1, Ordering::SeqCst)
                    )
                }),
                fetch_implementation: Some(fetch),
            },
            Duration::from_millis(100),
        );
        let mut ids = Vec::new();
        for _ in 0..16 {
            let connected = bridge.connect(&json!({"serverId": "t3-code"})).unwrap();
            let connection_id = connected["connectionId"].as_str().unwrap().to_owned();
            bridge
                .message(&json!({"connectionId": connection_id, "method": "initialize"}))
                .await
                .unwrap();
            ids.push(connection_id);
        }
        let too_many = bridge.connect(&json!({"serverId": "t3-code"})).unwrap_err();
        assert_eq!(too_many.message, "Too many MCP-over-ACP connections.");

        let started = Instant::now();
        bridge.dispose().await;
        let elapsed = started.elapsed();
        let mut started_count = 0usize;
        while started_rx.try_recv().is_ok() {
            started_count += 1;
        }
        assert_eq!(started_count, 16);
        assert_eq!(aborted.load(Ordering::SeqCst), 16);
        assert!(elapsed < Duration::from_secs(1));
        assert!(
            bridge
                .disconnect(&json!({"connectionId": ids[0]}))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn rejects_unknown_servers_connections_and_oversized_messages() {
        let fetch: FetchImplementation = Arc::new(|_request: FetchRequest| {
            Box::pin(async { Ok(encode_response(202, None, "", &[])) })
        });
        let bridge = make_acp_mcp_over_acp_bridge(AcpMcpOverAcpBridgeOptions {
            endpoint: "http://127.0.0.1:1/mcp".to_owned(),
            authorization: "Bearer bridge-test".to_owned(),
            allocate_connection_id: fixed_allocator("connection-1"),
            fetch_implementation: Some(fetch),
        });
        let unknown_server = bridge.connect(&json!({"serverId": "other"})).unwrap_err();
        assert_eq!(unknown_server.message, "Unknown ACP MCP server \"other\".");
        let unknown_connection = bridge
            .message(&json!({"connectionId": "missing", "method": "tools/list"}))
            .await
            .unwrap_err();
        assert_eq!(
            unknown_connection.message,
            "Unknown MCP-over-ACP connection \"missing\"."
        );
        let connected = bridge.connect(&json!({"serverId": "t3-code"})).unwrap();
        let connection_id = connected["connectionId"].as_str().unwrap().to_owned();
        let failure = bridge
            .message(&json!({
                "connectionId": connection_id,
                "method": "tools/call",
                "params": {"payload": "x".repeat(8 * 1024 * 1024)}
            }))
            .await
            .unwrap_err();
        assert!(failure.message.contains("exceeds 8 MiB"));
    }

    fn make_acp_mcp_over_acp_bridge_with_timeout_for_test(
        options: AcpMcpOverAcpBridgeOptions,
        timeout: Duration,
    ) -> AcpMcpOverAcpBridge {
        make_with_timeout(options, timeout)
    }
}
