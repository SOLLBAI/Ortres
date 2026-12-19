#![allow(dead_code)]
//! Port of `apps/server/src/device/ExpoApi.ts`.
//!
//! The Effect GraphQL client becomes a small GraphQL-over-HTTP call over an
//! injectable `ExpoHttpClient`; `HostProcess` reads come from `ortres-shared`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;

pub const EXPO_GRAPHQL_URL: &str = "https://api.expo.dev/graphql";
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExpoCredentialSource {
    #[serde(rename = "settings")]
    Settings,
    #[serde(rename = "env")]
    Env,
    #[serde(rename = "eas-login")]
    EasLogin,
}

impl ExpoCredentialSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Env => "env",
            Self::EasLogin => "eas-login",
        }
    }

    fn credential_source_name(self) -> &'static str {
        CREDENTIAL_SOURCE_NAMES
            .iter()
            .find(|(source, _)| *source == self.as_str())
            .map(|(_, name)| *name)
            .unwrap_or("")
    }
}

/// `CREDENTIAL_SOURCE_NAMES`.
pub const CREDENTIAL_SOURCE_NAMES: [(&str, &str); 3] = [
    ("settings", "The access token saved for this host"),
    ("env", "EXPO_TOKEN"),
    ("eas-login", "The eas login session"),
];

#[derive(Clone, PartialEq, Eq)]
pub struct ExpoCredentialHeader {
    pub name: String,
    pub value: String,
}

impl std::fmt::Debug for ExpoCredentialHeader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExpoCredentialHeader")
            .field("name", &self.name)
            .field("value", &"[redacted]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoCredential {
    pub source: ExpoCredentialSource,
    pub header: ExpoCredentialHeader,
}

/// `ExpoNotSignedInError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoNotSignedInError;

impl ExpoNotSignedInError {
    pub fn message(&self) -> &'static str {
        "No Expo credential on the server: save an access token for this host, set EXPO_TOKEN, or run `eas login`."
    }
}

impl std::fmt::Display for ExpoNotSignedInError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ExpoNotSignedInError {}

/// `ExpoInvalidCredentialError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoInvalidCredentialError {
    pub source: ExpoCredentialSource,
}

impl ExpoInvalidCredentialError {
    pub fn message(&self) -> String {
        format!(
            "{} is not a usable Expo credential. Replace it.",
            self.source.credential_source_name()
        )
    }
}

impl std::fmt::Display for ExpoInvalidCredentialError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ExpoInvalidCredentialError {}

/// The error union of `resolveExpoCredential`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpoCredentialError {
    NotSignedIn(ExpoNotSignedInError),
    InvalidCredential(ExpoInvalidCredentialError),
}

impl ExpoCredentialError {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::NotSignedIn(_) => "ExpoNotSignedInError",
            Self::InvalidCredential(_) => "ExpoInvalidCredentialError",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::NotSignedIn(error) => error.message().to_string(),
            Self::InvalidCredential(error) => error.message(),
        }
    }
}

impl std::fmt::Display for ExpoCredentialError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ExpoCredentialError {}

/// `credential`.
fn credential(
    source: ExpoCredentialSource,
    header_name: &str,
    value: &str,
) -> Result<ExpoCredential, ExpoInvalidCredentialError> {
    if value.is_empty() || !value.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return Err(ExpoInvalidCredentialError { source });
    }
    let header_value = if header_name == "authorization" {
        format!("Bearer {value}")
    } else {
        value.to_string()
    };
    Ok(ExpoCredential {
        source,
        header: ExpoCredentialHeader {
            name: header_name.to_string(),
            value: header_value,
        },
    })
}

/// `ExpoApiError`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpoApiError {
    pub operation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rejected: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

impl ExpoApiError {
    pub fn message(&self) -> String {
        match &self.detail {
            Some(detail) => format!("Expo could not {}: {detail}", self.operation),
            None => format!("Expo could not {}.", self.operation),
        }
    }
}

impl std::fmt::Display for ExpoApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ExpoApiError {}

/// `ExpoState`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ExpoState {
    pub auth: Option<ExpoAuthState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoAuthState {
    pub session_secret: Option<String>,
}

