use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use jiff::Timestamp;
use ortres_store::migrations::{RunMigrationsOptions, run_migration_module, run_migrations};
use pretty_assertions::assert_eq;
use rusqlite::Connection;
use serde_json::json;
use tokio::sync::oneshot;

use super::bootstrap_exchange_result::{
    RequestCredentialSource, parse_bearer_token, request_cookie, select_request_credential,
};
use super::*;
use crate::auth::environment_auth_policy::{self, AuthPolicyConfig};
use crate::auth::pairing_grant_store::stored_bootstrap_grant::{
    self, Clock, PairingGrantStoreConfig, PairingGrantStoreDeps, StoredPairingGrantStore,
    administrative_client_scopes, standard_client_scopes,
};
use crate::auth::pairing_grant_store::{
    AuthConnectDevice, AuthPairingLink, BootstrapCredentialChange, BootstrapCredentialError,
    BootstrapGrant, ConsumeInput, IssueOneTimeTokenInput, IssuedBootstrapCredential,
    PairingGrantStore, StoreFuture,
};
use crate::auth::session_store::{
    self, AuthWebSocketTicketUse, IssueSessionInput, SessionStore, SessionStoreConfig,
    SessionStoreDeps,
};
use crate::auth_dpop::testkit::{DpopKey, SignInput};
use crate::auth_server_secret_store::ServerSecretStore;
use crate::peer::peer_mcp_client::tokio_sleep;
use crate::policy::managed_limits::PolicyDocument;

const SECOND: i64 = 1_000;
const HOUR: i64 = 60 * 60 * SECOND;
const DAY_MS: i64 = 24 * HOUR;
const START: i64 = 1_767_225_600_000;
const DEV_TOKEN: &str = "reusable-dev-auth-token-that-is-long-enough";
const DESKTOP_TOKEN: &str = "desktop-bootstrap-token";
const LAN_HOST: &str = "192.168.1.50:3773";

type Hook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The real store, with a hook after a credential is spent and one before "revoke all others"
/// drops the other devices.
struct HookedStore {
    store: StoredPairingGrantStore,
    after_consume: Mutex<Option<Hook>>,
    before_revoke_except: Mutex<Option<Hook>>,
}

async fn run(hook: &Mutex<Option<Hook>>) {
    let hook = hook.lock().unwrap().clone();
    if let Some(hook) = hook {
        hook().await;
    }
}

impl PairingGrantStore for HookedStore {
    fn issue_one_time_token(
        &self,
        input: IssueOneTimeTokenInput,
    ) -> StoreFuture<'_, IssuedBootstrapCredential> {
        self.store.issue_one_time_token(input)
    }
    fn find_pending_connect<'a>(
        &'a self,
        key: &'a str,
    ) -> StoreFuture<'a, Option<IssuedBootstrapCredential>> {
        self.store.find_pending_connect(key)
    }
    fn record_connect_request_client<'a>(
        &'a self,
        id: &'a str,
        client: Value,
    ) -> StoreFuture<'a, ()> {
        self.store.record_connect_request_client(id, client)
    }
    fn approve_connect_request<'a>(&'a self, id: &'a str) -> StoreFuture<'a, bool> {
        self.store.approve_connect_request(id)
    }
    fn is_connect_device_trusted<'a>(&'a self, key: &'a str) -> StoreFuture<'a, bool> {
        self.store.is_connect_device_trusted(key)
    }
    fn trust_connect_device<'a>(&'a self, key: &'a str, client: Value) -> StoreFuture<'a, ()> {
        self.store.trust_connect_device(key, client)
    }
    fn list_connect_devices(&self) -> StoreFuture<'_, Vec<AuthConnectDevice>> {
        self.store.list_connect_devices()
    }
    fn revoke_connect_device<'a>(&'a self, key: &'a str) -> StoreFuture<'a, bool> {
        self.store.revoke_connect_device(key)
    }
    fn revoke_connect_devices_except<'a>(
        &'a self,
        keep: Option<&'a str>,
    ) -> StoreFuture<'a, usize> {
        Box::pin(async move {
            run(&self.before_revoke_except).await;
            self.store.revoke_connect_devices_except(keep).await
        })
    }
    fn list_active(&self) -> StoreFuture<'_, Vec<AuthPairingLink>> {
        self.store.list_active()
    }
    fn stream_changes(&self) -> BoxStream<'static, BootstrapCredentialChange> {
        self.store.stream_changes()
    }
    fn revoke<'a>(&'a self, id: &'a str) -> StoreFuture<'a, bool> {
        self.store.revoke(id)
    }
    fn consume<'a>(
        &'a self,
        credential: &'a str,
        input: ConsumeInput,
    ) -> StoreFuture<'a, BootstrapGrant, BootstrapCredentialError> {
        Box::pin(async move {
            let grant = self.store.consume(credential, input).await?;
            run(&self.after_consume).await;
            Ok(grant)
        })
    }
}

pub(crate) struct Options {
    pub(crate) mode: &'static str,
    pub(crate) host: Option<&'static str>,
    pub(crate) dev_url: Option<&'static str>,
    pub(crate) dev_auth_token: Option<&'static str>,
    pub(crate) desktop_bootstrap_token: Option<&'static str>,
    pub(crate) policy: PolicyDocument,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            mode: "web",
            host: None,
            dev_url: None,
            dev_auth_token: None,
            desktop_bootstrap_token: None,
            policy: PolicyDocument::default(),
        }
    }
}

pub(crate) struct Fixture {
    pub(crate) auth: EnvironmentAuth,
    sessions: SessionStore,
    links: Arc<HookedStore>,
    connection: Arc<Mutex<Connection>>,
    secrets: Arc<ServerSecretStore>,
    pub(crate) now_ms: Arc<AtomicI64>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn now(&self) -> i64 {
        self.now_ms.load(Ordering::SeqCst)
    }

    fn advance(&self, ms: i64) {
        self.now_ms.fetch_add(ms, Ordering::SeqCst);
    }

    fn deps(&self, options: &Options) -> EnvironmentAuthDeps {
        let now_ms = Arc::clone(&self.now_ms);
        EnvironmentAuthDeps {
            config: EnvironmentAuthConfig {
                mode: options.mode.to_owned(),
                dev_url: options.dev_url.map(str::to_owned),
                dev_auth_token: options
                    .dev_auth_token
                    .map(|token| Redacted::make(token.to_owned())),
                dev_allowed_origins: Vec::new(),
            },
            policy: environment_auth_policy::make(&AuthPolicyConfig {
                mode: options.mode,
                host: options.host,
                port: 13_773,
                state_dir: "/tmp/t3-auth-server-test/userdata",
                environment_id: "test-environment",
                development: options.dev_url.is_some(),
            }),
            managed_policy: options.policy.clone(),
            pairing_links: Arc::clone(&self.links) as Arc<dyn PairingGrantStore>,
            sessions: self.sessions.clone(),
            secrets: Arc::clone(&self.secrets),
            now: Arc::new(move || {
                Timestamp::from_millisecond(now_ms.load(Ordering::SeqCst)).unwrap()
            }),
        }
    }

    /// Another start of the server on the same stores.
    async fn restart(&self, options: &Options) -> EnvironmentAuth {
        make(self.deps(options)).await.unwrap()
    }

    fn cookie(&self, token: &str) -> String {
        format!("{}={token}", self.sessions.cookie_name())
    }

    async fn pair(&self, scopes: &[&str]) -> AuthPairingCredentialResult {
        self.auth
            .issue_pairing_credential(IssuePairingCredentialInput {
                scopes: Some(owned(scopes)),
                ..IssuePairingCredentialInput::default()
            })
            .await
            .unwrap()
    }

    async fn exchange(
        &self,
        credential: &str,
        scopes: Option<&[&str]>,
        proof_key: Option<&str>,
    ) -> Result<AuthAccessTokenResult, BootstrapExchangeError> {
        self.auth
            .exchange_bootstrap_credential_for_access_token(
                credential,
                scopes.map(owned).as_deref(),
                metadata(),
                proof_key,
            )
            .await
    }

    async fn listed_ids(&self) -> Vec<String> {
        let sessions = self.auth.list_sessions().await.unwrap();
        sessions
            .into_iter()
            .map(|session| session.session_id)
            .collect()
    }

    /// Makes every query of `table` fail, as a broken database does.
    fn break_table(&self, table: &str) {
        self.connection
            .lock()
            .unwrap()
            .execute_batch(&format!("ALTER TABLE {table} RENAME TO {table}_gone"))
            .unwrap();
    }

    fn repair_table(&self, table: &str) {
        self.connection
            .lock()
            .unwrap()
            .execute_batch(&format!("ALTER TABLE {table}_gone RENAME TO {table}"))
            .unwrap();
    }
}

pub(crate) async fn fixture(options: Options) -> Fixture {
    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    let connection = Arc::new(Mutex::new(connection));
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(ServerSecretStore::open(dir.path().join("secrets")).unwrap());
    let now_ms = Arc::new(AtomicI64::new(START));
    let clock = Arc::clone(&now_ms);
    let now: Clock =
        Arc::new(move || Timestamp::from_millisecond(clock.load(Ordering::SeqCst)).unwrap());
    let links = stored_bootstrap_grant::make(PairingGrantStoreDeps {
        now: Arc::clone(&now),
        ..PairingGrantStoreDeps::new(
            Arc::clone(&connection),
            PairingGrantStoreConfig {
                desktop_bootstrap_token: options.desktop_bootstrap_token.map(str::to_owned),
                desktop_bootstrap_secret: None,
                dev_url: options.dev_url.map(str::to_owned),
            },
        )
    })
    .unwrap();
    let random =
        PairingGrantStoreDeps::new(Arc::clone(&connection), PairingGrantStoreConfig::default())
            .random;
    let sessions = session_store::make(
        SessionStoreDeps {
            connection: Arc::clone(&connection),
            config: SessionStoreConfig {
                mode: options.mode.to_owned(),
                port: 13_773,
                host: options.host.map(str::to_owned),
                state_dir: "/tmp/t3-auth-server-test/userdata".to_owned(),
                dev_url: options.dev_url.map(str::to_owned),
                dev_auth_token: options.dev_auth_token.map(str::to_owned),
                environment_id: "test-environment".to_owned(),
            },
            random,
            now,
            sleep: tokio_sleep(),
        },
        &secrets,
    )
    .unwrap();
    let links = Arc::new(HookedStore {
        store: links,
        after_consume: Mutex::default(),
        before_revoke_except: Mutex::default(),
    });
    let mut fixture = Fixture {
        // Replaced below: `deps` needs the rest of the fixture.
        auth: EnvironmentAuth {
            inner: Arc::new(Inner {
                descriptor: Value::Null,
                managed_policy: PolicyDocument::default(),
                pairing_links: Arc::clone(&links) as Arc<dyn PairingGrantStore>,
                sessions: sessions.clone(),
                secrets: Arc::clone(&secrets),
                dev_auth: None,
                trusted_browser_origins: std::collections::HashSet::new(),
                connect_trust_lock: Arc::default(),
                other_session_revocations: Arc::default(),
                now: Arc::new(Timestamp::now),
            }),
        },
        sessions,
        links,
        connection,
        secrets,
        now_ms,
        _dir: dir,
    };
    fixture.auth = fixture.restart(&options).await;
    fixture
}

