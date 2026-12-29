#![allow(dead_code)]

//! `device.easAccount`: `DeviceService.easAccount` in `apps/server/src/device/DeviceService.ts`
//! (lines 1598–1628). Also what it shares with [`crate::device_simlock_identity`]: the saved
//! token of a device host and the request that checks it.
//!
//! Node answers whatever needs a secret provider, whose cache only Node reloads, and whatever
//! did not reach the network, where Node's certificates and proxies can differ.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::FutureExt as _;
use ortres_protocol::Failure;
use serde_json::{Map, Value, json};

use crate::auth_server_secret_store::ServerSecretStore;
use crate::device::expo_api::{
    BoxError, ExpoCredential, HttpClientFn, HttpClientRequest, HttpClientResponse, make_expo_api,
    resolve_expo_credential,
};
use crate::methods::{HandBack, hand_back_because, is_untrimmed};
use crate::source_control::server_source_control_host::ReadSettings;

pub const DEVICE_EAS_ACCOUNT: &str = "device.easAccount";

/// What the credential checks read.
pub struct DeviceCredentials {
    /// `settings.json` as `getSettings` answers it, secrets redacted.
    pub read_settings: ReadSettings,
    pub secrets_dir: PathBuf,
    pub environment: HashMap<String, String>,
    pub home: String,
    pub http: HttpClientFn,
}

impl DeviceCredentials {
    pub fn new(state_dir: &Path, managed_policy: bool, secrets_dir: PathBuf) -> Self {
        let environment = ortres_shared::host_process::environment()
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        Self {
            read_settings: crate::source_control::source_control_services::settings_file(
                state_dir.join("settings.json"),
                managed_policy,
            ),
            secrets_dir,
            environment,
            home: ortres_shared::host_process::home_directory(),
            http: fetch(),
        }
    }

    /// The host `id` in the settings list `hosts`. `None` when the list has no such host.
    pub fn saved_host(&self, hosts: &str, id: &str) -> Result<Option<Value>, Failure> {
        let settings = (self.read_settings)().ok_or_else(unsupported)?;
        let hosts = settings.get(hosts).and_then(Value::as_array);
        let mut hosts = hosts.into_iter().flatten();
        Ok(hosts.find(|host| host["id"] == id).cloned())
    }

    /// The token `host` keeps in the secret store as `<prefix>-<id>-<field>`; empty when it has
    /// none.
    pub fn saved_token(&self, host: &Value, prefix: &str, field: &str) -> Result<String, Failure> {
        match host.get(field) {
            None => return Ok(String::new()),
            Some(Value::String(text)) if text.is_empty() => return Ok(String::new()),
            Some(Value::String(_)) => {}
            Some(_) => return Err(unsupported()),
        }
        let encode = crate::auth_utils::base64_url_encode;
        let id = host["id"].as_str().unwrap_or_default();
        let name = format!("{prefix}-{}-{}", encode(id), encode(field));
        let io = || hand_back_because(HandBack::Io);
        let stored = ServerSecretStore::open(&self.secrets_dir)
            .and_then(|store| store.get(&name))
            .map_err(|_| io())?
            .ok_or_else(io)?;
        let token = String::from_utf8(stored).map_err(|_| unsupported())?;
        Ok(token.strip_prefix('\u{feff}').unwrap_or(&token).to_owned())
    }

    /// [`Self::http`], and whether a request over it failed without an answer.
    pub fn watched_http(&self) -> (HttpClientFn, Arc<AtomicBool>) {
        let unanswered = Arc::new(AtomicBool::new(false));
        let (http, seen) = (Arc::clone(&self.http), Arc::clone(&unanswered));
        let watched: HttpClientFn = Arc::new(move |request| {
            let (answer, seen) = (http(request), Arc::clone(&seen));
            Box::pin(answer.inspect(move |answer| {
                seen.fetch_or(answer.is_err(), Ordering::SeqCst);
            }))
        });
        (watched, unanswered)
    }
}

fn unsupported() -> Failure {
    hand_back_because(HandBack::Unsupported)
}

