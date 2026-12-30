//! `apps/server/src/auth/McpOAuth.ts`: how an MCP client outside this machine's threads signs in.
//!
//! Client ids are signed and hold their own registration, with the key Node signs them with, so
//! both processes know the same clients. Codes live only here, for a minute.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use ortres_shared::oauth_scope::encode_oauth_scope;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::auth::environment_auth::{
    ConsumeMcpApprovalCodeError, CredentialCheckError, EnvironmentAuth, IssueMcpClientSessionInput,
    mcp_client_scopes,
};
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::auth::pairing_grant_store::stored_bootstrap_grant::parse_mcp_approval_code;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::auth_utils::{
    base64_url_decode_utf8, base64_url_encode, derive_auth_client_metadata, js_trim,
    timing_safe_equal_base64_url,
};
use crate::payload_signer::{self, PayloadSigner};
use crate::request_url::request_url;

const SIGNING_SECRET_NAME: &str = "mcp-oauth-signing-key";
const AUTHORIZATION_CODE_TTL_MS: i64 = 60_000;
const MAX_CLIENT_NAME_LENGTH: usize = 100;
const MAX_REDIRECT_URIS: usize = 10;
const MAX_REDIRECT_URI_LENGTH: usize = 512;
/// The client id rides in the authorize URL, so past this many it is capped: Node refuses a request
/// with more than 16 KB of headers.
const MAX_UNBOUNDED_CLIENT_ID_REDIRECT_URIS: usize = 5;
const MAX_CLIENT_ID_LENGTH: usize = 10_240;
const DEFAULT_CLIENT_NAME: &str = "MCP client";
const LOOPBACK_HOSTNAMES: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];
/// Claiming it only ever adds limits.
const MCP_PEER_LINK_SOFTWARE_ID: &str = "t3code-peer-link";
const LINKS_OFF_THERE: &str = "Linked environments is off on that machine. Turn it on in its Settings → Labs, or without a desktop, set \"linkedEnvironmentsEnabled\": true in userdata/settings.json in its T3 home (~/.t3 by default).";
const UNKNOWN_CLIENT: &str =
    "This sign-in link names an unknown app. Start the sign-in again from it.";
const UNREGISTERED_REDIRECT: &str =
    "This sign-in link sends you to an address the app did not register.";
const NOT_AN_APPROVER: &str =
    "Your session cannot approve this request. Enter a pairing code instead.";
const INVALID_CODE: &str = "The authorization code is invalid or expired.";

/// An `error` with its `error_description`.
#[derive(Serialize)]
pub struct OAuthError {
    pub error: &'static str,
    pub error_description: String,
}

impl OAuthError {
    pub fn new(error: &'static str, description: impl Into<String>) -> Self {
        Self {
            error,
            error_description: description.into(),
        }
    }
}

/// Derived from the request, which can reach this server through loopback, Tailscale or a tunnel.
pub struct Urls {
    pub issuer: String,
    pub resource: String,
}

impl Urls {
    pub fn of(request: &Value) -> Self {
        let issuer = request_url(request).map_or_else(
            || "http://localhost".to_owned(),
            |url| url.origin().ascii_serialization(),
        );
        Self {
            resource: format!("{issuer}/mcp"),
            issuer,
        }
    }

    fn is_resource(&self, presented: Option<&str>) -> bool {
        let Some(presented) = presented else {
            return true;
        };
        // RFC 8707 also forbids an empty fragment.
        if presented.contains('#') {
            return false;
        }
        Url::parse(presented).is_ok_and(|url| {
            let origin = url.origin().ascii_serialization();
            format!("{origin}{}", url.path().trim_end_matches('/')) == self.resource
        })
    }
}

/// `AuthMcpClientRegistration`, without what is ignored.
pub struct Registration {
    pub client_name: Option<String>,
    pub software_id: Option<String>,
    pub redirect_uris: Vec<String>,
}

pub struct Client {
    pub client_id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
    /// Registered as another Ortres environment's link.
    pub peer_link: bool,
}

/// What a client id holds.
#[derive(Serialize, Deserialize)]
struct ClientIdPayload {
    v: u8,
    n: String,
    r: Vec<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    p: Option<u8>,
}