/// `decodeExpoState`.
pub fn decode_expo_state(text: &str) -> Option<ExpoState> {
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
            Some(ExpoAuthState { session_secret })
        }
        Some(_) => return None,
    };
    Some(ExpoState { auth })
}

fn environment_value<'a>(
    environment: &'a [(String, Option<String>)],
    name: &str,
) -> Option<&'a str> {
    environment
        .iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

fn resolve_expo_credential_with(
    saved_token: &str,
    environment: &[(String, Option<String>)],
    home_directory: &str,
) -> Result<ExpoCredential, ExpoCredentialError> {
    let saved = js_trim(saved_token);
    if !saved.is_empty() {
        return credential(ExpoCredentialSource::Settings, "authorization", saved)
            .map_err(ExpoCredentialError::InvalidCredential);
    }
    if let Some(from_env) = environment_value(environment, "EXPO_TOKEN").map(js_trim)
        && !from_env.is_empty()
    {
        return credential(ExpoCredentialSource::Env, "authorization", from_env)
            .map_err(ExpoCredentialError::InvalidCredential);
    }
    let state_path = std::path::Path::new(home_directory)
        .join(".expo")
        .join("state.json");
    let state = std::fs::read_to_string(state_path)
        .ok()
        .and_then(|text| decode_expo_state(&text));
    let secret = state
        .as_ref()
        .and_then(|state| state.auth.as_ref())
        .and_then(|auth| auth.session_secret.as_deref())
        .map(js_trim)
        .filter(|secret| !secret.is_empty());
    let Some(secret) = secret else {
        return Err(ExpoCredentialError::NotSignedIn(ExpoNotSignedInError));
    };
    credential(ExpoCredentialSource::EasLogin, "expo-session", secret)
        .map_err(ExpoCredentialError::InvalidCredential)
}

/// `resolveExpoCredential`.
pub fn resolve_expo_credential(saved_token: &str) -> Result<ExpoCredential, ExpoCredentialError> {
    let environment = host_process::environment();
    let home_directory = host_process::home_directory();
    resolve_expo_credential_with(saved_token, &environment, &home_directory)
}

/// `EasSessionStatus` (alias of the generated `DeviceRunSessionStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EasSessionStatus {
    Errored,
    InProgress,
    New,
    Queued,
    Starting,
    Stopped,
}

impl EasSessionStatus {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "ERRORED" => Some(Self::Errored),
            "IN_PROGRESS" => Some(Self::InProgress),
            "NEW" => Some(Self::New),
            "QUEUED" => Some(Self::Queued),
            "STARTING" => Some(Self::Starting),
            "STOPPED" => Some(Self::Stopped),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct EasEndpoint {
    pub url: String,
    pub token: String,
}

impl std::fmt::Debug for EasEndpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EasEndpoint")
            .field("url", &self.url)
            .field("token", &"[redacted]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EasSessionEndpoints {
    pub agent_device: EasEndpoint,
    pub preview: Option<EasEndpoint>,
}

/// `EasSession`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EasSession {
    pub id: String,
    pub status: EasSessionStatus,
    pub endpoints: Option<EasSessionEndpoints>,
}

/// `EasApp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EasApp {
    pub id: String,
    pub full_name: String,
}

/// `CreateEasSessionInput`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateEasSessionInput {
    pub app_id: String,
    pub platform: String,
    pub name: String,
    pub max_run_time_minutes: i64,
    pub max_idle_time_minutes: i64,
}

/// The inferred return of the `viewer` API call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoViewerResult {
    pub name: String,
    pub apps: Vec<EasApp>,
}

/// `ExpoAuth`: attaches the resolved credential header to each request.
#[derive(Clone)]
pub struct ExpoAuth {
    credential: ExpoCredential,
}

impl ExpoAuth {
    pub fn header(&self) -> (&str, &str) {
        (
            self.credential.header.name.as_str(),
            self.credential.header.value.as_str(),
        )
    }
}

/// `ExpoGroup`: the operations in `ExpoApi.graphql`.
pub struct ExpoGroup;