fn dev_server() -> Options {
    Options {
        dev_url: Some("http://127.0.0.1:5173"),
        dev_auth_token: Some(DEV_TOKEN),
        ..Options::default()
    }
}

fn desktop() -> Options {
    Options {
        desktop_bootstrap_token: Some(DESKTOP_TOKEN),
        ..Options::default()
    }
}

fn on_lan() -> Options {
    Options {
        host: Some("192.168.1.50"),
        ..Options::default()
    }
}

fn policy(limits: Value) -> PolicyDocument {
    PolicyDocument {
        document: Some(
            serde_json::from_value(json!({
                "schemaVersion": 1,
                "organization": "Example Corp",
                "limits": limits,
            }))
            .unwrap(),
        ),
    }
}

pub(crate) fn desktop_and_local_only() -> PolicyDocument {
    policy(json!({ "clients": ["desktop", "local-browser"] }))
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn metadata() -> Value {
    json!({
        "deviceType": "desktop",
        "os": "macOS",
        "browser": "Chrome",
        "ipAddress": "192.168.1.23",
    })
}

fn with(mut value: Value, fields: Value) -> Value {
    for (key, field) in fields.as_object().unwrap() {
        value[key] = field.clone();
    }
    value
}

fn cookie_request(cookies: &str) -> Value {
    json!({ "headers": { "cookie": cookies } })
}

fn bearer_request(token: &str) -> Value {
    json!({ "headers": { "authorization": format!("Bearer {token}") } })
}

fn credential_tag(error: AuthenticateError) -> &'static str {
    match error {
        AuthenticateError::Credential(error) => error.tag(),
        AuthenticateError::Internal(error) => error.tag(),
    }
}

fn check_tag(error: CredentialCheckError) -> &'static str {
    match error {
        CredentialCheckError::Invalid(_) => "ServerAuthInvalidCredentialError",
        CredentialCheckError::Internal(error) => error.tag(),
    }
}

pub(crate) fn exchange_tag(error: BootstrapExchangeError) -> &'static str {
    match error {
        BootstrapExchangeError::Invalid(_) => "ServerAuthInvalidCredentialError",
        BootstrapExchangeError::InvalidRequest(error) => error.tag(),
        BootstrapExchangeError::ConnectApprovalPending(_) => {
            "ServerAuthConnectApprovalPendingError"
        }
        BootstrapExchangeError::Internal(error) => error.tag(),
    }
}

fn code_refusal(error: ConsumeMcpApprovalCodeError) -> &'static str {
    match error {
        ConsumeMcpApprovalCodeError::Code(error) => error.reason.as_str(),
        ConsumeMcpApprovalCodeError::Internal(error) => error.tag(),
    }
}

async fn refused_request(auth: &EnvironmentAuth, request: &Value) -> &'static str {
    credential_tag(auth.authenticate_http_request(request).await.unwrap_err())
}

#[tokio::test]
async fn uses_the_reusable_dev_cookie_without_overriding_a_normal_scoped_cookie() {
    let f = fixture(dev_server()).await;
    let dev = f
        .auth
        .create_browser_session(DEV_TOKEN, metadata(), None)
        .await
        .unwrap();
    let pairing = f.pair(&["orchestration:read"]).await;
    let scoped = f
        .auth
        .create_browser_session(pairing.credential.value(), metadata(), None)
        .await
        .unwrap();
    let dev_cookie = dev.cookie_name.clone().unwrap();
    let request = cookie_request(&format!(
        "{}; {dev_cookie}={}",
        f.cookie(scoped.session_token.value()),
        dev.session_token.value()
    ));

    let authenticated = f.auth.authenticate_http_request(&request).await.unwrap();
    assert!(dev_cookie.starts_with("t3_dev_session_"));
    assert!(dev.expire_normal_cookie);
    assert_eq!(
        dev.response.scope_response,
        auth_scope_response(administrative_client_scopes())
    );
    assert_eq!(dev.response.expires_at_ms, START + 30 * DAY_MS);
    assert_eq!(authenticated.scopes, owned(&["orchestration:read"]));

    let dev_only = cookie_request(&format!("{dev_cookie}={DEV_TOKEN}"));
    let authenticated = f.auth.authenticate_http_request(&dev_only).await.unwrap();
    assert_eq!(authenticated.subject, "reusable-dev-token");
}

#[tokio::test]
async fn does_not_fall_back_to_the_dev_cookie_after_a_normal_cookie_is_rejected() {
    let f = fixture(dev_server()).await;
    let dev = f
        .auth
        .create_browser_session(DEV_TOKEN, metadata(), None)
        .await
        .unwrap();
    let pairing = f.pair(&["orchestration:read"]).await;
    let scoped = f
        .auth
        .create_browser_session(pairing.credential.value(), metadata(), None)
        .await
        .unwrap();
    let verified = f
        .sessions
        .verify(scoped.session_token.value())
        .await
        .unwrap();
    f.sessions.revoke(&verified.session_id).await.unwrap();
    let request = cookie_request(&format!(
        "{}; {}={}",
        f.cookie(scoped.session_token.value()),
        dev.cookie_name.unwrap(),
        dev.session_token.value()
    ));
    assert_eq!(
        refused_request(&f.auth, &request).await,
        "ServerAuthInvalidCredentialError"
    );
}

#[tokio::test]
async fn does_not_use_the_dev_cookie_when_authorization_is_invalid_or_empty() {
    let f = fixture(dev_server()).await;
    let dev = f
        .auth
        .create_browser_session(DEV_TOKEN, metadata(), None)
        .await
        .unwrap();
    let cookie = format!("{}={DEV_TOKEN}", dev.cookie_name.unwrap());
    for authorization in [
        "Bearer invalid",
        "bearer invalid",
        "bEaReR invalid",
        "Basic invalid",
        "",
    ] {
        let request = json!({ "headers": { "cookie": cookie, "authorization": authorization } });
        let error = f
            .auth
            .authenticate_http_request(&request)
            .await
            .unwrap_err();
        assert!(
            matches!(error, AuthenticateError::Credential(_)),
            "{authorization}: {error:?}"
        );
    }
}

#[tokio::test]
async fn exchanges_the_reusable_dev_token_for_a_local_scoped_oauth_session() {
    let f = fixture(dev_server()).await;
    let read: Option<&[&str]> = Some(&["orchestration:read"]);
    let exchanged = f.exchange(DEV_TOKEN, read, None).await.unwrap();
    assert_ne!(exchanged.access_token.value(), DEV_TOKEN);
    assert_eq!(exchanged.scope, "orchestration:read");
    assert_eq!(exchanged.token_type, "Bearer");
    let dpop = f
        .exchange(DEV_TOKEN, read, Some("test-proof-key"))
        .await
        .unwrap();
    assert_ne!(dpop.access_token.value(), DEV_TOKEN);
    assert_ne!(dpop.access_token, exchanged.access_token);
    assert_eq!(dpop.token_type, "DPoP");
    assert_eq!(dpop.scope, "orchestration:read");

    let second_bearer = f.exchange(DEV_TOKEN, read, None).await.unwrap();
    let first_session = f
        .auth
        .authenticate_http_request(&bearer_request(exchanged.access_token.value()))
        .await
        .unwrap();
    let second_session = f
        .auth
        .authenticate_http_request(&bearer_request(second_bearer.access_token.value()))
        .await
        .unwrap();
    assert_eq!(first_session.subject, "reusable-dev-token-child");
    assert_eq!(second_session.subject, "reusable-dev-token-child");
    assert_eq!(
        f.sessions.verify(DEV_TOKEN).await.unwrap().subject,
        "reusable-dev-token"
    );
    let list = || f.auth.list_client_sessions(&first_session.session_id);
    let before = list().await.unwrap();
    for scopes in [&["review:write"][..], &[]] {
        let denied = f.exchange(DEV_TOKEN, Some(scopes), None).await.unwrap_err();
        assert_eq!(exchange_tag(denied), "ServerAuthScopeNotGrantedError");
    }
    assert_eq!(list().await.unwrap(), before);
}

#[tokio::test]
async fn uses_a_one_time_startup_credential_after_local_dev_token_revocation() {
    let f = fixture(dev_server()).await;
    let initial = f.auth.issue_startup_pairing_credential().await.unwrap();
    let seeded = f.sessions.verify(DEV_TOKEN).await.unwrap();
    f.sessions.revoke(&seeded.session_id).await.unwrap();
    let recovery = f.auth.issue_startup_pairing_credential().await.unwrap();

    assert_eq!(initial.credential.value(), DEV_TOKEN);
    assert_ne!(recovery.credential.value(), DEV_TOKEN);
    assert_eq!(
        f.sessions.verify(DEV_TOKEN).await.unwrap_err().tag(),
        "SessionTokenRevokedError"
    );
    let browser = f
        .auth
        .create_browser_session(recovery.credential.value(), metadata(), None)
        .await
        .unwrap();
    assert!(browser.response.authenticated);
    assert_eq!(
        browser.response.scope_response,
        auth_scope_response(administrative_client_scopes())
    );
}

#[tokio::test]
async fn prefers_a_bearer_token_over_a_stale_legacy_cookie() {
    let f = fixture(on_lan()).await;
    let bearer = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    let legacy = f.sessions.legacy_cookie_name().unwrap();
    let request = with(
        json!({}),
        json!({ "headers": {
            "cookie": format!("{legacy}=stale"),
            "authorization": format!("Bearer {}", bearer.token.value()),
        } }),
    );
    let verified = f.auth.authenticate_http_request(&request).await.unwrap();
    assert_eq!(verified.session_id, bearer.session_id);
}

