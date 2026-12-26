#![allow(dead_code)]

//! Port of `apps/server/src/provider/CodexChatGptAuth.ts` lines 1–484.
//!
//! Part 1 holds the shared types, decoders, persistence helpers and the state of
//! `makeCodexChatGptAuth`. The rest of the flow (`authenticate`, `access`, `logout`,
//! `controller`, `reconnectProfile`, `exportProfile`, `importProfile`) is part 2.
//!
//! `verifyIdToken` is not ported here: no ID token may be trusted until it is.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderSetupError, is_setup_error as provider_is_setup_error,
};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::Semaphore;

use crate::auth_server_secret_store::ServerSecretStore;
use crate::codex_chat_gpt_session_lock::{WithChatGptSessionLockError, with_chat_gpt_session_lock};
use crate::environment::server_environment::ServerEnvironmentIdentity;
use crate::provider::provider_credential_store::{self, ProviderCredentialStore};

const RESOURCE: &str = "https://api.openai.com/v1";
const REQUIRED_SCOPE: &str = "chatgpt.tokens.use.direct";
const DISCOVERY: &str = "https://auth.openai.com/.well-known/openid-configuration";
const JWKS_CACHE_TTL_MS: f64 = 10.0 * 60.0 * 1000.0;

/// `isSetupError`.
pub fn is_setup_error(error: &(dyn std::error::Error + 'static)) -> bool {
    provider_is_setup_error(error)
}

/// `earliest_refresh_at` of a token response.
#[derive(Debug, Clone, PartialEq)]
pub enum EarliestRefreshAt {
    Number(f64),
    Text(String),
}

/// `TokenResponse`.
#[derive(Clone, PartialEq)]
pub struct TokenResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub token_type: String,
    pub expires_in: i64,
    pub scope: String,
    pub earliest_refresh_at: Option<EarliestRefreshAt>,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenResponse(<redacted>)")
    }
}

/// `Record` and its exported type `CodexChatGptCredentials`.
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexChatGptCredentials {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: f64,
    pub earliest_refresh_at: Option<f64>,
    pub scopes: Vec<String>,
    pub subject: String,
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
}

impl std::fmt::Debug for CodexChatGptCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CodexChatGptCredentials(<redacted>)")
    }
}

/// `Sessions`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Sessions {
    pub active_client_id: Option<String>,
    pub sessions: Vec<CodexChatGptCredentials>,
}

/// `Registration`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Registration {
    pub client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharing_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
}

/// `RegistrationProfiles`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrationProfiles {
    pub profiles: Vec<Registration>,
    pub last_client_id: Option<String>,
}

/// The `Schema.Union([RegistrationProfiles, Registration])` result of `decodeRegistration`.
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedRegistration {
    Profiles(RegistrationProfiles),
    Registration(Registration),
}

/// The `Schema.Union([Sessions, Record])` result of `decodeSessions`.
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedSessions {
    Sessions(Sessions),
    Record(CodexChatGptCredentials),
}

/// `Discovery`.
#[derive(Debug, Clone, PartialEq)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    pub revocation_endpoint: Option<String>,
}

/// `OAuthError`.
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthError {
    pub error: String,
}

/// `IdTokenClaims`.
#[derive(Debug, Clone, PartialEq)]
pub struct IdTokenClaims {
    pub sub: String,
    pub nonce: Option<Value>,
    pub email: Option<Value>,
}

/// `Jwks.KeySet`: one JSON Web Key object per entry.
#[derive(Debug, Clone, PartialEq)]
pub struct KeySet {
    pub keys: Vec<Map<String, Value>>,
}

impl std::fmt::Debug for ChatGptReconnectProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChatGptReconnectProfile(<redacted>)")
    }
}

/// `ChatGptReconnectProfile` (`packages/contracts/src/providerSetup.ts`).
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatGptReconnectProfile {
    pub client_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sharing_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id_token_hint: Option<String>,
}

/// `ChatGptTransferredProfile` (`packages/contracts/src/providerSetup.ts`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatGptTransferredProfile {
    pub registration: ChatGptReconnectProfile,
    pub credentials: CodexChatGptCredentials,
}

/// The inline options of `makeCodexChatGptAuth`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexChatGptAuthOptions {
    pub instance_id: String,
    pub discovery_url: Option<String>,
    pub resource: Option<String>,
    pub default_return_url: Option<String>,
    pub reconnect_profile: Option<ChatGptReconnectProfile>,
    pub expected_profile_key: Option<String>,
}

fn invalid() -> String {
    "invalid".to_owned()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn as_object(raw: &Value) -> Result<&Map<String, Value>, String> {
    raw.as_object().ok_or_else(invalid)
}

fn required_string(object: &Map<String, Value>, key: &str) -> Result<String, String> {
    match object.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        _ => Err(key.to_owned()),
    }
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(key.to_owned()),
    }
}

fn nullable_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match object.get(key) {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        _ => Err(key.to_owned()),
    }
}

fn optional_nullable_string(
    object: &Map<String, Value>,
    key: &str,
) -> Result<Option<Option<String>>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(value)) => Ok(Some(Some(value.clone()))),
        Some(_) => Err(key.to_owned()),
    }
}

fn required_bool(object: &Map<String, Value>, key: &str) -> Result<bool, String> {
    match object.get(key) {
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(key.to_owned()),
    }
}

fn optional_bool(object: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(key.to_owned()),
    }
}

