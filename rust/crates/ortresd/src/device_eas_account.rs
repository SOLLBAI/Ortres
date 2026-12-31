//! `device.easAccount`: `DeviceService.easAccount` in `apps/server/src/device/DeviceService.ts`
//! (lines 1598–1628). Also what it shares with [`crate::device_simlock_identity`].

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::device::expo_api::{
    BoxError, ExpoCredential, HttpClientFn, HttpClientRequest, HttpClientResponse, make_expo_api,
};
use crate::methods::is_untrimmed;

pub const DEVICE_EAS_ACCOUNT: &str = "device.easAccount";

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

/// Whether `payload` is one the method takes.
pub fn is_valid_input(payload: &Value) -> bool {
    plain_text_fields(payload, &["hostId", "accessToken"])
        .is_some_and(|payload| is_optional_host_id(payload.get("hostId")))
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

#[cfg(test)]
#[path = "device_credentials_tests.rs"]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
pub(crate) mod tests;