#[tokio::test]
async fn prefers_a_bearer_token_over_an_empty_primary_cookie() {
    let f = fixture(on_lan()).await;
    let bearer = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    let request = json!({ "headers": {
        "cookie": f.cookie(""),
        "authorization": format!("Bearer {}", bearer.token.value()),
    } });
    let verified = f.auth.authenticate_http_request(&request).await.unwrap();
    assert_eq!(verified.session_id, bearer.session_id);
}

#[tokio::test]
async fn holds_an_untrusted_ortres_connect_device_until_it_is_approved_and_revocation_cuts_it_off()
{
    const DEVICE_KEY: &str = "Kq3vZ8sYbTn0eW1pLr5uXc7dHf9gJm2aQs4tVw6yBzE";
    let f = fixture(Options::default()).await;
    let auth = &f.auth;
    let admin = auth
        .issue_session(IssueBearerSessionInput {
            label: Some("Owner".to_owned()),
            ..IssueBearerSessionInput::default()
        })
        .await
        .unwrap();
    let exchange = |credential: Redacted| {
        let f = &f;
        async move { f.exchange(credential.value(), None, Some(DEVICE_KEY)).await }
    };
    let mint = || async {
        auth.issue_connect_credential(DEVICE_KEY, true)
            .await
            .unwrap()
    };
    let waiting = || async {
        let mut links = auth.list_pairing_links(None).await.unwrap();
        links.retain(|link| link.listed.connect_device_request.is_some());
        links
    };
    let device_sessions = || async {
        let mut sessions = auth.list_client_sessions(&admin.session_id).await.unwrap();
        sessions.retain(|session| session.listed.subject == CLOUD_CONNECT_SUBJECT);
        sessions
    };

    // Relay mints can arrive together; they must share one request and one code.
    let (requested, concurrent) = tokio::join!(mint(), mint());
    assert_eq!(concurrent.credential, requested.credential);
    assert_eq!(
        exchange_tag(exchange(requested.credential.clone()).await.unwrap_err()),
        "ServerAuthConnectApprovalPendingError"
    );
    let links = waiting().await;
    let request = links.first().unwrap();
    let code = "CCRH-TWES";
    assert_eq!(
        serde_json::to_value(&request.listed.connect_device_request).unwrap(),
        json!({ "verificationCode": code, "client": metadata() })
    );
    // The code can be typed as it is read aloud.
    assert_eq!(
        auth.connect_requests_showing_code(" ccrh twes ")
            .await
            .unwrap(),
        std::slice::from_ref(&request.listed.id)
    );
    assert!(
        auth.connect_requests_showing_code("other")
            .await
            .unwrap()
            .is_empty()
    );
    // A retry through the relay keeps the one request the approver is looking at.
    assert_eq!(mint().await.credential, requested.credential);

    assert!(
        auth.approve_connect_device(&request.listed.id)
            .await
            .unwrap()
    );
    // A stale prompt on another client must not report denying an approved device.
    assert!(!auth.revoke_pairing_link(&request.listed.id).await.unwrap());
    assert!(waiting().await.is_empty());
    exchange(requested.credential).await.unwrap();
    let devices = auth.list_connect_devices().await.unwrap();
    assert_eq!(
        devices
            .iter()
            .map(|device| device.proof_key_thumbprint.as_str())
            .collect::<Vec<_>>(),
        [DEVICE_KEY]
    );
    assert_eq!(
        auth.connect_devices_showing_code(code).await.unwrap(),
        devices
    );

    exchange(mint().await.credential).await.unwrap();
    // A credential minted before revocation must not let the device back in afterwards.
    let unspent = mint().await;
    let sessions = device_sessions().await;
    assert_eq!(sessions.len(), 2);
    // Authorized clients lists Ortres Connect sessions under this name.
    assert_eq!(sessions[1].listed.client["label"], "Ortres Connect");
    // Revoking any one of the device's sessions ends all of them and its trust.
    assert!(
        auth.revoke_client_session(&admin.session_id, &sessions[0].listed.session_id)
            .await
            .unwrap()
    );
    assert!(device_sessions().await.is_empty());
    assert!(auth.list_connect_devices().await.unwrap().is_empty());
    assert_eq!(
        exchange_tag(exchange(unspent.credential).await.unwrap_err()),
        "ServerAuthInvalidCredentialError"
    );
    assert!(auth.list_connect_devices().await.unwrap().is_empty());
    let after_revoke = mint().await;
    assert_eq!(
        exchange_tag(exchange(after_revoke.credential.clone()).await.unwrap_err()),
        "ServerAuthConnectApprovalPendingError"
    );
    // Deny sticks: retries get the dead request back instead of a fresh prompt.
    let denied = waiting().await.remove(0);
    assert!(auth.revoke_pairing_link(&denied.listed.id).await.unwrap());
    let after_deny = mint().await;
    assert_eq!(after_deny.credential, after_revoke.credential);
    assert_eq!(
        exchange_tag(exchange(after_deny.credential).await.unwrap_err()),
        "ServerAuthInvalidCredentialError"
    );
    assert!(waiting().await.is_empty());
}

async fn session_expiry(f: &Fixture, session_id: &str) -> Option<i64> {
    let sessions = f.auth.list_sessions().await.unwrap();
    sessions
        .into_iter()
        .find(|session| session.session_id == session_id)
        .map(|session| session.expires_at_ms)
}