fn finite_number(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

fn nullable_finite(object: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    match object.get(key) {
        Some(Value::Null) => Ok(None),
        Some(value) => finite_number(value).map(Some).ok_or_else(|| key.to_owned()),
        None => Err(key.to_owned()),
    }
}

fn integer_value(value: &Value) -> Option<i64> {
    if let Some(integer) = value.as_i64() {
        return Some(integer);
    }
    let number = value.as_f64()?;
    if number.is_finite()
        && number.fract() == 0.0
        && number >= i64::MIN as f64
        && number <= i64::MAX as f64
    {
        Some(number as i64)
    } else {
        None
    }
}

fn string_array(object: &Map<String, Value>, key: &str) -> Result<Vec<String>, String> {
    let Some(Value::Array(items)) = object.get(key) else {
        return Err(key.to_owned());
    };
    items
        .iter()
        .map(|item| item.as_str().map(str::to_owned).ok_or_else(invalid))
        .collect()
}

fn is_registration_redirect_uri(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("http://") else {
        return false;
    };
    let Some((host, port_and_path)) = rest.split_once(':') else {
        return false;
    };
    if host != "127.0.0.1" && host != "localhost" {
        return false;
    }
    let Some(port) = port_and_path.strip_suffix("/auth/callback") else {
        return false;
    };
    let mut bytes = port.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (b'1'..=b'9').contains(&first) && bytes.len() <= 4 && bytes.all(|byte| byte.is_ascii_digit())
}

fn decode_credentials_object(
    object: &Map<String, Value>,
) -> Result<CodexChatGptCredentials, String> {
    let client_id = required_string(object, "clientId")?;
    let access_token = required_string(object, "accessToken")?;
    let refresh_token = nullable_string(object, "refreshToken")?;
    let expires_at = match object.get("expiresAt") {
        Some(value) => finite_number(value).ok_or_else(|| "expiresAt".to_owned())?,
        None => return Err("expiresAt".to_owned()),
    };
    let earliest_refresh_at = nullable_finite(object, "earliestRefreshAt")?;
    let scopes = string_array(object, "scopes")?;
    let subject = required_string(object, "subject")?;
    let email = nullable_string(object, "email")?;
    let id_token = optional_string(object, "idToken")?;
    let issuer = optional_string(object, "issuer")?;
    Ok(CodexChatGptCredentials {
        client_id,
        access_token,
        refresh_token,
        expires_at,
        earliest_refresh_at,
        scopes,
        subject,
        email,
        id_token,
        issuer,
    })
}

fn decode_sessions_object(object: &Map<String, Value>) -> Result<Sessions, String> {
    let active_client_id = nullable_string(object, "activeClientId")?;
    let Some(Value::Array(items)) = object.get("sessions") else {
        return Err("sessions".to_owned());
    };
    let sessions = items
        .iter()
        .map(|item| decode_credentials_object(as_object(item)?))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Sessions {
        active_client_id,
        sessions,
    })
}

fn decode_registration_object(object: &Map<String, Value>) -> Result<Registration, String> {
    let client_id = required_string(object, "clientId")?;
    if !client_id.starts_with("oaiapp_") {
        return Err("clientId".to_owned());
    }
    let subject = optional_string(object, "subject")?;
    let connection_label = optional_string(object, "connectionLabel")?;
    let sharing_enabled = optional_bool(object, "sharingEnabled")?;
    let email = optional_nullable_string(object, "email")?;
    let redirect_uri = optional_string(object, "redirectUri")?;
    if redirect_uri
        .as_deref()
        .is_some_and(|uri| !is_registration_redirect_uri(uri))
    {
        return Err("redirectUri".to_owned());
    }
    Ok(Registration {
        client_id,
        subject,
        connection_label,
        sharing_enabled,
        email,
        redirect_uri,
    })
}

fn decode_registration_profiles_object(
    object: &Map<String, Value>,
) -> Result<RegistrationProfiles, String> {
    let Some(Value::Array(items)) = object.get("profiles") else {
        return Err("profiles".to_owned());
    };
    let profiles = items
        .iter()
        .map(|item| decode_registration_object(as_object(item)?))
        .collect::<Result<Vec<_>, _>>()?;
    let last_client_id = nullable_string(object, "lastClientId")?;
    Ok(RegistrationProfiles {
        profiles,
        last_client_id,
    })
}

/// `decodeRegistration`.
pub fn decode_registration(json_text: &str) -> Result<DecodedRegistration, String> {
    let raw: Value = serde_json::from_str(json_text).map_err(|_| invalid())?;
    let object = as_object(&raw)?;
    match decode_registration_profiles_object(object) {
        Ok(profiles) => Ok(DecodedRegistration::Profiles(profiles)),
        Err(_) => decode_registration_object(object).map(DecodedRegistration::Registration),
    }
}

/// `encodeRegistration`.
pub fn encode_registration(value: &RegistrationProfiles) -> Result<String, String> {
    serde_json::to_string(value).map_err(|_| invalid())
}

/// `profileMethodId`.
pub fn profile_method_id(client_id: &str) -> String {
    format!("chatgpt-profile:{client_id}")
}