/// A GraphQL protocol reason, matching the `GraphQLClientError` reason used by
/// `toExpoApiError`.
enum ExpoGraphQlReason {
    Transport {
        status: Option<u16>,
    },
    Response {
        status: Option<u16>,
        errors: Vec<Value>,
        data: Option<Value>,
    },
    Encode,
    Other,
}

/// `toExpoApiError`.
fn to_expo_api_error(
    operation: &str,
    credential: &ExpoCredential,
    reason: ExpoGraphQlReason,
) -> ExpoApiError {
    let status = match &reason {
        ExpoGraphQlReason::Transport { status } | ExpoGraphQlReason::Response { status, .. } => {
            *status
        }
        _ => None,
    };
    let errors: &[Value] = match &reason {
        ExpoGraphQlReason::Response { errors, .. } => errors,
        _ => &[],
    };
    let fault = errors.iter().any(|error| {
        let extensions = error.get("extensions");
        extensions
            .and_then(|value| value.get("isTransient"))
            .and_then(Value::as_bool)
            == Some(true)
            || extensions
                .and_then(|value| value.get("errorType"))
                .is_some_and(|error_type| error_type.as_str() != Some("USER"))
            || extensions
                .and_then(|value| value.get("errorCode"))
                .and_then(Value::as_str)
                == Some("INTERNAL_SERVER_ERROR")
    });
    let users_fault = !errors.is_empty()
        && errors.iter().all(|error| {
            error
                .get("extensions")
                .and_then(|value| value.get("errorType"))
                .and_then(Value::as_str)
                == Some("USER")
        });
    let uncertain = match &reason {
        ExpoGraphQlReason::Response { data, .. } => {
            fault || (data.is_some() && !(data.as_ref().is_some_and(Value::is_null) && users_fault))
        }
        _ => false,
    };
    let rejected = matches!(&reason, ExpoGraphQlReason::Encode)
        || (status.is_some_and(|code| {
            code < 500
                && !uncertain
                && (code >= 400 || matches!(&reason, ExpoGraphQlReason::Response { .. }))
        }));
    let secret = credential.header.value.as_str();
    let token = secret.strip_prefix("Bearer ").unwrap_or(secret);
    let scrub = |text: &str| -> String {
        text.replace(secret, "[redacted]")
            .replace(token, "[redacted]")
            .chars()
            .take(300)
            .collect()
    };
    let failure = |detail: String| ExpoApiError {
        operation: operation.to_string(),
        detail: Some(scrub(&detail)),
        rejected: Some(rejected),
        status,
    };
    if matches!(status, Some(401) | Some(403)) {
        let what = if credential.source == ExpoCredentialSource::EasLogin {
            "eas login session"
        } else {
            "access token"
        };
        let code = status.unwrap_or(0);
        return failure(format!("the {what} was rejected (HTTP {code})"));
    }
    match reason {
        ExpoGraphQlReason::Response { .. } => failure(
            errors
                .iter()
                .filter_map(|error| error.get("message").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        ExpoGraphQlReason::Transport { status } => failure(match status {
            None => "Expo's API is unreachable".to_string(),
            Some(code) => format!("unexpected response (HTTP {code})"),
        }),
        ExpoGraphQlReason::Encode => failure("the request could not be encoded".to_string()),
        ExpoGraphQlReason::Other => failure("unexpected response".to_string()),
    }
}

/// `ExpoHttpClient` / `ExpoHttpResponse` model the one HTTP call each GraphQL
/// operation needs. `reqwest::Client` implements it for real calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpoHttpResponse {
    pub status: u16,
    pub body: String,
}

pub trait ExpoHttpClient: Send + Sync {
    fn send(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        body: String,
    ) -> Pin<Box<dyn Future<Output = Result<ExpoHttpResponse, String>> + Send + 'static>>;
}

impl ExpoHttpClient for reqwest::Client {
    fn send(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        body: String,
    ) -> Pin<Box<dyn Future<Output = Result<ExpoHttpResponse, String>> + Send + 'static>> {
        let client = self.clone();
        let url = url.to_string();
        Box::pin(async move {
            let mut request = client.post(&url).body(body);
            for (name, value) in headers {
                request = request.header(name, value);
            }
            let response = request.send().await.map_err(|error| error.to_string())?;
            let status = response.status().as_u16();
            let body = response.text().await.map_err(|error| error.to_string())?;
            Ok(ExpoHttpResponse { status, body })
        })
    }
}

