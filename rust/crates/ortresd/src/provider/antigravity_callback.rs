#![allow(dead_code)]

//! Port of `apps/server/src/provider/antigravityCallback.ts`.

use std::fmt;
use std::time::Duration;

use reqwest::Url;

/// `ProviderSetupError` from `packages/contracts/src/providerSetup.ts` (not generated in ortres-types).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSetupError {
    pub instance_id: String,
    pub operation: String,
    pub detail: String,
}

impl ProviderSetupError {
    pub fn message(&self) -> String {
        self.detail.clone()
    }
}

impl fmt::Display for ProviderSetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for ProviderSetupError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityPendingCallback {
    pub redirect_uri: String,
    pub state: String,
}

fn invalid(instance_id: &str, detail: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: instance_id.to_owned(),
        operation: "complete".to_owned(),
        detail: detail.to_owned(),
    }
}

fn query_values(callback: &Url, name: &str) -> Vec<String> {
    callback
        .query_pairs()
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .collect()
}

pub fn validate_antigravity_callback_url(
    instance_id: &str,
    pending: &AntigravityPendingCallback,
    callback_url: &str,
) -> Result<Url, ProviderSetupError> {
    if callback_url.encode_utf16().count() > 16_384 {
        return Err(invalid(
            instance_id,
            "The sign-in response URL is too long.",
        ));
    }
    let callback = Url::parse(callback_url).map_err(|_| {
        invalid(
            instance_id,
            "Paste the complete redirect URL from the Google sign-in page.",
        )
    })?;
    let expected = Url::parse(&pending.redirect_uri).map_err(|_| {
        invalid(
            instance_id,
            "This redirect URL does not belong to the current sign-in.",
        )
    })?;
    if callback.scheme() != "http"
        || callback.host_str() != Some("127.0.0.1")
        || callback.origin() != expected.origin()
        || callback.path() != expected.path()
        || !callback.username().is_empty()
        || !callback.password().unwrap_or_default().is_empty()
        || callback
            .fragment()
            .is_some_and(|fragment| !fragment.is_empty())
    {
        return Err(invalid(
            instance_id,
            "This redirect URL does not belong to the current sign-in.",
        ));
    }
    let states = query_values(&callback, "state");
    if states.len() != 1 || states[0] != pending.state {
        return Err(invalid(
            instance_id,
            "This redirect URL does not belong to the current sign-in.",
        ));
    }
    let codes = query_values(&callback, "code");
    let errors = query_values(&callback, "error");
    let has_code = codes.len() == 1 && !codes[0].is_empty() && errors.is_empty();
    let has_error = errors.len() == 1 && !errors[0].is_empty() && codes.is_empty();
    if !has_code && !has_error {
        return Err(invalid(
            instance_id,
            "The redirect URL must contain one Google sign-in response.",
        ));
    }
    let issuers = query_values(&callback, "iss");
    if issuers.len() > 1 || (issuers.len() == 1 && issuers[0] != "https://accounts.google.com") {
        return Err(invalid(
            instance_id,
            "The redirect URL is not a Google sign-in response.",
        ));
    }
    Ok(callback)
}

pub async fn forward_antigravity_callback(
    instance_id: &str,
    callback: &Url,
) -> Result<(), ProviderSetupError> {
    let failed = || {
        invalid(
            instance_id,
            "Could not deliver the sign-in response. Start sign-in again.",
        )
    };
    let timed_out = || {
        invalid(
            instance_id,
            "The sign-in response timed out. Start sign-in again.",
        )
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| failed())?;
    let deliver = async {
        let response = client
            .get(callback.clone())
            .send()
            .await
            .map_err(|_| failed())?;
        let status = response.status().as_u16();
        let _ = response.bytes().await.map_err(|_| failed())?;
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(failed())
        }
    };
    match tokio::time::timeout(Duration::from_secs(10), deliver).await {
        Ok(result) => result,
        Err(_) => Err(timed_out()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    const INSTANCE_ID: &str = "antigravity-callback-test";

    fn pending() -> AntigravityPendingCallback {
        AntigravityPendingCallback {
            redirect_uri: "http://127.0.0.1:51234/".to_owned(),
            state: "owned-state".to_owned(),
        }
    }

    #[test]
    fn accepts_the_exact_owned_google_callback_and_an_explicit_google_denial() {
        for response in ["code=example-code", "error=access_denied"] {
            let callback = format!(
                "http://127.0.0.1:51234/?state=owned-state&{response}&iss=https%3A%2F%2Faccounts.google.com"
            );
            let parsed = validate_antigravity_callback_url(INSTANCE_ID, &pending(), &callback)
                .unwrap_or_else(|_| panic!("expected {callback} to be accepted"));
            assert_eq!(parsed.to_string(), callback);
        }
    }

    #[test]
    fn rejects_different_targets_credentials_fragments_and_duplicate_oauth_fields() {
        let callbacks = [
            "https://127.0.0.1:51234/?state=owned-state&code=x",
            "http://localhost:51234/?state=owned-state&code=x",
            "http://127.0.0.2:51234/?state=owned-state&code=x",
            "http://127.0.0.1:51235/?state=owned-state&code=x",
            "http://127.0.0.1:51234/other?state=owned-state&code=x",
            "http://user:password@127.0.0.1:51234/?state=owned-state&code=x",
            "http://127.0.0.1:51234/?state=owned-state&code=x#fragment",
            "http://127.0.0.1:51234/?state=wrong-state&code=x",
            "http://127.0.0.1:51234/?state=owned-state&state=owned-state&code=x",
            "http://127.0.0.1:51234/?state=owned-state&code=x&code=y",
            "http://127.0.0.1:51234/?state=owned-state&code=x&error=access_denied",
            "http://127.0.0.1:51234/?state=owned-state&error=access_denied&error=other",
            "http://127.0.0.1:51234/?state=owned-state&code=",
            "http://127.0.0.1:51234/?state=owned-state&iss=https%3A%2F%2Faccounts.google.com",
            "http://127.0.0.1:51234/?state=owned-state&code=x&iss=https%3A%2F%2Fexample.com",
            "http://127.0.0.1:51234/?state=owned-state&code=x&iss=https%3A%2F%2Faccounts.google.com&iss=https%3A%2F%2Faccounts.google.com",
        ];
        for callback in callbacks {
            let result = validate_antigravity_callback_url(INSTANCE_ID, &pending(), callback);
            assert!(result.is_err(), "{callback}");
        }
    }
}