/// `FetchHttpClient`: Node's `fetch` reads no proxy settings, follows 20 redirects and names
/// itself.
pub(crate) fn fetch() -> HttpClientFn {
    let client = ortres_provider::outbound_client::trusting(reqwest::Client::builder())
        .no_proxy()
        .redirect(reqwest::redirect::Policy::limited(20))
        .user_agent("node")
        .build();
    let client = client.map_err(|error| Arc::new(error) as BoxError);
    Arc::new(move |request: HttpClientRequest| {
        let client = client.clone();
        Box::pin(async move {
            send(&client?, request)
                .await
                .map_err(|error| Arc::new(error) as BoxError)
        })
    })
}

async fn send(
    client: &reqwest::Client,
    request: HttpClientRequest,
) -> Result<HttpClientResponse, reqwest::Error> {
    let method = match request.method.as_str() {
        "POST" => reqwest::Method::POST,
        "DELETE" => reqwest::Method::DELETE,
        _ => reqwest::Method::GET,
    };
    let mut builder = client.request(method, &request.url);
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    if let Some(body) = &request.body {
        builder = builder.json(body);
    }
    let response = builder.send().await?;
    Ok(HttpClientResponse {
        status: response.status().as_u16(),
        body: response.bytes().await?.to_vec(),
    })
}

/// The payload with only `known` fields, each a string that decodes to itself and so names no
/// secret reference.
pub fn plain_text_fields<'a>(payload: &'a Value, known: &[&str]) -> Option<&'a Map<String, Value>> {
    let payload = payload.as_object()?;
    let plain = payload.iter().all(|(name, value)| {
        known.contains(&name.as_str()) && value.as_str().is_some_and(is_untrimmed)
    });
    plain.then_some(payload)
}

/// `DeviceHostId`, or no id.
pub fn is_optional_host_id(id: Option<&Value>) -> bool {
    match id.map(Value::as_str) {
        None => true,
        Some(id) => id.is_some_and(|id| !id.is_empty() && id.encode_utf16().count() <= 128),
    }
}

/// Whether Rust answers `payload`; anything else goes to Node.
pub fn is_valid_input(payload: &Value) -> bool {
    plain_text_fields(payload, &["hostId", "accessToken"])
        .is_some_and(|payload| is_optional_host_id(payload.get("hostId")))
}

fn failed(reason: impl Into<String>) -> Failure {
    let reason: String = reason.into();
    Failure::Fail(json!({ "_tag": "DeviceEasAccountError", "reason": reason }))
}

/// The account behind `credential`, or the reason it could not be read. Only a category for what
/// Expo answered reaches the browser, never Expo's text.
pub async fn check_account(
    http: HttpClientFn,
    credential: ExpoCredential,
) -> Result<Value, String> {
    let source = credential.source.as_str();
    let viewer = make_expo_api(http, credential).viewer().await;
    let viewer = viewer.map_err(|error| match error.status {
        Some(status @ (401 | 403)) => format!("Expo rejected the credential (HTTP {status})."),
        _ if error.rejected == Some(true) => "Expo refused the account check.".to_owned(),
        _ => "Could not complete the Expo account check.".to_owned(),
    })?;
    let apps = viewer.apps.iter();
    let apps: Vec<Value> = apps
        .map(|app| json!({ "id": app.id, "fullName": app.full_name }))
        .collect();
    Ok(json!({ "signedInAs": viewer.name, "credentialSource": source, "apps": apps }))
}

/// Who an Expo credential signs in as and which Expo projects it can run sessions under.
pub async fn eas_account(
    credentials: &DeviceCredentials,
    payload: &Value,
) -> Result<Value, Failure> {
    let host = match payload.get("hostId").and_then(Value::as_str) {
        Some(id) => credentials.saved_host("easDeviceHosts", id)?,
        None => None,
    };
    let token = match (payload.get("accessToken").and_then(Value::as_str), &host) {
        (Some(entered), _) => entered.to_owned(),
        (None, Some(host)) => credentials.saved_token(host, "device-host", "accessToken")?,
        (None, None) => String::new(),
    };
    let credential = resolve_expo_credential(&token, &credentials.environment, &credentials.home)
        .map_err(|error| failed(error.to_string()))?;
    let (http, unanswered) = credentials.watched_http();
    let account = check_account(http, credential).await;
    account.map_err(|reason| {
        if unanswered.load(Ordering::SeqCst) {
            hand_back_because(HandBack::Io)
        } else {
            failed(reason)
        }
    })
}

#[cfg(test)]
#[path = "device_credentials_tests.rs"]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
pub(crate) mod tests;
