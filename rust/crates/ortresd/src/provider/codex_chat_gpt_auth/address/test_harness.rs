//! `makeHarnessFor` of `CodexChatGptAuth.test.ts`: an identity provider on the loopback address, a
//! clock the test moves, and a browser that follows the redirect to the loopback listener.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

use futures::StreamExt as _;
use ortres_provider::provider_core::server_provider_auth_flow::ProviderAuthStartOptions;
use ortres_provider::provider_core::server_snapshot_probe::Sleep;
use p256::ecdsa::signature::Signer as _;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::{Notify, watch};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::pem::PemObject as _;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

use super::*;
use crate::auth_mtls_pki::sign_x509_certificate::{SignX509CertificateInput, generate_ec_key_pair};
use crate::auth_mtls_pki::x509_certificate::{PrivateKey, sign_with_key, tls_provider};
use crate::environment::server_environment::make_identity;
use crate::provider::provider_credential_store;

pub(crate) const ORIGIN: &str = "https://identity.test";
pub(crate) const INSTANCE: &str = "managed-codex-test";
const ALL_SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";

/// Fails a test that would otherwise wait forever.
pub(crate) async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), future)
        .await
        .expect("the test waited too long")
}

/// `TestClock`. Pauses of a second or less pass at once; longer sleeps are timeouts, which end
/// only when a test moves the clock.
pub(crate) struct TestClock {
    now: watch::Sender<i64>,
    pub pauses: Mutex<Vec<Duration>>,
}

impl TestClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            now: watch::channel(0).0,
            pauses: Mutex::default(),
        })
    }

    pub fn now_ms(&self) -> i64 {
        *self.now.borrow()
    }

    pub fn adjust(&self, by_ms: i64) {
        self.now.send_modify(|now| *now += by_ms);
    }

    fn sleep(self: &Arc<Self>) -> Sleep {
        let clock = Arc::clone(self);
        Arc::new(move |duration| {
            if duration <= Duration::from_secs(1) {
                lock(&clock.pauses).push(duration);
                return std::future::ready(()).boxed();
            }
            let deadline = clock.now_ms() + i64::try_from(duration.as_millis()).unwrap();
            let mut now = clock.now.subscribe();
            async move {
                if now.wait_for(|now| *now >= deadline).await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
            .boxed()
        })
    }
}

/// The state directory of one environment, which outlives a restart of the server.
pub(crate) struct Storage {
    _directory: tempfile::TempDir,
    pub secrets: Arc<ServerSecretStore>,
    pub environment: ServerEnvironmentIdentity,
}

impl Storage {
    pub async fn new() -> Arc<Self> {
        Self::of(&uuid::Uuid::new_v4().to_string()).await
    }

    pub async fn of(environment_id: &str) -> Arc<Self> {
        let directory = tempfile::tempdir().unwrap();
        let path = |name: &str| directory.path().join(name).to_str().unwrap().to_owned();
        std::fs::write(path("environment-id"), environment_id).unwrap();
        let environment =
            make_identity(directory.path(), &directory.path().join("environment-id")).unwrap();
        assert_eq!(environment.get_environment_id(), environment_id);
        Arc::new(Self {
            secrets: Arc::new(ServerSecretStore::open(path("secrets")).unwrap()),
            environment,
            _directory: directory,
        })
    }

    fn files(&self) -> Vec<PathBuf> {
        let entries = std::fs::read_dir(self.secrets.directory()).unwrap();
        let paths = entries.map(|entry| entry.unwrap().path());
        let is_secret = |path: &PathBuf| path.extension().is_some_and(|name| name == "bin");
        let mut files: Vec<PathBuf> = paths.filter(is_secret).collect();
        files.sort();
        files
    }

    fn values(&self) -> Vec<Value> {
        let read = |path: &PathBuf| serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        self.files().iter().map(read).collect()
    }

    pub fn len(&self) -> usize {
        self.files().len()
    }

    /// Rewrites every saved value that `change` answers for.
    pub fn rewrite(&self, change: impl Fn(&Value) -> Option<Value>) {
        for (path, value) in self.files().iter().zip(self.values()) {
            if let Some(changed) = change(&value) {
                std::fs::write(path, changed.to_string()).unwrap();
            }
        }
    }