#[tokio::test]
async fn renews_a_pairing_link_dpop_session_in_place_while_its_device_keeps_using_it() {
    let f = fixture(on_lan()).await;
    let admin = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    let key = DpopKey::make();
    let other = DpopKey::make();
    let pair = |proof_key: Option<String>| {
        let f = &f;
        async move {
            let pairing = f.pair(&["orchestration:read"]).await;
            f.exchange(pairing.credential.value(), None, proof_key.as_deref())
                .await
                .unwrap()
        }
    };
    let refused = |token: Redacted, thumbprint: String| {
        let auth = f.auth.clone();
        async move {
            let never = async { panic!("Invalid credentials cannot consume a proof.") };
            check_tag(
                auth.renew_access_token(token.value(), &thumbprint, never)
                    .await
                    .unwrap_err(),
            )
        }
    };

    let paired = pair(Some(key.thumbprint.clone())).await;
    assert_eq!(paired.expires_in, 60 * 60);
    let session_id = f
        .sessions
        .verify(paired.access_token.value())
        .await
        .unwrap()
        .session_id;
    let paired_at = f.now();
    // Listed for the whole renewal window, so an idle device can still be revoked.
    assert_eq!(
        session_expiry(&f, &session_id).await,
        Some(paired_at + 30 * DAY_MS)
    );

    f.advance(20 * DAY_MS);
    let replay = CredentialCheckError::Invalid(ServerAuthInvalidCredentialError {
        dpop_failure_reason: Some("replay"),
        ..ServerAuthInvalidCredentialError::default()
    });
    let rejected = f
        .auth
        .renew_access_token(paired.access_token.value(), &key.thumbprint, async {
            Err(replay.clone())
        })
        .await
        .unwrap_err();
    assert_eq!(rejected, replay);
    assert_eq!(
        session_expiry(&f, &session_id).await,
        Some(paired_at + 30 * DAY_MS)
    );

    let renewed = f
        .auth
        .renew_access_token(paired.access_token.value(), &key.thumbprint, async {
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(renewed.scope, "orchestration:read");
    let verified = f
        .sessions
        .verify(renewed.access_token.value())
        .await
        .unwrap();
    assert_eq!(verified.session_id, session_id);
    assert_eq!(
        session_expiry(&f, &session_id).await,
        Some(paired_at + 50 * DAY_MS)
    );

    const INVALID: &str = "ServerAuthInvalidCredentialError";
    assert_eq!(
        refused(renewed.access_token.clone(), other.thumbprint.clone()).await,
        INVALID
    );
    // Bearer and Ortres Connect sessions keep their fixed lifetimes, so unlinking still cuts off.
    let bearer = pair(None).await;
    assert_eq!(
        refused(bearer.access_token, key.thumbprint.clone()).await,
        INVALID
    );
    let connect = f
        .auth
        .issue_connect_credential(&key.thumbprint, false)
        .await
        .unwrap();
    let connected = f
        .exchange(connect.credential.value(), None, Some(&key.thumbprint))
        .await
        .unwrap();
    assert_eq!(
        refused(connected.access_token, key.thumbprint.clone()).await,
        INVALID
    );

    // Inside the renewed window, so only the revocation can refuse it.
    assert!(
        f.auth
            .revoke_client_session(&admin.session_id, &session_id)
            .await
            .unwrap()
    );
    assert_eq!(
        refused(renewed.access_token, key.thumbprint.clone()).await,
        INVALID
    );

    // Idle past the window, the device pairs again.
    let idle = pair(Some(key.thumbprint.clone())).await;
    f.advance(31 * DAY_MS);
    assert_eq!(
        refused(idle.access_token, key.thumbprint.clone()).await,
        INVALID
    );
}

fn mcp_session(
    label: &str,
    access: AuthMcpClientAccess,
    peer_link: bool,
) -> IssueMcpClientSessionInput {
    IssueMcpClientSessionInput {
        label: label.to_owned(),
        access,
        peer_link,
        client: metadata(),
        approved_at_revocation_count: None,
    }
}

#[tokio::test]
async fn renews_a_peer_links_session_while_it_is_used_and_no_other_mcp_clients() {
    let f = fixture(on_lan()).await;
    let issue = |peer_link: bool| {
        let label = if peer_link { "Ortres · A" } else { "ChatGPT" };
        f.auth
            .issue_mcp_client_session(mcp_session(label, AuthMcpClientAccess::Auto, peer_link))
            .map(Result::unwrap)
    };
    let use_session = |session: &IssuedMcpClientSession| {
        let request = bearer_request(session.token.value());
        let auth = f.auth.clone();
        async move {
            auth.authenticate_mcp_client(&request)
                .await
                .map(|client| client.link_expires_at_ms)
                .map_err(credential_tag)
        }
    };
    const REFUSED: Result<Option<i64>, &str> = Err("ServerAuthInvalidCredentialError");
    let issued_at = f.now();
    let used = issue(true).await;
    let idle = issue(true).await;
    let revoked = issue(true).await;
    let outside = issue(false).await;

    // Within a day of its full lifetime, a call leaves the session row alone.
    f.advance(12 * HOUR);
    assert_eq!(use_session(&used).await, Ok(Some(issued_at + 30 * DAY_MS)));
    assert_eq!(
        session_expiry(&f, &used.session_id).await,
        Some(issued_at + 30 * DAY_MS)
    );

    f.advance(468 * HOUR);
    assert_eq!(use_session(&used).await, Ok(Some(issued_at + 50 * DAY_MS)));
    assert_eq!(
        session_expiry(&f, &used.session_id).await,
        Some(issued_at + 50 * DAY_MS)
    );
    assert_eq!(use_session(&outside).await, Ok(None));
    assert_eq!(
        session_expiry(&f, &outside.session_id).await,
        Some(issued_at + 30 * DAY_MS)
    );
    assert!(f.auth.revoke_session(&revoked.session_id).await.unwrap());
    assert_eq!(use_session(&revoked).await, REFUSED);

    // Day 40: past the token's own 30 days, so only the renewal keeps the used link.
    f.advance(20 * DAY_MS);
    assert_eq!(use_session(&used).await, Ok(Some(issued_at + 70 * DAY_MS)));
    assert_eq!(use_session(&idle).await, REFUSED);
    assert_eq!(use_session(&outside).await, REFUSED);
    assert_eq!(use_session(&revoked).await, REFUSED);
    assert_eq!(session_expiry(&f, &idle.session_id).await, None);
    assert_eq!(session_expiry(&f, &revoked.session_id).await, None);

    // Renewed links still end 30 days after their last use.
    f.advance(30 * DAY_MS);
    assert_eq!(use_session(&used).await, REFUSED);
}

#[tokio::test]
async fn preserves_pairing_grants_after_rejecting_scopes_they_do_not_grant() {
    let f = fixture(Options::default()).await;
    let pairing = f
        .pair(&["orchestration:read", "orchestration:operate"])
        .await;
    let is_listed = || async {
        let links = f.auth.list_pairing_links(None).await.unwrap();
        links.iter().any(|link| link.listed.id == pairing.id)
    };
    let credential = pairing.credential.value();
    let error = f
        .exchange(credential, Some(&["access:write"]), None)
        .await
        .unwrap_err();
    assert_eq!(exchange_tag(error), "ServerAuthScopeNotGrantedError");
    assert!(is_listed().await);
    assert!(f.auth.list_sessions().await.unwrap().is_empty());

    let read: Option<&[&str]> = Some(&["orchestration:read"]);
    let token = f.exchange(credential, read, None).await.unwrap();
    let session = f
        .auth
        .authenticate_http_request(&bearer_request(token.access_token.value()))
        .await
        .unwrap();
    assert_eq!(token.scope, "orchestration:read");
    assert_eq!(session.scopes, owned(&["orchestration:read"]));
    assert!(!is_listed().await);
    let reused = f.exchange(credential, read, None).await.unwrap_err();
    assert_eq!(exchange_tag(reused), "ServerAuthInvalidCredentialError");
}

#[tokio::test]
async fn inherits_a_constrained_pairing_grant_when_token_exchange_asks_for_nothing_or_too_much() {
    let f = fixture(Options::default()).await;
    let too_much: &[&str] = &[
        "orchestration:read",
        "access:write",
        "orchestration:read",
        "relay:configure",
    ];
    for (label, requested) in [
        ("omits scope", None),
        (
            "requests unsupported permissions alongside a granted one",
            Some(too_much),
        ),
    ] {
        for proof_key in [None, Some("proof-key")] {
            let pairing = f.pair(&["orchestration:read"]).await;
            let token = f
                .exchange(pairing.credential.value(), requested, proof_key)
                .await
                .unwrap();
            assert_eq!(token.scope, "orchestration:read", "{label}");
            let session = f.sessions.verify(token.access_token.value()).await.unwrap();
            assert_eq!(session.scopes, owned(&["orchestration:read"]), "{label}");
        }
    }
}

#[tokio::test]
async fn preserves_a_rejected_mcp_pairing_code_for_exactly_one_concurrent_lower_access_retry() {
    let f = fixture(Options::default()).await;
    let pairing = f.pair(&["orchestration:read"]).await;
    let consume = |access| {
        f.auth
            .consume_mcp_approval_code(pairing.credential.value(), access, false)
    };
    let rejected = consume(AuthMcpClientAccess::FullAccess).await.unwrap_err();
    assert_eq!(code_refusal(rejected), "insufficient_scope");

    let (first, second) = tokio::join!(
        consume(AuthMcpClientAccess::ReadOnly),
        consume(AuthMcpClientAccess::ReadOnly)
    );
    let mut refusals = Vec::new();
    for result in [first, second] {
        match result {
            Ok(access) => assert_eq!(access, AuthMcpClientAccess::ReadOnly),
            Err(error) => refusals.push(code_refusal(error)),
        }
    }
    assert_eq!(refusals, ["unknown_or_used"]);
}

#[tokio::test]
async fn spends_peer_link_pairing_codes_only_for_the_chosen_link_access() {
    use AuthMcpClientAccess::{ApprovalRequired, Auto};
    let f = fixture(Options::default()).await;
    let pairing = f
        .auth
        .issue_pairing_credential(IssuePairingCredentialInput {
            access: Some(ApprovalRequired),
            is_peer_link: true,
            ..IssuePairingCredentialInput::default()
        })
        .await
        .unwrap();
    assert_eq!(pairing.purpose, Some("peer-link"));
    assert_eq!(pairing.access, Some("approval-required"));

    let credential = pairing.credential.value();
    let ordinary = f.exchange(credential, None, None).await.unwrap_err();
    assert_eq!(exchange_tag(ordinary), "ServerAuthInvalidCredentialError");
    let browser = f
        .auth
        .create_browser_session(credential, metadata(), None)
        .await
        .unwrap_err();
    assert_eq!(check_tag(browser), "ServerAuthInvalidCredentialError");
    for (access, peer_link) in [(ApprovalRequired, false), (Auto, true)] {
        let rejected = f
            .auth
            .consume_mcp_approval_code(credential, access, peer_link)
            .await
            .unwrap_err();
        assert!(matches!(rejected, ConsumeMcpApprovalCodeError::Code(_)));
    }
    assert_eq!(
        f.auth
            .consume_mcp_approval_code(&format!(" {credential}\n"), ApprovalRequired, true)
            .await
            .unwrap(),
        ApprovalRequired
    );
}

#[tokio::test]
async fn narrows_seeded_desktop_grants_to_the_requested_scopes() {
    let f = fixture(desktop()).await;
    let token = f
        .exchange(DESKTOP_TOKEN, Some(&["orchestration:read"]), None)
        .await
        .unwrap();
    let session = f
        .auth
        .authenticate_http_request(&bearer_request(token.access_token.value()))
        .await
        .unwrap();
    assert_eq!(token.scope, "orchestration:read");
    assert_eq!(session.scopes, owned(&["orchestration:read"]));
}

#[tokio::test]
async fn rotates_desktop_bearer_sessions_without_accumulating_authorized_clients() {
    let f = fixture(desktop()).await;
    let browser = f
        .auth
        .create_browser_session(DESKTOP_TOKEN, metadata(), None)
        .await
        .unwrap();
    let browser_session = f
        .auth
        .authenticate_http_request(&cookie_request(&f.cookie(browser.session_token.value())))
        .await
        .unwrap();
    let mut stale = Vec::new();
    for _ in 0..3 {
        let session = f
            .sessions
            .issue(IssueSessionInput {
                subject: Some("desktop-bootstrap".to_owned()),
                method: Some("bearer-access-token".to_owned()),
                ..IssueSessionInput::default()
            })
            .await
            .unwrap();
        stale.push(session.token);
    }
    let pairing = f
        .auth
        .issue_pairing_credential(IssuePairingCredentialInput::default())
        .await
        .unwrap();
    let paired = f
        .auth
        .exchange_bootstrap_credential_for_access_token(
            pairing.credential.value(),
            None,
            with(metadata(), json!({ "label": "Ortres Desktop" })),
            None,
        )
        .await
        .unwrap();
    let authenticate = |token: Redacted| {
        let auth = f.auth.clone();
        async move {
            auth.authenticate_http_request(&bearer_request(token.value()))
                .await
        }
    };
    let first = f.exchange(DESKTOP_TOKEN, None, None).await.unwrap();
    let first_session = authenticate(first.access_token.clone()).await.unwrap();
    let second = f.exchange(DESKTOP_TOKEN, None, None).await.unwrap();

    let active = f.listed_ids().await;
    let first_error = authenticate(first.access_token).await.unwrap_err();
    let second_session = authenticate(second.access_token).await.unwrap();
    assert_eq!(active.len(), 3);
    assert!(active.contains(&browser_session.session_id));
    assert!(active.contains(&second_session.session_id));
    assert!(!active.contains(&first_session.session_id));
    assert_eq!(
        credential_tag(first_error),
        "ServerAuthInvalidCredentialError"
    );
    for token in stale {
        let error = f.sessions.verify(&token).await.unwrap_err();
        assert_eq!(error.tag(), "SessionTokenRevokedError");
    }
    let paired_session = authenticate(paired.access_token).await.unwrap();
    assert_eq!(paired_session.subject, "one-time-token");
    assert!(active.contains(&paired_session.session_id));
}

#[tokio::test]
async fn issues_startup_pairing_urls_that_bootstrap_administrative_sessions() {
    let f = fixture(Options::default()).await;
    let pairing_url = f
        .auth
        .issue_startup_pairing_url("http://127.0.0.1:3773")
        .await
        .unwrap();
    let token = pairing_url
        .strip_prefix("http://127.0.0.1:3773/pair#token=")
        .unwrap();
    assert!(!token.is_empty());
    assert!(f.auth.list_pairing_links(None).await.unwrap().is_empty());
    assert_eq!(f.auth.list_pairing_links(Some(&[])).await.unwrap().len(), 1);

    let exchanged = f
        .auth
        .create_browser_session(token, metadata(), None)
        .await
        .unwrap();
    let verified = f
        .auth
        .authenticate_http_request(&cookie_request(&f.cookie(exchanged.session_token.value())))
        .await
        .unwrap();
    assert_eq!(verified.scopes, administrative_client_scopes());
    assert_eq!(verified.subject, "administrative-bootstrap");
}

#[tokio::test]
async fn a_startup_url_keeps_the_base_urls_query_but_never_its_token() {
    let f = fixture(dev_server()).await;
    let url = f
        .auth
        .issue_startup_pairing_url("https://box.example/old?token=stale&theme=dark&token=2#x")
        .await
        .unwrap();
    assert_eq!(
        url,
        format!("https://box.example/pair?theme=dark#token={DEV_TOKEN}")
    );
    let error = f
        .auth
        .issue_startup_pairing_url("not a url")
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "ServerAuthPairingLinkCreationError");
}

#[tokio::test]
async fn lists_pairing_links_and_revokes_other_sessions_while_keeping_the_administrative_session() {
    let f = fixture(desktop()).await;
    let auth = &f.auth;
    let session_of = |token: Redacted| {
        let request = cookie_request(&f.cookie(token.value()));
        async move { auth.authenticate_http_request(&request).await.unwrap() }
    };
    let administrative = auth
        .create_browser_session(DESKTOP_TOKEN, metadata(), None)
        .await
        .unwrap();
    let administrative = session_of(administrative.session_token).await;
    let labelled = |label: &str| IssuePairingCredentialInput {
        label: Some(label.to_owned()),
        ..IssuePairingCredentialInput::default()
    };
    let pairing = auth
        .issue_pairing_credential(labelled("Julius iPhone"))
        .await
        .unwrap();
    let links = auth.list_pairing_links(None).await.unwrap();
    let phone = with(
        metadata(),
        json!({
            "deviceType": "mobile",
            "os": "iOS",
            "browser": "Safari",
            "ipAddress": "192.168.1.88",
        }),
    );
    let client = auth
        .create_browser_session(pairing.credential.value(), phone, None)
        .await
        .unwrap();
    let client = session_of(client.session_token).await;
    let before = auth
        .list_client_sessions(&administrative.session_id)
        .await
        .unwrap();
    let unspent = auth
        .issue_pairing_credential(labelled("unspent"))
        .await
        .unwrap();
    let approval = auth
        .issue_pairing_credential(IssuePairingCredentialInput {
            access: Some(AuthMcpClientAccess::ReadOnly),
            ..IssuePairingCredentialInput::default()
        })
        .await
        .unwrap();
    let revoked = auth
        .revoke_other_client_sessions(&administrative.session_id)
        .await
        .unwrap();
    let after = auth
        .list_client_sessions(&administrative.session_id)
        .await
        .unwrap();
    assert!(
        auth.create_browser_session(unspent.credential.value(), metadata(), None)
            .await
            .is_err()
    );
    assert!(
        auth.consume_mcp_approval_code(
            approval.credential.value(),
            AuthMcpClientAccess::ReadOnly,
            false
        )
        .await
        .is_err()
    );

    let listed = links
        .iter()
        .find(|link| link.listed.id == pairing.id)
        .unwrap();
    assert_eq!(listed.listed.label.as_deref(), Some("Julius iPhone"));
    assert_eq!(before.len(), 2);
    let find = |id: &str| {
        before
            .iter()
            .find(|entry| entry.listed.session_id == id)
            .unwrap()
    };
    assert!(find(&administrative.session_id).listed.current);
    let entry = &find(&client.session_id).listed;
    assert!(!entry.current);
    assert_eq!(entry.client["label"], "Julius iPhone");
    assert_eq!(entry.client["deviceType"], "mobile");
    assert_eq!(revoked, 1);
    assert_eq!(auth.other_session_revocation_count(), 1);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].listed.session_id, administrative.session_id);
}