/// `decodeKeySet`.
pub fn decode_key_set(raw: &Value) -> Result<KeySet, String> {
    const PRIVATE_MEMBERS: [&str; 8] = ["d", "p", "q", "dp", "dq", "qi", "oth", "k"];
    let Some(items) = raw.get("keys").and_then(Value::as_array) else {
        return Err(invalid());
    };
    let mut keys = Vec::with_capacity(items.len());
    for item in items {
        let object = as_object(item)?;
        if PRIVATE_MEMBERS
            .iter()
            .any(|name| object.contains_key(*name))
        {
            return Err(invalid());
        }
        let key_type = required_string(object, "kty")?;
        let curve = object.get("crv").and_then(Value::as_str);
        let members: Option<&[&str]> = match key_type.as_str() {
            "RSA" => Some(&["n", "e"]),
            "EC" if curve.is_none_or(|curve| ["P-256", "P-384", "P-521"].contains(&curve)) => {
                Some(&["crv", "x", "y"])
            }
            "OKP" if curve.is_none_or(|curve| curve == "Ed25519") => Some(&["crv", "x"]),
            "oct" => return Err("kty".to_owned()),
            // `UnsupportedJwk`: kept, so that a new kind of key does not reject the whole set.
            _ => None,
        };
        if let Some(members) = members {
            for member in members {
                required_string(object, member)?;
            }
            optional_string(object, "kid")?;
            optional_string(object, "alg")?;
            optional_string(object, "use")?;
            let operations = object.get("key_ops").map(Value::as_array);
            if operations
                .is_some_and(|names| names.is_none_or(|names| !names.iter().all(Value::is_string)))
            {
                return Err("key_ops".to_owned());
            }
        }
        keys.push(object.clone());
    }
    Ok(KeySet { keys })
}

/// `decodeSessions`.
pub fn decode_sessions(json_text: &str) -> Result<DecodedSessions, String> {
    let raw: Value = serde_json::from_str(json_text).map_err(|_| invalid())?;
    let object = as_object(&raw)?;
    match decode_sessions_object(object) {
        Ok(sessions) => Ok(DecodedSessions::Sessions(sessions)),
        Err(_) => decode_credentials_object(object).map(DecodedSessions::Record),
    }
}

/// `encodeSessions`.
pub fn encode_sessions(value: &Sessions) -> Result<String, String> {
    serde_json::to_string(value).map_err(|_| invalid())
}

/// `decodeTokens`.
pub fn decode_tokens(raw: &Value) -> Result<TokenResponse, String> {
    let object = as_object(raw)?;
    let access_token = required_string(object, "access_token")?;
    if access_token.is_empty() {
        return Err("access_token".to_owned());
    }
    let refresh_token = match object.get("refresh_token") {
        None => None,
        Some(Value::String(value)) if !value.is_empty() => Some(value.clone()),
        Some(_) => return Err("refresh_token".to_owned()),
    };
    let id_token = optional_string(object, "id_token")?;
    let token_type = required_string(object, "token_type")?;
    let Some(expires_in_value) = object.get("expires_in") else {
        return Err("expires_in".to_owned());
    };
    let Some(expires_in) = integer_value(expires_in_value) else {
        return Err("expires_in".to_owned());
    };
    if !(1..=9_007_199_254_740_991).contains(&expires_in) {
        return Err("expires_in".to_owned());
    }
    let scope = required_string(object, "scope")?;
    let earliest_refresh_at = match object.get("earliest_refresh_at") {
        None => None,
        Some(Value::Number(number)) => {
            let value = number
                .as_f64()
                .filter(|number| number.is_finite())
                .ok_or_else(|| "earliest_refresh_at".to_owned())?;
            Some(EarliestRefreshAt::Number(value))
        }
        Some(Value::String(value)) => Some(EarliestRefreshAt::Text(value.clone())),
        Some(_) => return Err("earliest_refresh_at".to_owned()),
    };
    Ok(TokenResponse {
        access_token,
        refresh_token,
        id_token,
        token_type,
        expires_in,
        scope,
        earliest_refresh_at,
    })
}

/// `decodeDiscoveryEffect`.
pub fn decode_discovery_effect(raw: &Value) -> Result<Discovery, String> {
    let object = as_object(raw)?;
    let issuer = required_string(object, "issuer")?;
    let authorization_endpoint = required_string(object, "authorization_endpoint")?;
    let token_endpoint = required_string(object, "token_endpoint")?;
    let jwks_uri = required_string(object, "jwks_uri")?;
    let revocation_endpoint = optional_string(object, "revocation_endpoint")?;
    Ok(Discovery {
        issuer,
        authorization_endpoint,
        token_endpoint,
        jwks_uri,
        revocation_endpoint,
    })
}

/// `decodeOAuthError`.
pub fn decode_oauth_error(raw: &Value) -> Result<OAuthError, String> {
    let object = as_object(raw)?;
    Ok(OAuthError {
        error: required_string(object, "error")?,
    })
}

type SessionLocks = Mutex<HashMap<String, HashMap<String, Arc<Semaphore>>>>;

fn session_locks() -> &'static SessionLocks {
    static SESSION_LOCKS: OnceLock<SessionLocks> = OnceLock::new();
    SESSION_LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn session_lock(secrets_directory: &Path, store_key: &str) -> Arc<Semaphore> {
    let mut locks = lock(session_locks());
    let environment = locks
        .entry(secrets_directory.to_string_lossy().into_owned())
        .or_default();
    Arc::clone(
        environment
            .entry(store_key.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(1))),
    )
}

#[derive(Debug, Clone)]
struct CachedKeySet {
    keys: KeySet,
    expires_at: f64,
}