/// Unlike serde's own reading, a `null` is not an absent field.
fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<u8>, D::Error> {
    u8::deserialize(deserializer).map(Some)
}

/// `AuthMcpAuthorizationRequest`: the fields are checked in [`McpOAuth::validate`].
#[derive(Default)]
pub struct AuthorizationRequest {
    pub response_type: Option<String>,
    pub client_id: Option<String>,
    pub redirect_uri: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub state: Option<String>,
    pub resource: Option<String>,
}

/// A request that names a known client and one of its addresses.
pub struct Authorization {
    pub client: Client,
    pub redirect: Url,
    redirect_uri: String,
    code_challenge: String,
    state: Option<String>,
    resource: String,
    issuer: String,
}

pub enum AuthorizationRefusal {
    /// The client or its address is not verified: this is shown, and never redirects.
    Page(&'static str),
    /// Where the client is told.
    Redirect(String),
}

pub enum Decision {
    PairingCode {
        access: AuthMcpClientAccess,
        code: String,
    },
    BrowserSession {
        access: AuthMcpClientAccess,
        csrf_token: String,
    },
}

/// The session of a browser that may approve.
pub struct Approver {
    pub csrf_token: String,
    pub scopes: Vec<String>,
}

impl Approver {
    /// A session may only hand out scopes it holds.
    pub fn may_grant(&self, access: AuthMcpClientAccess) -> bool {
        mcp_client_scopes(access)
            .iter()
            .all(|scope| self.scopes.contains(scope))
    }
}

/// `AuthMcpTokenRequest`.
pub struct TokenRequest<'a> {
    pub grant_type: Option<&'a str>,
    pub code: Option<&'a str>,
    pub redirect_uri: Option<&'a str>,
    pub client_id: Option<&'a str>,
    pub code_verifier: Option<&'a str>,
    pub resource: Option<&'a str>,
}

/// `AuthMcpTokenResult`. It holds the token.
#[derive(Serialize)]
pub struct IssuedToken {
    access_token: String,
    token_type: &'static str,
    expires_in: i64,
    scope: String,
}

struct PendingCode {
    client_id: String,
    client_name: String,
    peer_link: bool,
    redirect_uri: String,
    code_challenge: String,
    resource: String,
    access: AuthMcpClientAccess,
    approved_at_revocation_count: u64,
    expires_at_ms: i64,
}

pub struct McpOAuth {
    signer: PayloadSigner,
    codes: Mutex<HashMap<String, PendingCode>>,
}

impl McpOAuth {
    pub fn open(secrets: &ServerSecretStore) -> Result<Self, String> {
        let key = secrets
            .get_or_create_random(SIGNING_SECRET_NAME, 32)
            .map_err(|error| error.message())?;
        let signer = payload_signer::from_secret(&key);
        Ok(Self {
            signer: signer.ok_or("the key that signs MCP client ids is empty")?,
            codes: Mutex::default(),
        })
    }

    fn sign(&self, domain: &str, payload: &str) -> String {
        let Ok(signature) = self.signer.sign(&format!("{domain}.{payload}"));
        signature
    }

    fn sign_client_id(&self, payload: &ClientIdPayload) -> Option<String> {
        let body = base64_url_encode(serde_json::to_string(payload).ok()?);
        let signature = self.sign("mcp-client-id", &body);
        Some(format!("{body}.{signature}"))
    }

    fn parse_client_id(&self, client_id: &str) -> Option<Client> {
        let (body, signature) = client_id.split_once('.')?;
        if body.is_empty() || signature.is_empty() || signature.contains('.') {
            return None;
        }
        let Ok(verified) = self
            .signer
            .verify(&format!("mcp-client-id.{body}"), signature);
        if !verified {
            return None;
        }
        let payload: ClientIdPayload = serde_json::from_str(&base64_url_decode_utf8(body)?).ok()?;
        (payload.v == 1 && payload.p.is_none_or(|peer_link| peer_link == 1)).then(|| Client {
            client_id: client_id.to_owned(),
            name: payload.n,
            redirect_uris: payload.r,
            peer_link: payload.p.is_some(),
        })
    }