    /// Refuses writes until the answer is dropped.
    #[cfg(unix)]
    pub fn refuse_writes(&self) -> impl Drop + use<> {
        struct Refused(PathBuf);
        impl Refused {
            fn set_mode(&self, mode: u32) {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::Permissions::from_mode(mode);
                std::fs::set_permissions(&self.0, mode).unwrap();
            }
        }
        impl Drop for Refused {
            fn drop(&mut self) {
                self.set_mode(0o700);
            }
        }
        let refused = Refused(self.secrets.directory().to_owned());
        refused.set_mode(0o500);
        refused
    }
}

/// The TS harness signs with RSA. No crate here can make an RSA key, so these tokens are ES256;
/// `id_token.rs` checks an RS256 token made by Node.
#[derive(Clone)]
pub(crate) struct SigningKey {
    kid: &'static str,
    key: p256::ecdsa::SigningKey,
}

impl SigningKey {
    pub fn new(kid: &'static str, scalar: u8) -> Self {
        Self {
            kid,
            key: p256::ecdsa::SigningKey::from_slice(&[scalar; 32]).unwrap(),
        }
    }

    pub fn public_jwk(&self) -> Value {
        let point = self.key.verifying_key().to_encoded_point(false);
        json!({
            "kty": "EC",
            "crv": "P-256",
            "x": base64_url_encode(point.x().unwrap()),
            "y": base64_url_encode(point.y().unwrap()),
            "kid": self.kid,
            "alg": "ES256",
            "use": "sig",
        })
    }

    pub fn sign_as(&self, header: &Value, claims: &Value) -> String {
        let encode = |value: &Value| base64_url_encode(value.to_string());
        let input = format!("{}.{}", encode(header), encode(claims));
        let signature: p256::ecdsa::Signature = self.key.sign(input.as_bytes());
        format!("{input}.{}", base64_url_encode(signature.to_bytes()))
    }
}

/// `URLSearchParams`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Form(pub Vec<(String, String)>);

impl Form {
    pub fn parse(body: &str) -> Self {
        let url = Url::parse(&format!("http://form.test/?{body}")).unwrap();
        Self(url.query_pairs().into_owned().collect())
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        let found = self.0.iter().find(|(key, _)| key == name);
        found.map(|(_, value)| value.as_str())
    }
}

pub(crate) fn param(url: &Url, name: &str) -> Option<String> {
    Form(url.query_pairs().into_owned().collect())
        .get(name)
        .map(str::to_owned)
}

/// Holds the answers to token requests until the test releases them.
#[derive(Clone, Default)]
pub(crate) struct Pause {
    pub entered: Arc<Notify>,
    pub release: Arc<Notify>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IdentityFailure {
    Issuer,
    Audience,
    Signature,
}

/// What the TS harness keeps in `let` variables and changes through its setters.
pub(crate) struct OpenAi {
    pub signing_key: SigningKey,
    pub jwks_requests: usize,
    /// What `/jwks` answers instead of the signing key.
    pub published_keys: Option<Value>,
    pub jwks_pause: Option<Pause>,
    pub authorize: Option<Url>,
    pub refreshes: usize,
    /// The refresh tokens that still work, once a test counts them: each is taken once.
    pub live: Option<HashSet<String>>,
    pub refused: Vec<String>,
    pub revoked: bool,
    pub refresh_error: Option<String>,
    pub revocation_statuses: Vec<u16>,
    pub code_error: Option<String>,
    pub revocations: Vec<Form>,
    pub transient: bool,
    pub invalid_nonce: bool,
    pub identity_failure: Option<IdentityFailure>,
    pub subject: String,
    pub email: String,
    pub grant_scope: String,
    pub token_type: String,
    pub exchanges: Vec<Form>,
    pub pause: Option<Pause>,
}

pub(crate) struct HttpRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

pub(crate) struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

pub(crate) fn json_response(status: u16, body: &Value) -> HttpResponse {
    HttpResponse {
        status,
        body: body.to_string().into_bytes(),
    }
}

type Answer = Arc<dyn Fn(HttpRequest) -> BoxFuture<'static, HttpResponse> + Send + Sync>;

/// A certificate for the hosts that tests stand in for, made once for each test run.
fn certificate() -> &'static (String, Arc<ServerConfig>) {
    static CERTIFICATE: OnceLock<(String, Arc<ServerConfig>)> = OnceLock::new();
    CERTIFICATE.get_or_init(|| {
        let (_, spki, key) = generate_ec_key_pair().unwrap();
        let signed = sign_with_key(
            &SignX509CertificateInput {
                subject_common_name: "Ortres tests",
                issuer_common_name: "Ortres tests",
                subject_spki_der: &spki,
                issuer_public_key_spki_der: &spki,
                not_before: "2026-01-01T00:00:00Z".parse().unwrap(),
                not_after: "2099-01-01T00:00:00Z".parse().unwrap(),
                is_ca: false,
                extended_key_usages: None,
                sans: Some(&["identity.test", "auth.openai.com"]),
            },
            &PrivateKey::from_pem(&key).unwrap(),
        );
        let certificate = signed.unwrap().pem;
        let config = ServerConfig::builder_with_provider(Arc::new(tls_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_slice(certificate.as_bytes()).unwrap()],
                PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
            );
        (certificate, Arc::new(config.unwrap()))
    })
}