/// The state `makeCodexChatGptAuth` builds and its persistence, discovery and exchange helpers.
pub struct CodexChatGptAuth {
    options: CodexChatGptAuthOptions,
    settings: Option<Value>,
    http: reqwest::Client,
    secrets: Arc<ServerSecretStore>,
    store_key: String,
    registration_store_key: String,
    lock: Arc<Semaphore>,
    host_id: String,
    resource: String,
    metadata: Mutex<Option<Discovery>>,
    key_set: Mutex<Option<CachedKeySet>>,
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

fn normalize_registrations(saved: RegistrationProfiles) -> RegistrationProfiles {
    let labeled: Vec<Registration> = saved
        .profiles
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, mut profile)| {
            if profile.connection_label.is_none() {
                profile.connection_label = Some(format!("Connection {}", index + 1));
            }
            profile
        })
        .collect();
    let last = saved.last_client_id.as_deref().and_then(|last_client_id| {
        labeled
            .iter()
            .find(|profile| profile.client_id == last_client_id)
            .cloned()
    });
    let profiles = match last {
        Some(last) => {
            let last_client_id = last.client_id.clone();
            let mut ordered = vec![last];
            ordered.extend(
                labeled
                    .into_iter()
                    .filter(|profile| profile.client_id != last_client_id),
            );
            ordered
        }
        None => labeled,
    };
    RegistrationProfiles {
        profiles,
        last_client_id: saved.last_client_id,
    }
}

fn encode_form(pairs: &[(String, String)]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    fn push_encoded(out: &mut String, value: &str) {
        for byte in value.bytes() {
            if byte == b' ' {
                out.push('+');
            } else if byte.is_ascii_alphanumeric() || matches!(byte, b'*' | b'-' | b'.' | b'_') {
                out.push(byte as char);
            } else {
                out.push('%');
                out.push(HEX[(byte >> 4) as usize] as char);
                out.push(HEX[(byte & 0x0f) as usize] as char);
            }
        }
    }
    let mut out = String::new();
    for (index, (name, value)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        push_encoded(&mut out, name);
        out.push('=');
        push_encoded(&mut out, value);
    }
    out
}

fn form_value<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn earliest(value: Option<&EarliestRefreshAt>) -> Option<f64> {
    let value = value?;
    let time = match value {
        EarliestRefreshAt::Number(number) => number * 1000.0,
        EarliestRefreshAt::Text(text) => ortres_shared::date_parse::date_parse(text)? as f64,
    };
    time.is_finite().then_some(time)
}

impl CodexChatGptAuth {
    fn failure(&self, operation: &str, detail: &str) -> ProviderSetupError {
        ProviderSetupError {
            instance_id: self.options.instance_id.clone(),
            operation: operation.to_owned(),
            detail: detail.to_owned(),
        }
    }