fn revoke_others(auth: &EnvironmentAuth, session_id: &str) -> Hook {
    let auth = auth.clone();
    let session_id = session_id.to_owned();
    Arc::new(move || {
        let auth = auth.clone();
        let session_id = session_id.clone();
        Box::pin(async move {
            auth.revoke_other_client_sessions(&session_id)
                .await
                .unwrap();
        })
    })
}

#[tokio::test]
async fn issues_no_session_to_an_exchange_that_revoking_all_others_overtook() {
    let f = fixture(Options::default()).await;
    let owner = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    for browser in [true, false] {
        let pairing = f
            .auth
            .issue_pairing_credential(IssuePairingCredentialInput::default())
            .await
            .unwrap();
        *f.links.after_consume.lock().unwrap() = Some(revoke_others(&f.auth, &owner.session_id));
        let credential = pairing.credential.value();
        let succeeded = if browser {
            f.auth
                .create_browser_session(credential, metadata(), None)
                .await
                .is_ok()
        } else {
            f.exchange(credential, None, None).await.is_ok()
        };
        *f.links.after_consume.lock().unwrap() = None;

        assert!(!succeeded);
        assert_eq!(
            f.listed_ids().await,
            std::slice::from_ref(&owner.session_id)
        );
    }
}

#[tokio::test]
async fn revoking_all_others_waits_for_a_proof_key_exchange_and_ends_its_session() {
    let f = fixture(Options::default()).await;
    let owner = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    let pairing = f.pair(&["orchestration:read"]).await;
    let revocation = Arc::new(Mutex::new(None));
    let started = Arc::clone(&revocation);
    let auth = f.auth.clone();
    let owner_id = owner.session_id.clone();
    *f.links.after_consume.lock().unwrap() = Some(Arc::new(move || {
        assert!(
            auth.inner.connect_trust_lock.try_lock().is_err(),
            "the credential was spent outside the lock"
        );
        let auth = auth.clone();
        let owner_id = owner_id.clone();
        *started.lock().unwrap() = Some(tokio::spawn(async move {
            auth.revoke_other_client_sessions(&owner_id).await
        }));
        Box::pin(async {})
    }));
    f.exchange(pairing.credential.value(), None, Some("proof-key"))
        .await
        .unwrap();
    let revocation = revocation.lock().unwrap().take().unwrap();
    assert_eq!(revocation.await.unwrap().unwrap(), 1);
    assert_eq!(f.listed_ids().await, [owner.session_id]);
}

#[tokio::test]
async fn a_dropped_revoke_all_others_still_counts_once_its_write_is_done() {
    let f = fixture(Options::default()).await;
    let owner = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    let (entered, has_entered) = oneshot::channel();
    let (release, released) = oneshot::channel::<()>();
    let gate = Arc::new(Mutex::new(Some((entered, released))));
    *f.links.before_revoke_except.lock().unwrap() = Some(Arc::new(move || {
        let (entered, released) = gate.lock().unwrap().take().unwrap();
        Box::pin(async move {
            entered.send(()).unwrap();
            released.await.unwrap();
        })
    }));
    let approved_at = f.auth.other_session_revocation_count();
    let request = tokio::spawn({
        let auth = f.auth.clone();
        async move { auth.revoke_other_client_sessions(&owner.session_id).await }
    });
    has_entered.await.unwrap();
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());

    // The write still runs, so nothing else may take a turn yet.
    assert!(f.auth.inner.connect_trust_lock.try_lock().is_err());
    assert_eq!(f.auth.other_session_revocation_count(), approved_at);
    release.send(()).unwrap();
    drop(f.auth.inner.connect_trust_lock.lock().await);
    assert_eq!(f.auth.other_session_revocation_count(), approved_at + 1);

    // A sign-in approved before it gets no session.
    let error = f
        .auth
        .issue_mcp_client_session(IssueMcpClientSessionInput {
            approved_at_revocation_count: Some(approved_at),
            ..mcp_session("ChatGPT", AuthMcpClientAccess::Auto, false)
        })
        .await
        .unwrap_err();
    assert_eq!(check_tag(error), "ServerAuthInvalidCredentialError");
}

#[tokio::test]
async fn a_revoke_all_others_that_fails_is_counted_too() {
    let f = fixture(Options::default()).await;
    let owner = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    f.break_table("auth_connect_devices");
    let error = f
        .auth
        .revoke_other_client_sessions(&owner.session_id)
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "ServerAuthConnectDevicesError");
    assert_eq!(f.auth.other_session_revocation_count(), 1);
}

#[tokio::test]
async fn accepts_cookie_sessions_on_socket_upgrades_only_from_the_apps_own_origins() {
    let f = fixture(Options {
        dev_url: Some("http://localhost:5733"),
        ..on_lan()
    })
    .await;
    let pairing = f.pair(&["orchestration:read"]).await;
    let exchanged = f
        .auth
        .create_browser_session(pairing.credential.value(), metadata(), None)
        .await
        .unwrap();
    let cookie = f.cookie(exchanged.session_token.value());
    let upgrade = |headers: Value| {
        let request = json!({
            "url": "/ws",
            "headers": with(json!({ "host": LAN_HOST, "cookie": cookie }), headers),
        });
        let auth = f.auth.clone();
        async move {
            auth.authenticate_web_socket_upgrade(&request, AuthWebSocketTicketUse::Rpc)
                .await
                .map_err(credential_tag)
        }
    };
    for headers in [
        json!({ "origin": "http://192.168.1.50:3773" }),
        json!({
            "origin": "https://box.tail1234.ts.net",
            "x-forwarded-host": "box.tail1234.ts.net",
        }),
        json!({ "origin": "t3code://app" }),
        json!({ "origin": "http://localhost:5733" }),
        json!({}),
    ] {
        assert!(upgrade(headers.clone()).await.is_ok(), "{headers}");
    }
    for origin in [
        "http://192.168.1.50:8080",
        "null",
        "",
        "https://",
        "file:///etc",
    ] {
        assert_eq!(
            upgrade(json!({ "origin": origin })).await.unwrap_err(),
            "ServerAuthInvalidCredentialError",
            "{origin}"
        );
    }
}

#[tokio::test]
async fn accepts_cookie_sessions_on_http_requests_only_from_the_apps_own_origins() {
    let f = fixture(Options::default()).await;
    let pairing = f.pair(&["orchestration:read"]).await;
    let exchanged = f
        .auth
        .create_browser_session(pairing.credential.value(), metadata(), None)
        .await
        .unwrap();
    let cookie = f.cookie(exchanged.session_token.value());
    let request = |headers: Value| {
        json!({
            "headers": with(json!({ "host": "localhost:13773", "cookie": cookie }), headers),
        })
    };
    for headers in [
        json!({ "origin": "http://192.168.1.50:5733", "sec-fetch-site": "same-origin" }),
        json!({ "origin": "http://localhost:13773" }),
    ] {
        f.auth
            .authenticate_http_request(&request(headers))
            .await
            .unwrap();
    }
    let other_port =
        request(json!({ "origin": "http://localhost:3000", "sec-fetch-site": "same-site" }));
    assert_eq!(
        refused_request(&f.auth, &other_port).await,
        "ServerAuthInvalidCredentialError"
    );
    let state = f
        .auth
        .get_session_state(&request(json!({ "origin": "http://localhost:3000" })))
        .await
        .unwrap();
    assert!(!state.authenticated);
}