    pub fn register(
        &self,
        input: Registration,
        links_enabled: impl FnOnce() -> bool,
    ) -> Result<Client, OAuthError> {
        let invalid = |description: String| OAuthError::new("invalid_redirect_uri", description);
        let name = match js_trim(input.client_name.as_deref().unwrap_or_default()) {
            "" => DEFAULT_CLIENT_NAME,
            name => cut(name, MAX_CLIENT_NAME_LENGTH),
        };
        let redirect_uris = input.redirect_uris;
        if redirect_uris.is_empty() || redirect_uris.len() > MAX_REDIRECT_URIS {
            return Err(invalid(format!(
                "Register between 1 and {MAX_REDIRECT_URIS} redirect URIs."
            )));
        }
        if !redirect_uris
            .iter()
            .all(|uri| parse_redirect(uri).is_some())
        {
            return Err(invalid(
                "Redirect URIs must be https, or http on localhost, 127.0.0.1 or [::1].".to_owned(),
            ));
        }
        let peer_link = input.software_id.as_deref() == Some(MCP_PEER_LINK_SOFTWARE_ID);
        if peer_link && !links_enabled() {
            return Err(OAuthError::new("invalid_client_metadata", LINKS_OFF_THERE));
        }
        let payload = ClientIdPayload {
            v: 1,
            n: name.to_owned(),
            r: redirect_uris,
            p: peer_link.then_some(1),
        };
        let too_long = "Redirect URIs are too long to fit in an authorization request.";
        let client_id = self
            .sign_client_id(&payload)
            .filter(|id| {
                payload.r.len() <= MAX_UNBOUNDED_CLIENT_ID_REDIRECT_URIS
                    || id.len() <= MAX_CLIENT_ID_LENGTH
            })
            .ok_or_else(|| invalid(too_long.to_owned()))?;
        Ok(Client {
            client_id,
            name: payload.n,
            redirect_uris: payload.r,
            peer_link,
        })
    }

    pub fn validate(
        &self,
        urls: &Urls,
        request: AuthorizationRequest,
    ) -> Result<Authorization, AuthorizationRefusal> {
        let client = self
            .parse_client_id(request.client_id.as_deref().unwrap_or_default())
            .ok_or(AuthorizationRefusal::Page(UNKNOWN_CLIENT))?;
        let Some((redirect_uri, redirect)) = request
            .redirect_uri
            .filter(|presented| {
                let mut registered = client.redirect_uris.iter();
                registered.any(|registered| redirect_matches(registered, presented))
            })
            .and_then(|uri| parse_redirect(&uri).map(|url| (uri, url)))
        else {
            return Err(AuthorizationRefusal::Page(UNREGISTERED_REDIRECT));
        };
        let state = request.state;
        let refused = |error: &str, description: &str| {
            AuthorizationRefusal::Redirect(redirect_with(
                &redirect,
                &[
                    ("error", Some(error)),
                    ("error_description", Some(description)),
                    ("state", state.as_deref()),
                    ("iss", Some(&urls.issuer)),
                ],
            ))
        };
        if request.response_type.as_deref() != Some("code") {
            return Err(refused(
                "unsupported_response_type",
                "Only response_type=code is supported.",
            ));
        }
        let code_challenge = request
            .code_challenge
            .filter(|_| request.code_challenge_method.as_deref() == Some("S256"))
            .filter(|challenge| is_code_challenge(challenge));
        let Some(code_challenge) = code_challenge else {
            return Err(refused(
                "invalid_request",
                "PKCE with code_challenge_method=S256 is required.",
            ));
        };
        if !urls.is_resource(request.resource.as_deref()) {
            let description = format!("This server only issues tokens for {}.", urls.resource);
            return Err(refused("invalid_target", &description));
        }
        Ok(Authorization {
            client,
            redirect,
            redirect_uri,
            code_challenge,
            state,
            resource: urls.resource.clone(),
            issuer: urls.issuer.clone(),
        })
    }