const T3_EXPO_VIEWER_QUERY: &str = r#"query T3ExpoViewer {
  meActor {
    __typename
    ... on UserActor {
      username
    }
    ... on Robot {
      firstName
    }
    accounts {
      name
      appsPaginated(first: 100) {
        edges {
          node {
            id
            fullName
          }
        }
      }
    }
  }
}"#;

const T3_CREATE_EAS_SIMULATOR_SESSION_MUTATION: &str = r#"mutation T3CreateEasSimulatorSession($input: CreateDeviceRunSessionInput!) {
  deviceRunSession {
    createDeviceRunSession(deviceRunSessionInput: $input) {
      id
    }
  }
}"#;

const T3_EAS_SIMULATOR_SESSION_QUERY: &str = r#"query T3EasSimulatorSession($id: ID!) {
  deviceRunSessions {
    byId(deviceRunSessionId: $id) {
      id
      status
      remoteConfig {
        ... on AgentDeviceRunSessionRemoteConfig {
          agentDeviceRemoteSessionUrl
          agentDeviceRemoteSessionToken
          webPreviewToken
          previewApiUrl
        }
      }
    }
  }
}"#;

const T3_ACTIVE_EAS_SIMULATOR_SESSIONS_QUERY: &str = r#"query T3ActiveEasSimulatorSessions($appId: String!, $filter: DeviceRunSessionFilterInput) {
  app {
    byId(appId: $appId) {
      deviceRunSessionsPaginated(first: 50, filter: $filter) {
        edges {
          node {
            id
            status
            name
          }
        }
      }
    }
  }
}"#;

const T3_STOP_EAS_SIMULATOR_SESSION_MUTATION: &str = r#"mutation T3StopEasSimulatorSession($id: ID!) {
  deviceRunSession {
    ensureDeviceRunSessionStopped(deviceRunSessionId: $id) {
      id
      status
    }
  }
}"#;