/// The request line, the headers and the body; `None` when the client closed the connection.
async fn read_http(
    stream: &mut (impl AsyncRead + Unpin),
) -> Option<(String, Vec<(String, String)>, String)> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(stream.read_u8().await.ok()?);
    }
    let head = String::from_utf8(head).unwrap();
    let mut lines = head.lines().filter(|line| !line.is_empty());
    let request = lines.next().unwrap().to_owned();
    let headers: Vec<(String, String)> = lines
        .map(|line| line.split_once(": ").unwrap())
        .map(|(name, value)| (name.to_ascii_lowercase(), value.to_owned()))
        .collect();
    let length = headers.iter().find(|(name, _)| name == "content-length");
    let mut body = vec![0; length.map_or(0, |(_, length)| length.parse().unwrap())];
    stream.read_exact(&mut body).await.ok()?;
    Some((request, headers, String::from_utf8(body).unwrap()))
}

/// The proxy's side of one connection: it ends the TLS here, whatever host the client asked for.
async fn serve(mut stream: TcpStream, answer: Answer) -> Option<()> {
    let (connect, _, _) = read_http(&mut stream).await?;
    let host = connect
        .strip_prefix("CONNECT ")
        .and_then(|target| target.strip_suffix(":443 HTTP/1.1"))
        .expect("only https goes out");
    stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.ok()?;
    let tls = TlsAcceptor::from(Arc::clone(&certificate().1));
    let mut stream = tls.accept(stream).await.ok()?;
    while let Some((request, headers, body)) = read_http(&mut stream).await {
        let target = request.split(' ').nth(1).unwrap();
        let url = format!("https://{host}{target}");
        let response = answer(HttpRequest { url, headers, body }).await;
        respond(&mut stream, &response).await?;
    }
    Some(())
}

async fn respond(stream: &mut (impl AsyncWrite + Unpin), response: &HttpResponse) -> Option<()> {
    let (status, length) = (response.status, response.body.len());
    let head = format!("HTTP/1.1 {status} Answer\r\ncontent-length: {length}\r\n\r\n");
    stream.write_all(head.as_bytes()).await.ok()?;
    stream.write_all(&response.body).await.ok()?;
    stream.flush().await.ok()
}

/// `HttpClient.make`: a client whose every connection ends at `answer`, so nothing it asks for
/// leaves this process.
pub(crate) fn http_client<Answered: Future<Output = HttpResponse> + Send + 'static>(
    answer: impl Fn(HttpRequest) -> Answered + Send + Sync + 'static,
) -> reqwest::Client {
    let answer: Answer = Arc::new(move |request| answer(request).boxed());
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream, Arc::clone(&answer)));
        }
    });
    let root = reqwest::Certificate::from_pem(certificate().0.as_bytes()).unwrap();
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy).unwrap())
        .tls_built_in_root_certs(false)
        .add_root_certificate(root)
        .build()
        .unwrap()
}