    /// `None` for a request whose session may not approve, and for one without a session.
    pub async fn approver(
        &self,
        auth: &EnvironmentAuth,
        request: &Value,
        authorization: &Authorization,
    ) -> Option<Approver> {
        let session = auth.authenticate_http_request(request).await.ok()?;
        let holds = |scope: &str| session.scopes.iter().any(|held| held == scope);
        // Approving manages access.
        if !holds("access:write") || !holds("orchestration:read") {
            return None;
        }
        // The hosted app may get a fresh credential per call, all bound to one browser key.
        let holder = match &session.proof_key_thumbprint {
            None => session.session_id,
            Some(thumbprint) => format!("dpop:{thumbprint}"),
        };
        let bound = serde_json::to_string(&[
            holder.as_str(),
            &authorization.client.client_id,
            &authorization.redirect_uri,
            &authorization.code_challenge,
        ]);
        Some(Approver {
            csrf_token: self.sign("mcp-csrf", &bound.ok()?),
            scopes: session.scopes,
        })
    }

    /// Where the client goes with its code, or what the approval page says.
    pub async fn approve(
        &self,
        auth: &EnvironmentAuth,
        request: &Value,
        authorization: &Authorization,
        decision: Decision,
    ) -> Result<String, String> {
        // Read before the approver is checked: "revoke all others" then ends this sign-in whether
        // it lands before the check or after the code is handed out.
        let approved_at_revocation_count = auth.other_session_revocation_count();
        let client = &authorization.client;
        let (access, method) = match decision {
            Decision::PairingCode { access, code } => {
                // An approval code is for one app's sign-in, never for linking an environment.
                if client.peer_link && parse_mcp_approval_code(&code).is_some() {
                    let refusal = "Linking needs a plain pairing code, not an app approval code.";
                    return Err(refusal.to_owned());
                }
                let granted = auth
                    .consume_mcp_approval_code(&code, access, client.peer_link)
                    .await
                    .map_err(|error| match error {
                        ConsumeMcpApprovalCodeError::Code(error) => error.to_string(),
                        ConsumeMcpApprovalCodeError::Internal(error) => {
                            tracing::error!(error = error.tag(), "an MCP approval check failed");
                            "The code could not be checked. Try again.".to_owned()
                        }
                    })?;
                (granted, "pairing-code")
            }
            Decision::BrowserSession { access, csrf_token } => {
                self.approver(auth, request, authorization)
                    .await
                    .filter(|approver| {
                        timing_safe_equal_base64_url(&csrf_token, &approver.csrf_token)
                            && approver.may_grant(access)
                    })
                    .ok_or(NOT_AN_APPROVER)?;
                (access, "browser-session")
            }
        };
        let pending = PendingCode {
            client_id: client.client_id.clone(),
            client_name: client.name.clone(),
            peer_link: client.peer_link,
            redirect_uri: authorization.redirect_uri.clone(),
            code_challenge: authorization.code_challenge.clone(),
            resource: authorization.resource.clone(),
            access,
            approved_at_revocation_count,
            expires_at_ms: auth.now_ms() + AUTHORIZATION_CODE_TTL_MS,
        };
        let code = self
            .mint_code(pending, auth.now_ms())
            .ok_or("The code could not be created. Try again.")?;
        tracing::info!(
            client = client.name,
            access = access.as_str(),
            method,
            "Approved an MCP client sign-in."
        );
        Ok(redirect_with(
            &authorization.redirect,
            &[
                ("code", Some(&code)),
                ("state", authorization.state.as_deref()),
                ("iss", Some(&authorization.issuer)),
            ],
        ))
    }

    pub fn deny(authorization: &Authorization) -> String {
        redirect_with(
            &authorization.redirect,
            &[
                ("error", Some("access_denied")),
                ("state", authorization.state.as_deref()),
                ("iss", Some(&authorization.issuer)),
            ],
        )
    }

    fn mint_code(&self, pending: PendingCode, now_ms: i64) -> Option<String> {
        let mut random = [0_u8; 32];
        getrandom::fill(&mut random).ok()?;
        let code = base64_url_encode(random);
        let mut codes = self.codes.lock().unwrap_or_else(PoisonError::into_inner);
        codes.retain(|_, pending| pending.expires_at_ms > now_ms);
        codes.insert(code.clone(), pending);
        Some(code)
    }

    /// A presented code is spent even when a later check fails (RFC 6749 §4.1.2).
    fn spend_code(&self, code: &str) -> Option<PendingCode> {
        let mut codes = self.codes.lock().unwrap_or_else(PoisonError::into_inner);
        codes.remove(code)
    }

