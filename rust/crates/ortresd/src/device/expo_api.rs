#![allow(dead_code)]
#![allow(clippy::result_large_err)]
#![allow(clippy::type_complexity)]

//! Port of `apps/server/src/device/ExpoApi.ts`.
//!
//! The Effect GraphQL/HTTP client is mapped to a small injected HTTP closure and plain JSON
//! decoding. Query documents come from `apps/server/src/device/ExpoApi.graphql`.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::timeout;

pub const EXPO_GRAPHQL_URL: &str = "https://api.expo.dev/graphql";
pub const REQUEST_TIMEOUT: &str = "30 seconds";

const T3_EXPO_VIEWER_QUERY: &str = "query T3ExpoViewer { meActor { __typename ... on UserActor { username } ... on Robot { firstName } accounts { name appsPaginated(first: 100) { edges { node { id fullName } } } } } }";
const T3_CREATE_EAS_SIMULATOR_SESSION_MUTATION: &str = "mutation T3CreateEasSimulatorSession($input: CreateDeviceRunSessionInput!) { deviceRunSession { createDeviceRunSession(deviceRunSessionInput: $input) { id } } }";
const T3_EAS_SIMULATOR_SESSION_QUERY: &str = "query T3EasSimulatorSession($id: ID!) { deviceRunSessions { byId(deviceRunSessionId: $id) { id status remoteConfig { __typename ... on AgentDeviceRunSessionRemoteConfig { agentDeviceRemoteSessionUrl agentDeviceRemoteSessionToken webPreviewToken previewApiUrl } } } } }";
const T3_ACTIVE_EAS_SIMULATOR_SESSIONS_QUERY: &str = "query T3ActiveEasSimulatorSessions($appId: String!, $filter: DeviceRunSessionFilterInput) { app { byId(appId: $appId) { deviceRunSessionsPaginated(first: 50, filter: $filter) { edges { node { id status name } } } } } }";
const T3_STOP_EAS_SIMULATOR_SESSION_MUTATION: &str = "mutation T3StopEasSimulatorSession($id: ID!) { deviceRunSession { ensureDeviceRunSessionStopped(deviceRunSessionId: $id) { id status } } }";

pub type BoxError = Arc<dyn std::error::Error + Send + Sync>;
pub type HttpClientFn = Arc<
    dyn Fn(
            HttpClientRequest,
        ) -> Pin<Box<dyn Future<Output = Result<HttpClientResponse, BoxError>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientRequest {
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpoCredentialSource {
    Settings,
    Env,
    EasLogin,
}

impl ExpoCredentialSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ExpoCredentialSource::Settings => "settings",
            ExpoCredentialSource::Env => "env",
            ExpoCredentialSource::EasLogin => "eas-login",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoCredentialHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoCredential {
    pub source: ExpoCredentialSource,
    pub header: ExpoCredentialHeader,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoNotSignedInError;

impl ExpoNotSignedInError {
    pub fn tag(&self) -> &'static str {
        "ExpoNotSignedInError"
    }

    pub fn message(&self) -> &'static str {
        "No Expo credential on the server: save an access token for this host, set EXPO_TOKEN, or run `eas login`."
    }
}

impl fmt::Display for ExpoNotSignedInError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ExpoNotSignedInError {}

fn credential_source_name(source: ExpoCredentialSource) -> &'static str {
    match source {
        ExpoCredentialSource::Settings => "The access token saved for this host",
        ExpoCredentialSource::Env => "EXPO_TOKEN",
        ExpoCredentialSource::EasLogin => "The eas login session",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoInvalidCredentialError {
    pub source: ExpoCredentialSource,
}

impl ExpoInvalidCredentialError {
    pub fn tag(&self) -> &'static str {
        "ExpoInvalidCredentialError"
    }

    pub fn message(&self) -> String {
        format!(
            "{} is not a usable Expo credential. Replace it.",
            credential_source_name(self.source)
        )
    }
}

impl fmt::Display for ExpoInvalidCredentialError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ExpoInvalidCredentialError {}

