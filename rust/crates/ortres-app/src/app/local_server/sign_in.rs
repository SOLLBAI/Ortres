//! Requests to the server on this machine: whether it is the one that was started, and a session.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ortres_client::connection::{HttpError, PairingError, PairingRequest, pair};
use ortres_client::thread_commands::uuid_v4;
use ortres_shared::desktop_bootstrap_token::{
    current_desktop_bootstrap_token, desktop_readiness_proof,
};

/// The Electron app's times (apps/desktop/src/backend/DesktopLocalEnvironmentAuth.ts).
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(60);
const RETRY_DELAY: Duration = Duration::from_millis(500);
const PROOF_TIMEOUT: Duration = Duration::from_secs(1);
/// More than either answer read here.
const LONGEST_ANSWER: u64 = 64 * 1024;
/// The name in the server's list of signed-in devices.
const CLIENT_LABEL: &str = "Ortres Native";

#[derive(Debug, thiserror::Error)]
pub enum SignInError {
    #[error("Could not ask the server: {0}")]
    Request(#[from] PairingError),
    #[error("Could not ask the server: {0}")]
    Runtime(#[from] std::io::Error),
}

/// A plain GET from this machine: the status and the text. The client crate reads only JSON.
fn get(address: &str, path: &str) -> Option<(u16, String)> {
    let host: SocketAddr = address.strip_prefix("http://")?.parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&host, PROOF_TIMEOUT).ok()?;
    stream.set_read_timeout(Some(PROOF_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(PROOF_TIMEOUT)).ok()?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;
    let mut answer = Vec::new();
    // What came before a server kept the connection open is the answer.
    let _ = stream.take(LONGEST_ANSWER).read_to_end(&mut answer);
    let answer = String::from_utf8_lossy(&answer);
    let status = answer.split(' ').nth(1)?.parse().ok()?;
    let body = answer.split_once("\r\n\r\n")?.1;
    Some((status, body.to_owned()))
}

/// Asks the server at one address to prove that it got this launch's secret.
pub struct Proof {
    address: String,
    path: String,
    answer: String,
}

impl Proof {
    pub fn new(address: &str, secret: &str) -> std::io::Result<Self> {
        let challenge = uuid_v4().map_err(std::io::Error::other)?;
        Ok(Self {
            address: address.to_owned(),
            path: format!("/.well-known/t3/desktop-readiness?challenge={challenge}"),
            answer: desktop_readiness_proof(secret, &challenge),
        })
    }

    pub fn is_given(&self) -> bool {
        get(&self.address, &self.path)
            .is_some_and(|(status, answer)| status == 200 && answer.trim() == self.answer)
    }

    /// Whether the server answers who is signed in. ortresd alone refuses that with 503 until its
    /// providers and threads run.
    pub fn sign_in_is_open(&self) -> bool {
        get(&self.address, "/api/auth/session")
            .is_some_and(|(status, _)| (200..300).contains(&status))
    }
}

fn is_passing(error: &PairingError) -> bool {
    matches!(
        error,
        PairingError::Request(
            HttpError::Fetch { .. }
                | HttpError::Timeout { .. }
                | HttpError::Internal { .. }
                | HttpError::UndeclaredStatus {
                    status: 502..=504,
                    ..
                }
        )
    )
}

/// Trades the credential only this launch can make for a session, as the Electron window does.
pub fn sign_in(address: &str, secret: &str) -> Result<String, SignInError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let deadline = Instant::now() + SIGN_IN_TIMEOUT;
    loop {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| {
                i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
            });
        let request = PairingRequest {
            address: address.to_owned(),
            code: current_desktop_bootstrap_token(secret, now),
            environment_id: None,
            client_label: CLIENT_LABEL.to_owned(),
        };
        let error = match runtime.block_on(pair(request)) {
            Ok(paired) => return Ok(paired.token.expose().to_owned()),
            Err(error) => error,
        };
        if !is_passing(&error) || Instant::now() >= deadline {
            return Err(error.into());
        }
        std::thread::sleep(RETRY_DELAY);
    }
}