    pub async fn exchange_code(
        &self,
        auth: &EnvironmentAuth,
        request: &Value,
        urls: &Urls,
        token: TokenRequest<'_>,
    ) -> Result<IssuedToken, OAuthError> {
        if token.grant_type != Some("authorization_code") {
            return Err(OAuthError::new(
                "unsupported_grant_type",
                "Only authorization_code is supported.",
            ));
        }
        let given = |field: Option<&str>| field.map(str::to_owned).filter(|text| !text.is_empty());
        let (Some(code), Some(redirect_uri), Some(client_id), Some(verifier)) = (
            given(token.code),
            given(token.redirect_uri),
            given(token.client_id),
            given(token.code_verifier),
        ) else {
            return Err(OAuthError::new(
                "invalid_request",
                "code, redirect_uri, client_id and code_verifier are required.",
            ));
        };
        if self.parse_client_id(&client_id).is_none() {
            return Err(OAuthError::new("invalid_client", "The client is unknown."));
        }
        let now_ms = auth.now_ms();
        let pending = self
            .spend_code(&code)
            .filter(|pending| {
                pending.expires_at_ms > now_ms
                    && pending.client_id == client_id
                    && pending.redirect_uri == redirect_uri
                    && pending.resource == urls.resource
                    && urls.is_resource(token.resource)
                    && pkce_verifies(&verifier, &pending.code_challenge)
            })
            .ok_or_else(|| OAuthError::new("invalid_grant", INVALID_CODE))?;
        let issued = auth
            .issue_mcp_client_session(IssueMcpClientSessionInput {
                label: pending.client_name,
                access: pending.access,
                peer_link: pending.peer_link,
                client: derive_auth_client_metadata(request, None),
                approved_at_revocation_count: Some(pending.approved_at_revocation_count),
            })
            .await
            .map_err(|error| match error {
                CredentialCheckError::Invalid(_) => OAuthError::new("invalid_grant", INVALID_CODE),
                CredentialCheckError::Internal(error) => {
                    tracing::error!(error = error.tag(), "no MCP client session could be issued");
                    OAuthError::new("invalid_grant", "The session could not be issued.")
                }
            })?;
        Ok(IssuedToken {
            access_token: issued.token.value().to_owned(),
            token_type: "Bearer",
            expires_in: issued.expires_at_ms.saturating_sub(now_ms).max(0) / 1000,
            scope: encode_oauth_scope(&mcp_client_scopes(pending.access)).unwrap_or_default(),
        })
    }
}

/// `slice(0, length)`, which counts UTF-16 units, without half of a character at the end.
fn cut(text: &str, length: usize) -> &str {
    let mut units = 0;
    let end = text.char_indices().find_map(|(index, character)| {
        units += character.len_utf16();
        (units > length).then_some(index)
    });
    end.and_then(|end| text.get(..end)).unwrap_or(text)
}

fn parse_redirect(value: &str) -> Option<Url> {
    // RFC 6749 §3.1.2 also forbids an empty fragment.
    if value.encode_utf16().count() > MAX_REDIRECT_URI_LENGTH || value.contains('#') {
        return None;
    }
    let url = Url::parse(value).ok()?;
    let allowed = match url.scheme() {
        "https" => true,
        "http" => url
            .host_str()
            .is_some_and(|host| LOOPBACK_HOSTNAMES.contains(&host)),
        _ => false,
    };
    let anonymous = url.username().is_empty() && url.password().is_none_or(str::is_empty);
    (allowed && anonymous).then_some(url)
}

/// Loopback redirects ignore the port (RFC 8252 §7.3); HTTPS redirects match exactly.
fn redirect_matches(registered: &str, presented: &str) -> bool {
    let (Some(left), Some(right)) = (parse_redirect(registered), parse_redirect(presented)) else {
        return false;
    };
    if left.scheme() == "https" || right.scheme() == "https" {
        return left == right;
    }
    left.host_str() == right.host_str()
        && left.path() == right.path()
        && left.query().unwrap_or_default() == right.query().unwrap_or_default()
}

