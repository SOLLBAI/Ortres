#![allow(dead_code)]

//! Port of `apps/server/src/provider/CodexChatGptAuth.ts` lines 485–993.
//!
//! Part 2 finishes `authenticate`, then ports `profileKey`, `access`, `logout`, the
//! `ProviderAuthFlow` controller and its methods, `reconnectProfile`, `exportProfile`,
//! `importProfile` and the returned service. It uses the types and helpers defined by part 1
//! in `mod.rs`; `authenticate` is implemented whole here because it cannot be split across
//! Rust files.

use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_provider_auth_flow::{
    Controller, CredentialBinding, ProviderAuthCompleteFn, ProviderAuthFlowContext,
    ProviderAuthFlowOptions, ProviderAuthInteraction, ProviderAuthMethod, ProviderAuthMethodType,
    ProviderAuthScope, ProviderAuthState,
};
use ortres_shared::codex_auth_handoff::codex_callback_url;
use p256::ecdsa::signature::hazmat::PrehashVerifier;
use reqwest::Url;
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::*;
use crate::provider::codex_auth_callback_page::codex_auth_return_url;

type SetupFuture<T = ()> = BoxFuture<'static, Result<T, ProviderSetupError>>;

const CALLBACK_BASE: &str = "http://127.0.0.1/auth/callback";
const AUTHORIZATION_SCOPE: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const REDIRECT_MISMATCH: &str = "This redirect URL does not belong to the active ChatGPT sign-in.";
const RESPONSE_MISMATCH: &str = "This response does not belong to the active sign-in.";
const SIGN_IN_UNREACHABLE: &str = "Could not reach ChatGPT sign-in. Try again.";
const SHA256_DIGEST_INFO: [u8; 19] = [
    0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01, 0x05,
    0x00, 0x04, 0x20,
];

fn setup_failure(instance_id: &str, operation: &str, detail: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: instance_id.to_owned(),
        operation: operation.to_owned(),
        detail: detail.to_owned(),
    }
}

fn truthy_registration_email(registration: &Registration) -> Option<&str> {
    registration
        .email
        .as_ref()
        .and_then(|email| email.as_deref())
        .filter(|email| !email.is_empty())
}

fn truthy_profile_email(profile: &ChatGptReconnectProfile) -> Option<&str> {
    profile
        .email
        .as_ref()
        .and_then(|email| email.as_deref())
        .filter(|email| !email.is_empty())
}

fn claims_email_matches(claim_email: Option<&Value>, credentials_email: &Option<String>) -> bool {
    match claim_email {
        Some(Value::String(email)) => Some(email.as_str()) == credentials_email.as_deref(),
        Some(Value::Null) | None => credentials_email.is_none(),
        Some(_) => false,
    }
}

fn redirect_uri_conflicts(original: &str, current: &str) -> bool {
    let (Ok(original), Ok(current)) = (Url::parse(original), Url::parse(current)) else {
        return true;
    };
    original.scheme() != current.scheme()
        || original.host_str() != current.host_str()
        || original.path() != current.path()
}