#[tokio::test]
async fn accepts_bearer_in_any_case_for_http_and_socket_upgrades_regardless_of_page_origin() {
    let f = fixture(on_lan()).await;
    for scheme in ["Bearer", "bearer", "bEaReR"] {
        let bearer = f
            .auth
            .issue_session(IssueBearerSessionInput::default())
            .await
            .unwrap();
        let request = json!({
            "url": "/ws",
            "headers": {
                "host": LAN_HOST,
                "origin": "http://192.168.1.50:8080",
                "authorization": format!("{scheme} {}", bearer.token.value()),
            },
        });
        let verified = f
            .auth
            .authenticate_web_socket_upgrade(&request, AuthWebSocketTicketUse::Rpc)
            .await
            .unwrap();
        assert_eq!(verified.session_id, bearer.session_id);
        let verified = f.auth.authenticate_http_request(&request).await.unwrap();
        assert_eq!(verified.session_id, bearer.session_id);
    }
}

async fn proof_bound_session(f: &Fixture, key: &DpopKey) -> (Redacted, AuthenticatedSession) {
    let token = f
        .exchange(
            DESKTOP_TOKEN,
            Some(&["orchestration:read"]),
            Some(&key.thumbprint),
        )
        .await
        .unwrap()
        .access_token;
    let session = f.sessions.verify(token.value()).await.unwrap();
    (
        token,
        super::bootstrap_exchange_result::authenticated(session),
    )
}

fn ticket(
    f: &Fixture,
    session: &AuthenticatedSession,
    ticket_use: Option<AuthWebSocketTicketUse>,
) -> Redacted {
    f.auth
        .issue_web_socket_ticket(
            &session.session_id,
            session.proof_key_thumbprint.as_deref(),
            ticket_use,
        )
        .unwrap()
        .ticket
}

fn socket_proof(f: &Fixture, key: &DpopKey, ticket: &Redacted) -> String {
    key.sign(SignInput {
        method: "GET",
        url: &format!("http://{LAN_HOST}/ws"),
        token: ticket.value(),
        iat: f.now() / SECOND,
    })
}

fn upgrade_request(ticket: &Redacted, proof: Option<&str>) -> Value {
    let proof = proof
        .map(|proof| format!("&dpop={proof}"))
        .unwrap_or_default();
    json!({
        "method": "GET",
        "url": format!("/ws?orchestrationProtocol=2&wsTicket={}{proof}", ticket.value()),
        "headers": { "host": LAN_HOST },
    })
}

#[tokio::test]
async fn binds_a_dpop_sessions_rpc_socket_ticket_to_its_proof_key() {
    use AuthWebSocketTicketUse::{Media, Rpc};
    let f = fixture(desktop()).await;
    let key = DpopKey::make();
    let other = DpopKey::make();
    let (_, session) = proof_bound_session(&f, &key).await;
    let upgrade = |ticket: &Redacted, ticket_use, proof: Option<String>| {
        let request = upgrade_request(ticket, proof.as_deref());
        let auth = f.auth.clone();
        async move {
            match auth
                .authenticate_web_socket_upgrade(&request, ticket_use)
                .await
            {
                Ok(session) => Ok(session.session_id),
                Err(AuthenticateError::Credential(
                    ServerAuthCredentialError::ServerAuthInvalidCredentialError(error),
                )) => Err((error.diagnostic, error.dpop_failure_reason)),
                Err(error) => panic!("{error:?}"),
            }
        }
    };

    let rpc = ticket(&f, &session, Some(Rpc));
    assert_eq!(
        upgrade(&rpc, Rpc, None).await,
        Err((
            Some("DPoP-bound WebSocket ticket requires a DPoP proof.".to_owned()),
            Some("invalid_proof")
        ))
    );
    let signed = upgrade(&rpc, Rpc, Some(socket_proof(&f, &key, &rpc))).await;
    assert_eq!(signed, Ok(session.session_id.clone()));
    let wrong_key = upgrade(&rpc, Rpc, Some(socket_proof(&f, &other, &rpc))).await;
    assert_eq!(wrong_key.unwrap_err().1, Some("key_mismatch"));
    assert_eq!(
        upgrade(&rpc, Media, Some(socket_proof(&f, &key, &rpc))).await,
        Err((
            Some("WebSocket ticket was issued for the rpc route.".to_owned()),
            None
        ))
    );

    let media = ticket(&f, &session, Some(Media));
    assert_eq!(
        upgrade(&media, Media, None).await,
        Ok(session.session_id.clone())
    );
    assert!(upgrade(&media, Rpc, None).await.is_err());
    // A proof made for another ticket of the same session does not carry over.
    f.advance(SECOND);
    let second = ticket(&f, &session, Some(Rpc));
    let borrowed = upgrade(&second, Rpc, Some(socket_proof(&f, &key, &rpc))).await;
    assert_eq!(borrowed.unwrap_err().1, Some("token_mismatch"));

    // Clients that predate ticket binding still connect with the unbound ticket they mint.
    let legacy = ticket(&f, &session, None);
    assert_eq!(upgrade(&legacy, Rpc, None).await, Ok(session.session_id));
}

#[tokio::test]
async fn accepts_dpop_in_any_case_for_a_proof_bound_http_request() {
    let f = fixture(desktop()).await;
    let key = DpopKey::make();
    for scheme in ["DPoP", "dpop", "dPoP"] {
        let (token, session) = proof_bound_session(&f, &key).await;
        let request = json!({
            "method": "GET",
            "url": "/api/auth/session",
            "headers": {
                "host": LAN_HOST,
                "authorization": format!("{scheme} {}", token.value()),
                "dpop": key.sign(SignInput {
                    method: "GET",
                    url: "http://192.168.1.50:3773/api/auth/session",
                    token: token.value(),
                    iat: f.now() / SECOND,
                }),
            },
        });
        let verified = f.auth.authenticate_http_request(&request).await.unwrap();
        assert_eq!(verified.session_id, session.session_id);
        assert_eq!(verified.proof_key_thumbprint, Some(key.thumbprint.clone()));

        // The same proof does not authenticate a second request.
        let state = f.auth.get_session_state(&request).await.unwrap();
        assert!(!state.authenticated);
    }
}

#[tokio::test]
async fn rejects_a_replayed_proof_on_a_bound_rpc_socket_ticket() {
    let f = fixture(desktop()).await;
    let key = DpopKey::make();
    let (_, session) = proof_bound_session(&f, &key).await;
    let rpc = ticket(&f, &session, Some(AuthWebSocketTicketUse::Rpc));
    let request = upgrade_request(&rpc, Some(&socket_proof(&f, &key, &rpc)));
    let upgrade = || {
        f.auth
            .authenticate_web_socket_upgrade(&request, AuthWebSocketTicketUse::Rpc)
    };
    upgrade().await.unwrap();
    let AuthenticateError::Credential(replayed) = upgrade().await.unwrap_err() else {
        panic!("expected a refusal");
    };
    assert_eq!(server_auth_dpop_failure_reason(&replayed), Some("replay"));
    assert_eq!(
        server_auth_credential_reason(&replayed),
        "invalid_credential"
    );
}

#[tokio::test]
async fn a_bound_token_needs_dpop_and_an_unbound_one_refuses_it() {
    let f = fixture(desktop()).await;
    let key = DpopKey::make();
    let (bound, _) = proof_bound_session(&f, &key).await;
    let unbound = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    let cases = [
        (
            bearer_request(bound.value()),
            "DPoP-bound access token requires DPoP authorization.",
        ),
        (
            cookie_request(&f.cookie(bound.value())),
            "DPoP-bound access token requires DPoP authorization.",
        ),
        // The token in the cookie is not the one the DPoP scheme names.
        (
            json!({ "headers": {
                "cookie": f.cookie(bound.value()),
                "authorization": format!("DPoP {}", unbound.token.value()),
            } }),
            "DPoP-bound access token requires DPoP authorization.",
        ),
        (
            json!({ "headers": { "authorization": format!("DPoP {}", unbound.token.value()) } }),
            "DPoP authorization requires a proof-bound access token.",
        ),
    ];
    for (request, diagnostic) in cases {
        assert_eq!(
            f.auth
                .authenticate_http_request(&request)
                .await
                .unwrap_err(),
            ServerAuthInvalidCredentialError {
                dpop_failure_reason: Some("invalid_proof"),
                ..ServerAuthInvalidCredentialError::diagnostic(diagnostic)
            }
            .into()
        );
    }
}

/// `EnvironmentAuthAdmin.test.ts`.
mod administrative_operations {
    use pretty_assertions::assert_eq;

    use super::*;

    #[tokio::test]
    async fn refuses_pairing_links_when_the_policy_does_not_allow_remote_clients() {
        let f = fixture(Options {
            policy: desktop_and_local_only(),
            ..Options::default()
        })
        .await;
        let error = f
            .auth
            .issue_pairing_credential(IssuePairingCredentialInput::default())
            .await
            .unwrap_err();
        let startup = f.auth.issue_startup_pairing_credential().await.unwrap();
        assert_eq!(
            error.to_string(),
            "Example Corp's policy does not allow remote clients, so this server cannot create pairing links."
        );
        assert!(!startup.credential.value().is_empty());
        let connect = f.auth.issue_connect_credential("device", true).await;
        assert!(matches!(
            connect,
            Err(CreatePairingLinkError::PolicyRefused(_))
        ));
    }

    async fn issue(f: &Fixture, subject: &str, client: Option<Value>) -> String {
        f.sessions
            .issue(IssueSessionInput {
                subject: Some(subject.to_owned()),
                client,
                ..IssueSessionInput::default()
            })
            .await
            .unwrap()
            .session_id
    }