impl OpenAi {
    fn new() -> Self {
        Self {
            signing_key: SigningKey::new("test", 1),
            jwks_requests: 0,
            published_keys: None,
            jwks_pause: None,
            authorize: None,
            refreshes: 0,
            live: None,
            refused: Vec::new(),
            revoked: false,
            refresh_error: None,
            revocation_statuses: Vec::new(),
            code_error: None,
            revocations: Vec::new(),
            transient: false,
            invalid_nonce: false,
            identity_failure: None,
            subject: "user-test".to_owned(),
            email: "hidden@example.test".to_owned(),
            grant_scope: ALL_SCOPES.to_owned(),
            token_type: "Bearer".to_owned(),
            exchanges: Vec::new(),
            pause: None,
        }
    }

    fn token(&mut self, body: &Form) -> HttpResponse {
        if body.get("grant_type") == Some("refresh_token") {
            let token = body.get("refresh_token").unwrap();
            if self.live.as_mut().is_some_and(|live| !live.remove(token)) {
                self.refused.push(token.to_owned());
                return json_response(400, &json!({ "error": "refresh_token_reused" }));
            }
            self.refreshes += 1;
            if self.transient {
                return json_response(503, &json!({ "error": "temporarily_unavailable" }));
            }
            if self.revoked || self.refresh_error.is_some() {
                let error = self.refresh_error.as_deref().unwrap_or("invalid_grant");
                return json_response(400, &json!({ "error": error }));
            }
            let refreshes = self.refreshes;
            if let Some(live) = &mut self.live {
                live.insert(format!("refresh-{refreshes}"));
            }
            return json_response(
                200,
                &json!({
                    "access_token": format!("access-{refreshes}"),
                    "refresh_token": format!("refresh-{refreshes}"),
                    "token_type": self.token_type,
                    "expires_in": 3600,
                    "scope": self.grant_scope,
                }),
            );
        }
        if let Some(error) = &self.code_error {
            return json_response(400, &json!({ "error": error }));
        }
        let Some(authorize) = &self.authorize else {
            return json_response(400, &json!({}));
        };
        assert_same_callback(
            body.get("redirect_uri").unwrap(),
            &param(authorize, "redirect_uri").unwrap(),
        );
        assert_eq!(
            base64_url_encode(Sha256::digest(body.get("code_verifier").unwrap())),
            param(authorize, "code_challenge").unwrap(),
        );
        let failure = self.identity_failure;
        let nonce = param(authorize, "nonce").unwrap();
        let claims = json!({
            "nonce": if self.invalid_nonce { "incorrect" } else { &nonce },
            "email": self.email,
            "iss": if failure == Some(IdentityFailure::Issuer) {
                "https://untrusted-issuer.test"
            } else {
                ORIGIN
            },
            "aud": if failure == Some(IdentityFailure::Audience) {
                "oaiapp_untrusted_audience"
            } else {
                body.get("client_id").unwrap()
            },
            "sub": self.subject,
            "exp": 4_102_444_800_i64,
        });
        let signer = if failure == Some(IdentityFailure::Signature) {
            SigningKey::new("untrusted", 3)
        } else {
            self.signing_key.clone()
        };
        let header = json!({ "alg": "ES256", "kid": self.signing_key.kid });
        json_response(
            200,
            &json!({
                "access_token": "initial-access",
                "refresh_token": "initial-refresh",
                "id_token": signer.sign_as(&header, &claims),
                "token_type": self.token_type,
                "expires_in": 3600,
                "scope": self.grant_scope,
            }),
        )
    }
}