fn parse_graphql_response(status: u16, body: &str) -> Result<Value, ExpoGraphQlReason> {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let Some(parsed) = parsed else {
        if (200..300).contains(&status) {
            return Err(ExpoGraphQlReason::Other);
        }
        return Err(ExpoGraphQlReason::Response {
            status: Some(status),
            errors: Vec::new(),
            data: None,
        });
    };
    let errors = parsed
        .get("errors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let data = parsed.get("data").cloned();
    if !(200..300).contains(&status) || !errors.is_empty() {
        return Err(ExpoGraphQlReason::Response {
            status: Some(status),
            errors,
            data,
        });
    }
    match data {
        Some(value) if !value.is_null() => Ok(value),
        _ => Err(ExpoGraphQlReason::Other),
    }
}

/// `toSession`.
fn to_session(session: &Value) -> Result<EasSession, ()> {
    let id = session.get("id").and_then(Value::as_str).ok_or(())?;
    let status = session
        .get("status")
        .and_then(Value::as_str)
        .and_then(EasSessionStatus::parse)
        .ok_or(())?;
    let remote = session.get("remoteConfig").filter(|value| !value.is_null());
    let endpoints = match remote {
        Some(remote)
            if remote.get("__typename").and_then(Value::as_str)
                == Some("AgentDeviceRunSessionRemoteConfig") =>
        {
            let agent_device = EasEndpoint {
                url: remote
                    .get("agentDeviceRemoteSessionUrl")
                    .and_then(Value::as_str)
                    .ok_or(())?
                    .to_string(),
                token: remote
                    .get("agentDeviceRemoteSessionToken")
                    .and_then(Value::as_str)
                    .ok_or(())?
                    .to_string(),
            };
            let preview_url = remote.get("previewApiUrl").and_then(Value::as_str);
            let preview_token = remote.get("webPreviewToken").and_then(Value::as_str);
            let preview = match (preview_url, preview_token) {
                (Some(url), Some(token)) if !url.is_empty() && !token.is_empty() => {
                    Some(EasEndpoint {
                        url: url.to_string(),
                        token: token.to_string(),
                    })
                }
                _ => None,
            };
            Some(EasSessionEndpoints {
                agent_device,
                preview,
            })
        }
        _ => None,
    };
    Ok(EasSession {
        id: id.to_string(),
        status,
        endpoints,
    })
}

/// `ExpoApi` (`ReturnType<typeof makeExpoApi>`).
pub struct ExpoApi {
    pub credential: ExpoCredential,
    http: Arc<dyn ExpoHttpClient>,
    auth: ExpoAuth,
}

impl ExpoApi {
    async fn call(
        &self,
        operation: &str,
        query: &str,
        variables: Value,
    ) -> Result<Value, ExpoApiError> {
        let body = match serde_json::to_string(&json!({
            "query": query,
            "variables": variables,
        })) {
            Ok(body) => body,
            Err(_) => {
                return Err(to_expo_api_error(
                    operation,
                    &self.credential,
                    ExpoGraphQlReason::Encode,
                ));
            }
        };
        let (header_name, header_value) = self.auth.header();
        let headers = vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("accept".to_string(), "application/json".to_string()),
            (header_name.to_string(), header_value.to_string()),
        ];
        let request = self.http.send(EXPO_GRAPHQL_URL, headers, body);
        let response = match tokio::time::timeout(REQUEST_TIMEOUT, request).await {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => {
                return Err(to_expo_api_error(
                    operation,
                    &self.credential,
                    ExpoGraphQlReason::Transport { status: None },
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
        match parse_graphql_response(response.status, &response.body) {
            Ok(data) => Ok(data),
            Err(reason) => Err(to_expo_api_error(operation, &self.credential, reason)),
        }
    }

    /// `viewer`.
    pub async fn viewer(&self) -> Result<ExpoViewerResult, ExpoApiError> {
        let data = self
            .call(
                "read the signed-in account",
                T3_EXPO_VIEWER_QUERY,
                json!({}),
            )
            .await?;
        let me_actor = data.get("meActor").cloned().unwrap_or(Value::Null);
        if me_actor.is_null() {
            return Err(ExpoApiError {
                operation: "read the signed-in account".to_string(),
                detail: Some("no account is signed in".to_string()),
                rejected: None,
                status: None,
            });
        }
        let typename = me_actor
            .get("__typename")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let name = if me_actor.get("username").is_some() {
            me_actor
                .get("username")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else if me_actor.get("firstName").is_some() {
            me_actor
                .get("firstName")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or(typename)
        } else {
            typename
        };
        let mut apps = Vec::new();
        for account in me_actor
            .get("accounts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for edge in account
                .get("appsPaginated")
                .and_then(|apps| apps.get("edges"))
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                if let Some(node) = edge.get("node") {
                    let id = node
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let full_name = node
                        .get("fullName")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    apps.push(EasApp { id, full_name });
                }
            }
        }
        Ok(ExpoViewerResult { name, apps })
    }

    /// `create`.
    pub async fn create(&self, input: &CreateEasSessionInput) -> Result<String, ExpoApiError> {
        let platform = if input.platform == "ios" {
            "IOS"
        } else {
            "ANDROID"
        };
        let data = self
            .call(
                "start a simulator session",
                T3_CREATE_EAS_SIMULATOR_SESSION_MUTATION,
                json!({
                    "input": {
                        "appId": input.app_id,
                        "platform": platform,
                        "type": "AGENT_DEVICE",
                        "name": input.name,
                        "maxRunTimeMinutes": input.max_run_time_minutes,
                        "maxIdleTimeMinutes": input.max_idle_time_minutes,
                        "corsOrigins": ["http://localhost"],
                    }
                }),
            )
            .await?;
        data.get("deviceRunSession")
            .and_then(|session| session.get("createDeviceRunSession"))
            .and_then(|created| created.get("id"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| ExpoApiError {
                operation: "start a simulator session".to_string(),
                detail: Some("unexpected response".to_string()),
                rejected: Some(false),
                status: None,
            })
    }

    /// `session`.
    pub async fn session(&self, id: &str) -> Result<EasSession, ExpoApiError> {
        let data = self
            .call(
                "read a simulator session",
                T3_EAS_SIMULATOR_SESSION_QUERY,
                json!({ "id": id }),
            )
            .await?;
        let session = data
            .get("deviceRunSessions")
            .and_then(|sessions| sessions.get("byId"))
            .ok_or_else(|| ExpoApiError {
                operation: "read a simulator session".to_string(),
                detail: Some("unexpected response".to_string()),
                rejected: Some(false),
                status: None,
            })?;
        to_session(session).map_err(|()| ExpoApiError {
            operation: "read a simulator session".to_string(),
            detail: Some("unexpected response".to_string()),
            rejected: Some(false),
            status: None,
        })
    }

    /// `activeSessions`.
    pub async fn active_sessions(&self, app_id: &str) -> Result<Vec<Value>, ExpoApiError> {
        let data = self
            .call(
                "list simulator sessions",
                T3_ACTIVE_EAS_SIMULATOR_SESSIONS_QUERY,
                json!({
                    "appId": app_id,
                    "filter": { "statuses": ["NEW", "QUEUED", "STARTING", "IN_PROGRESS"] },
                }),
            )
            .await?;
        Ok(data
            .get("app")
            .and_then(|app| app.get("byId"))
            .and_then(|app| app.get("deviceRunSessionsPaginated"))
            .and_then(|sessions| sessions.get("edges"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|edge| edge.get("node").cloned())
            .collect())
    }

    /// `stop`.
    pub async fn stop(&self, id: &str) -> Result<EasSessionStatus, ExpoApiError> {
        let data = self
            .call(
                "stop a simulator session",
                T3_STOP_EAS_SIMULATOR_SESSION_MUTATION,
                json!({ "id": id }),
            )
            .await?;
        let status = data
            .get("deviceRunSession")
            .and_then(|session| session.get("ensureDeviceRunSessionStopped"))
            .and_then(|session| session.get("status"))
            .and_then(Value::as_str)
            .and_then(EasSessionStatus::parse);
        status.ok_or_else(|| ExpoApiError {
            operation: "stop a simulator session".to_string(),
            detail: Some("unexpected response".to_string()),
            rejected: Some(false),
            status: None,
        })
    }
}

/// `makeExpoApi`.
pub fn make_expo_api(http: Arc<dyn ExpoHttpClient>, credential: ExpoCredential) -> ExpoApi {
    let auth = ExpoAuth {
        credential: credential.clone(),
    };
    ExpoApi {
        credential,
        http,
        auth,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;
    use tempfile::tempdir;

    use super::*;

    struct MockHttp {
        requests: Arc<Mutex<Vec<(Vec<(String, String)>, Value)>>>,
        responses: Mutex<VecDeque<Result<ExpoHttpResponse, String>>>,
    }

    impl MockHttp {
        fn new(responses: Vec<Result<ExpoHttpResponse, String>>) -> Arc<Self> {
            Arc::new(Self {
                requests: Arc::new(Mutex::new(Vec::new())),
                responses: Mutex::new(responses.into()),
            })
        }

        fn json(status: u16, value: Value) -> Arc<Self> {
            Self::new(vec![Ok(ExpoHttpResponse {
                status,
                body: serde_json::to_string(&value).unwrap(),
            })])
        }

        fn text(status: u16, body: &str) -> Arc<Self> {
            Self::new(vec![Ok(ExpoHttpResponse {
                status,
                body: body.to_string(),
            })])
        }
    }

    impl ExpoHttpClient for MockHttp {
        fn send(
            &self,
            _url: &str,
            headers: Vec<(String, String)>,
            body: String,
        ) -> Pin<Box<dyn Future<Output = Result<ExpoHttpResponse, String>> + Send + 'static>>
        {
            let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            self.requests
                .lock()
                .unwrap()
                .push((headers.clone(), parsed));
            let response = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err("connection reset".to_string()));
            Box::pin(async move { response })
        }
    }

    fn header_value(headers: &[(String, String)], name: &str) -> Option<String> {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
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

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), Some(value.to_string())))
            .collect()
    }

    // ---- ported TS cases ----

    #[test]
    fn prefers_saved_token_then_env_token_then_eas_login_session() {
        let home = tempdir().unwrap();
        let expo_dir = home.path().join(".expo");
        std::fs::create_dir_all(&expo_dir).unwrap();
        std::fs::write(
            expo_dir.join("state.json"),
            r#"{"auth":{"sessionSecret":"session-secret","username":"julius"}}"#,
        )
        .unwrap();
        let home_path = home.path().to_string_lossy().to_string();
        let saved = resolve_expo_credential_with(
            " saved ",
            &env(&[("EXPO_TOKEN", "env-token")]),
            &home_path,
        )
        .unwrap();
        assert_eq!(saved.source, ExpoCredentialSource::Settings);
        assert_eq!(saved.header.name, "authorization");
        assert_eq!(saved.header.value, "Bearer saved");
        let from_env =
            resolve_expo_credential_with("", &env(&[("EXPO_TOKEN", "env-token")]), &home_path)
                .unwrap();
        assert_eq!(from_env.source, ExpoCredentialSource::Env);
        assert_eq!(from_env.header.name, "authorization");
        assert_eq!(from_env.header.value, "Bearer env-token");
        let from_state = resolve_expo_credential_with("", &[], &home_path).unwrap();
        assert_eq!(from_state.source, ExpoCredentialSource::EasLogin);
        assert_eq!(from_state.header.name, "expo-session");
        assert_eq!(from_state.header.value, "session-secret");
        std::fs::write(expo_dir.join("state.json"), r#"{"auth":null}"#).unwrap();
        let missing = resolve_expo_credential_with("", &[], &home_path).unwrap_err();
        assert!(matches!(missing, ExpoCredentialError::NotSignedIn(_)));
        assert!(missing.message().contains("eas login"));
    }

    #[test]
    fn refuses_the_redacted_placeholder_without_echoing_it() {
        let error = resolve_expo_credential_with(
            "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}",
            &[],
            "",
        )
        .unwrap_err();
        assert_eq!(error.tag(), "ExpoInvalidCredentialError");
        assert_eq!(
            error.message(),
            "The access token saved for this host is not a usable Expo credential. Replace it."
        );
        assert!(!error.message().contains('\u{2022}'));
    }

    #[test]
    fn refuses_a_pasted_newline_without_echoing_it() {
        let error = resolve_expo_credential_with("abc\ndef", &[], "").unwrap_err();
        assert_eq!(error.tag(), "ExpoInvalidCredentialError");
        assert_eq!(
            error.message(),
            "The access token saved for this host is not a usable Expo credential. Replace it."
        );
        assert!(!error.message().contains("abc"));
    }

    #[test]
    fn refuses_a_malformed_expo_token_without_echoing_it() {
        let error =
            resolve_expo_credential_with("", &env(&[("EXPO_TOKEN", "abc def")]), "").unwrap_err();
        assert_eq!(error.tag(), "ExpoInvalidCredentialError");
        assert_eq!(
            error.message(),
            "EXPO_TOKEN is not a usable Expo credential. Replace it."
        );
        assert!(!error.message().contains("abc def"));
    }

    #[tokio::test]
    async fn sends_the_credential_and_reads_session_endpoints_once_ready() {
        let http = MockHttp::json(
            200,
            json!({
                "data": {
                    "deviceRunSessions": {
                        "byId": {
                            "id": "session-1",
                            "status": "IN_PROGRESS",
                            "remoteConfig": {
                                "__typename": "AgentDeviceRunSessionRemoteConfig",
                                "agentDeviceRemoteSessionUrl": "https://agent.test",
                                "agentDeviceRemoteSessionToken": "agent-token",
                                "webPreviewToken": "preview-token",
                                "previewApiUrl": "https://preview.test?token=preview-token",
                            },
                        },
                    },
                },
            }),
        );
        let api = make_expo_api(http.clone(), eas_login_credential());
        let session = api.session("session-1").await.unwrap();
        let requests = http.requests.lock().unwrap();
        let (headers, body) = requests.first().unwrap();
        assert_eq!(
            header_value(headers, "expo-session").as_deref(),
            Some("session-secret")
        );
        assert_eq!(body["variables"], json!({ "id": "session-1" }));
        assert_eq!(session.status, EasSessionStatus::InProgress);
        let endpoints = session.endpoints.unwrap();
        assert_eq!(endpoints.agent_device.url, "https://agent.test");
        assert_eq!(endpoints.agent_device.token, "agent-token");
        let preview = endpoints.preview.unwrap();
        assert_eq!(preview.url, "https://preview.test?token=preview-token");
        assert_eq!(preview.token, "preview-token");
    }

    #[tokio::test]
    async fn keeps_the_credential_out_of_errors_when_expo_is_unreachable() {
        let http = MockHttp::new(vec![]);
        let error = make_expo_api(http, eas_login_credential())
            .viewer()
            .await
            .unwrap_err();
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
        let api_for = |http: Arc<MockHttp>| make_expo_api(http, eas_login_credential());
        let graph_q_l = api_for(MockHttp::json(
            200,
            json!({ "errors": [{ "message": "Feature not enabled" }] }),
        ))
        .stop("session-1")
        .await
        .unwrap_err();
        assert_eq!(
            graph_q_l.message(),
            "Expo could not stop a simulator session: Feature not enabled"
        );
        let rejected = api_for(MockHttp::text(401, "no"))
            .stop("session-1")
            .await
            .unwrap_err();
        assert_eq!(
            rejected.message(),
            "Expo could not stop a simulator session: the eas login session was rejected (HTTP 401)"
        );
        let server_error = api_for(MockHttp::json(
            502,
            json!({ "errors": [{ "message": "Internal server error" }] }),
        ))
        .stop("session-1")
        .await
        .unwrap_err();
        assert_eq!(
            server_error.message(),
            "Expo could not stop a simulator session: Internal server error"
        );
        let expo_refusal = api_for(MockHttp::json(
            200,
            json!({
                "errors": [{
                    "message": "Experience with id 0000 does not exist.",
                    "extensions": {
                        "code": "INTERNAL_SERVER_ERROR",
                        "errorCode": "EXPERIENCE_NOT_FOUND",
                        "errorType": "USER",
                        "isTransient": false,
                    },
                }],
                "data": null,
            }),
        ))
        .stop("session-1")
        .await
        .unwrap_err();
        let internal_error = api_for(MockHttp::json(
            200,
            json!({
                "errors": [{
                    "message": "Something went wrong",
                    "extensions": { "errorCode": "INTERNAL_SERVER_ERROR" },
                }],
            }),
        ))
        .stop("session-1")
        .await
        .unwrap_err();
        let transient = api_for(MockHttp::json(
            200,
            json!({
                "errors": [{
                    "message": "Something went wrong",
                    "extensions": { "errorCode": "INTERNAL_SERVER_ERROR", "isTransient": true },
                }],
            }),
        ))
        .stop("session-1")
        .await
        .unwrap_err();
        let ran = api_for(MockHttp::json(
            200,
            json!({
                "data": { "deviceRunSession": { "stopDeviceRunSession": null } },
                "errors": [{
                    "message": "Session is already stopping",
                    "extensions": { "errorCode": "CONFLICT" },
                }],
            }),
        ))
        .stop("session-1")
        .await
        .unwrap_err();
        let fault = api_for(MockHttp::json(
            200,
            json!({
                "errors": [{
                    "message": "Something went wrong",
                    "extensions": { "errorType": "INTERNAL" },
                }],
            }),
        ))
        .stop("session-1")
        .await
        .unwrap_err();
        let echoed_message = format!("Session session-secret is not yours ({})", "x".repeat(400));
        let echoed = api_for(MockHttp::json(
            200,
            json!({ "errors": [{ "message": echoed_message }] }),
        ))
        .stop("session-1")
        .await
        .unwrap_err();
        assert!(echoed.message().contains("Session [redacted] is not yours"));
        assert!(!echoed.message().contains("session-secret"));
        assert!(echoed.message().len() < 400);
        let user_error = api_for(MockHttp::json(
            200,
            json!({
                "errors": [{
                    "message": "Not allowed",
                    "extensions": { "errorType": "USER", "errorCode": "FORBIDDEN" },
                }],
            }),
        ))
        .stop("session-1")
        .await
        .unwrap_err();
        assert_eq!(
            user_error.message(),
            "Expo could not stop a simulator session: Not allowed"
        );
        assert_eq!(
            [
                graph_q_l.rejected,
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
}