fn query_first(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

fn has_query(url: &Url, key: &str) -> bool {
    url.query_pairs().any(|(name, _)| name == key)
}

fn profile_key_for_record(record: &CodexChatGptCredentials) -> String {
    let id_token = record
        .id_token
        .as_ref()
        .map_or(Value::Null, |token| json!(token));
    let parts = json!([&record.client_id, &record.subject, id_token]);
    let bytes = serde_json::to_vec(&parts).unwrap_or_default();
    hex::encode(Sha256::digest(&bytes))
}

struct CallbackServer {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for CallbackServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> std::io::Result<()> {
    let mut response = format!(
        "HTTP/1.1 {status} {reason}\r\nconnection: close\r\ncontent-length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(body);
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

#[allow(clippy::too_many_arguments)]
fn spawn_callback_server(
    listener: TcpListener,
    state: String,
    callback_sender: Arc<Mutex<Option<oneshot::Sender<Url>>>>,
    used: Arc<AtomicBool>,
    page_rx: oneshot::Receiver<bool>,
    page_done_tx: oneshot::Sender<()>,
    return_url: Option<String>,
    page_nonce: String,
) -> CallbackServer {
    let task = tokio::spawn(async move {
        let mut page_rx = Some(page_rx);
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = Vec::with_capacity(1024);
            let mut chunk = [0u8; 1024];
            loop {
                match stream.read(&mut chunk).await {
                    Ok(0) => break,
                    Ok(read) => {
                        buffer.extend_from_slice(&chunk[..read]);
                        if buffer.windows(4).any(|window| window == b"\r\n\r\n")
                            || buffer.len() >= 16_384
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let request = String::from_utf8_lossy(&buffer);
            let request_line = request.lines().next().unwrap_or("");
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let target = parts.next().unwrap_or("");
            let parsed = Url::parse(CALLBACK_BASE).and_then(|base| base.join(target));
            let Ok(parsed) = parsed else {
                let _ = write_http_response(&mut stream, 404, "Not Found", &[], "").await;
                continue;
            };
            if method != "GET" || parsed.path() != "/auth/callback" {
                let _ = write_http_response(&mut stream, 404, "Not Found", &[], "").await;
                continue;
            }
            if used.load(AtomicOrdering::SeqCst) {
                let _ = write_http_response(
                    &mut stream,
                    410,
                    "Gone",
                    &[("content-type", "text/plain; charset=utf-8")],
                    "Sign-in is no longer active.",
                )
                .await;
                continue;
            }
            let Ok(returned) = codex_callback_url(parsed.as_str(), CALLBACK_BASE, &state) else {
                let _ = write_http_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    &[("content-type", "text/plain; charset=utf-8")],
                    RESPONSE_MISMATCH,
                )
                .await;
                continue;
            };
            used.store(true, AtomicOrdering::SeqCst);
            if let Some(sender) = lock(&callback_sender).take() {
                let _ = sender.send(returned);
            }
            let success = match page_rx.take() {
                Some(receiver) => receiver.await.unwrap_or(false),
                None => false,
            };
            let body = crate::provider::codex_auth_callback_page::codex_auth_callback_page(
                success,
                return_url.as_deref(),
                &page_nonce,
            );
            let policy = format!(
                "default-src 'none'; style-src 'unsafe-inline'; script-src 'nonce-{page_nonce}'; base-uri 'none'; frame-ancestors 'none'"
            );
            let headers = [
                ("content-type", "text/html; charset=utf-8"),
                ("cache-control", "no-store"),
                ("referrer-policy", "no-referrer"),
                ("content-security-policy", policy.as_str()),
                ("x-content-type-options", "nosniff"),
            ];
            let _ = write_http_response(&mut stream, 200, "OK", &headers, &body).await;
            let _ = page_done_tx.send(());
            return;
        }
    });
    CallbackServer { task }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JwtVerifyError {
    KeyNotFound,
    Invalid,
}

#[derive(Debug, Clone)]
struct BigUint {
    limbs: Vec<u32>,
}

impl BigUint {
    fn from_u32(value: u32) -> Self {
        if value == 0 {
            Self { limbs: Vec::new() }
        } else {
            Self { limbs: vec![value] }
        }
    }

    fn from_limbs(mut limbs: Vec<u32>) -> Self {
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
        Self { limbs }
    }

    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut limbs = Vec::with_capacity(bytes.len().div_ceil(4));
        let mut index = bytes.len();
        while index > 0 {
            let take = index.min(4);
            let mut chunk = [0u8; 4];
            chunk[4 - take..].copy_from_slice(&bytes[index - take..index]);
            limbs.push(u32::from_be_bytes(chunk));
            index -= take;
        }
        Self::from_limbs(limbs)
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn compare(&self, other: &Self) -> Ordering {
        match self.limbs.len().cmp(&other.limbs.len()) {
            Ordering::Equal => {
                for index in (0..self.limbs.len()).rev() {
                    match self.limbs[index].cmp(&other.limbs[index]) {
                        Ordering::Equal => {}
                        ordering => return ordering,
                    }
                }
                Ordering::Equal
            }
            ordering => ordering,
        }
    }

    fn bit_len(&self) -> usize {
        match self.limbs.last() {
            None => 0,
            Some(last) => (self.limbs.len() - 1) * 32 + (32 - last.leading_zeros() as usize),
        }
    }

    fn bit(&self, index: usize) -> bool {
        let limb = index / 32;
        self.limbs
            .get(limb)
            .is_some_and(|value| (value >> (index % 32)) & 1 == 1)
    }

    fn shl1_add_bit(&mut self, bit: bool) {
        let mut carry = u64::from(bit);
        for limb in &mut self.limbs {
            let next = (u64::from(*limb) << 1) | carry;
            *limb = next as u32;
            carry = next >> 32;
        }
        if carry != 0 {
            self.limbs.push(carry as u32);
        }
    }

    fn sub_assign(&mut self, other: &Self) {
        let mut borrow = 0i64;
        for (index, limb) in self.limbs.iter_mut().enumerate() {
            let right = i64::from(other.limbs.get(index).copied().unwrap_or(0));
            let value = i64::from(*limb) - right - borrow;
            if value < 0 {
                *limb = (value + (1i64 << 32)) as u32;
                borrow = 1;
            } else {
                *limb = value as u32;
                borrow = 0;
            }
        }
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn multiply(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self { limbs: Vec::new() };
        }
        let mut result = vec![0u32; self.limbs.len() + other.limbs.len()];
        for (index, a) in self.limbs.iter().copied().enumerate() {
            let mut carry = 0u64;
            for (offset, b) in other.limbs.iter().copied().enumerate() {
                let position = index + offset;
                let total = u64::from(result[position]) + u64::from(a) * u64::from(b) + carry;
                result[position] = total as u32;
                carry = total >> 32;
            }
            let mut position = index + other.limbs.len();
            while carry != 0 {
                if position >= result.len() {
                    result.push(0);
                }
                let total = u64::from(result[position]) + carry;
                result[position] = total as u32;
                carry = total >> 32;
                position += 1;
            }
        }
        Self::from_limbs(result)
    }

    fn remainder(&self, modulus: &Self) -> Self {
        let mut remainder = Self { limbs: Vec::new() };
        for index in (0..self.bit_len()).rev() {
            remainder.shl1_add_bit(self.bit(index));
            if remainder.compare(modulus) != Ordering::Less {
                remainder.sub_assign(modulus);
            }
        }
        remainder
    }

    fn mod_mul(left: &Self, right: &Self, modulus: &Self) -> Self {
        left.multiply(right).remainder(modulus)
    }

    fn mod_pow(base: &Self, exponent: &Self, modulus: &Self) -> Self {
        let mut result = Self::from_u32(1).remainder(modulus);
        let base = base.remainder(modulus);
        for index in (0..exponent.bit_len()).rev() {
            result = Self::mod_mul(&result, &result, modulus);
            if exponent.bit(index) {
                result = Self::mod_mul(&result, &base, modulus);
            }
        }
        result
    }

    fn to_be_bytes_padded(&self, length: usize) -> Vec<u8> {
        let mut out = vec![0u8; length];
        for (limb_index, limb) in self.limbs.iter().enumerate() {
            let bytes = limb.to_be_bytes();
            for (byte_index, byte) in bytes.iter().enumerate() {
                let position = limb_index * 4 + (3 - byte_index);
                if position < length {
                    out[length - 1 - position] = *byte;
                }
            }
        }
        out
    }
}

fn jwk_bytes(jwk: &Map<String, Value>, key: &str) -> Option<Vec<u8>> {
    crate::auth_utils::base64_url_decode(jwk.get(key)?.as_str()?)
}

fn verify_rs256(signature: &[u8], message: &[u8], jwk: &Map<String, Value>) -> bool {
    if jwk.get("kty").and_then(Value::as_str) != Some("RSA") {
        return false;
    }
    let (Some(n_bytes), Some(e_bytes)) = (jwk_bytes(jwk, "n"), jwk_bytes(jwk, "e")) else {
        return false;
    };
    let n = BigUint::from_be_bytes(&n_bytes);
    let e = BigUint::from_be_bytes(&e_bytes);
    if n.is_zero() {
        return false;
    }
    let modulus_len = n.bit_len().div_ceil(8);
    if signature.len() != modulus_len {
        return false;
    }
    let s = BigUint::from_be_bytes(signature);
    if s.compare(&n) != Ordering::Less {
        return false;
    }
    let message_encoded = BigUint::mod_pow(&s, &e, &n).to_be_bytes_padded(modulus_len);
    if modulus_len < 3 + SHA256_DIGEST_INFO.len() + 32 {
        return false;
    }
    let padding_len = modulus_len - 3 - SHA256_DIGEST_INFO.len() - 32;
    let mut expected = Vec::with_capacity(modulus_len);
    expected.extend_from_slice(&[0x00, 0x01]);
    expected.extend(std::iter::repeat_n(0xffu8, padding_len));
    expected.push(0x00);
    expected.extend_from_slice(&SHA256_DIGEST_INFO);
    expected.extend_from_slice(&Sha256::digest(message));
    message_encoded == expected
}

fn verify_es256(signature: &[u8], message_hash: &[u8; 32], jwk: &Map<String, Value>) -> bool {
    if jwk.get("kty").and_then(Value::as_str) != Some("EC")
        || jwk.get("crv").and_then(Value::as_str) != Some("P-256")
    {
        return false;
    }
    let (Some(x), Some(y)) = (jwk_bytes(jwk, "x"), jwk_bytes(jwk, "y")) else {
        return false;
    };
    if x.len() != 32 || y.len() != 32 {
        return false;
    }
    let mut public_key = [0u8; 65];
    public_key[0] = 0x04;
    public_key[1..33].copy_from_slice(&x);
    public_key[33..].copy_from_slice(&y);
    let Ok(signature) = p256::ecdsa::Signature::from_slice(signature) else {
        return false;
    };
    let Ok(key) = p256::ecdsa::VerifyingKey::from_sec1_bytes(&public_key) else {
        return false;
    };
    key.verify_prehash(message_hash, &signature).is_ok()
}

fn verify_jwt_with_key_set(
    token: &str,
    keys: &KeySet,
    issuer: &str,
    audience: &str,
) -> Result<IdTokenClaims, JwtVerifyError> {
    let parts: Vec<&str> = token.split('.').collect();
    let [header_part, payload_part, signature_part] = parts.as_slice() else {
        return Err(JwtVerifyError::Invalid);
    };
    if header_part.is_empty() || payload_part.is_empty() || signature_part.is_empty() {
        return Err(JwtVerifyError::Invalid);
    }
    let header_bytes =
        crate::auth_utils::base64_url_decode(header_part).ok_or(JwtVerifyError::Invalid)?;
    let payload_bytes =
        crate::auth_utils::base64_url_decode(payload_part).ok_or(JwtVerifyError::Invalid)?;
    let signature =
        crate::auth_utils::base64_url_decode(signature_part).ok_or(JwtVerifyError::Invalid)?;
    let header: Value =
        serde_json::from_slice(&header_bytes).map_err(|_| JwtVerifyError::Invalid)?;
    let payload: Value =
        serde_json::from_slice(&payload_bytes).map_err(|_| JwtVerifyError::Invalid)?;
    let header = header.as_object().ok_or(JwtVerifyError::Invalid)?;
    let alg = header
        .get("alg")
        .and_then(Value::as_str)
        .ok_or(JwtVerifyError::Invalid)?;
    if alg != "RS256" && alg != "ES256" {
        return Err(JwtVerifyError::Invalid);
    }
    let header_kid = header.get("kid").and_then(Value::as_str);
    let key = keys.keys.iter().find(|key| {
        let key_type_ok = match alg {
            "RS256" => key.get("kty").and_then(Value::as_str) == Some("RSA"),
            "ES256" => {
                key.get("kty").and_then(Value::as_str) == Some("EC")
                    && key.get("crv").and_then(Value::as_str) == Some("P-256")
            }
            _ => false,
        };
        let kid_ok = match header_kid {
            Some(kid) => key.get("kid").and_then(Value::as_str) == Some(kid),
            None => true,
        };
        key_type_ok && kid_ok
    });
    let Some(key) = key else {
        return Err(JwtVerifyError::KeyNotFound);
    };
    let signing_input = format!("{header_part}.{payload_part}");
    let hash = Sha256::digest(signing_input.as_bytes());
    let verified = if alg == "RS256" {
        verify_rs256(&signature, signing_input.as_bytes(), key)
    } else {
        let mut digest = [0u8; 32];
        digest.copy_from_slice(&hash[..]);
        verify_es256(&signature, &digest, key)
    };
    if !verified {
        return Err(JwtVerifyError::Invalid);
    }
    let claims = payload.as_object().ok_or(JwtVerifyError::Invalid)?;
    if claims.get("iss").and_then(Value::as_str) != Some(issuer) {
        return Err(JwtVerifyError::Invalid);
    }
    let audience_ok = match claims.get("aud") {
        Some(Value::String(value)) => value == audience,
        Some(Value::Array(values)) => values.iter().any(|value| value.as_str() == Some(audience)),
        _ => false,
    };
    if !audience_ok {
        return Err(JwtVerifyError::Invalid);
    }
    let now = now_ms() / 1000.0;
    let expires_at = claims
        .get("exp")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .ok_or(JwtVerifyError::Invalid)?;
    if now > expires_at + 5.0 {
        return Err(JwtVerifyError::Invalid);
    }
    if let Some(not_before) = claims.get("nbf").and_then(Value::as_f64)
        && now + 5.0 < not_before
    {
        return Err(JwtVerifyError::Invalid);
    }
    let sub = claims
        .get("sub")
        .and_then(Value::as_str)
        .ok_or(JwtVerifyError::Invalid)?
        .to_owned();
    Ok(IdTokenClaims {
        sub,
        nonce: claims.get("nonce").cloned(),
        email: claims.get("email").cloned(),
    })
}

impl CodexChatGptAuth {
    async fn acquire_lock(&self) -> Result<tokio::sync::OwnedSemaphorePermit, ProviderSetupError> {
        let semaphore = Arc::clone(&self.lock);
        semaphore.acquire_owned().await.map_err(|_| {
            self.failure(
                "credential-lock",
                "Could not lock the ChatGPT connection for an update. Try again.",
            )
        })
    }

    fn random_token(&self, size: usize) -> Result<String, ProviderSetupError> {
        let mut bytes = vec![0u8; size];
        getrandom::fill(&mut bytes).map_err(|_| {
            self.failure(
                "callback",
                "Could not start the local sign-in callback. Try again.",
            )
        })?;
        Ok(crate::auth_utils::base64_url_encode(bytes))
    }

    async fn verify_id_token(
        &self,
        token: &str,
        audience: &str,
    ) -> Result<IdTokenClaims, ProviderSetupError> {
        let endpoints = self.discover().await?;
        let failure = || self.failure("verify", SIGN_IN_UNREACHABLE);
        let verify_with =
            |keys: &KeySet| verify_jwt_with_key_set(token, keys, &endpoints.issuer, audience);
        let cached = lock(&self.key_set).clone();
        match cached {
            Some(cached) if cached.expires_at > now_ms() => match verify_with(&cached.keys) {
                Ok(claims) => Ok(claims),
                Err(JwtVerifyError::KeyNotFound) => {
                    let keys = self.fetch_key_set(&endpoints.jwks_uri).await?;
                    verify_with(&keys).map_err(|_| failure())
                }
                Err(JwtVerifyError::Invalid) => Err(failure()),
            },
            _ => {
                let keys = self.fetch_key_set(&endpoints.jwks_uri).await?;
                verify_with(&keys).map_err(|_| failure())
            }
        }
    }

    async fn methods(&self) -> Result<Vec<ProviderAuthMethod>, ProviderSetupError> {
        let saved = self.read_registrations().await?;
        let active = self.read().await?;
        let sessions = self.read_sessions().await?.sessions;
        let active_or_last = active
            .as_ref()
            .map(|record| record.client_id.clone())
            .or_else(|| saved.last_client_id.clone());
        let current = saved
            .profiles
            .iter()
            .find(|profile| Some(profile.client_id.as_str()) == active_or_last.as_deref())
            .cloned();
        let profiles = match current.clone() {
            Some(current) => {
                let mut profiles = vec![current.clone()];
                profiles.extend(
                    saved
                        .profiles
                        .into_iter()
                        .filter(|profile| profile.client_id != current.client_id),
                );
                profiles
            }
            None => saved.profiles,
        };
        let current_email = current
            .as_ref()
            .and_then(truthy_registration_email)
            .map(str::to_owned);
        let mut methods = vec![
            ProviderAuthMethod {
                id: "chatgpt".to_owned(),
                account_email: current_email.clone(),
                can_remove: None,
                name: "Sign in with ChatGPT".to_owned(),
                description: current_email
                    .as_ref()
                    .map(|email| format!("Reconnect {email}.")),
                method_type: ProviderAuthMethodType::Agent,
            },
            ProviderAuthMethod {
                id: "chatgpt-change-account".to_owned(),
                account_email: None,
                can_remove: None,
                name: "Use a different ChatGPT account".to_owned(),
                description: Some("Register a connection for another ChatGPT account.".to_owned()),
                method_type: ProviderAuthMethodType::Agent,
            },
        ];
        for profile in profiles.iter().take(30) {
            let profile_email = truthy_registration_email(profile).map(str::to_owned);
            let label = profile.connection_label.as_deref().unwrap_or_default();
            methods.push(ProviderAuthMethod {
                id: profile_method_id(&profile.client_id),
                account_email: profile_email.clone(),
                can_remove: Some(
                    profile.subject.is_none()
                        && !sessions
                            .iter()
                            .any(|session| session.client_id == profile.client_id),
                ),
                name: format!(
                    "{} · {}",
                    profile_email.as_deref().unwrap_or("ChatGPT account"),
                    label
                ),
                description: Some("Reuse this account's original sign-in registration.".to_owned()),
                method_type: ProviderAuthMethodType::Agent,
            });
        }
        Ok(methods)
    }

    async fn authenticate_with_lock(
        self: &Arc<Self>,
        method: String,
        context: ProviderAuthFlowContext,
    ) -> Result<(), ProviderSetupError> {
        let _permit = self.acquire_lock().await?;
        self.authenticate(&method, context).await
    }

    async fn authenticate(
        &self,
        method: &str,
        context: ProviderAuthFlowContext,
    ) -> Result<(), ProviderSetupError> {
        let endpoints = self.discover().await?;
        let previous = self.read().await?;
        let registrations = self.read_registrations().await?;
        let changing_account = method == "chatgpt-change-account";
        let selected_client_id = match method.strip_prefix("chatgpt-profile:") {
            Some(client_id) => Some(client_id.to_owned()),
            None => previous
                .as_ref()
                .map(|record| record.client_id.clone())
                .or_else(|| registrations.last_client_id.clone()),
        };
        let saved_registration = if changing_account {
            None
        } else {
            selected_client_id.as_deref().and_then(|client_id| {
                registrations
                    .profiles
                    .iter()
                    .find(|profile| profile.client_id == client_id)
                    .cloned()
            })
        };
        let legacy_callback = saved_registration
            .as_ref()
            .and_then(|registration| registration.redirect_uri.as_deref())
            .is_some_and(|uri| uri.contains("//localhost:"));
        let registered_client_id = if legacy_callback {
            None
        } else {
            saved_registration
                .as_ref()
                .map(|registration| registration.client_id.clone())
        };
        let selected_tokens = self
            .read_sessions()
            .await?
            .sessions
            .into_iter()
            .find(|session| Some(session.client_id.as_str()) == selected_client_id.as_deref());
        let state = self.random_token(32)?;
        let nonce = self.random_token(32)?;
        let verifier = self.random_token(64)?;
        let return_url = codex_auth_return_url(context.return_url.as_deref())
            .or_else(|| codex_auth_return_url(self.options.default_return_url.as_deref()));
        let page_nonce = self.random_token(24)?;
        let client_callback = context.callback_mode.as_deref() == Some("client");
        let (callback_sender, callback_rx) = oneshot::channel::<Url>();
        let callback_sender = Arc::new(Mutex::new(Some(callback_sender)));
        let used = Arc::new(AtomicBool::new(false));
        let (page_tx, page_rx) = oneshot::channel::<bool>();
        let (page_done_tx, page_done_rx) = oneshot::channel::<()>();
        let server = if client_callback {
            drop(page_rx);
            drop(page_done_tx);
            None
        } else {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|_| {
                self.failure(
                    "callback",
                    "Could not start the local sign-in callback. Try again.",
                )
            })?;
            let address = listener.local_addr().map_err(|_| {
                self.failure(
                    "callback",
                    "Could not start the local sign-in callback. Try again.",
                )
            })?;
            Some((
                spawn_callback_server(
                    listener,
                    state.clone(),
                    Arc::clone(&callback_sender),
                    Arc::clone(&used),
                    page_rx,
                    page_done_tx,
                    return_url.clone(),
                    page_nonce.clone(),
                ),
                address,
            ))
        };
        let port = match &server {
            Some((_, address)) => address.port(),
            None => {
                let random = getrandom::u32().map_err(|_| {
                    self.failure(
                        "callback",
                        "Could not start the local sign-in callback. Try again.",
                    )
                })?;
                (49_152 + (random % (65_536 - 49_152))) as u16
            }
        };
        let _server = server.map(|(server, _)| server);
        let redirect_uri = format!("http://127.0.0.1:{port}/auth/callback");
        let id_token_hint = selected_tokens
            .as_ref()
            .and_then(|tokens| tokens.id_token.clone())
            .or_else(|| {
                self.options
                    .reconnect_profile
                    .as_ref()
                    .and_then(|profile| profile.id_token_hint.clone())
            });
        let code_challenge =
            crate::auth_utils::base64_url_encode(&Sha256::digest(verifier.as_bytes())[..]);
        let mut url = Url::parse(&endpoints.authorization_endpoint).map_err(|_| {
            self.failure(
                "callback",
                "Could not start the local sign-in callback. Try again.",
            )
        })?;
        url.set_query(None);
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair(
                "client_id",
                registered_client_id
                    .as_deref()
                    .unwrap_or("dynamic_agent_client"),
            );
            if registered_client_id.is_some() {
                if let Some(email) = saved_registration
                    .as_ref()
                    .and_then(truthy_registration_email)
                {
                    pairs.append_pair("login_hint", email);
                }
                if let Some(hint) = id_token_hint.as_deref().filter(|hint| !hint.is_empty()) {
                    pairs.append_pair("id_token_hint", hint);
                }
                let sharing_disabled = saved_registration
                    .as_ref()
                    .and_then(|registration| registration.sharing_enabled)
                    == Some(false)
                    || selected_tokens.as_ref().is_some_and(|tokens| {
                        !tokens.scopes.iter().any(|scope| scope == REQUIRED_SCOPE)
                    });
                if sharing_disabled {
                    pairs.append_pair("prompt", "consent");
                }
            } else {
                pairs.append_pair("agent_name_hint", "Ortres");
            }
            pairs.append_pair("ext_agent_host_id", &self.host_id);
            pairs.append_pair("response_type", "code");
            pairs.append_pair("redirect_uri", &redirect_uri);
            pairs.append_pair("scope", AUTHORIZATION_SCOPE);
            pairs.append_pair("resource", &self.resource);
            pairs.append_pair("state", &state);
            pairs.append_pair("nonce", &nonce);
            pairs.append_pair("code_challenge_method", "S256");
            pairs.append_pair("code_challenge", &code_challenge);
        }
        let instance_id = self.options.instance_id.clone();
        let complete_redirect_uri = redirect_uri.clone();
        let complete_state = state.clone();
        let complete_sender = Arc::clone(&callback_sender);
        let complete_used = Arc::clone(&used);
        let complete: ProviderAuthCompleteFn =
            Arc::new(move |callback_url: String| -> SetupFuture {
                let redirect_uri = complete_redirect_uri.clone();
                let state = complete_state.clone();
                let callback_sender = Arc::clone(&complete_sender);
                let used = Arc::clone(&complete_used);
                let instance_id = instance_id.clone();
                Box::pin(async move {
                    let returned = codex_callback_url(&callback_url, &redirect_uri, &state)
                        .map_err(|_| setup_failure(&instance_id, "complete", REDIRECT_MISMATCH))?;
                    if used.swap(true, AtomicOrdering::SeqCst) {
                        return Err(setup_failure(&instance_id, "complete", REDIRECT_MISMATCH));
                    }
                    let sender = lock(&callback_sender).take().ok_or_else(|| {
                        setup_failure(
                            &instance_id,
                            "callback",
                            "ChatGPT sign-in could not be completed.",
                        )
                    })?;
                    sender.send(returned).map_err(|_| {
                        setup_failure(
                            &instance_id,
                            "callback",
                            "ChatGPT sign-in could not be completed.",
                        )
                    })?;
                    Ok(())
                })
            });
        context.set_interaction(
            ProviderAuthInteraction::Browser {
                id: context.flow_id.clone(),
                url: url.to_string(),
                requires_consent: false,
                accepts_callback: Some(true),
            },
            None,
            Some(complete),
        );
        let received = match callback_rx.await {
            Ok(url) => url,
            Err(_) => {
                let _ = page_tx.send(false);
                return Err(self.failure("callback", "ChatGPT sign-in could not be completed."));
            }
        };
        let nonce_value = Value::String(nonce.clone());
        let result = self
            .complete_sign_in(
                received,
                &endpoints,
                previous.as_ref(),
                &registrations,
                registered_client_id.as_deref(),
                saved_registration.as_ref(),
                &state,
                &verifier,
                &redirect_uri,
                &nonce_value,
                &context,
            )
            .await;
        let _ = page_tx.send(result.is_ok());
        let _ = page_done_rx.await;
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn complete_sign_in(
        &self,
        returned: Url,
        endpoints: &Discovery,
        previous: Option<&CodexChatGptCredentials>,
        registrations: &RegistrationProfiles,
        registered_client_id: Option<&str>,
        saved_registration: Option<&Registration>,
        state: &str,
        verifier: &str,
        redirect_uri: &str,
        nonce: &Value,
        context: &ProviderAuthFlowContext,
    ) -> Result<(), ProviderSetupError> {
        if query_first(&returned, "state").as_deref() != Some(state) {
            return Err(self.failure(
                "callback",
                "ChatGPT sign-in could not be verified. Start again.",
            ));
        }
        if has_query(&returned, "error") {
            let detail = if query_first(&returned, "error").as_deref() == Some("access_denied") {
                "ChatGPT sign-in was declined. Sign in again when you are ready."
            } else {
                "ChatGPT sign-in could not be completed. Start again."
            };
            return Err(self.failure("callback", detail));
        }
        let code = query_first(&returned, "code").filter(|code| !code.is_empty());
        let client_id = registered_client_id
            .map(str::to_owned)
            .or_else(|| query_first(&returned, "client_id"));
        let Some(code) = code else {
            return Err(self.failure(
                "callback",
                "ChatGPT registration is incomplete. Start sign-in again.",
            ));
        };
        let Some(client_id) = client_id.filter(|client_id| client_id.starts_with("oaiapp_")) else {
            return Err(self.failure(
                "callback",
                "ChatGPT registration is incomplete. Start sign-in again.",
            ));
        };
        let returned_client_id = query_first(&returned, "client_id");
        if registered_client_id.is_some()
            && has_query(&returned, "client_id")
            && returned_client_id.as_deref() != registered_client_id
        {
            return Err(self.failure(
                "callback",
                "ChatGPT registration is incomplete. Start sign-in again.",
            ));
        }
        context.verifying();
        let tokens = match self
            .exchange(&[
                ("grant_type".to_owned(), "authorization_code".to_owned()),
                ("client_id".to_owned(), client_id.clone()),
                ("code".to_owned(), code),
                ("code_verifier".to_owned(), verifier.to_owned()),
                ("redirect_uri".to_owned(), redirect_uri.to_owned()),
                ("resource".to_owned(), self.resource.clone()),
            ])
            .await
        {
            Ok(tokens) => tokens,
            Err(error) if error.operation == "code-expired" => {
                if registered_client_id.is_none() {
                    let registration = Registration {
                        client_id: client_id.clone(),
                        subject: None,
                        connection_label: None,
                        sharing_enabled: None,
                        email: None,
                        redirect_uri: Some(redirect_uri.to_owned()),
                    };
                    self.with_session_lock(async { self.save_registration(registration).await })
                        .await?;
                }
                return Err(self.failure(
                    "exchange",
                    "This sign-in code expired. Reconnect the saved ChatGPT profile to start a fresh sign-in.",
                ));
            }
            Err(error) => return Err(error),
        };
        let Some(id_token) = tokens.id_token.clone().filter(|token| !token.is_empty()) else {
            return Err(self.failure(
                "verify",
                "ChatGPT did not return a verified identity. Sign in again.",
            ));
        };
        let claims = self
            .verify_id_token(&id_token, &client_id)
            .await
            .map_err(|_| {
                self.failure(
                    "verify",
                    "ChatGPT sign-in could not be verified. Start again.",
                )
            })?;
        if claims.nonce.as_ref() != Some(nonce) {
            return Err(self.failure(
                "verify",
                "ChatGPT sign-in could not be verified. Start again.",
            ));
        }
        let identity = (
            claims.sub,
            claims
                .email
                .as_ref()
                .and_then(Value::as_str)
                .map(str::to_owned),
        );
        let expected_subject = saved_registration
            .and_then(|registration| registration.subject.clone())
            .or_else(|| {
                previous
                    .filter(|record| registered_client_id == Some(record.client_id.as_str()))
                    .map(|record| record.subject.clone())
            });
        if registered_client_id.is_some()
            && expected_subject
                .as_deref()
                .is_some_and(|subject| identity.0.as_str() != subject)
        {
            return Err(self.failure(
                "verify",
                "This sign-in returned a different ChatGPT account. Use the different-account sign-in option instead. Your saved connection is unchanged.",
            ));
        }
        let known_profile = registrations
            .profiles
            .iter()
            .find(|profile| profile.client_id == client_id);
        if let Some(known_profile) = known_profile {
            let callback_conflict = known_profile
                .redirect_uri
                .as_deref()
                .is_some_and(|original| redirect_uri_conflicts(original, redirect_uri));
            let subject_conflict = known_profile
                .subject
                .as_deref()
                .is_some_and(|subject| !subject.is_empty() && subject != identity.0.as_str());
            if callback_conflict || subject_conflict {
                return Err(self.failure(
                    "verify",
                    "ChatGPT returned a conflicting account registration. Start again.",
                ));
            }
        }
        if tokens.token_type.to_lowercase() != "bearer" {
            return Err(self.failure(
                "verify",
                "ChatGPT returned an unsupported connection. Sign in again.",
            ));
        }
        let scopes: Vec<String> = tokens.scope.split_whitespace().map(str::to_owned).collect();
        let sharing_enabled = scopes.iter().any(|scope| scope == REQUIRED_SCOPE);
        let record = CodexChatGptCredentials {
            client_id: client_id.clone(),
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: now_ms() + tokens.expires_in as f64 * 1000.0,
            earliest_refresh_at: earliest(tokens.earliest_refresh_at.as_ref()),
            scopes: scopes.clone(),
            subject: identity.0.clone(),
            email: identity.1.clone(),
            id_token: Some(id_token),
            issuer: Some(endpoints.issuer.clone()),
        };
        self.with_session_lock(async {
            self.save_registration(Registration {
                client_id: client_id.clone(),
                subject: Some(identity.0.clone()),
                connection_label: None,
                sharing_enabled: Some(sharing_enabled),
                email: Some(identity.1.clone()),
                redirect_uri: Some(redirect_uri.to_owned()),
            })
            .await?;
            let activate = sharing_enabled || self.read().await?.is_none();
            self.save(record, activate).await
        })
        .await?;
        if !sharing_enabled {
            let changed_account = previous.is_some_and(|record| record.client_id != client_id);
            let detail = if changed_account {
                "Token sharing was not enabled for the new account. Your existing ChatGPT connection is unchanged."
            } else {
                "Signed in with ChatGPT, but token sharing is disabled. Sign in again and enable token sharing, or use another provider."
            };
            return Err(self.failure("sharing", detail));
        }
        Ok(())
    }

    fn profile_key(&self, record: &CodexChatGptCredentials) -> String {
        profile_key_for_record(record)
    }

    async fn access(&self) -> Result<CodexChatGptCredentials, ProviderSetupError> {
        let _permit = self.acquire_lock().await?;
        self.with_session_lock(async { self.access_unlocked().await })
            .await
    }

    async fn access_unlocked(&self) -> Result<CodexChatGptCredentials, ProviderSetupError> {
        let Some(mut record) = self.read().await? else {
            return Err(self.failure("access", "Sign in with ChatGPT to use managed Codex."));
        };
        if self
            .options
            .expected_profile_key
            .as_deref()
            .is_some_and(|expected| expected != self.profile_key(&record))
        {
            return Err(self.failure(
                "access",
                "The ChatGPT connection changed. Start a new session.",
            ));
        }
        if !record.scopes.iter().any(|scope| scope == REQUIRED_SCOPE) {
            return Err(self.failure(
                "sharing",
                "Token sharing is disabled. Sign in with ChatGPT and enable token sharing.",
            ));
        }
        let now = now_ms();
        if record.expires_at - now > 60_000.0 {
            return Ok(record);
        }
        if let Some(earliest_refresh_at) = record.earliest_refresh_at
            && earliest_refresh_at > now
        {
            if record.expires_at > now {
                return Ok(record);
            }
            return Err(self.failure(
                "refresh",
                "ChatGPT cannot renew this connection yet. Try again shortly.",
            ));
        }
        let refresh_token = record
            .refresh_token
            .clone()
            .filter(|token| !token.is_empty());
        let Some(refresh_token) = refresh_token else {
            self.remove().await?;
            return Err(self.failure("refresh", "Your ChatGPT connection expired. Sign in again."));
        };
        let refresh_body = [
            ("grant_type".to_owned(), "refresh_token".to_owned()),
            ("client_id".to_owned(), record.client_id.clone()),
            ("refresh_token".to_owned(), refresh_token),
            ("resource".to_owned(), self.resource.clone()),
        ];
        let exchange = self.exchange(&refresh_body);
        let tokens = match tokio::time::timeout(Duration::from_secs(20), exchange).await {
            Ok(Ok(tokens)) => tokens,
            Ok(Err(error)) if error.operation == "client" => return Err(error),
            _ => {
                return Err(self.failure(
                    "refresh",
                    "Could not renew the ChatGPT connection. Retry, or sign in again.",
                ));
            }
        };
        let Some(refresh_token) = tokens
            .refresh_token
            .clone()
            .filter(|token| !token.is_empty())
        else {
            return Err(self.failure(
                "refresh",
                "ChatGPT returned an invalid renewal. Sign in again.",
            ));
        };
        if tokens.token_type.to_lowercase() != "bearer" {
            return Err(self.failure(
                "refresh",
                "ChatGPT returned an invalid renewal. Sign in again.",
            ));
        }
        record.access_token = tokens.access_token;
        record.refresh_token = Some(refresh_token);
        record.expires_at = now_ms() + tokens.expires_in as f64 * 1000.0;
        record.earliest_refresh_at = earliest(tokens.earliest_refresh_at.as_ref());
        record.scopes = tokens.scope.split_whitespace().map(str::to_owned).collect();
        self.save(record.clone(), true).await?;
        if !record.scopes.iter().any(|scope| scope == REQUIRED_SCOPE) {
            return Err(self.failure(
                "sharing",
                "ChatGPT token sharing is no longer enabled. Sign in again.",
            ));
        }
        Ok(record)
    }

    async fn logout(&self) -> Result<Option<String>, ProviderSetupError> {
        let _permit = self.acquire_lock().await?;
        self.with_session_lock(async { self.logout_unlocked().await })
            .await
    }

    async fn logout_unlocked(&self) -> Result<Option<String>, ProviderSetupError> {
        let credentials = self.read().await?;
        let refresh_token = credentials
            .as_ref()
            .and_then(|record| record.refresh_token.clone())
            .filter(|token| !token.is_empty());
        let mut confirmed = refresh_token.is_none();
        if let Some(refresh_token) = refresh_token {
            let client_id = credentials
                .as_ref()
                .map(|record| record.client_id.clone())
                .unwrap_or_default();
            for attempt in 0..3 {
                let (attempt_confirmed, retry) =
                    self.revoke_token(&refresh_token, &client_id).await;
                confirmed = attempt_confirmed;
                if confirmed || !retry || attempt == 2 {
                    break;
                }
                let delay = if attempt == 0 { 250 } else { 1_000 };
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
        self.remove().await?;
        if confirmed {
            Ok(None)
        } else {
            Ok(Some(
                "Signed out locally. Remote revocation could not be confirmed. Disconnect the app in ChatGPT Settings."
                    .to_owned(),
            ))
        }
    }

    async fn revoke_token(&self, token: &str, client_id: &str) -> (bool, bool) {
        let work = async {
            let Ok(endpoints) = self.discover().await else {
                return (false, true);
            };
            let Some(endpoint) = endpoints.revocation_endpoint else {
                return (false, false);
            };
            let response = self
                .http
                .post(&endpoint)
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/x-www-form-urlencoded",
                )
                .body(encode_form(&[
                    ("token".to_owned(), token.to_owned()),
                    ("token_type_hint".to_owned(), "refresh_token".to_owned()),
                    ("client_id".to_owned(), client_id.to_owned()),
                ]))
                .send()
                .await;
            let Ok(response) = response else {
                return (false, true);
            };
            let status = response.status().as_u16();
            (status == 200, status >= 500)
        };
        match tokio::time::timeout(Duration::from_secs(10), work).await {
            Ok(result) => result,
            Err(_) => (false, true),
        }
    }

    async fn remove_saved_method(
        self: &Arc<Self>,
        method_id: &str,
    ) -> Result<(), ProviderSetupError> {
        let _permit = self.acquire_lock().await?;
        let method_id = method_id.to_owned();
        let auth = Arc::clone(self);
        let task_auth = Arc::clone(&auth);
        auth.with_session_lock(async move {
            let saved = task_auth.read_registrations().await?;
            let profile = saved
                .profiles
                .iter()
                .find(|entry| profile_method_id(&entry.client_id) == method_id)
                .cloned();
            let Some(profile) = profile else {
                return Err(task_auth.failure(
                    "removeMethod",
                    "Only incomplete ChatGPT connections can be removed.",
                ));
            };
            if profile.subject.is_some()
                || task_auth
                    .read_sessions()
                    .await?
                    .sessions
                    .iter()
                    .any(|session| session.client_id == profile.client_id)
            {
                return Err(task_auth.failure(
                    "removeMethod",
                    "Only incomplete ChatGPT connections can be removed.",
                ));
            }
            let profiles: Vec<Registration> = saved
                .profiles
                .into_iter()
                .filter(|entry| entry.client_id != profile.client_id)
                .collect();
            let last_client_id =
                if saved.last_client_id.as_deref() == Some(profile.client_id.as_str()) {
                    profiles.first().map(|entry| entry.client_id.clone())
                } else {
                    saved.last_client_id
                };
            let failed = || {
                task_auth.failure(
                    "removeMethod",
                    "Could not remove the saved ChatGPT connection. Try again.",
                )
            };
            let encoded = encode_registration(&RegistrationProfiles {
                profiles,
                last_client_id,
            })
            .map_err(|_| failed())?;
            task_auth
                .registration_store()
                .set(encoded.as_bytes())
                .map_err(|_| failed())
        })
        .await
    }

    async fn reconnect_profile(
        &self,
        method_id: &str,
    ) -> Result<Option<ChatGptReconnectProfile>, ProviderSetupError> {
        if method_id == "chatgpt-change-account" {
            return Ok(None);
        }
        let registrations = self.read_registrations().await?;
        let active = self.read().await?;
        let client_id = match method_id.strip_prefix("chatgpt-profile:") {
            Some(client_id) => Some(client_id.to_owned()),
            None => active
                .as_ref()
                .map(|record| record.client_id.clone())
                .or_else(|| registrations.last_client_id.clone()),
        };
        let registration = client_id.as_deref().and_then(|client_id| {
            registrations
                .profiles
                .iter()
                .find(|profile| profile.client_id == client_id)
                .cloned()
        });
        let Some(registration) = registration else {
            if method_id.starts_with("chatgpt-profile:") {
                return Err(self.failure("export", "This saved connection is no longer available."));
            }
            return Ok(None);
        };
        let session = self
            .read_sessions()
            .await?
            .sessions
            .into_iter()
            .find(|session| Some(session.client_id.as_str()) == client_id.as_deref());
        let id_token_hint = session
            .and_then(|session| session.id_token)
            .filter(|id_token| !id_token.is_empty());
        Ok(Some(ChatGptReconnectProfile {
            client_id: registration.client_id,
            subject: registration.subject,
            email: registration.email,
            redirect_uri: registration.redirect_uri,
            connection_label: registration.connection_label,
            sharing_enabled: registration.sharing_enabled,
            id_token_hint,
        }))
    }

    async fn export_profile(&self) -> Result<ChatGptTransferredProfile, ProviderSetupError> {
        let credentials = self.read().await?;
        let Some(credentials) = credentials else {
            return Err(self.failure(
                "export",
                "Complete ChatGPT sign-in before transferring this connection.",
            ));
        };
        let registration = self
            .read_registrations()
            .await?
            .profiles
            .into_iter()
            .find(|profile| profile.client_id == credentials.client_id);
        let Some(registration) = registration else {
            return Err(self.failure(
                "export",
                "Complete ChatGPT sign-in before transferring this connection.",
            ));
        };
        if credentials
            .id_token
            .as_deref()
            .is_none_or(|token| token.is_empty())
            || credentials
                .issuer
                .as_deref()
                .is_none_or(|issuer| issuer.is_empty())
        {
            return Err(self.failure(
                "export",
                "Complete ChatGPT sign-in before transferring this connection.",
            ));
        }
        Ok(ChatGptTransferredProfile {
            registration: ChatGptReconnectProfile {
                client_id: registration.client_id,
                subject: registration.subject,
                email: registration.email,
                redirect_uri: registration.redirect_uri,
                connection_label: registration.connection_label,
                sharing_enabled: registration.sharing_enabled,
                id_token_hint: None,
            },
            credentials,
        })
    }

    async fn import_profile(
        self: &Arc<Self>,
        controller: &Controller,
        profile: ChatGptTransferredProfile,
        stop_sessions: SetupFuture<()>,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        let _permit = self.acquire_lock().await?;
        let endpoints = self.discover().await?;
        let credentials = &profile.credentials;
        let invalid_detail = "The transferred ChatGPT connection is invalid or expired.";
        if credentials.client_id != profile.registration.client_id
            || credentials.issuer.as_deref() != Some(endpoints.issuer.as_str())
            || !credentials
                .scopes
                .iter()
                .any(|scope| scope == REQUIRED_SCOPE)
            || credentials.expires_at <= now_ms()
        {
            return Err(self.failure("import", invalid_detail));
        }
        let id_token = credentials
            .id_token
            .as_deref()
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                self.failure(
                    "import",
                    "The transferred ChatGPT identity could not be verified.",
                )
            })?;
        let claims = self
            .verify_id_token(id_token, &credentials.client_id)
            .await
            .map_err(|_| {
                self.failure(
                    "import",
                    "The transferred ChatGPT identity could not be verified.",
                )
            })?;
        let registration_email_matches = match &profile.registration.email {
            None => true,
            Some(email) => email == &credentials.email,
        };
        if claims.sub != credentials.subject
            || profile.registration.subject.as_deref() != Some(credentials.subject.as_str())
            || !claims_email_matches(claims.email.as_ref(), &credentials.email)
            || !registration_email_matches
        {
            return Err(self.failure(
                "import",
                "The transferred ChatGPT identity does not match its profile.",
            ));
        }
        let auth = Arc::clone(self);
        let profile_for_save = profile.clone();
        let update: SetupFuture<()> = Box::pin(async move {
            let save = {
                let auth = Arc::clone(&auth);
                async move { auth.save_imported(profile_for_save).await }
            };
            auth.with_session_lock(save).await
        });
        controller.adopt_credentials(update, stop_sessions).await
    }

    async fn save_imported(
        &self,
        profile: ChatGptTransferredProfile,
    ) -> Result<(), ProviderSetupError> {
        let registration = Registration {
            client_id: profile.registration.client_id,
            subject: profile.registration.subject,
            connection_label: profile.registration.connection_label,
            sharing_enabled: profile.registration.sharing_enabled,
            email: profile.registration.email,
            redirect_uri: profile.registration.redirect_uri,
        };
        let saved = self.read_registrations().await?;
        if let Some(existing) = saved
            .profiles
            .iter()
            .find(|saved| saved.client_id == registration.client_id)
            && let Some(subject) = existing
                .subject
                .as_deref()
                .filter(|subject| !subject.is_empty())
            && subject != profile.credentials.subject.as_str()
        {
            return Err(self.failure(
                "import",
                "The transferred identity conflicts with the saved ChatGPT connection.",
            ));
        }
        self.save_registration(registration).await?;
        self.save(profile.credentials, true).await
    }

    fn controller(self: &Arc<Self>, scope: &ProviderAuthScope) -> Controller {
        let methods_auth = Arc::clone(self);
        let methods = Arc::new(move || -> SetupFuture<Vec<ProviderAuthMethod>> {
            let auth = Arc::clone(&methods_auth);
            Box::pin(async move { auth.methods().await })
        });
        let authenticate_auth = Arc::clone(self);
        let authenticate = Arc::new(
            move |method: String, context: ProviderAuthFlowContext| -> SetupFuture {
                let auth = Arc::clone(&authenticate_auth);
                Box::pin(async move { auth.authenticate_with_lock(method, context).await })
            },
        );
        let logout_auth = Arc::clone(self);
        let logout = Arc::new(move || -> SetupFuture<Option<String>> {
            let auth = Arc::clone(&logout_auth);
            Box::pin(async move { auth.logout().await })
        });
        let remove_auth = Arc::clone(self);
        let remove_method: Option<Arc<dyn Fn(String) -> SetupFuture + Send + Sync>> =
            Some(Arc::new(move |method_id: String| -> SetupFuture {
                let auth = Arc::clone(&remove_auth);
                Box::pin(async move { auth.remove_saved_method(&method_id).await })
            }));
        let options = ProviderAuthFlowOptions {
            instance_id: self.options.instance_id.clone(),
            credential_binding: CredentialBinding {
                owner: "t3".to_owned(),
                key: self.store_key.clone(),
            },
            methods,
            default_method_id: None,
            refresh_methods_after_auth: true,
            authenticate,
            logout,
            remove_method,
            timeout_ms: None,
        };
        ortres_provider::provider_core::server_provider_auth_flow::make(options, scope)
    }
}

/// The object `makeCodexChatGptAuth` returns once the sign-in flow controller exists.
pub struct CodexChatGptAuthService {
    pub controller: Controller,
    auth: Arc<CodexChatGptAuth>,
    scope: ProviderAuthScope,
}

impl CodexChatGptAuthService {
    pub async fn read(&self) -> Result<Option<CodexChatGptCredentials>, ProviderSetupError> {
        self.auth.read().await
    }

    pub async fn access(&self) -> Result<CodexChatGptCredentials, ProviderSetupError> {
        self.auth.access().await
    }

    pub fn profile_key(&self, record: &CodexChatGptCredentials) -> String {
        self.auth.profile_key(record)
    }

    pub async fn export_profile(&self) -> Result<ChatGptTransferredProfile, ProviderSetupError> {
        self.auth.export_profile().await
    }

    pub async fn reconnect_profile(
        &self,
        method_id: &str,
    ) -> Result<Option<ChatGptReconnectProfile>, ProviderSetupError> {
        self.auth.reconnect_profile(method_id).await
    }

    pub async fn import_profile(
        &self,
        profile: ChatGptTransferredProfile,
        stop_sessions: SetupFuture<()>,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        self.auth
            .import_profile(&self.controller, profile, stop_sessions)
            .await
    }

    pub async fn revoke(&self) -> Result<(), ProviderSetupError> {
        let _permit = self.auth.acquire_lock().await?;
        self.auth
            .with_session_lock(async { self.auth.remove().await })
            .await
    }
}

/// `makeCodexChatGptAuth`, completed: save an initial reconnect profile, build the
/// `ProviderAuthFlow` controller and return the service part 2 exposes.
pub async fn make_codex_chat_gpt_auth_service(
    auth: Arc<CodexChatGptAuth>,
) -> Result<CodexChatGptAuthService, ProviderSetupError> {
    if let Some(reconnect) = auth.options.reconnect_profile.clone() {
        let registration = Registration {
            client_id: reconnect.client_id,
            subject: reconnect.subject,
            connection_label: reconnect.connection_label,
            sharing_enabled: reconnect.sharing_enabled,
            email: reconnect.email,
            redirect_uri: reconnect.redirect_uri,
        };
        auth.save_registration(registration).await?;
    }
    let scope = ProviderAuthScope::make();
    let controller = auth.controller(&scope);
    Ok(CodexChatGptAuthService {
        controller,
        auth,
        scope,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    const RSA_JWK: &str = r#"{"kty":"RSA","n":"tZu4RWFExPrrFGWr1OI-wdqfkLzwvXO0GiSbl5l3_GhLaIUWii3Gwh7N03eukFVTonvFSrQEJacVPD7xgDQkLlmUpenjLVhbsxRu_MoP8_Fg-HRRNvJ2vQw9ElJiuHO-TKTMOnzud8KtPRZaFRLscyfIK1IgWd8WMhihaxdunpkqgU3FO3lUaiFGSo0O70m8iADWnreGlRz3G58yib-FRb_aoPsPOCOmEXkMBp8IarM9gyCBrkxIdIE6T4A1yDLSB1q3V41jvGEdMeg8RfRv9-3xJg87kYFqb1VMWJXjYPp73-HdO-boUdhkek1ZPCC_J8_abTSFmvzhVVf9pBaeXQ","e":"AQAB","kid":"test","alg":"RS256","use":"sig"}"#;
    const RSA_TOKEN: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6InRlc3QifQ.eyJpc3MiOiJodHRwczovL2F1dGgub3BlbmFpLmNvbSIsImF1ZCI6Im9haWFwcF90ZXN0Iiwic3ViIjoidXNlci10ZXN0Iiwibm9uY2UiOiJub25jZS0xIiwiZW1haWwiOiJoaWRkZW5AZXhhbXBsZS50ZXN0IiwiZXhwIjo0MTAyNDQ0ODAwfQ.Egqy1iLud_DG7JrptbZWj2f8qXX6NYeB5SKfv9wiT-Z7M6-OjL2im2d2hmWxUl7pO3x6w_ZbH2Xe7SNCrlJ2hs8HbPMbQVvDQSWVK4u0CVH-V6dQ--Upcfdhm_b018KkPd3m9-dwoxU3iLwfGmS45hOwV_mFs62UKYysxirsn2etontqQQwIZbJJZVxTQUt8NfzQPOYQtuxRt-5hMToGGH96obQiB24PeZVgYzyPqxFihRU4ZSf5ojPd64RZsFqmaMWhjTgnpD8tCovVOH4mOgk0ULJPya8-xB5vWox2N4Gjuk_YmWi4NtMEYVOm13ZsWMDC7UzMJqDE2gTPbVyWkA";

    #[test]
    fn verifies_rs256_id_tokens_and_claims() {
        let jwk: Value = serde_json::from_str(RSA_JWK).expect("jwk");
        let keys = decode_key_set(&json!([jwk])).expect("key set");
        let claims =
            verify_jwt_with_key_set(RSA_TOKEN, &keys, "https://auth.openai.com", "oaiapp_test")
                .expect("verified token");
        assert_eq!(claims.sub, "user-test");
        assert_eq!(claims.nonce, Some(json!("nonce-1")));
        assert_eq!(claims.email, Some(json!("hidden@example.test")));
        assert_eq!(
            verify_jwt_with_key_set(RSA_TOKEN, &keys, "https://auth.openai.com", "other"),
            Err(JwtVerifyError::Invalid)
        );
        let missing_kid = {
            let mut key = keys.keys[0].clone();
            key.remove("kid");
            KeySet { keys: vec![key] }
        };
        assert_eq!(
            verify_jwt_with_key_set(
                RSA_TOKEN,
                &missing_kid,
                "https://auth.openai.com",
                "oaiapp_test"
            ),
            Err(JwtVerifyError::KeyNotFound)
        );
    }

    #[test]
    fn big_uint_modular_exponentiation_handles_rsa_terms() {
        let base = BigUint::from_u32(2);
        let exponent = BigUint::from_u32(10);
        let modulus = BigUint::from_u32(1_000);
        assert_eq!(
            BigUint::mod_pow(&base, &exponent, &modulus).to_be_bytes_padded(2),
            vec![0, 24]
        );
        let left = BigUint::from_be_bytes(&[0x01, 0x02, 0x03, 0x04]);
        let right = BigUint::from_be_bytes(&[0x05, 0x06]);
        assert_eq!(
            left.multiply(&right).to_be_bytes_padded(6),
            vec![0x00, 0x05, 0x10, 0x1b, 0x26, 0x18]
        );
    }

    #[test]
    fn profile_key_hashes_client_subject_and_id_token() {
        let record = CodexChatGptCredentials {
            client_id: "oaiapp_test".to_owned(),
            access_token: "access".to_owned(),
            refresh_token: None,
            expires_at: 4_102_444_800_000.0,
            earliest_refresh_at: None,
            scopes: vec![REQUIRED_SCOPE.to_owned()],
            subject: "user-test".to_owned(),
            email: None,
            id_token: Some("token".to_owned()),
            issuer: Some("https://auth.openai.com".to_owned()),
        };
        assert_eq!(
            profile_key_for_record(&record),
            "e2275d7edeafc87635f90f921e481c39fd0b3f45556d60fa3793f448ed9577fa"
        );
    }

    #[test]
    fn claim_email_and_redirect_comparisons_match_the_typescript_checks() {
        assert!(claims_email_matches(
            Some(&json!("a@example.test")),
            &Some("a@example.test".to_owned())
        ));
        assert!(claims_email_matches(Some(&Value::Null), &None));
        assert!(claims_email_matches(None, &None));
        assert!(!claims_email_matches(Some(&json!(1)), &None));
        assert!(!redirect_uri_conflicts(
            "http://127.0.0.1:51234/auth/callback",
            "http://127.0.0.1:60000/auth/callback"
        ));
        assert!(redirect_uri_conflicts(
            "http://127.0.0.1:51234/auth/callback",
            "http://localhost:51234/auth/callback"
        ));
    }
}