async fn identity_provider(openai: Arc<Mutex<OpenAi>>, request: HttpRequest) -> HttpResponse {
    let form = Form::parse(&request.body);
    match request.url.strip_prefix(ORIGIN).unwrap() {
        "/discovery" => json_response(
            200,
            &json!({
                "issuer": ORIGIN,
                "authorization_endpoint": format!("{ORIGIN}/authorize"),
                "token_endpoint": format!("{ORIGIN}/token"),
                "jwks_uri": format!("{ORIGIN}/jwks"),
                "revocation_endpoint": format!("{ORIGIN}/revoke"),
            }),
        ),
        "/jwks" => {
            let (keys, pause) = {
                let mut openai = lock(&openai);
                openai.jwks_requests += 1;
                let published = openai.published_keys.clone();
                let keys = published.unwrap_or_else(|| json!([openai.signing_key.public_jwk()]));
                (keys, openai.jwks_pause.clone())
            };
            if let Some(pause) = pause {
                pause.entered.notify_one();
                pause.release.notified().await;
            }
            json_response(200, &json!({ "keys": keys }))
        }
        "/revoke" => {
            let mut openai = lock(&openai);
            openai.revocations.push(form);
            let statuses = &mut openai.revocation_statuses;
            let status = match statuses.as_slice() {
                [] => 200,
                [status] => *status,
                [..] => statuses.remove(0),
            };
            HttpResponse {
                status,
                body: Vec::new(),
            }
        }
        "/token" => {
            let header = |name: &str| {
                let found = request.headers.iter().find(|(key, _)| key == name);
                found.map(|(_, value)| value.as_str())
            };
            assert_eq!(
                header("content-type"),
                Some("application/x-www-form-urlencoded")
            );
            assert_eq!(header("authorization"), None);
            assert_eq!(form.get("client_secret"), None);
            assert_eq!(form.get("resource"), Some(format!("{ORIGIN}/v1").as_str()));
            let (answer, pause) = {
                let mut openai = lock(&openai);
                openai.exchanges.push(form.clone());
                (openai.token(&form), openai.pause.clone())
            };
            // The provider has spent the token by now; only its answer is held back.
            if let Some(pause) = pause {
                pause.entered.notify_one();
                pause.release.notified().await;
            }
            answer
        }
        _ => json_response(404, &json!({})),
    }
}

pub(crate) fn assert_same_callback(actual: &str, expected: &str) {
    let (actual, expected) = (Url::parse(actual).unwrap(), Url::parse(expected).unwrap());
    assert_eq!(actual.scheme(), expected.scheme());
    assert_eq!(actual.host_str(), expected.host_str());
    assert_eq!(actual.path(), expected.path());
}

pub(crate) struct BrowserResponse {
    pub status: u16,
    headers: Vec<(String, String)>,
    pub body: String,
}

impl BrowserResponse {
    pub fn header(&self, name: &str) -> &str {
        let found = self.headers.iter().find(|(key, _)| key == name);
        &found.expect("the header").1
    }
}

/// `fetch(url)` to the loopback listener.
pub(crate) async fn fetch(url: &Url) -> std::io::Result<BrowserResponse> {
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    send(
        url,
        &format!("GET {target} HTTP/1.1\r\nhost: callback\r\n\r\n"),
    )
    .await
}

pub(crate) async fn send(url: &Url, request: &str) -> std::io::Result<BrowserResponse> {
    let mut stream = TcpStream::connect(("127.0.0.1", url.port().unwrap())).await?;
    stream.write_all(request.as_bytes()).await?;
    let mut text = String::new();
    within(stream.read_to_string(&mut text)).await?;
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or(std::io::ErrorKind::UnexpectedEof)?;
    let mut lines = head.lines();
    let status = lines.next().unwrap().split(' ').nth(1).unwrap();
    let headers = lines.map(|line| line.split_once(": ").unwrap());
    Ok(BrowserResponse {
        status: status.parse().unwrap(),
        headers: headers
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
        body: body.to_owned(),
    })
}

/// The first state of `auth` in this phase.
pub(crate) async fn phase_of(auth: &ChatGptAuth, phase: &str) -> ProviderAuthState {
    let mut states = auth.controller.subscribe("owner").boxed();
    let found = async {
        loop {
            let state = states.next().await.expect("the sign-in goes on");
            if state.phase == phase {
                return state;
            }
        }
    };
    within(found).await
}