fn is_usable_credential(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

fn credential(
    source: ExpoCredentialSource,
    header: &str,
    value: &str,
) -> Result<ExpoCredential, ExpoInvalidCredentialError> {
    if !is_usable_credential(value) {
        return Err(ExpoInvalidCredentialError { source });
    }
    let header_value = if header == "authorization" {
        format!("Bearer {value}")
    } else {
        value.to_string()
    };
    Ok(ExpoCredential {
        source,
        header: ExpoCredentialHeader {
            name: header.to_string(),
            value: header_value,
        },
    })
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ExpoApiError {
    pub operation: String,
    pub detail: Option<String>,
    pub rejected: Option<bool>,
    pub status: Option<i64>,
}

impl ExpoApiError {
    pub fn tag(&self) -> &'static str {
        "ExpoApiError"
    }

    pub fn message(&self) -> String {
        let suffix = match &self.detail {
            Some(detail) if !detail.is_empty() => format!(": {detail}"),
            _ => ".".to_string(),
        };
        format!("Expo could not {}{suffix}", self.operation)
    }
}

impl fmt::Display for ExpoApiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ExpoApiError {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpoStateAuth {
    session_secret: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExpoState {
    auth: Option<ExpoStateAuth>,
}

fn decode_expo_state(text: &str) -> Option<ExpoState> {
    let value: Value = serde_json::from_str(text).ok()?;
    let object = value.as_object()?;
    let auth = match object.get("auth") {
        None | Some(Value::Null) => None,
        Some(Value::Object(auth_object)) => {
            let session_secret = match auth_object.get("sessionSecret") {
                None | Some(Value::Null) => None,
                Some(Value::String(secret)) => Some(secret.clone()),
                Some(_) => return None,
            };
            Some(ExpoStateAuth { session_secret })
        }
        Some(_) => return None,
    };
    Some(ExpoState { auth })
}

pub fn resolve_expo_credential(
    saved_token: &str,
    environment: &HashMap<String, String>,
    home_directory: &str,
) -> Result<ExpoCredential, BoxError> {
    let saved = saved_token.trim();
    if !saved.is_empty() {
        return credential(ExpoCredentialSource::Settings, "authorization", saved)
            .map_err(|error| Arc::new(error) as BoxError);
    }
    if let Some(from_env) = environment
        .get("EXPO_TOKEN")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        return credential(ExpoCredentialSource::Env, "authorization", from_env)
            .map_err(|error| Arc::new(error) as BoxError);
    }
    let state_path = std::path::Path::new(home_directory)
        .join(".expo")
        .join("state.json");
    let state = std::fs::read_to_string(state_path)
        .ok()
        .and_then(|text| decode_expo_state(&text));
    let secret = state
        .and_then(|state| state.auth)
        .and_then(|auth| auth.session_secret)
        .map(|secret| secret.trim().to_string())
        .filter(|secret| !secret.is_empty());
    let Some(secret) = secret else {
        return Err(Arc::new(ExpoNotSignedInError));
    };
    credential(ExpoCredentialSource::EasLogin, "expo-session", &secret)
        .map_err(|error| Arc::new(error) as BoxError)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EasDeviceEndpoint {
    pub url: String,
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EasSessionEndpoints {
    pub agent_device: EasDeviceEndpoint,
    pub preview: Option<EasDeviceEndpoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EasSession {
    pub id: String,
    pub status: String,
    pub endpoints: Option<EasSessionEndpoints>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EasApp {
    pub id: String,
    pub full_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateEasSessionInput {
    pub app_id: String,
    pub platform: String,
    pub name: String,
    pub max_run_time_minutes: i64,
    pub max_idle_time_minutes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeDeviceRunSession {
    pub id: String,
    pub status: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoViewer {
    pub name: String,
    pub apps: Vec<EasApp>,
}

#[derive(Clone)]
struct ExpoAuth {
    credential: ExpoCredential,
}

impl ExpoAuth {
    fn apply(&self, request: &mut HttpClientRequest) {
        request.headers.insert(
            self.credential.header.name.clone(),
            self.credential.header.value.clone(),
        );
    }
}

#[derive(Clone)]
struct ExpoGroup {
    auth: ExpoAuth,
}

impl ExpoGroup {
    fn authorize(&self, request: &mut HttpClientRequest) {
        self.auth.apply(request);
    }
}

struct GraphQlError {
    message: String,
    extensions: Option<Value>,
}

enum GraphQlReason {
    Transport {
        status: Option<i64>,
    },
    Response {
        status: i64,
        errors: Vec<GraphQlError>,
        data: Option<Value>,
    },
    /// Expo answered, but not with what was asked for: a mutation may have run.
    Decode,
}

fn extension_field<'a>(error: &'a GraphQlError, field: &str) -> Option<&'a Value> {
    error
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.get(field))
}

fn to_expo_api_error(
    operation: &str,
    credential: &ExpoCredential,
    reason: GraphQlReason,
) -> ExpoApiError {
    let status = match &reason {
        GraphQlReason::Transport { status } => *status,
        GraphQlReason::Response { status, .. } => Some(*status),
        GraphQlReason::Decode => None,
    };
    let errors: &[GraphQlError] = match &reason {
        GraphQlReason::Response { errors, .. } => errors,
        _ => &[],
    };
    let fault = errors.iter().any(|error| {
        extension_field(error, "isTransient").and_then(Value::as_bool) == Some(true)
            || extension_field(error, "errorType").is_some_and(|error_type| error_type != "USER")
            || extension_field(error, "errorCode").and_then(Value::as_str)
                == Some("INTERNAL_SERVER_ERROR")
    });
    let users_fault = !errors.is_empty()
        && errors.iter().all(|error| {
            extension_field(error, "errorType").and_then(Value::as_str) == Some("USER")
        });
    let uncertain = match &reason {
        GraphQlReason::Response { data, .. } => {
            fault
                || data
                    .as_ref()
                    .is_some_and(|data| !(data.is_null() && users_fault))
        }
        _ => false,
    };
    let rejected = status.is_some_and(|status| {
        status < 500
            && !uncertain
            && (status >= 400 || matches!(reason, GraphQlReason::Response { .. }))
    });
    let secret = credential.header.value.as_str();
    let token = secret.strip_prefix("Bearer ").unwrap_or(secret);
    let scrub = |text: &str| {
        text.replace(secret, "[redacted]")
            .replace(token, "[redacted]")
            .chars()
            .take(300)
            .collect::<String>()
    };
    let failure = |detail: String| ExpoApiError {
        operation: operation.to_string(),
        detail: Some(scrub(&detail)),
        rejected: Some(rejected),
        status,
    };
    if status == Some(401) || status == Some(403) {
        let what = if credential.source == ExpoCredentialSource::EasLogin {
            "eas login session"
        } else {
            "access token"
        };
        return failure(format!(
            "the {what} was rejected (HTTP {})",
            status.unwrap_or_default()
        ));
    }
    match reason {
        GraphQlReason::Response { errors, .. } => failure(
            errors
                .iter()
                .map(|error| error.message.as_str())
                .collect::<Vec<_>>()
                .join("; "),
        ),
        GraphQlReason::Transport { status } => failure(match status {
            None => "Expo's API is unreachable".to_string(),
            Some(status) => format!("unexpected response (HTTP {status})"),
        }),
        GraphQlReason::Decode => failure("unexpected response".to_string()),
    }
}

fn to_session(session: &Value) -> Option<EasSession> {
    let object = session.as_object()?;
    let id = object.get("id")?.as_str()?.to_string();
    let status = object.get("status")?.as_str()?.to_string();
    let endpoints = match object.get("remoteConfig")? {
        Value::Null => None,
        Value::Object(remote) => {
            if remote.get("__typename").and_then(Value::as_str)
                != Some("AgentDeviceRunSessionRemoteConfig")
            {
                None
            } else {
                let agent_url = remote
                    .get("agentDeviceRemoteSessionUrl")
                    .and_then(Value::as_str)?
                    .to_string();
                let agent_token = remote
                    .get("agentDeviceRemoteSessionToken")
                    .and_then(Value::as_str)?
                    .to_string();
                let preview = match (remote.get("previewApiUrl"), remote.get("webPreviewToken")) {
                    (Some(Value::String(url)), Some(Value::String(token)))
                        if !url.is_empty() && !token.is_empty() =>
                    {
                        Some(EasDeviceEndpoint {
                            url: url.clone(),
                            token: token.clone(),
                        })
                    }
                    (
                        Some(Value::Null | Value::String(_)),
                        Some(Value::Null | Value::String(_)),
                    ) => None,
                    _ => return None,
                };
                Some(EasSessionEndpoints {
                    agent_device: EasDeviceEndpoint {
                        url: agent_url,
                        token: agent_token,
                    },
                    preview,
                })
            }
        }
        _ => return None,
    };
    Some(EasSession {
        id,
        status,
        endpoints,
    })
}

/// Effect's `GraphQLError` schema: `None` for an entry it does not decode.
fn parse_error(entry: &Value) -> Option<GraphQlError> {
    let error = entry.as_object()?;
    let message = error.get("message")?.as_str()?.to_string();
    let is_position = |value: &Value| value["line"].is_number() && value["column"].is_number();
    let each = |field: &str, is_valid: &dyn Fn(&Value) -> bool| match error.get(field) {
        None => true,
        Some(value) => (value.as_array()).is_some_and(|items| items.iter().all(is_valid)),
    };
    let is_valid = each("locations", &is_position)
        && each("path", &|step| step.is_string() || step.is_number())
        && error.get("extensions").is_none_or(Value::is_object);
    is_valid.then(|| GraphQlError {
        message,
        extensions: error.get("extensions").cloned(),
    })
}

/// What Effect's GraphQL client makes of a JSON answer: `readResponse`, `decodeResponse` and
/// `decodeStrict`.
fn classify_response(status: u16, body: &[u8]) -> Result<Value, GraphQlReason> {
    let is_ok = (200..300).contains(&status);
    let status = i64::from(status);
    let transport = GraphQlReason::Transport {
        status: Some(status),
    };
    let Ok(body) = serde_json::from_slice::<Value>(body) else {
        return Err(transport);
    };
    let (data, errors) = (body.get("data"), body.get("errors"));
    let is_graphql = (data.is_some() || errors.is_some())
        && errors.is_none_or(Value::is_array)
        && data.is_none_or(|data| data.is_null() || data.is_object());
    if !is_graphql && !is_ok {
        return Err(transport);
    }
    let errors: Option<Vec<GraphQlError>> = match errors {
        None => Some(Vec::new()),
        Some(errors) => {
            (errors.as_array()).and_then(|errors| errors.iter().map(parse_error).collect())
        }
    };
    let has_valid_extensions = body.get("extensions").is_none_or(Value::is_object);
    let Some(errors) = errors.filter(|_| body.is_object() && has_valid_extensions) else {
        return Err(GraphQlReason::Decode);
    };
    if !errors.is_empty() {
        return Err(GraphQlReason::Response {
            status,
            errors,
            data: data.cloned(),
        });
    }
    if !is_ok {
        return Err(transport);
    }
    (data.filter(|data| !data.is_null()).cloned()).ok_or(GraphQlReason::Decode)
}

#[derive(Clone)]
pub struct ExpoApi {
    http: HttpClientFn,
    credential: ExpoCredential,
    group: ExpoGroup,
}

impl ExpoApi {
    async fn call(
        &self,
        operation: &str,
        query: &str,
        variables: Value,
    ) -> Result<Value, ExpoApiError> {
        let mut body = Map::new();
        body.insert("query".to_string(), json!(query));
        body.insert("variables".to_string(), variables);
        let mut request = HttpClientRequest {
            method: "POST".to_string(),
            url: EXPO_GRAPHQL_URL.to_string(),
            headers: BTreeMap::new(),
            body: Some(Value::Object(body)),
        };
        self.group.authorize(&mut request);
        let duration = Duration::from_secs(30);
        let response = match timeout(duration, (self.http)(request)).await {
            Ok(Ok(response)) => response,
            Ok(Err(_error)) => {
                return Err(to_expo_api_error(
                    operation,
                    &self.credential,
                    GraphQlReason::Transport { status: None },
                ));
            }
            Err(_) => {
                return Err(ExpoApiError {
                    operation: operation.to_string(),
                    detail: Some("Expo's API did not answer in time".to_string()),
                    rejected: None,
                    status: None,
                });
            }
        };
        match classify_response(response.status, &response.body) {
            Ok(value) => Ok(value),
            Err(reason) => Err(to_expo_api_error(operation, &self.credential, reason)),
        }
    }

    fn decode_error(&self, operation: &str) -> ExpoApiError {
        to_expo_api_error(operation, &self.credential, GraphQlReason::Decode)
    }

    pub async fn viewer(&self) -> Result<ExpoViewer, ExpoApiError> {
        let operation = "read the signed-in account";
        let data = self
            .call(operation, T3_EXPO_VIEWER_QUERY, json!({}))
            .await?;
        let Some(actor_value) = data.get("meActor") else {
            return Err(self.decode_error(operation));
        };
        if actor_value.is_null() {
            return Err(ExpoApiError {
                operation: operation.to_string(),
                detail: Some("no account is signed in".to_string()),
                rejected: None,
                status: None,
            });
        }
        let Some(actor) = actor_value.as_object() else {
            return Err(self.decode_error(operation));
        };
        let Some(typename) = actor.get("__typename").and_then(Value::as_str) else {
            return Err(self.decode_error(operation));
        };
        let name = if actor.contains_key("username") {
            match actor.get("username").and_then(Value::as_str) {
                Some(username) => username.to_string(),
                None => return Err(self.decode_error(operation)),
            }
        } else if actor.contains_key("firstName") {
            match actor.get("firstName") {
                Some(Value::String(first_name)) => first_name.clone(),
                Some(Value::Null) | None => typename.to_string(),
                Some(_) => return Err(self.decode_error(operation)),
            }
        } else {
            typename.to_string()
        };
        let Some(accounts) = actor.get("accounts").and_then(Value::as_array) else {
            return Err(self.decode_error(operation));
        };
        let mut apps = Vec::new();
        for account in accounts {
            let Some(edges) = account
                .get("appsPaginated")
                .and_then(|paginated| paginated.get("edges"))
                .and_then(Value::as_array)
            else {
                return Err(self.decode_error(operation));
            };
            for edge in edges {
                let Some(node) = edge.get("node") else {
                    return Err(self.decode_error(operation));
                };
                let (Some(id), Some(full_name)) = (
                    node.get("id").and_then(Value::as_str),
                    node.get("fullName").and_then(Value::as_str),
                ) else {
                    return Err(self.decode_error(operation));
                };
                apps.push(EasApp {
                    id: id.to_string(),
                    full_name: full_name.to_string(),
                });
            }
        }
        Ok(ExpoViewer { name, apps })
    }

    pub async fn create(&self, input: CreateEasSessionInput) -> Result<String, ExpoApiError> {
        let operation = "start a simulator session";
        let platform = if input.platform == "ios" {
            "IOS"
        } else {
            "ANDROID"
        };
        let variables = json!({
            "input": {
                "appId": input.app_id,
                "platform": platform,
                "type": "AGENT_DEVICE",
                "name": input.name,
                "maxRunTimeMinutes": input.max_run_time_minutes,
                "maxIdleTimeMinutes": input.max_idle_time_minutes,
                "corsOrigins": ["http://localhost"],
            }
        });
        let data = self
            .call(
                operation,
                T3_CREATE_EAS_SIMULATOR_SESSION_MUTATION,
                variables,
            )
            .await?;
        data.pointer("/deviceRunSession/createDeviceRunSession/id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| self.decode_error(operation))
    }

    pub async fn session(&self, id: &str) -> Result<EasSession, ExpoApiError> {
        let operation = "read a simulator session";
        let data = self
            .call(
                operation,
                T3_EAS_SIMULATOR_SESSION_QUERY,
                json!({ "id": id }),
            )
            .await?;
        to_session(
            data.pointer("/deviceRunSessions/byId")
                .ok_or_else(|| self.decode_error(operation))?,
        )
        .ok_or_else(|| self.decode_error(operation))
    }

    pub async fn active_sessions(
        &self,
        app_id: &str,
    ) -> Result<Vec<NodeDeviceRunSession>, ExpoApiError> {
        let operation = "list simulator sessions";
        let data = self
            .call(
                operation,
                T3_ACTIVE_EAS_SIMULATOR_SESSIONS_QUERY,
                json!({
                    "appId": app_id,
                    "filter": { "statuses": ["NEW", "QUEUED", "STARTING", "IN_PROGRESS"] }
                }),
            )
            .await?;
        let Some(edges) = data
            .pointer("/app/byId/deviceRunSessionsPaginated/edges")
            .and_then(Value::as_array)
        else {
            return Err(self.decode_error(operation));
        };
        let mut sessions = Vec::with_capacity(edges.len());
        for edge in edges {
            let Some(node) = edge.get("node") else {
                return Err(self.decode_error(operation));
            };
            let Some(id) = node.get("id").and_then(Value::as_str) else {
                return Err(self.decode_error(operation));
            };
            let Some(status) = node.get("status").and_then(Value::as_str) else {
                return Err(self.decode_error(operation));
            };
            let name = match node.get("name") {
                Some(Value::String(name)) => Some(name.clone()),
                Some(Value::Null) => None,
                _ => return Err(self.decode_error(operation)),
            };
            sessions.push(NodeDeviceRunSession {
                id: id.to_string(),
                status: status.to_string(),
                name,
            });
        }
        Ok(sessions)
    }

    pub async fn stop(&self, id: &str) -> Result<String, ExpoApiError> {
        let operation = "stop a simulator session";
        let data = self
            .call(
                operation,
                T3_STOP_EAS_SIMULATOR_SESSION_MUTATION,
                json!({ "id": id }),
            )
            .await?;
        data.pointer("/deviceRunSession/ensureDeviceRunSessionStopped/status")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| self.decode_error(operation))
    }
}

pub fn make_expo_api(http: HttpClientFn, credential: ExpoCredential) -> ExpoApi {
    let group = ExpoGroup {
        auth: ExpoAuth {
            credential: credential.clone(),
        },
    };
    ExpoApi {
        http,
        credential,
        group,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;

    fn header(credential: &ExpoCredential) -> (ExpoCredentialSource, &str, &str) {
        (
            credential.source,
            credential.header.name.as_str(),
            credential.header.value.as_str(),
        )
    }

    #[test]
    fn prefer_the_saved_token_then_expo_token_then_the_eas_login_session() {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().to_string_lossy().into_owned();
        let expo_dir = std::path::Path::new(&home).join(".expo");
        std::fs::create_dir_all(&expo_dir).unwrap();
        let state_path = expo_dir.join("state.json");
        std::fs::write(
            &state_path,
            r#"{"auth":{"sessionSecret":"session-secret","username":"julius"}}"#,
        )
        .unwrap();
        let mut env_token = HashMap::new();
        env_token.insert("EXPO_TOKEN".to_string(), "env-token".to_string());
        let safe = credential(ExpoCredentialSource::Settings, "authorization", "saved").unwrap();
        assert_eq!(
            header(&resolve_expo_credential(" saved ", &env_token, &home).unwrap()),
            (
                ExpoCredentialSource::Settings,
                "authorization",
                "Bearer saved"
            )
        );
        assert_eq!(
            header(&resolve_expo_credential("", &env_token, &home).unwrap()),
            (
                ExpoCredentialSource::Env,
                "authorization",
                "Bearer env-token"
            )
        );
        assert_eq!(
            header(&resolve_expo_credential("", &HashMap::new(), &home).unwrap()),
            (
                ExpoCredentialSource::EasLogin,
                "expo-session",
                "session-secret"
            )
        );
        std::fs::write(&state_path, r#"{"auth":null}"#).unwrap();
        let missing =
            resolve_expo_credential("", &HashMap::new(), &home).expect_err("missing credential");
        assert!(missing.to_string().contains("eas login"));
        assert_eq!(safe.header.value, "Bearer saved");
        assert_eq!(ExpoNotSignedInError.tag(), "ExpoNotSignedInError");
    }

    #[test]
    fn refuses_the_redacted_placeholder_without_echoing_it() {
        let saved = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";
        let home = std::env::temp_dir();
        let error = resolve_expo_credential(saved, &HashMap::new(), &home.to_string_lossy())
            .expect_err("invalid placeholder");
        assert!(error.downcast_ref::<ExpoInvalidCredentialError>().is_some());
        assert!(!error.to_string().contains(saved));
    }

    #[test]
    fn refuses_a_pasted_newline_without_echoing_it() {
        let saved = "abc\ndef";
        let home = std::env::temp_dir();
        let error = resolve_expo_credential(saved, &HashMap::new(), &home.to_string_lossy())
            .expect_err("invalid newline");
        assert!(error.downcast_ref::<ExpoInvalidCredentialError>().is_some());
        assert!(!error.to_string().contains(saved));
        assert!(!error.to_string().contains("abc def"));
    }

    #[test]
    fn refuses_a_malformed_expo_token_without_echoing_it() {
        let mut env = HashMap::new();
        env.insert("EXPO_TOKEN".to_string(), "abc def".to_string());
        let home = std::env::temp_dir();
        let error = resolve_expo_credential("", &env, &home.to_string_lossy())
            .expect_err("invalid env token");
        assert!(error.downcast_ref::<ExpoInvalidCredentialError>().is_some());
        assert!(!error.to_string().contains("abc def"));
    }

    fn static_http(status: u16, body: &str) -> HttpClientFn {
        let bytes = body.as_bytes().to_vec();
        Arc::new(move |_request| {
            let bytes = bytes.clone();
            Box::pin(async move {
                Ok(HttpClientResponse {
                    status,
                    body: bytes,
                })
            })
        })
    }

    fn recording_http(
        status: u16,
        body: &str,
    ) -> (HttpClientFn, Arc<Mutex<Vec<HttpClientRequest>>>) {
        let bytes = body.as_bytes().to_vec();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorder = requests.clone();
        let http: HttpClientFn = Arc::new(move |request: HttpClientRequest| {
            recorder.lock().unwrap().push(request);
            let bytes = bytes.clone();
            Box::pin(async move {
                Ok(HttpClientResponse {
                    status,
                    body: bytes,
                })
            })
        });
        (http, requests)
    }

    fn failing_http() -> HttpClientFn {
        Arc::new(|_request| {
            Box::pin(async {
                Err(Arc::new(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "connection reset",
                )) as BoxError)
            })
        })
    }

    fn eas_login_credential() -> ExpoCredential {
        ExpoCredential {
            source: ExpoCredentialSource::EasLogin,
            header: ExpoCredentialHeader {
                name: "expo-session".to_string(),
                value: "session-secret".to_string(),
            },
        }
    }

    #[tokio::test]
    async fn sends_the_credential_and_reads_session_endpoints_once_the_simulator_is_ready() {
        let (http, requests) = recording_http(
            200,
            r#"{"data":{"deviceRunSessions":{"byId":{"id":"session-1","status":"IN_PROGRESS","remoteConfig":{"__typename":"AgentDeviceRunSessionRemoteConfig","agentDeviceRemoteSessionUrl":"https://agent.test","agentDeviceRemoteSessionToken":"agent-token","webPreviewToken":"preview-token","previewApiUrl":"https://preview.test?token=preview-token"}}}}}"#,
        );
        let api = make_expo_api(http, eas_login_credential());
        let session = api.session("session-1").await.unwrap();
        let requests = requests.lock().unwrap();
        assert_eq!(
            requests[0].headers.get("expo-session").unwrap(),
            "session-secret"
        );
        assert_eq!(
            requests[0].body.as_ref().unwrap()["variables"]["id"],
            json!("session-1")
        );
        let query = requests[0].body.as_ref().unwrap()["query"].as_str();
        assert!(query.unwrap().contains("remoteConfig { __typename "));
        assert_eq!(session.status, "IN_PROGRESS");
        let endpoints = session.endpoints.unwrap();
        assert_eq!(endpoints.agent_device.url, "https://agent.test");
        assert_eq!(endpoints.agent_device.token, "agent-token");
        let preview = endpoints.preview.unwrap();
        assert_eq!(preview.url, "https://preview.test?token=preview-token");
        assert_eq!(preview.token, "preview-token");
    }

    #[tokio::test]
    async fn keeps_the_credential_out_of_errors_when_expo_is_unreachable() {
        let api = make_expo_api(failing_http(), eas_login_credential());
        let error = api.viewer().await.expect_err("unreachable");
        assert!(error.message().contains("Expo's API is unreachable"));
        assert!(
            !serde_json::to_string(&error)
                .unwrap()
                .contains("session-secret")
        );
        assert_eq!(error.rejected, Some(false));
    }

    #[tokio::test]
    async fn reports_graphql_errors_and_rejected_credentials_as_expo_failures() {
        let stop = |http: HttpClientFn| async move {
            make_expo_api(http, eas_login_credential())
                .stop("session-1")
                .await
                .expect_err("failed stop")
        };
        let graph_ql = stop(static_http(
            200,
            r#"{"errors":[{"message":"Feature not enabled"}]}"#,
        ))
        .await;
        assert_eq!(
            graph_ql.message(),
            "Expo could not stop a simulator session: Feature not enabled"
        );
        let rejected = stop(static_http(401, "no")).await;
        assert_eq!(
            rejected.message(),
            "Expo could not stop a simulator session: the eas login session was rejected (HTTP 401)"
        );
        let server_error = stop(static_http(
            502,
            r#"{"errors":[{"message":"Internal server error"}]}"#,
        ))
        .await;
        assert_eq!(
            server_error.message(),
            "Expo could not stop a simulator session: Internal server error"
        );
        let expo_refusal = stop(static_http(
            200,
            r#"{"errors":[{"message":"Experience with id 0000 does not exist.","extensions":{"code":"INTERNAL_SERVER_ERROR","errorCode":"EXPERIENCE_NOT_FOUND","errorType":"USER","isTransient":false}}],"data":null}"#,
        ))
        .await;
        let internal_error = stop(static_http(
            200,
            r#"{"errors":[{"message":"Something went wrong","extensions":{"errorCode":"INTERNAL_SERVER_ERROR"}}]}"#,
        ))
        .await;
        let transient = stop(static_http(
            200,
            r#"{"errors":[{"message":"Something went wrong","extensions":{"errorCode":"INTERNAL_SERVER_ERROR","isTransient":true}}]}"#,
        ))
        .await;
        let ran = stop(static_http(
            200,
            r#"{"data":{"deviceRunSession":{"stopDeviceRunSession":null}},"errors":[{"message":"Session is already stopping","extensions":{"errorCode":"CONFLICT"}}]}"#,
        ))
        .await;
        let fault = stop(static_http(
            200,
            r#"{"errors":[{"message":"Something went wrong","extensions":{"errorType":"INTERNAL"}}]}"#,
        ))
        .await;
        let echoed_message = format!("Session session-secret is not yours ({})", "x".repeat(400));
        let echoed_body = serde_json::to_string(&json!({
            "errors": [{ "message": echoed_message }]
        }))
        .unwrap();
        let echoed = stop(static_http(200, &echoed_body)).await;
        assert!(echoed.message().contains("Session [redacted] is not yours"));
        assert!(!echoed.message().contains("session-secret"));
        assert!(echoed.message().len() < 400);
        let user_error = stop(static_http(
            200,
            r#"{"errors":[{"message":"Not allowed","extensions":{"errorType":"USER","errorCode":"FORBIDDEN"}}]}"#,
        ))
        .await;
        assert_eq!(
            [
                graph_ql.rejected,
                rejected.rejected,
                user_error.rejected,
                expo_refusal.rejected,
                server_error.rejected,
                internal_error.rejected,
                transient.rejected,
                fault.rejected,
                ran.rejected,
            ],
            [
                Some(true),
                Some(true),
                Some(true),
                Some(true),
                Some(false),
                Some(false),
                Some(false),
                Some(false),
                Some(false),
            ]
        );
    }

    // Not in the TypeScript tests: the rows its comment on `rejected` describes. Only a refusal
    // frees a simulator slot, so an answer that says nothing about the mutation must not be one.
    #[tokio::test]
    async fn an_answer_that_cannot_be_read_is_not_a_refusal() {
        for (status, body, detail, rejected, known_status) in [
            (
                200,
                "not json",
                "unexpected response (HTTP 200)",
                false,
                Some(200),
            ),
            (
                404,
                "not json",
                "unexpected response (HTTP 404)",
                true,
                Some(404),
            ),
            (
                502,
                "not json",
                "unexpected response (HTTP 502)",
                false,
                Some(502),
            ),
            (200, "[]", "unexpected response", false, None),
            (200, "{}", "unexpected response", false, None),
            (200, r#"{"data":null}"#, "unexpected response", false, None),
            (200, r#"{"data":{}}"#, "unexpected response", false, None),
            (200, r#"{"errors":[]}"#, "unexpected response", false, None),
            (
                200,
                r#"{"errors":"Throttled"}"#,
                "unexpected response",
                false,
                None,
            ),
            (
                200,
                r#"{"errors":[{}]}"#,
                "unexpected response",
                false,
                None,
            ),
            (
                429,
                r#"{"errors":"Throttled"}"#,
                "unexpected response (HTTP 429)",
                true,
                Some(429),
            ),
            (
                200,
                r#"{"errors":[{"message":"Odd","extensions":{"errorType":null}}]}"#,
                "Odd",
                false,
                Some(200),
            ),
        ] {
            let api = make_expo_api(static_http(status, body), eas_login_credential());
            let error = api.stop("session-1").await.expect_err("failed stop");
            let name = format!("{status} {body}");
            assert_eq!(error.detail.as_deref(), Some(detail), "{name}");
            assert_eq!(error.rejected, Some(rejected), "{name}");
            assert_eq!(error.status, known_status, "{name}");
        }
    }
}