/// Sets each parameter as `URLSearchParams.set` does: in the place of the first of its name.
fn redirect_with(redirect: &Url, params: &[(&str, Option<&str>)]) -> String {
    let mut pairs: Vec<(String, String)> = redirect.query_pairs().into_owned().collect();
    for (name, value) in params {
        let Some(value) = value else { continue };
        let mut is_set = false;
        pairs.retain_mut(|(known, current)| {
            if known.as_str() != *name {
                return true;
            }
            let is_first = !is_set;
            if is_first {
                (*value).clone_into(current);
                is_set = true;
            }
            is_first
        });
        if !is_set {
            pairs.push(((*name).to_owned(), (*value).to_owned()));
        }
    }
    let mut url = redirect.clone();
    url.query_pairs_mut().clear().extend_pairs(pairs);
    url.into()
}

fn is_code_challenge(text: &str) -> bool {
    let known = |byte: u8| byte.is_ascii_alphanumeric() || b"_-".contains(&byte);
    text.len() == 43 && text.bytes().all(known)
}

fn pkce_verifies(verifier: &str, challenge: &str) -> bool {
    let known = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte);
    (43..=128).contains(&verifier.len())
        && verifier.bytes().all(known)
        && timing_safe_equal_base64_url(&base64_url_encode(Sha256::digest(verifier)), challenge)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    impl McpOAuth {
        /// As when a minute has passed.
        pub fn expire_codes(&self) {
            for pending in self.codes.lock().unwrap().values_mut() {
                pending.expires_at_ms -= AUTHORIZATION_CODE_TTL_MS;
            }
        }
    }

    fn pending(expires_at_ms: i64) -> PendingCode {
        PendingCode {
            client_id: String::new(),
            client_name: String::new(),
            peer_link: false,
            redirect_uri: String::new(),
            code_challenge: String::new(),
            resource: String::new(),
            access: AuthMcpClientAccess::ReadOnly,
            approved_at_revocation_count: 0,
            expires_at_ms,
        }
    }

    #[test]
    fn keeps_a_code_until_it_is_spent_or_expired() {
        let oauth = McpOAuth::open(&ServerSecretStore::in_memory()).unwrap();
        let old = oauth.mint_code(pending(1_000), 0).unwrap();
        let spent = oauth.mint_code(pending(2_000), 999).unwrap();
        assert!(oauth.spend_code(&spent).is_some());
        assert!(oauth.spend_code(&spent).is_none());
        oauth.mint_code(pending(2_000), 1_000).unwrap();
        assert!(oauth.spend_code(&old).is_none());
        assert_eq!(oauth.codes.lock().unwrap().len(), 1);
    }

    #[test]
    fn knows_the_clients_of_a_server_with_the_same_key() {
        let secrets = ServerSecretStore::in_memory();
        let id = |payload: &str| {
            let body = base64_url_encode(payload);
            let signature = McpOAuth::open(&secrets)
                .unwrap()
                .sign("mcp-client-id", &body);
            format!("{body}.{signature}")
        };
        let known = |payload: &str| {
            let client = McpOAuth::open(&secrets)
                .unwrap()
                .parse_client_id(&id(payload));
            client.map(|client| client.peer_link)
        };
        assert_eq!(known(r#"{"v":1,"n":"App","r":[]}"#), Some(false));
        assert_eq!(known(r#"{"v":1,"n":"App","r":[],"p":1}"#), Some(true));
        for unknown in [
            r#"{"v":2,"n":"App","r":[]}"#,
            r#"{"v":1,"n":"App","r":[],"p":null}"#,
            r#"{"v":1,"n":"App","r":[],"p":2}"#,
            r#"{"v":1,"n":"App"}"#,
        ] {
            assert_eq!(known(unknown), None, "{unknown}");
        }
        let other = McpOAuth::open(&ServerSecretStore::in_memory()).unwrap();
        let foreign = id(r#"{"v":1,"n":"App","r":[]}"#);
        assert!(other.parse_client_id(&foreign).is_none());
    }

    #[test]
    fn sets_a_redirect_parameter_in_the_place_of_the_first() {
        let redirect = Url::parse("http://localhost/cb?code=1&a=~&code=2").unwrap();
        assert_eq!(
            redirect_with(&redirect, &[("code", Some("x y")), ("state", None)]),
            "http://localhost/cb?code=x+y&a=%7E"
        );
    }

    #[test]
    fn cuts_a_name_between_characters() {
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abcd", 3), "abc");
        assert_eq!(cut("ab\u{1f600}", 3), "ab");
    }
}