/// The test's own copy of the sign-in, with everything it can change and look at.
pub(crate) struct Harness {
    pub auth: ChatGptAuth,
    pub openai: Arc<Mutex<OpenAi>>,
    pub clock: Arc<TestClock>,
    pub storage: Arc<Storage>,
    pub services: CodexChatGptAuthServices,
    instance_id: String,
    pub return_url: String,
    pub callback_client_id: Option<String>,
    pub mismatched_state: bool,
    pub authorization_requests: Vec<Url>,
    pub callback_responses: Vec<BrowserResponse>,
    scope: Scoped,
}

pub(crate) struct RemoteSignIn {
    pub waiting: ProviderAuthState,
    pub flow_id: String,
    pub callback_url: String,
}

impl Harness {
    pub async fn make() -> Self {
        Self::make_for(INSTANCE, &Storage::new().await).await
    }

    pub async fn make_for(instance_id: &str, storage: &Arc<Storage>) -> Self {
        let openai = Arc::new(Mutex::new(OpenAi::new()));
        let clock = TestClock::new();
        let now = Arc::clone(&clock);
        let services = CodexChatGptAuthServices {
            client: ChatGptAuthClient {
                http: http_client({
                    let openai = Arc::clone(&openai);
                    move |request| identity_provider(Arc::clone(&openai), request)
                }),
                now_ms: Arc::new(move || now.now_ms()),
                sleep: clock.sleep(),
            },
            secrets: Arc::clone(&storage.secrets),
            environment: storage.environment.clone(),
        };
        let scope = Scoped::make();
        let options = Self::options(instance_id);
        let auth = make_codex_chat_gpt_auth(options, services.clone(), &scope.0).await;
        Self {
            auth: auth.ok().unwrap(),
            openai,
            clock,
            storage: Arc::clone(storage),
            services,
            instance_id: instance_id.to_owned(),
            return_url: "http://localhost:7001/welcome".to_owned(),
            callback_client_id: None,
            mismatched_state: false,
            authorization_requests: Vec::new(),
            callback_responses: Vec::new(),
            scope,
        }
    }

    fn options(instance_id: &str) -> CodexChatGptAuthOptions {
        CodexChatGptAuthOptions {
            instance_id: instance_id.to_owned(),
            discovery_url: Some(format!("{ORIGIN}/discovery")),
            resource: Some(format!("{ORIGIN}/v1")),
            default_return_url: None,
            reconnect_profile: None,
            expected_profile_key: None,
        }
    }

    /// `recreateAuth`, or `bindProfile` with a profile key.
    pub async fn recreate_auth(&self, expected_profile_key: Option<String>) -> ChatGptAuth {
        let options = CodexChatGptAuthOptions {
            expected_profile_key,
            ..Self::options(&self.instance_id)
        };
        let auth = make_codex_chat_gpt_auth(options, self.services.clone(), &self.scope.0).await;
        auth.ok().unwrap()
    }

    /// `destination`: another environment that uses the same identity provider.
    pub async fn destination(&self) -> (ChatGptAuth, Arc<Storage>) {
        let storage = Storage::new().await;
        let services = CodexChatGptAuthServices {
            secrets: Arc::clone(&storage.secrets),
            ..self.services.clone()
        };
        let options = Self::options(&self.instance_id);
        let auth = make_codex_chat_gpt_auth(options, services, &self.scope.0).await;
        (auth.ok().unwrap(), storage)
    }

