//! Requests to the server on this machine: whether it is the one that was started, and a session.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ortres_shared::desktop_bootstrap_token::current_desktop_bootstrap_token;
use reqwest::StatusCode;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

/// The Electron app's times (apps/desktop/src/backend/DesktopLocalEnvironmentAuth.ts).
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(60);
const RETRY_DELAY: Duration = Duration::from_millis(500);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const PROOF_TIMEOUT: Duration = Duration::from_secs(1);
/// The name in the server's list of signed-in devices.
const CLIENT_LABEL: &str = "Ortres Native";

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    #[error("Could not ask the server: {0}")]
    Request(#[from] reqwest::Error),
    #[error("Could not ask the server: {0}")]
    Runtime(#[from] std::io::Error),
    #[error("The server refused the sign-in with status {0}")]
    Refused(StatusCode),
}

struct Http {
    client: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl Http {
    fn new() -> Result<Self, SignInError> {
        Ok(Self {
            // A proxy has no way to this machine.
            client: reqwest::Client::builder().no_proxy().build()?,
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?,
        })
    }
}

/// Asks the server at one address to prove that it got this launch's secret.
pub struct Proof {
    http: Http,
    url: String,
    session_url: String,
    challenge: String,
    answer: String,
}

impl Proof {
    pub fn new(address: &str, secret: &str) -> Result<Self, SignInError> {
        let challenge = Uuid::new_v4().simple().to_string();
        let message = format!("t3-desktop-readiness:{challenge}");
        Ok(Self {
            http: Http::new()?,
            url: format!("{address}/.well-known/t3/desktop-readiness"),
            session_url: format!("{address}/api/auth/session"),
            answer: hmac_sha256(secret.as_bytes(), message.as_bytes()),
            challenge,
        })
    }

    pub fn is_given(&self) -> bool {
        let answer = async {
            let request = self
                .http
                .client
                .get(&self.url)
                .query(&[("challenge", &self.challenge)])
                .timeout(PROOF_TIMEOUT);
            request.send().await?.error_for_status()?.text().await
        };
        self.http
            .runtime
            .block_on(answer)
            .is_ok_and(|answer| answer.trim() == self.answer)
    }

    /// Whether the server answers who is signed in. ortresd alone refuses that with 503 until its
    /// providers and threads run.
    pub fn sign_in_is_open(&self) -> bool {
        let answer = async {
            let request = self.http.client.get(&self.session_url);
            request.timeout(PROOF_TIMEOUT).send().await
        };
        self.http
            .runtime
            .block_on(answer)
            .is_ok_and(|answer| answer.status().is_success())
    }
}

/// In hex. The workspace's HMAC crate is not one of this crate's dependencies.
fn hmac_sha256(key: &[u8], message: &[u8]) -> String {
    let mut block = [0_u8; 64];
    let hashed = Sha256::digest(key);
    let key = if key.len() > block.len() {
        hashed.as_slice()
    } else {
        key
    };
    for (slot, byte) in block.iter_mut().zip(key) {
        *slot = *byte;
    }
    let pad = |with: u8| block.map(|byte| byte ^ with);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    let outer = Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize();
    outer.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Deserialize)]
struct Session {
    access_token: String,
}

fn is_passing(status: StatusCode) -> bool {
    matches!(status.as_u16(), 502..=504)
}

/// Trades the credential only this launch can make for a session, as the Electron window does.
pub fn sign_in(address: &str, secret: &str) -> Result<String, SignInError> {
    let http = Http::new()?;
    let deadline = Instant::now() + SIGN_IN_TIMEOUT;
    loop {
        let error = match ask(&http, address, secret) {
            Ok(token) => return Ok(token),
            Err(error) => error,
        };
        let passing = match &error {
            SignInError::Request(error) => !error.is_decode(),
            SignInError::Refused(status) => is_passing(*status),
            SignInError::Runtime(_) => false,
        };
        if !passing || Instant::now() >= deadline {
            return Err(error);
        }
        std::thread::sleep(RETRY_DELAY);
    }
}

fn ask(http: &Http, address: &str, secret: &str) -> Result<String, SignInError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| {
            i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
        });
    let credential = current_desktop_bootstrap_token(secret, now);
    let form = [
        (
            "grant_type",
            "urn:ietf:params:oauth:grant-type:token-exchange",
        ),
        ("subject_token", credential.as_str()),
        (
            "subject_token_type",
            "urn:t3:params:oauth:token-type:environment-bootstrap",
        ),
        (
            "requested_token_type",
            "urn:ietf:params:oauth:token-type:access_token",
        ),
        ("client_label", CLIENT_LABEL),
        ("client_device_type", "desktop"),
    ];
    http.runtime.block_on(async {
        let request = http
            .client
            .post(format!("{address}/oauth/token"))
            .form(&form)
            .timeout(REQUEST_TIMEOUT);
        let answer = request.send().await.map_err(reqwest::Error::without_url)?;
        if !answer.status().is_success() {
            return Err(SignInError::Refused(answer.status()));
        }
        // Read as text: reqwest's JSON support is a feature this build does not turn on.
        let text = answer.text().await.map_err(reqwest::Error::without_url)?;
        serde_json::from_str::<Session>(&text)
            .map(|session| session.access_token)
            .map_err(|error| SignInError::Runtime(error.into()))
    })
}

#[derive(Deserialize)]
struct Pairing {
    credential: String,
}

/// A credential that signs a browser in once, from a session that may hand one out.
pub fn browser_credential(address: &str, token: &str) -> Result<String, SignInError> {
    let http = Http::new()?;
    http.runtime.block_on(async {
        let request = http
            .client
            .post(format!("{address}/api/auth/pairing-token"))
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body("{}")
            .timeout(REQUEST_TIMEOUT);
        let answer = request.send().await.map_err(reqwest::Error::without_url)?;
        if !answer.status().is_success() {
            return Err(SignInError::Refused(answer.status()));
        }
        let text = answer.text().await.map_err(reqwest::Error::without_url)?;
        serde_json::from_str::<Pairing>(&text)
            .map(|pairing| pairing.credential)
            .map_err(|error| SignInError::Runtime(error.into()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The second test case of RFC 4231, and its sixth, whose key is longer than a block.
    #[test]
    fn signs_as_the_standard_says() {
        assert_eq!(
            hmac_sha256(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            ),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }
}