    #[tokio::test]
    async fn revokes_link_paired_clients_on_startup_under_a_policy_without_remote_clients() {
        let f = fixture(Options::default()).await;
        let phone = issue(&f, "one-time-token", None).await;
        let bot = issue(&f, "cli-issued-session", None).await;
        let at = |address: &str| Some(json!({ "deviceType": "unknown", "ipAddress": address }));
        let subject = INTERNAL_ADMINISTRATIVE_BOOTSTRAP_SUBJECT;
        let startup_phone = issue(&f, subject, at("192.168.1.20")).await;
        let startup_browser = issue(&f, subject, at("127.0.0.1")).await;
        f.auth
            .create_pairing_link(IssueOneTimeTokenInput {
                subject: Some("one-time-token".to_owned()),
                ..IssueOneTimeTokenInput::default()
            })
            .await
            .unwrap();
        f.auth
            .issue_pairing_credential(IssuePairingCredentialInput {
                access: Some(AuthMcpClientAccess::Auto),
                ..IssuePairingCredentialInput::default()
            })
            .await
            .unwrap();
        assert_eq!(f.links.list_active().await.unwrap().len(), 2);

        f.restart(&Options {
            policy: desktop_and_local_only(),
            ..Options::default()
        })
        .await;

        let remaining = f.listed_ids().await;
        assert!(!remaining.contains(&phone));
        assert!(!remaining.contains(&startup_phone));
        assert!(remaining.contains(&startup_browser));
        assert!(remaining.contains(&bot));
        assert_eq!(f.links.list_active().await.unwrap(), []);
    }

    #[tokio::test]
    async fn revokes_only_ortres_connect_clients_when_the_policy_keeps_remote_clients() {
        let f = fixture(Options::default()).await;
        let phone = issue(&f, "one-time-token", None).await;
        let connect = issue(&f, "cloud-connect", None).await;
        f.restart(&Options {
            policy: policy(json!({ "connect": false })),
            ..Options::default()
        })
        .await;
        let remaining = f.listed_ids().await;
        assert!(remaining.contains(&phone));
        assert!(!remaining.contains(&connect));
    }

    #[tokio::test]
    async fn creates_lists_and_revokes_client_pairing_links() {
        let f = fixture(Options::default()).await;
        let created = f
            .auth
            .create_pairing_link(IssueOneTimeTokenInput {
                scopes: Some(owned(&["orchestration:read"])),
                subject: Some("one-time-token".to_owned()),
                label: Some("CI phone".to_owned()),
                ..IssueOneTimeTokenInput::default()
            })
            .await
            .unwrap();
        // An app approval code is never listed.
        f.auth
            .issue_pairing_credential(IssuePairingCredentialInput {
                access: Some(AuthMcpClientAccess::Auto),
                ..IssuePairingCredentialInput::default()
            })
            .await
            .unwrap();
        let before = f.auth.list_pairing_links(None).await.unwrap();
        let revoked = f.auth.revoke_pairing_link(&created.id).await.unwrap();
        let after = f.auth.list_pairing_links(None).await.unwrap();

        assert_eq!(created.scopes, owned(&["orchestration:read"]));
        assert!(!created.credential.value().is_empty());
        assert_eq!(before.len(), 1);
        assert_eq!(
            serde_json::to_value(&before[0]).unwrap(),
            json!({
                "id": created.id,
                "scopes": ["orchestration:read"],
                "permissions": ["orchestration:read"],
                "subject": "one-time-token",
                "label": "CI phone",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "expiresAt": "2026-01-01T00:05:00.000Z",
            })
        );
        assert!(revoked);
        assert!(after.is_empty());
    }