    fn store(&self) -> ProviderCredentialStore<'_> {
        provider_credential_store::make(
            self.secrets.as_ref(),
            "codex-chatgpt",
            &self.options.instance_id,
        )
    }

    fn registration_store(&self) -> ProviderCredentialStore<'_> {
        provider_credential_store::make(
            self.secrets.as_ref(),
            "codex-chatgpt-registration",
            &self.options.instance_id,
        )
    }

    async fn with_session_lock<A, F>(&self, task: F) -> Result<A, ProviderSetupError>
    where
        F: std::future::Future<Output = Result<A, ProviderSetupError>>,
    {
        let directory = self.secrets.directory().to_string_lossy().into_owned();
        let directory = (!directory.is_empty()).then_some(directory.as_str());
        match with_chat_gpt_session_lock(
            directory,
            &self.store_key,
            &self.options.instance_id,
            task,
        )
        .await
        {
            Ok(value) => Ok(value),
            Err(WithChatGptSessionLockError::Task(error)) => Err(error),
            Err(WithChatGptSessionLockError::ProviderSetup(error)) => Err(ProviderSetupError {
                instance_id: error.instance_id,
                operation: error.operation,
                detail: error.detail,
            }),
        }
    }

    async fn discover(&self) -> Result<Discovery, ProviderSetupError> {
        if let Some(metadata) = lock(&self.metadata).clone() {
            return Ok(metadata);
        }
        let unreachable =
            || self.failure("discover", "Could not reach ChatGPT sign-in. Try again.");
        let url = self
            .options
            .discovery_url
            .clone()
            .unwrap_or_else(|| DISCOVERY.to_owned());
        let response = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|_| unreachable())?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(unreachable());
        }
        let raw: Value = response.json().await.map_err(|_| unreachable())?;
        let result = decode_discovery_effect(&raw).map_err(|_| unreachable())?;
        if self.options.discovery_url.is_none() && !self.discovery_matches_issuer(&result) {
            return Err(self.failure(
                "discover",
                "ChatGPT sign-in configuration could not be verified.",
            ));
        }
        *lock(&self.metadata) = Some(result.clone());
        Ok(result)
    }

    fn discovery_matches_issuer(&self, result: &Discovery) -> bool {
        if result.issuer != "https://auth.openai.com" {
            return false;
        }
        let urls = [
            Some(result.authorization_endpoint.as_str()),
            Some(result.token_endpoint.as_str()),
            Some(result.jwks_uri.as_str()),
            result
                .revocation_endpoint
                .as_deref()
                .filter(|url| !url.is_empty()),
        ];
        urls.into_iter().flatten().all(|url| {
            reqwest::Url::parse(url)
                .map(|parsed| parsed.origin().ascii_serialization() == result.issuer)
                .unwrap_or(false)
        })
    }

    async fn fetch_key_set(&self, jwks_uri: &str) -> Result<KeySet, ProviderSetupError> {
        let unreachable = || self.failure("verify", "Could not reach ChatGPT sign-in. Try again.");
        let request = async {
            let response = self
                .http
                .get(jwks_uri)
                .send()
                .await
                .map_err(|_| unreachable())?;
            if response.status().as_u16() != 200 {
                return Err(unreachable());
            }
            let raw: Value = response.json().await.map_err(|_| unreachable())?;
            decode_key_set(&raw).map_err(|_| unreachable())
        };
        let fetched = tokio::time::timeout(Duration::from_secs(5), request)
            .await
            .map_err(|_| unreachable())??;
        *lock(&self.key_set) = Some(CachedKeySet {
            keys: fetched.clone(),
            expires_at: now_ms() + JWKS_CACHE_TTL_MS,
        });
        Ok(fetched)
    }

    async fn read_sessions(&self) -> Result<Sessions, ProviderSetupError> {
        let bytes = self
            .store()
            .get()
            .map_err(|_| self.failure("read", "Could not read the saved ChatGPT connection."))?;
        let Some(bytes) = bytes else {
            return Ok(Sessions {
                active_client_id: None,
                sessions: Vec::new(),
            });
        };
        let text = String::from_utf8_lossy(&bytes);
        let text: &str = &text;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        match decode_sessions(text).map_err(|_| {
            self.failure(
                "read",
                "The saved ChatGPT connection is invalid. Sign in again.",
            )
        })? {
            DecodedSessions::Sessions(sessions) => Ok(sessions),
            DecodedSessions::Record(record) => Ok(Sessions {
                active_client_id: Some(record.client_id.clone()),
                sessions: vec![record],
            }),
        }
    }

    async fn read(&self) -> Result<Option<CodexChatGptCredentials>, ProviderSetupError> {
        let saved = self.read_sessions().await?;
        let active_client_id = saved.active_client_id.clone();
        Ok(saved
            .sessions
            .into_iter()
            .find(|session| active_client_id.as_deref() == Some(session.client_id.as_str())))
    }

    async fn write_sessions(&self, saved: &Sessions) -> Result<(), ProviderSetupError> {
        let json = encode_sessions(saved)
            .map_err(|_| self.failure("save", "Could not save the ChatGPT connection."))?;
        self.store()
            .set(json.as_bytes())
            .map_err(|_| self.failure("save", "Could not save the ChatGPT connection."))
    }

    async fn read_registrations(&self) -> Result<RegistrationProfiles, ProviderSetupError> {
        let bytes = self.registration_store().get().map_err(|_| {
            self.failure(
                "registration",
                "Could not read the ChatGPT sign-in registration. Try again.",
            )
        })?;
        let Some(bytes) = bytes else {
            return Ok(RegistrationProfiles {
                profiles: Vec::new(),
                last_client_id: None,
            });
        };
        let text = String::from_utf8_lossy(&bytes);
        let text: &str = &text;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let invalid = || {
            self.failure(
                "registration",
                "The saved ChatGPT sign-in registration is invalid.",
            )
        };
        let saved = match decode_registration(text).map_err(|_| invalid())? {
            DecodedRegistration::Profiles(profiles) => profiles,
            DecodedRegistration::Registration(record) => RegistrationProfiles {
                last_client_id: Some(record.client_id.clone()),
                profiles: vec![record],
            },
        };
        Ok(normalize_registrations(saved))
    }

    async fn save_registration(&self, profile: Registration) -> Result<(), ProviderSetupError> {
        let saved = self.read_registrations().await?;
        let mut connection_number = saved.profiles.len() + 1;
        loop {
            let label = format!("Connection {connection_number}");
            if !saved
                .profiles
                .iter()
                .any(|entry| entry.connection_label.as_deref() == Some(label.as_str()))
            {
                break;
            }
            connection_number += 1;
        }
        let connection_label = saved
            .profiles
            .iter()
            .find(|entry| entry.client_id == profile.client_id)
            .and_then(|entry| entry.connection_label.clone())
            .or_else(|| profile.connection_label.clone())
            .unwrap_or_else(|| format!("Connection {connection_number}"));
        let mut profile = profile;
        profile.connection_label = Some(connection_label);
        let mut profiles = vec![profile.clone()];
        profiles.extend(
            saved
                .profiles
                .into_iter()
                .filter(|entry| entry.client_id != profile.client_id),
        );
        let failed = || {
            self.failure(
                "registration",
                "Could not save the ChatGPT sign-in registration. Try again.",
            )
        };
        let encoded = encode_registration(&RegistrationProfiles {
            last_client_id: Some(profile.client_id.clone()),
            profiles,
        })
        .map_err(|_| failed())?;
        self.registration_store()
            .set(encoded.as_bytes())
            .map_err(|_| failed())
    }

    async fn save(
        &self,
        record: CodexChatGptCredentials,
        activate: bool,
    ) -> Result<(), ProviderSetupError> {
        let saved = self.read_sessions().await?;
        let active_client_id = if activate {
            Some(record.client_id.clone())
        } else {
            saved.active_client_id
        };
        let mut sessions: Vec<CodexChatGptCredentials> = saved
            .sessions
            .into_iter()
            .filter(|session| session.client_id != record.client_id)
            .collect();
        sessions.push(record);
        self.write_sessions(&Sessions {
            active_client_id,
            sessions,
        })
        .await
    }

    async fn clear_tokens(&self) -> Result<(), ProviderSetupError> {
        let saved = self.read_sessions().await?;
        let active_client_id = saved.active_client_id;
        let sessions: Vec<CodexChatGptCredentials> = saved
            .sessions
            .into_iter()
            .filter(|session| Some(session.client_id.as_str()) != active_client_id.as_deref())
            .collect();
        if !sessions.is_empty() {
            self.write_sessions(&Sessions {
                active_client_id: None,
                sessions,
            })
            .await
        } else {
            self.store().remove().map_err(|_| {
                self.failure(
                    "disconnect",
                    "Could not clear the ChatGPT connection. Try again.",
                )
            })
        }
    }

    async fn remove(&self) -> Result<(), ProviderSetupError> {
        let credentials = self.read().await?;
        if let Some(credentials) = credentials {
            let saved = self.read_registrations().await?;
            if let Some(profile) = saved
                .profiles
                .into_iter()
                .find(|entry| entry.client_id == credentials.client_id)
                && (profile.subject.is_none() || profile.email.is_none())
            {
                self.save_registration(Registration {
                    subject: Some(credentials.subject.clone()),
                    email: Some(credentials.email.clone()),
                    ..profile
                })
                .await?;
            }
        }
        self.clear_tokens().await
    }

    async fn exchange(
        &self,
        body: &[(String, String)],
    ) -> Result<TokenResponse, ProviderSetupError> {
        let endpoints = self.discover().await?;
        let unavailable = || {
            self.failure(
                "exchange",
                "ChatGPT sign-in is temporarily unavailable. Try again.",
            )
        };
        let response = self
            .http
            .post(&endpoints.token_endpoint)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(encode_form(body))
            .send()
            .await
            .map_err(|_| unavailable())?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(|_| unavailable())?;
        // Effect reads an empty body as `null`.
        let raw: Value = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).map_err(|_| unavailable())?
        };
        if !(200..300).contains(&status) {
            let error = decode_oauth_error(&raw)
                .map_err(|_| {
                    self.failure(
                        "exchange",
                        "ChatGPT did not accept this sign-in. Try again.",
                    )
                })?
                .error;
            if form_value(body, "grant_type") == Some("refresh_token")
                && [
                    "invalid_grant",
                    "invalid_refresh_token",
                    "token_expired",
                    "refresh_token_expired",
                    "refresh_token_invalidated",
                    "refresh_token_reused",
                ]
                .contains(&error.as_str())
            {
                self.remove().await?;
                return Err(self.failure(
                    "refresh",
                    "Your ChatGPT connection expired or was disconnected. Sign in again.",
                ));
            }
            if error == "invalid_client" {
                return Err(self.failure(
                    "client",
                    "OpenAI rejected this app's client registration. Check the ChatGPT connection configuration.",
                ));
            }
            if form_value(body, "grant_type") == Some("authorization_code")
                && error == "invalid_grant"
            {
                return Err(self.failure("code-expired", "This sign-in code expired. Start again."));
            }
            let detail = if error == "access_denied" {
                "ChatGPT sign-in was declined. Sign in again when you are ready."
            } else {
                "ChatGPT could not complete sign-in. Try again."
            };
            return Err(self.failure("exchange", detail));
        }
        decode_tokens(&raw).map_err(|_| {
            self.failure(
                "exchange",
                "ChatGPT returned an invalid token response. Sign in again.",
            )
        })
    }
}