    pub fn openai(&self) -> MutexGuard<'_, OpenAi> {
        lock(&self.openai)
    }

    pub fn set_identity(&self, subject: &str, email: &str) {
        let mut openai = self.openai();
        openai.subject = subject.to_owned();
        openai.email = email.to_owned();
    }

    pub fn set_callback_client_id(&mut self, client_id: &str) {
        self.callback_client_id = Some(client_id.to_owned());
    }

    pub fn decline_sharing(&self) {
        self.openai().grant_scope = "openid profile email".to_owned();
    }

    pub async fn phase(&self, phase: &str) -> ProviderAuthState {
        phase_of(&self.auth, phase).await
    }

    pub fn prepare_callback(&mut self, waiting: &ProviderAuthState) -> Url {
        let authorize = Url::parse(waiting.authorization_url.as_deref().unwrap()).unwrap();
        let state = param(&authorize, "state").unwrap();
        let mut query = vec![
            ("code", "authorization-code"),
            (
                "state",
                if self.mismatched_state {
                    "unmatched-state"
                } else {
                    &state
                },
            ),
        ];
        if let Some(client_id) = &self.callback_client_id {
            query.push(("client_id", client_id));
        } else if param(&authorize, "client_id").as_deref() == Some("dynamic_agent_client") {
            query.push(("client_id", "oaiapp_test"));
        }
        let redirect_uri = param(&authorize, "redirect_uri").unwrap();
        let callback = Url::parse_with_params(&redirect_uri, query).unwrap();
        self.openai().authorize = Some(authorize.clone());
        self.authorization_requests.push(authorize);
        callback
    }

    async fn start(
        &self,
        method_id: Option<&str>,
        callback_mode: Option<&str>,
    ) -> ProviderAuthState {
        let options = ProviderAuthStartOptions {
            stop_sessions: None,
            method_id: method_id.map(str::to_owned),
            return_url: Some(self.return_url.clone()),
            callback_mode: callback_mode.map(str::to_owned),
        };
        self.auth.controller.start("owner", options).await.unwrap();
        self.phase("waiting").await
    }

    pub async fn start_remote(&mut self, method_id: Option<&str>) -> RemoteSignIn {
        let waiting = self.start(method_id, Some("client")).await;
        RemoteSignIn {
            flow_id: waiting.flow_id.clone().unwrap(),
            callback_url: self.prepare_callback(&waiting).into(),
            waiting,
        }
    }

    /// Starts a sign-in on this machine and answers where the browser returns to.
    pub async fn start_local(&mut self, method_id: Option<&str>) -> Url {
        let waiting = self.start(method_id, None).await;
        self.prepare_callback(&waiting)
    }

    pub async fn sign_in_with(&mut self, method_id: Option<&str>) {
        let callback = self.start_local(method_id).await;
        let response = fetch(&callback).await.unwrap();
        self.callback_responses.push(response);
    }

    pub async fn sign_in(&mut self) {
        self.sign_in_with(None).await;
    }

    pub async fn change_account(&mut self) {
        self.sign_in_with(Some("chatgpt-change-account")).await;
    }

    pub async fn reconnect_profile(&mut self, client_id: &str) {
        self.sign_in_with(Some(&format!("chatgpt-profile:{client_id}")))
            .await;
    }

    /// Signs in and waits until the sign-in has ended well.
    pub async fn signed_in(&mut self) {
        self.sign_in().await;
        self.phase("succeeded").await;
    }

    pub async fn log_out(&self) -> ProviderAuthState {
        let stop_sessions = std::future::ready(Ok(())).boxed();
        within(self.auth.controller.logout(stop_sessions))
            .await
            .unwrap()
    }

    pub fn read(&self) -> Option<CodexChatGptCredentials> {
        let reading = self.auth.read();
        let read = reading.now_or_never().expect("reading does not wait");
        read.unwrap()
    }

    /// Makes the saved access token old enough to renew.
    pub fn seed_expired(&self) {
        let record = CodexChatGptCredentials {
            expires_at: 0.0,
            ..self.read().unwrap()
        };
        let secrets = self.services.secrets.as_ref();
        provider_credential_store::make(secrets, "codex-chatgpt", &self.instance_id)
            .set(&serde_json::to_vec(&record).unwrap())
            .unwrap();
    }

    pub fn stored_records(&self) -> Vec<Value> {
        let records = self.storage.values().into_iter();
        records
            .flat_map(
                |record| match record.get("sessions").and_then(Value::as_array) {
                    Some(sessions) => sessions.clone(),
                    None => vec![record],
                },
            )
            .collect()
    }

    /// The stored record that lists the registered accounts.
    pub fn stored_profiles(&self) -> Vec<Value> {
        let records = self.stored_records();
        let found = records.iter().find_map(|record| record.get("profiles"));
        found.unwrap().as_array().unwrap().clone()
    }

    pub fn authorized(&self, request: usize, name: &str) -> Option<String> {
        param(&self.authorization_requests[request], name)
    }

    pub fn exchanged(&self, exchange: usize, name: &str) -> Option<String> {
        self.openai().exchanges[exchange]
            .get(name)
            .map(str::to_owned)
    }
}