    #[tokio::test]
    async fn issues_bearer_access_token_sessions_without_exposing_raw_tokens() {
        let f = fixture(Options::default()).await;
        let issued = f
            .auth
            .issue_session(IssueBearerSessionInput {
                label: Some("deploy-bot".to_owned()),
                ..IssueBearerSessionInput::default()
            })
            .await
            .unwrap();
        let verified = f.sessions.verify(issued.token.value()).await.unwrap();
        let before = f.auth.list_sessions().await.unwrap();
        let revoked = f.auth.revoke_session(&issued.session_id).await.unwrap();
        let after = f.auth.list_sessions().await.unwrap();

        assert_eq!(issued.method, "bearer-access-token");
        assert_eq!(issued.scopes, standard_client_scopes());
        assert_eq!(issued.client["deviceType"], "bot");
        assert_eq!(issued.client["label"], "deploy-bot");
        assert_eq!(verified.session_id, issued.session_id);
        assert_eq!(verified.scopes, standard_client_scopes());
        assert_eq!(verified.method, "bearer-access-token");
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].session_id, issued.session_id);
        assert!(
            serde_json::to_value(&before[0])
                .unwrap()
                .get("token")
                .is_none()
        );
        assert!(revoked);
        assert!(after.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn exactly_one_of_many_callers_spends_a_pairing_credential() {
    let f = Arc::new(fixture(Options::default()).await);
    for proof_key in [None, Some("proof-key")] {
        let pairing = f.pair(&["orchestration:read"]).await;
        let attempts = (0..12).map(|index| {
            let f = Arc::clone(&f);
            let credential = pairing.credential.clone();
            tokio::spawn(async move {
                if index % 2 == 0 {
                    f.exchange(credential.value(), None, proof_key)
                        .await
                        .is_ok()
                } else {
                    f.auth
                        .create_browser_session(credential.value(), metadata(), None)
                        .await
                        .is_ok()
                }
            })
        });
        let results = futures::future::join_all(attempts).await;
        let winners = results
            .into_iter()
            .filter(|won| *won.as_ref().unwrap())
            .count();
        assert_eq!(winners, 1);
    }
    assert_eq!(f.auth.list_sessions().await.unwrap().len(), 2);
}

#[tokio::test]
async fn an_mcp_client_token_authenticates_nothing_but_the_mcp_endpoint() {
    let f = fixture(Options::default()).await;
    for peer_link in [false, true] {
        let issued = f
            .auth
            .issue_mcp_client_session(mcp_session(
                "Ortres · A",
                AuthMcpClientAccess::FullAccess,
                peer_link,
            ))
            .await
            .unwrap();
        for request in [
            bearer_request(issued.token.value()),
            cookie_request(&f.cookie(issued.token.value())),
        ] {
            assert_eq!(
                f.auth
                    .authenticate_http_request(&request)
                    .await
                    .unwrap_err(),
                ServerAuthInvalidCredentialError::diagnostic(
                    "MCP client sessions are only accepted by the MCP endpoint."
                )
                .into()
            );
        }
        let ticket = f
            .auth
            .issue_web_socket_ticket(&issued.session_id, None, None)
            .unwrap()
            .ticket;
        assert!(
            f.auth
                .authenticate_web_socket_upgrade(
                    &upgrade_request(&ticket, None),
                    AuthWebSocketTicketUse::Rpc
                )
                .await
                .is_err()
        );
        let client = f
            .auth
            .authenticate_mcp_client(&bearer_request(issued.token.value()))
            .await
            .unwrap();
        assert_eq!(client.label, "Ortres · A");
        assert_eq!(client.access, AuthMcpClientAccess::FullAccess);
        assert_eq!(client.peer_link, peer_link);
        assert!(
            f.auth
                .revoke_mcp_client_token(issued.token.value())
                .await
                .unwrap()
        );
        assert!(
            !f.auth
                .revoke_mcp_client_token(issued.token.value())
                .await
                .unwrap()
        );
    }
}

#[tokio::test]
async fn the_mcp_endpoint_accepts_only_mcp_client_tokens_at_their_own_access() {
    let f = fixture(Options::default()).await;
    for access in AuthMcpClientAccess::ALL {
        let issued = f
            .auth
            .issue_mcp_client_session(mcp_session("Agent", access, false))
            .await
            .unwrap();
        let session = f.sessions.verify(issued.token.value()).await.unwrap();
        assert_eq!(session.scopes, mcp_client_scopes(access));
        assert_eq!(session.client["deviceType"], "bot");
        let client = f
            .auth
            .authenticate_mcp_client(&bearer_request(issued.token.value()))
            .await
            .unwrap();
        assert_eq!(client.access, access);
    }
    let bot = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    let ordinary = bearer_request(bot.token.value());
    assert_eq!(
        credential_tag(f.auth.authenticate_mcp_client(&ordinary).await.unwrap_err()),
        "ServerAuthInvalidCredentialError"
    );
    assert!(
        !f.auth
            .revoke_mcp_client_token(bot.token.value())
            .await
            .unwrap()
    );
    for request in [
        cookie_request(&f.cookie(bot.token.value())),
        json!({ "headers": { "authorization": format!("DPoP {}", bot.token.value()) } }),
    ] {
        assert_eq!(
            credential_tag(f.auth.authenticate_mcp_client(&request).await.unwrap_err()),
            "ServerAuthMissingCredentialError"
        );
    }
}

#[tokio::test]
async fn a_desktop_token_never_approves_an_agent() {
    let f = fixture(desktop()).await;
    let error = f
        .auth
        .consume_mcp_approval_code(DESKTOP_TOKEN, AuthMcpClientAccess::Auto, false)
        .await
        .unwrap_err();
    assert_eq!(code_refusal(error), "not_a_pairing_code");
}

#[tokio::test]
async fn a_client_cannot_revoke_itself_and_revoking_a_sibling_keeps_its_own_device() {
    let f = fixture(Options::default()).await;
    let connect = || async {
        let minted = f
            .auth
            .issue_connect_credential("device-key", false)
            .await
            .unwrap();
        let token = f
            .exchange(minted.credential.value(), None, Some("device-key"))
            .await
            .unwrap();
        f.sessions
            .verify(token.access_token.value())
            .await
            .unwrap()
            .session_id
    };
    let current = connect().await;
    let sibling = connect().await;
    assert_eq!(
        f.auth
            .revoke_client_session(&current, &current)
            .await
            .unwrap_err(),
        ServerAuthForbiddenOperationError.into()
    );
    assert!(
        f.auth
            .revoke_client_session(&current, &sibling)
            .await
            .unwrap()
    );
    assert_eq!(f.listed_ids().await, [current]);
    assert_eq!(f.auth.list_connect_devices().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_new_browser_session_replaces_the_browser_session_it_comes_from() {
    let f = fixture(Options::default()).await;
    let pair = |previous: Option<String>| {
        let f = &f;
        async move {
            let pairing = f.pair(&["orchestration:read"]).await;
            f.auth
                .create_browser_session(pairing.credential.value(), metadata(), previous.as_deref())
                .await
                .unwrap()
                .session_token
        }
    };
    let first = pair(None).await;
    let bot = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    // A token that is not a browser's, or not a token, is left alone.
    pair(Some(bot.token.value().to_owned())).await;
    pair(Some("stale".to_owned())).await;
    assert_eq!(f.listed_ids().await.len(), 4);
    pair(Some(first.value().to_owned())).await;
    assert_eq!(f.listed_ids().await.len(), 4);
    assert_eq!(
        f.sessions.verify(first.value()).await.unwrap_err().tag(),
        "SessionTokenRevokedError"
    );
}

#[tokio::test]
async fn a_failing_store_is_the_servers_error_and_spends_nothing() {
    let f = fixture(Options::default()).await;
    let pairing = f.pair(&["orchestration:read"]).await;
    let credential = pairing.credential.value();
    let bot = f
        .auth
        .issue_session(IssueBearerSessionInput::default())
        .await
        .unwrap();
    let request = bearer_request(bot.token.value());

    f.break_table("auth_sessions");
    // The previous session is looked up before the credential is spent.
    let error = f
        .auth
        .create_browser_session(credential, metadata(), Some(bot.token.value()))
        .await
        .unwrap_err();
    assert_eq!(
        check_tag(error),
        "ServerAuthSessionCredentialValidationError"
    );
    assert_eq!(
        f.auth.get_session_state(&request).await.unwrap_err().tag(),
        "ServerAuthSessionCredentialValidationError"
    );
    assert_eq!(
        credential_tag(f.auth.authenticate_mcp_client(&request).await.unwrap_err()),
        "ServerAuthSessionCredentialValidationError"
    );
    f.repair_table("auth_sessions");

    f.break_table("auth_pairing_links");
    let error = f.exchange(credential, None, None).await.unwrap_err();
    assert_eq!(
        exchange_tag(error),
        "ServerAuthBootstrapCredentialValidationError"
    );
    let error = f
        .auth
        .consume_mcp_approval_code(credential, AuthMcpClientAccess::ReadOnly, false)
        .await
        .unwrap_err();
    assert_eq!(
        code_refusal(error),
        "ServerAuthBootstrapCredentialValidationError"
    );
    f.repair_table("auth_pairing_links");
    f.exchange(credential, None, None).await.unwrap();
}

#[test]
fn chooses_one_credential_of_a_request() {
    use RequestCredentialSource::{Bearer, Cookie, Dpop, LegacyCookie};
    let select = |cookie: Option<&str>, authorization: Option<&str>| {
        let mut request = json!({ "headers": {} });
        if let Some(cookie) = cookie {
            request["headers"]["cookie"] = json!(cookie);
        }
        if let Some(authorization) = authorization {
            request["headers"]["authorization"] = json!(authorization);
        }
        select_request_credential(&request, "session", Some("legacy"))
            .map(|credential| (credential.token.value().to_owned(), credential.source))
    };
    let chosen = |token: &str, source| Some((token.to_owned(), source));
    assert_eq!(
        select(Some("session=a; legacy=b"), Some("Bearer c")),
        chosen("a", Cookie)
    );
    assert_eq!(
        select(Some("session=; legacy=b"), Some("Bearer c")),
        chosen("c", Bearer)
    );
    assert_eq!(
        select(Some("legacy=b"), Some("DPoP  c ")),
        chosen("c", Dpop)
    );
    assert_eq!(
        select(Some("legacy=b"), Some("Bearer  ")),
        chosen("b", LegacyCookie)
    );
    // An empty legacy cookie is still the choice, so nothing after it is tried.
    assert_eq!(select(Some("legacy="), None), chosen("", LegacyCookie));
    assert_eq!(select(None, Some("Basic c")), None);
    assert_eq!(select(None, Some("Bearer")), None);
    assert_eq!(
        parse_bearer_token(&json!({ "headers": { "authorization": "Béarer c" } })),
        None
    );
}

#[test]
fn reads_cookies_as_effect_does() {
    let read = |header: &str| request_cookie(&cookie_request(header), "a");
    assert_eq!(read("a=1; a=2").as_deref(), Some("1"));
    assert_eq!(read("b; =x; a = 1 ").as_deref(), Some("1"));
    assert_eq!(read("a=x=y").as_deref(), Some("x=y"));
    assert_eq!(read(r#"a=" 1 ""#).as_deref(), Some("1"));
    assert_eq!(read(r#"a=""#).as_deref(), Some(""));
    assert_eq!(read("a=%C3%A9+").as_deref(), Some("é+"));
    assert_eq!(read("a=%E0%A4%A").as_deref(), Some("%E0%A4%A"));
    assert_eq!(read("A=1; ab=2"), None);
    assert_eq!(read("a"), None);
}

#[tokio::test]
async fn answers_carry_the_contracts_fields_and_print_no_credential() {
    let f = fixture(Options {
        dev_url: Some("http://127.0.0.1:5173"),
        ..desktop()
    })
    .await;
    let key = "proof-key";
    let token = f
        .exchange(DESKTOP_TOKEN, Some(&["settings:write"]), Some(key))
        .await
        .unwrap();
    let raw = token.access_token.value().to_owned();
    assert_eq!(
        serde_json::to_value(&token).unwrap(),
        json!({
            "access_token": raw,
            "issued_token_type": "urn:ietf:params:oauth:token-type:access_token",
            "token_type": "DPoP",
            "expires_in": 3600,
            "scope": "settings:write",
        })
    );
    let session = f.sessions.verify(&raw).await.unwrap();
    let ticket = f
        .auth
        .issue_web_socket_ticket(&session.session_id, Some(key), None)
        .unwrap();
    assert_eq!(
        serde_json::to_value(&ticket).unwrap()["ticket"],
        ticket.ticket.value()
    );
    let pairing = f.pair(&["orchestration:read"]).await;
    assert_eq!(
        serde_json::to_value(&pairing).unwrap(),
        json!({
            "id": pairing.id,
            "credential": pairing.credential.value(),
            "expiresAt": "2026-01-01T00:05:00.000Z",
        })
    );
    let browser = f
        .auth
        .create_browser_session(pairing.credential.value(), metadata(), None)
        .await
        .unwrap();
    let state = f
        .auth
        .get_session_state(&cookie_request(&f.cookie(browser.session_token.value())))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&state).unwrap(),
        json!({
            "authenticated": true,
            "auth": f.auth.get_descriptor(),
            "scopes": ["orchestration:read"],
            "permissions": ["orchestration:read"],
            "sessionMethod": "browser-session-cookie",
            "expiresAt": serde_json::to_value(&browser.response).unwrap()["expiresAt"],
        })
    );
    let none = f
        .auth
        .get_session_state(&json!({ "headers": {} }))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&none).unwrap(),
        json!({ "authenticated": false, "auth": f.auth.get_descriptor() })
    );

    let printed = format!("{token:?}{ticket:?}{pairing:?}{browser:?}");
    for secret in [
        raw.as_str(),
        ticket.ticket.value(),
        pairing.credential.value(),
        browser.session_token.value(),
    ] {
        assert!(!printed.contains(secret));
    }
}

#[tokio::test]
async fn a_refusal_never_quotes_the_credential_or_says_which_check_refused() {
    let f = fixture(Options::default()).await;
    let pairing = f.pair(&["orchestration:read"]).await;
    let credential = pairing.credential.value();
    f.exchange(credential, None, None).await.unwrap();
    let expired = f.pair(&["orchestration:read"]).await;
    f.advance(HOUR);
    for credential in ["UNKNOWNCODE2", credential, expired.credential.value()] {
        let error = f.exchange(credential, None, None).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "Server authentication credential is invalid."
        );
        assert!(!format!("{error:?}").contains(credential));
        let error = f
            .auth
            .consume_mcp_approval_code(credential, AuthMcpClientAccess::ReadOnly, false)
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "That pairing code is unknown, expired, or already used."
        );
    }
}

#[test]
fn lists_managing_then_connected_then_newest_sessions_first() {
    let session =
        |id: &str, scopes: &[&str], connected, issued_at_ms| session_store::AuthClientSession {
            session_id: id.to_owned(),
            subject: "one-time-token".to_owned(),
            scopes: owned(scopes),
            method: "bearer-access-token".to_owned(),
            client: json!({}),
            issued_at_ms,
            expires_at_ms: 0,
            last_connected_at_ms: None,
            connected,
            current: false,
        };
    let mut sessions = [
        session("old", &[], false, 1),
        session("connected", &[], true, 1),
        session("new", &[], false, 2),
        session("manager", &["access:write"], false, 0),
    ];
    sessions.sort_by(super::bootstrap_exchange_result::by_session_priority);
    let ids = sessions.map(|session| session.session_id);
    assert_eq!(ids, ["manager", "connected", "new", "old"]);
}

#[test]
fn a_response_names_every_permission_and_the_scopes_old_clients_know() {
    let response = auth_scope_response(administrative_client_scopes());
    assert_eq!(response.permissions, administrative_client_scopes());
    assert_eq!(
        response.scopes,
        owned(&[
            "orchestration:read",
            "orchestration:operate",
            "terminal:operate",
            "relay:read",
            "access:read",
            "access:write",
            "relay:write",
        ])
    );
}

#[tokio::test]
async fn the_layer_builds_the_service_on_one_database() {
    let connection = Connection::open_in_memory().unwrap();
    run_migrations(
        &connection,
        RunMigrationsOptions::default(),
        &run_migration_module,
        &mut |_| {},
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let secrets = Arc::new(ServerSecretStore::open(dir.path().join("secrets")).unwrap());
    let auth = layer(
        Arc::new(Mutex::new(connection)),
        renew_peer_link_session::EnvironmentAuthLayerConfig {
            mode: "desktop".to_owned(),
            port: 13_773,
            state_dir: "/tmp/t3-auth-server-test/userdata".to_owned(),
            environment_id: "test-environment".to_owned(),
            desktop_bootstrap_token: Some(Redacted::make(DESKTOP_TOKEN.to_owned())),
            ..Default::default()
        },
        secrets,
        PolicyDocument::default(),
    )
    .await
    .unwrap();
    assert_eq!(auth.get_descriptor()["policy"], "desktop-managed-local");
    let browser = auth
        .create_browser_session(DESKTOP_TOKEN, metadata(), None)
        .await
        .unwrap();
    let cookie = format!(
        "{}={}",
        auth.get_descriptor()["sessionCookieName"].as_str().unwrap(),
        browser.session_token.value()
    );
    let session = auth
        .authenticate_http_request(&cookie_request(&cookie))
        .await
        .unwrap();
    assert_eq!(session.subject, "desktop-bootstrap");
}