/// `makeCodexChatGptAuth`: the shared state, decoders and helpers of the ChatGPT sign-in.
///
/// `settings` is `Effect.serviceOption(ServerSettings.ServerSettingsService)`; `http` is the
/// `HttpClient.HttpClient` service; `secrets` is `ServerSecretStore.ServerSecretStore`; and
/// `environment` is `ServerEnvironment.ServerEnvironmentIdentity`. `store` and
/// `registrationStore` are derived from `secrets` and `options.instance_id` on demand because
/// the Rust credential store borrows the secret store.
pub fn make_codex_chat_gpt_auth(
    options: CodexChatGptAuthOptions,
    settings: Option<Value>,
    http: reqwest::Client,
    secrets: Arc<ServerSecretStore>,
    environment: &ServerEnvironmentIdentity,
) -> CodexChatGptAuth {
    let store_key =
        provider_credential_store::make(secrets.as_ref(), "codex-chatgpt", &options.instance_id)
            .key;
    let registration_store_key = provider_credential_store::make(
        secrets.as_ref(),
        "codex-chatgpt-registration",
        &options.instance_id,
    )
    .key;
    let lock = session_lock(secrets.directory(), &store_key);
    let host_id = format!("urn:uuid:{}", environment.get_environment_id());
    let resource = options
        .resource
        .clone()
        .unwrap_or_else(|| RESOURCE.to_owned());
    CodexChatGptAuth {
        options,
        settings,
        http,
        secrets,
        store_key,
        registration_store_key,
        lock,
        host_id,
        resource,
        metadata: Mutex::new(None),
        key_set: Mutex::new(None),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn credentials() -> CodexChatGptCredentials {
        CodexChatGptCredentials {
            client_id: "oaiapp_test".to_owned(),
            access_token: "initial-access".to_owned(),
            refresh_token: Some("initial-refresh".to_owned()),
            expires_at: 4_102_444_800_000.0,
            earliest_refresh_at: None,
            scopes: vec![REQUIRED_SCOPE.to_owned()],
            subject: "user-test".to_owned(),
            email: Some("hidden@example.test".to_owned()),
            id_token: Some("token".to_owned()),
            issuer: Some("https://auth.openai.com".to_owned()),
        }
    }

    #[test]
    fn constants_and_helpers_match_the_typescript_file() {
        assert_eq!(RESOURCE, "https://api.openai.com/v1");
        assert_eq!(REQUIRED_SCOPE, "chatgpt.tokens.use.direct");
        assert_eq!(
            DISCOVERY,
            "https://auth.openai.com/.well-known/openid-configuration"
        );
        assert_eq!(JWKS_CACHE_TTL_MS, 600_000.0);
        assert_eq!(
            profile_method_id("oaiapp_test"),
            "chatgpt-profile:oaiapp_test"
        );
    }

    #[test]
    fn decodes_sessions_and_legacy_single_records() {
        let record = json!({
            "clientId": "oaiapp_test",
            "accessToken": "access",
            "refreshToken": "refresh",
            "expiresAt": 4102444800000.0,
            "earliestRefreshAt": null,
            "scopes": ["chatgpt.tokens.use.direct"],
            "subject": "user-test",
            "email": "hidden@example.test",
            "idToken": "id-token",
            "issuer": "https://auth.openai.com",
        });
        let legacy = decode_sessions(&record.to_string()).expect("legacy record");
        assert!(matches!(legacy, DecodedSessions::Record(_)));
        let sessions = json!({
            "activeClientId": "oaiapp_test",
            "sessions": [record],
        });
        let decoded = decode_sessions(&sessions.to_string()).expect("sessions");
        let DecodedSessions::Sessions(decoded) = decoded else {
            panic!("expected sessions");
        };
        assert_eq!(decoded.active_client_id.as_deref(), Some("oaiapp_test"));
        assert_eq!(decoded.sessions.len(), 1);
        let encoded = encode_sessions(&decoded).expect("encode sessions");
        assert!(encoded.contains("\"activeClientId\":\"oaiapp_test\""));
        assert!(encoded.contains("\"accessToken\":\"access\""));
        assert!(!encoded.contains("earliest_refresh_at"));
    }

    #[test]
    fn rejects_invalid_saved_sessions() {
        assert!(decode_sessions("not json").is_err());
        assert!(decode_sessions("{}").is_err());
        let mut record = serde_json::to_value(credentials()).expect("record");
        record["expiresAt"] = Value::Null;
        assert!(decode_sessions(&record.to_string()).is_err());
    }

    #[test]
    fn decodes_registration_profiles_and_legacy_registrations() {
        let single =
            r#"{"clientId":"oaiapp_test","redirectUri":"http://127.0.0.1:51234/auth/callback"}"#;
        let decoded = decode_registration(single).expect("single registration");
        let DecodedRegistration::Registration(registration) = decoded else {
            panic!("expected single registration");
        };
        assert_eq!(registration.client_id, "oaiapp_test");
        assert_eq!(
            registration.redirect_uri.as_deref(),
            Some("http://127.0.0.1:51234/auth/callback")
        );

        let profiles = r#"{"profiles":[{"clientId":"oaiapp_test","email":null,"sharingEnabled":true}],"lastClientId":"oaiapp_test"}"#;
        let decoded = decode_registration(profiles).expect("profiles");
        let DecodedRegistration::Profiles(decoded) = decoded else {
            panic!("expected profiles");
        };
        assert_eq!(decoded.profiles.len(), 1);
        assert_eq!(decoded.profiles[0].email, Some(None));
        assert_eq!(decoded.last_client_id.as_deref(), Some("oaiapp_test"));
    }

    #[test]
    fn registration_validation_matches_the_schema_patterns() {
        for invalid in [
            r#"{"clientId":"test"}"#,
            r#"{"clientId":"oaiapp_test","redirectUri":"http://example.test:51234/auth/callback"}"#,
            r#"{"clientId":"oaiapp_test","redirectUri":"http://127.0.0.1:0/auth/callback"}"#,
            r#"{"clientId":"oaiapp_test","redirectUri":"http://127.0.0.1:51234/other"}"#,
        ] {
            assert!(decode_registration(invalid).is_err(), "{invalid}");
        }
        assert!(
            decode_registration(
                r#"{"clientId":"oaiapp_test","redirectUri":"http://localhost:65535/auth/callback"}"#
            )
            .is_ok()
        );
    }

    #[test]
    fn normalizing_registrations_orders_the_last_profile_and_labels_gaps() {
        let saved = RegistrationProfiles {
            profiles: vec![
                Registration {
                    client_id: "oaiapp_one".to_owned(),
                    subject: None,
                    connection_label: None,
                    sharing_enabled: None,
                    email: None,
                    redirect_uri: None,
                },
                Registration {
                    client_id: "oaiapp_two".to_owned(),
                    subject: None,
                    connection_label: Some("Connection 3".to_owned()),
                    sharing_enabled: None,
                    email: None,
                    redirect_uri: None,
                },
            ],
            last_client_id: Some("oaiapp_two".to_owned()),
        };
        let normalized = normalize_registrations(saved);
        assert_eq!(normalized.profiles[0].client_id, "oaiapp_two");
        assert_eq!(
            normalized.profiles[0].connection_label.as_deref(),
            Some("Connection 3")
        );
        assert_eq!(normalized.profiles[1].client_id, "oaiapp_one");
        assert_eq!(
            normalized.profiles[1].connection_label.as_deref(),
            Some("Connection 1")
        );
    }

    #[test]
    fn decodes_tokens_and_oauth_errors() {
        let valid = json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "id_token": "id",
            "token_type": "Bearer",
            "expires_in": 3600,
            "scope": "chatgpt.tokens.use.direct",
            "earliest_refresh_at": 1700000000,
        });
        let tokens = decode_tokens(&valid).expect("tokens");
        assert_eq!(tokens.access_token, "access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("refresh"));
        assert_eq!(
            tokens.earliest_refresh_at,
            Some(EarliestRefreshAt::Number(1_700_000_000.0))
        );
        assert!(decode_tokens(&json!({"error": "invalid_grant"})).is_err());
        assert!(
            decode_tokens(
                &json!({"access_token": "a", "token_type": "Bearer", "expires_in": 0, "scope": ""})
            )
            .is_err()
        );
        assert!(decode_tokens(&json!({"access_token": "a", "refresh_token": "", "token_type": "Bearer", "expires_in": 1, "scope": ""})).is_err());
        assert_eq!(
            decode_oauth_error(&json!({"error": "invalid_grant"})).expect("error"),
            OAuthError {
                error: "invalid_grant".to_owned()
            }
        );
        assert!(decode_oauth_error(&json!({})).is_err());
    }

    #[test]
    fn decodes_discovery_and_key_sets() {
        let discovery = json!({
            "issuer": "https://auth.openai.com",
            "authorization_endpoint": "https://auth.openai.com/authorize",
            "token_endpoint": "https://auth.openai.com/token",
            "jwks_uri": "https://auth.openai.com/jwks",
            "revocation_endpoint": "https://auth.openai.com/revoke",
        });
        let decoded = decode_discovery_effect(&discovery).expect("discovery");
        assert_eq!(decoded.issuer, "https://auth.openai.com");
        assert_eq!(
            decoded.revocation_endpoint.as_deref(),
            Some("https://auth.openai.com/revoke")
        );
        assert!(decode_discovery_effect(&json!({"issuer": 1})).is_err());

        let rsa = json!({
            "kty": "RSA", "kid": "test", "alg": "RS256", "use": "sig", "n": "abc", "e": "AQAB"
        });
        let decoded = decode_key_set(&json!({ "keys": [rsa] })).expect("key set");
        assert_eq!(decoded.keys.len(), 1);
        assert_eq!(decoded.keys[0]["kid"], json!("test"));
        assert!(decode_key_set(&json!([rsa])).is_err());
        assert!(decode_key_set(&json!({ "keys": [{ "kty": "RSA" }] })).is_err());
        assert!(decode_key_set(&json!({})).is_err());

        let unknown = json!({ "kty": "AKP", "alg": "ML-DSA-65", "pub": "AA" });
        let decoded = decode_key_set(&json!({ "keys": [rsa, unknown] })).expect("unknown kind");
        assert_eq!(decoded.keys.len(), 2);
        assert!(decode_key_set(&json!({ "keys": [{ "kty": "oct", "k": "AA" }] })).is_err());
        let mut private = rsa.clone();
        private["d"] = json!("AA");
        assert!(decode_key_set(&json!({ "keys": [private] })).is_err());
        let mut operations = rsa.clone();
        operations["key_ops"] = json!("verify");
        assert!(decode_key_set(&json!({ "keys": [operations] })).is_err());
    }

    #[test]
    fn debug_output_leaves_out_the_tokens() {
        let raw = json!({
            "access_token": "secret-access",
            "refresh_token": "secret-refresh",
            "id_token": "secret-id",
            "token_type": "Bearer",
            "expires_in": 60,
            "scope": "openid",
        });
        let shown = format!("{:?}", decode_tokens(&raw).expect("tokens"));
        assert!(!shown.contains("secret"), "{shown}");
        let mut unsafe_integer = raw;
        unsafe_integer["expires_in"] = json!(9_007_199_254_740_992_i64);
        assert!(decode_tokens(&unsafe_integer).is_err());
    }

    #[test]
    fn earliest_refresh_accepts_seconds_iso_dates_and_rejects_bad_text() {
        assert_eq!(earliest(None), None);
        assert_eq!(
            earliest(Some(&EarliestRefreshAt::Number(12.5))),
            Some(12_500.0)
        );
        assert_eq!(
            earliest(Some(&EarliestRefreshAt::Text(
                "2024-01-02T03:04:05.000Z".to_owned()
            ))),
            Some(1_704_164_645_000.0)
        );
        assert_eq!(
            earliest(Some(&EarliestRefreshAt::Text("not a date".to_owned()))),
            None
        );
    }

    #[test]
    fn form_encoding_uses_application_x_www_form_urlencoded() {
        assert_eq!(
            encode_form(&[
                ("grant_type".to_owned(), "authorization_code".to_owned()),
                ("scope".to_owned(), "a b+c".to_owned()),
            ]),
            "grant_type=authorization_code&scope=a+b%2Bc"
        );
        assert_eq!(
            form_value(
                &[("grant_type".to_owned(), "refresh_token".to_owned())],
                "grant_type"
            ),
            Some("refresh_token")
        );
    }

    #[test]
    fn session_locks_are_shared_per_secrets_directory_and_store_key() {
        let first = session_lock(std::path::Path::new("/tmp/first"), "store-key");
        let same = session_lock(std::path::Path::new("/tmp/first"), "store-key");
        let other_key = session_lock(std::path::Path::new("/tmp/first"), "other-key");
        let other_directory = session_lock(std::path::Path::new("/tmp/second"), "store-key");
        assert!(std::sync::Arc::ptr_eq(&first, &same));
        assert!(!std::sync::Arc::ptr_eq(&first, &other_key));
        assert!(!std::sync::Arc::ptr_eq(&first, &other_directory));
    }

    #[test]
    fn setup_error_detection_uses_the_contract_type() {
        let setup = ProviderSetupError {
            instance_id: "managed-codex-test".to_owned(),
            operation: "discover".to_owned(),
            detail: "detail".to_owned(),
        };
        assert!(is_setup_error(&setup));
        assert!(!is_setup_error(&std::io::Error::other("other")));
    }
}
