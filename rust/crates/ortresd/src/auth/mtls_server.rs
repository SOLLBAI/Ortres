#![allow(dead_code)]

//! Port of `apps/server/src/auth/MtlsServer.ts`: local TLS 1.3 mutual-TLS (mTLS) HTTPS server and
//! client helpers.
//!
//! [`MtlsHttpsServer::serve`] is the listener: rustls demands a client certificate from the CA
//! during the handshake, and the peer is checked for revocation after the handshake and again
//! before every request or upgrade.

use std::convert::Infallible;
use std::fmt;
use std::future::IntoFuture;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::extract::connect_info::{ConnectInfo, Connected};
use axum::extract::{Extension, Request};
use axum::http::{HeaderValue, StatusCode};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use axum::serve::{IncomingStream, Listener};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::server::{NoServerSessionStorage, WebPkiClientVerifier};
use tokio_rustls::rustls::{RootCertStore, ServerConfig, version};
use tokio_rustls::server::TlsStream;

use crate::auth_mtls_pki::MtlsPkiError;
use crate::auth_mtls_pki::ensure_local_mtls_pki::{EnsureLocalMtlsPkiHost, ensure_for_server};
use crate::auth_mtls_pki::issue_mtls_client_certificate::{
    EnsureMaterialsFn, GenerateKeyPairFn, is_mtls_client_revoked,
    issue_ephemeral_local_cli_client_cert,
};
use crate::auth_mtls_pki::sign_x509_certificate::generate_ec_key_pair;
use crate::auth_mtls_pki::x509_certificate::{PrivateKey, X509Certificate, tls_provider};
use crate::proxy::Peer;
use crate::sidecar::Listen;

/// Node's `handshakeTimeout`: a client that never finishes is dropped after this long.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MtlsServerOptionsInput {
    pub enabled: bool,
    pub mtls_dir: String,
    pub host: Option<String>,
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
    pub ca_path: Option<String>,
}

/// `NodeHttps.ServerOptions`. `key` is a private key, so there is no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpsServerOptions {
    pub cert: String,
    pub key: String,
    pub ca: String,
    pub min_version: &'static str,
    pub request_cert: bool,
    pub reject_unauthorized: bool,
}

impl HttpsServerOptions {
    fn mutual_tls(cert: String, key: String, ca: String) -> Self {
        Self {
            cert,
            key,
            ca,
            min_version: "TLSv1.3",
            request_cert: true,
            reject_unauthorized: true,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedMtlsServerConfig {
    pub https_options: HttpsServerOptions,
    pub ca_fingerprint256: String,
    pub server_fingerprint256: String,
    pub mtls_dir: String,
    pub is_managed_pki: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MtlsConfigError {
    pub detail: String,
    pub cause: Option<String>,
}

impl fmt::Display for MtlsConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Invalid mTLS configuration: {}", self.detail)
    }
}

impl std::error::Error for MtlsConfigError {}

/// What `resolve_mtls_server_config` fails with.
#[derive(Debug, Clone, PartialEq)]
pub enum ResolveMtlsServerConfigError {
    Config(MtlsConfigError),
    Pki(MtlsPkiError),
}

impl fmt::Display for ResolveMtlsServerConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => error.fmt(f),
            Self::Pki(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ResolveMtlsServerConfigError {}

pub fn is_mtls_enabled(
    mtls_enabled: Option<bool>,
    tls_cert_path: Option<&str>,
    tls_key_path: Option<&str>,
    tls_ca_path: Option<&str>,
) -> bool {
    mtls_enabled == Some(true)
        || tls_cert_path.is_some()
        || tls_key_path.is_some()
        || tls_ca_path.is_some()
}

fn custom_config(
    mtls_dir: &str,
    (cert_path, key_path, ca_path): (&str, &str, &str),
) -> Result<ResolvedMtlsServerConfig, String> {
    let read = |path: &str| std::fs::read_to_string(path).map_err(|error| error.to_string());
    let cert_pem = read(cert_path)?;
    let key_pem = read(key_path)?;
    let ca_pem = read(ca_path)?;
    let server_x509 = X509Certificate::from_pem(&cert_pem)?;
    let ca_x509 = X509Certificate::from_pem(&ca_pem)?;
    if PrivateKey::from_pem(&key_pem)?.public_key_spki()? != server_x509.public_key_spki {
        return Err("--tls-key does not match the public key in --tls-cert.".to_string());
    }
    Ok(ResolvedMtlsServerConfig {
        https_options: HttpsServerOptions::mutual_tls(cert_pem, key_pem, ca_pem),
        ca_fingerprint256: ca_x509.fingerprint256,
        server_fingerprint256: server_x509.fingerprint256,
        mtls_dir: mtls_dir.to_string(),
        is_managed_pki: false,
    })
}

/// `ensure_local_mtls_pki` is `ensureLocalMtlsPki`; its second argument is the extra SAN. The live one is
/// `ensure_local_mtls_pki::ensure_for_server`.
pub async fn resolve_mtls_server_config(
    input: &MtlsServerOptionsInput,
    ensure_local_mtls_pki: &EnsureMaterialsFn,
) -> Result<ResolvedMtlsServerConfig, ResolveMtlsServerConfigError> {
    let has_custom_any =
        input.cert_path.is_some() || input.key_path.is_some() || input.ca_path.is_some();
    if has_custom_any {
        let given = |path: &Option<String>| path.clone().filter(|path| !path.is_empty());
        let (Some(cert_path), Some(key_path), Some(ca_path)) = (
            given(&input.cert_path),
            given(&input.key_path),
            given(&input.ca_path),
        ) else {
            return Err(ResolveMtlsServerConfigError::Config(MtlsConfigError {
                detail: "Custom mTLS requires all three of --tls-cert, --tls-key, and --tls-ca (or use --mtls for automatic local PKI).".to_string(),
                cause: None,
            }));
        };
        return custom_config(&input.mtls_dir, (&cert_path, &key_path, &ca_path)).map_err(
            |cause| {
                ResolveMtlsServerConfigError::Config(MtlsConfigError {
                    detail: "Failed to read, parse, or match --tls-cert, --tls-key, and --tls-ca."
                        .to_string(),
                    cause: Some(cause),
                })
            },
        );
    }

    let host = input.host.clone().filter(|host| !host.is_empty());
    let materials = ensure_local_mtls_pki(input.mtls_dir.clone(), host)
        .await
        .map_err(ResolveMtlsServerConfigError::Pki)?;
    Ok(ResolvedMtlsServerConfig {
        https_options: HttpsServerOptions::mutual_tls(
            materials.server_cert_pem,
            materials.server_key_pem,
            materials.ca_cert_pem,
        ),
        ca_fingerprint256: materials.ca_fingerprint256,
        server_fingerprint256: materials.server_fingerprint256,
        mtls_dir: input.mtls_dir.clone(),
        is_managed_pki: true,
    })
}

/// The mTLS settings of the public listener, `None` when it has none.
pub async fn for_listen(
    listen: &Listen,
) -> Result<Option<ResolvedMtlsServerConfig>, ResolveMtlsServerConfigError> {
    if !listen.mtls {
        return Ok(None);
    }
    let files = listen.tls.clone().unwrap_or_default();
    let input = MtlsServerOptionsInput {
        enabled: true,
        mtls_dir: listen.mtls_dir.clone(),
        host: listen.host.clone(),
        cert_path: files.cert_path,
        key_path: files.key_path,
        ca_path: files.ca_path,
    };
    // Node has just ensured the certificate for this machine's names. Reading them again, in
    // another way, could replace the one whose fingerprint Node logged.
    let host = EnsureLocalMtlsPkiHost {
        hostname: Arc::new(String::new),
        network_interfaces: Arc::new(Vec::new),
        ..EnsureLocalMtlsPkiHost::live()
    };
    resolve_mtls_server_config(&input, &ensure_for_server(host))
        .await
        .map(Some)
}

/// [`MtlsHttpsServer::serve`] for a public listener, naming refused clients in the log as Node does.
pub fn serve_public<L: Listener<Addr = SocketAddr>>(
    resolved: ResolvedMtlsServerConfig,
    listener: L,
    app: Router,
) -> Result<impl Future<Output = io::Result<()>> + Send + 'static, String> {
    let on_revoked_client: OnRevokedClient = Box::new(|peer: &PeerCertificate| {
        tracing::warn!(
            serial_number = peer.serial_number.as_deref().unwrap_or_default(),
            fingerprint256 = peer.fingerprint256.as_deref().unwrap_or_default(),
            "Rejected revoked mTLS client certificate"
        );
    });
    create_mtls_https_server(resolved, Some(on_revoked_client)).serve(listener, app)
}

/// `tlsSocket.getPeerCertificate(false)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerCertificate {
    pub serial_number: Option<String>,
    pub fingerprint256: Option<String>,
}

pub type OnRevokedClient = Box<dyn Fn(&PeerCertificate) + Send + Sync>;

/// A TLS 1.3 mutual-TLS HTTPS server's options and peer check.
pub struct MtlsHttpsServer {
    resolved: ResolvedMtlsServerConfig,
    on_revoked_client: Option<OnRevokedClient>,
}

pub fn create_mtls_https_server(
    resolved: ResolvedMtlsServerConfig,
    on_revoked_client: Option<OnRevokedClient>,
) -> MtlsHttpsServer {
    MtlsHttpsServer {
        resolved,
        on_revoked_client,
    }
}

impl MtlsHttpsServer {
    pub fn https_options(&self) -> &HttpsServerOptions {
        &self.resolved.https_options
    }

    /// Whether the connection must be destroyed without serving it. Run it after the handshake and
    /// again before every request or upgrade reaches a handler, so a revoked client on an
    /// already-open keep-alive socket can never trigger side effects.
    #[must_use]
    pub fn reject_if_revoked(&self, authorized: bool, peer: Option<&PeerCertificate>) -> bool {
        if !authorized {
            return true;
        }
        let Some(peer) = peer else { return true };
        let fingerprint = peer
            .fingerprint256
            .as_deref()
            .filter(|fingerprint| !fingerprint.is_empty());
        if fingerprint.is_none() {
            return true;
        }
        if self.resolved.is_managed_pki
            && is_mtls_client_revoked(
                &self.resolved.mtls_dir,
                peer.serial_number.as_deref(),
                fingerprint,
            )
        {
            if let Some(on_revoked_client) = &self.on_revoked_client {
                on_revoked_client(peer);
            }
            return true;
        }
        false
    }
}

impl MtlsHttpsServer {
    /// The TLS 1.3 settings of the listener. Errors never quote the private key.
    fn tls_config(&self) -> Result<ServerConfig, String> {
        let options = self.https_options();
        if !options.request_cert || !options.reject_unauthorized || options.min_version != "TLSv1.3"
        {
            return Err("mTLS must require a client certificate over TLS 1.3.".to_string());
        }
        let certificates = |pem: &str| {
            CertificateDer::pem_slice_iter(pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "The mTLS certificates are not valid PEM.".to_string())
        };
        let mut roots = RootCertStore::empty();
        for certificate in certificates(&options.ca)? {
            roots.add(certificate).map_err(|error| error.to_string())?;
        }
        let key = PrivateKeyDer::from_pem_slice(options.key.as_bytes())
            .map_err(|_| "The mTLS server key is not usable.".to_string())?;
        let provider = Arc::new(tls_provider());
        // Refuses an empty root store, and clients without a certificate.
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
                .build()
                .map_err(|error| error.to_string())?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&version::TLS13])
            .map_err(|error| error.to_string())?
            .with_client_cert_verifier(verifier)
            .with_single_cert(certificates(&options.cert)?, key)
            .map_err(|error| error.to_string())?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        // A resumed session would skip verifying the certificate again.
        config.session_storage = Arc::new(NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        Ok(config)
    }

    /// Serves `app` over mTLS on `listener`. Handlers see the client's address as
    /// `ConnectInfo<Peer>`. Fails before accepting anything when the TLS settings are unusable.
    pub fn serve<L>(
        self,
        listener: L,
        app: Router,
    ) -> Result<impl Future<Output = io::Result<()>> + Send + 'static, String>
    where
        L: Listener<Addr = SocketAddr>,
    {
        let listener = MtlsListener {
            inner: listener,
            acceptor: TlsAcceptor::from(Arc::new(self.tls_config()?)),
            server: Arc::new(self),
            handshakes: JoinSet::new(),
        };
        let app = app
            .layer(from_fn(reject_revoked_requests))
            .into_make_service_with_connect_info::<MtlsConnection>();
        Ok(axum::serve(listener, app).into_future())
    }

    /// [`Self::reject_if_revoked`] away from the async threads: it reads the registry from disk.
    async fn rejects(self: &Arc<Self>, peer: Option<PeerCertificate>) -> bool {
        let server = Arc::clone(self);
        tokio::task::spawn_blocking(move || server.reject_if_revoked(peer.is_some(), peer.as_ref()))
            .await
            .unwrap_or(true)
    }
}

/// One accepted connection: who is on it, and whether it was destroyed.
#[derive(Clone)]
struct MtlsConnection {
    server: Arc<MtlsHttpsServer>,
    address: SocketAddr,
    peer: Option<PeerCertificate>,
    destroyed: Arc<AtomicBool>,
}

impl<L: Listener<Addr = SocketAddr>> Connected<IncomingStream<'_, MtlsListener<L>>>
    for MtlsConnection
{
    fn connect_info(stream: IncomingStream<'_, MtlsListener<L>>) -> Self {
        stream.io().connection.clone()
    }
}

/// Runs before any handler, on every request of a kept-alive connection and on every upgrade.
async fn reject_revoked_requests(
    Extension(ConnectInfo(connection)): Extension<ConnectInfo<MtlsConnection>>,
    mut request: Request,
    next: Next,
) -> Result<Response, Infallible> {
    if connection.server.rejects(connection.peer).await {
        // The response never leaves: the stream refuses the write, which closes the connection.
        connection.destroyed.store(true, Ordering::Release);
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    request
        .extensions_mut()
        .insert(ConnectInfo(Peer(connection.address)));
    // As a proxy that ends TLS says it: sign-in here and Node behind this server both read the
    // URL the client used from it.
    request
        .headers_mut()
        .insert("x-forwarded-proto", HeaderValue::from_static("https"));
    Ok(next.run(request).await)
}

/// A TLS stream that `tlsSocket.destroy()` can cut.
struct MtlsStream<S> {
    tls: TlsStream<S>,
    connection: MtlsConnection,
}

impl<S> MtlsStream<S> {
    fn check_open(&self) -> io::Result<()> {
        if self.connection.destroyed.load(Ordering::Acquire) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        Ok(())
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for MtlsStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check_open()?;
        Pin::new(&mut self.tls).poll_read(context, buffer)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for MtlsStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check_open()?;
        Pin::new(&mut self.tls).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check_open()?;
        Pin::new(&mut self.tls).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check_open()?;
        Pin::new(&mut self.tls).poll_shutdown(context)
    }
}

/// Accepts connections whose handshake succeeded and whose peer is not revoked. Handshakes run
/// beside each other, so a slow one never holds up the next connection.
struct MtlsListener<L: Listener> {
    inner: L,
    acceptor: TlsAcceptor,
    server: Arc<MtlsHttpsServer>,
    handshakes: JoinSet<Option<(MtlsStream<L::Io>, SocketAddr)>>,
}

impl<L: Listener<Addr = SocketAddr>> Listener for MtlsListener<L> {
    type Io = MtlsStream<L::Io>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                (stream, address) = self.inner.accept() => {
                    let (acceptor, server) = (self.acceptor.clone(), Arc::clone(&self.server));
                    self.handshakes.spawn(handshake(acceptor, server, stream, address));
                }
                Some(finished) = self.handshakes.join_next() => {
                    if let Ok(Some(connection)) = finished {
                        return connection;
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// `None` drops the connection: the handshake failed or timed out, or the peer is revoked.
async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(
    acceptor: TlsAcceptor,
    server: Arc<MtlsHttpsServer>,
    stream: S,
    address: SocketAddr,
) -> Option<(MtlsStream<S>, SocketAddr)> {
    let tls = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream))
        .await
        .ok()?
        .ok()?;
    let peer = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(<[_]>::first)
        .and_then(|der| X509Certificate::from_der(der))
        .map(|x509| PeerCertificate {
            serial_number: Some(x509.serial_number),
            fingerprint256: Some(x509.fingerprint256),
        });
    if server.rejects(peer.clone()).await {
        return None;
    }
    let connection = MtlsConnection {
        server,
        address,
        peer,
        destroyed: Arc::default(),
    };
    Some((MtlsStream { tls, connection }, address))
}

/// `createLocalCliMtlsFetch`'s mTLS-authenticated client. Dropping it closes its connections.
/// `None` when this machine has no local PKI.
pub fn create_local_cli_mtls_fetch(mtls_dir: &str) -> Result<Option<reqwest::Client>, String> {
    let generate: GenerateKeyPairFn = Arc::new(generate_ec_key_pair);
    let Some(bundle) =
        issue_ephemeral_local_cli_client_cert(mtls_dir, &generate, jiff::Timestamp::now())?
    else {
        return Ok(None);
    };
    let build = || {
        let identity = reqwest::Identity::from_pem(
            format!("{}\n{}", bundle.cert_pem, bundle.key_pem).as_bytes(),
        )?;
        let ca = reqwest::Certificate::from_pem(bundle.ca_cert_pem.as_bytes())?;
        reqwest::Client::builder()
            .use_rustls_tls()
            // Only this machine's own CA vouches for the server.
            .tls_built_in_root_certs(false)
            .add_root_certificate(ca)
            .identity(identity)
            .min_tls_version(reqwest::tls::Version::TLS_1_3)
            .http1_only()
            // undici's Agent ignores proxy variables.
            .no_proxy()
            .build()
    };
    build()
        .map(Some)
        .map_err(|error: reqwest::Error| error.to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use axum::http::HeaderMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::TlsConnector;
    use tokio_rustls::rustls::pki_types::ServerName;
    use tokio_rustls::rustls::{ClientConfig, ProtocolVersion, SupportedProtocolVersion};

    use super::*;
    use crate::auth_mtls_pki::ensure_local_mtls_pki::ensure_for_client;
    use crate::auth_mtls_pki::issue_mtls_client_certificate::{
        IssueClientInput, IssueDeps, issue_mtls_client_certificate, revoke_mtls_client_certificate,
    };
    use crate::auth_mtls_pki::sign_x509_certificate::SignX509CertificateInput;
    use crate::auth_mtls_pki::x509_certificate::sign_with_key;
    use crate::auth_mtls_pki::{
        IssuedMtlsClientBundle, MtlsServerMaterials, OID_SERVER_AUTH, resolve_mtls_paths,
    };

    struct Key {
        spki: Vec<u8>,
        pem: String,
    }
    impl Key {
        fn new() -> Self {
            let (_, spki, pem) = generate_ec_key_pair().unwrap();
            Self { spki, pem }
        }
    }

    fn certificate(subject: &Key, issuer: &Key, is_ca: bool, usage: &str) -> String {
        sign_with_key(
            &SignX509CertificateInput {
                subject_common_name: "Ortres Local CA",
                issuer_common_name: "Ortres Local CA",
                subject_spki_der: &subject.spki,
                issuer_public_key_spki_der: &issuer.spki,
                not_before: "2026-01-01T00:00:00Z".parse().unwrap(),
                not_after: "2036-01-01T00:00:00Z".parse().unwrap(),
                is_ca,
                extended_key_usages: Some(&[usage]),
                sans: None,
            },
            &PrivateKey::from_pem(&issuer.pem).ok().unwrap(),
        )
        .unwrap()
        .pem
    }

    fn no_pki() -> EnsureMaterialsFn {
        Arc::new(|_, _| panic!("custom TLS files must not create a local PKI"))
    }

    fn write(dir: &Path, name: &str, contents: &str) -> Option<String> {
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        Some(path.to_string_lossy().into_owned())
    }

    fn resolved(mtls_dir: &str, is_managed_pki: bool) -> ResolvedMtlsServerConfig {
        ResolvedMtlsServerConfig {
            https_options: HttpsServerOptions::mutual_tls("c".into(), "k".into(), "a".into()),
            ca_fingerprint256: String::new(),
            server_fingerprint256: String::new(),
            mtls_dir: mtls_dir.to_string(),
            is_managed_pki,
        }
    }

    #[test]
    fn any_tls_path_enables_mtls() {
        assert!(is_mtls_enabled(Some(true), None, None, None));
        assert!(is_mtls_enabled(None, Some("c"), None, None));
        assert!(is_mtls_enabled(Some(false), None, Some("k"), None));
        assert!(is_mtls_enabled(None, None, None, Some("")));
        assert!(!is_mtls_enabled(Some(false), None, None, None));
    }

    // TS: "rejects partial custom TLS flag sets, mismatched cert/key pairs, and invalid SANs"
    #[tokio::test]
    async fn rejects_partial_custom_tls_flag_sets_and_mismatched_pairs() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, server, client) = (Key::new(), Key::new(), Key::new());
        let mut input = MtlsServerOptionsInput {
            enabled: true,
            mtls_dir: dir.path().to_string_lossy().into_owned(),
            cert_path: write(
                dir.path(),
                "server.pem",
                &certificate(&server, &ca, false, OID_SERVER_AUTH),
            ),
            ..MtlsServerOptionsInput::default()
        };
        let resolve = |input: MtlsServerOptionsInput| async move {
            resolve_mtls_server_config(&input, &no_pki()).await
        };
        let detail_of = |result: Result<_, ResolveMtlsServerConfigError>| match result {
            Err(ResolveMtlsServerConfigError::Config(error)) => error,
            Err(ResolveMtlsServerConfigError::Pki(error)) => panic!("{error}"),
            Ok(ResolvedMtlsServerConfig { .. }) => panic!("expected a config error"),
        };
        let partial = detail_of(resolve(input.clone()).await);
        assert!(partial.detail.starts_with("Custom mTLS requires all three"));
        assert!(
            partial
                .to_string()
                .starts_with("Invalid mTLS configuration: ")
        );

        input.ca_path = write(
            dir.path(),
            "ca.pem",
            &certificate(&ca, &ca, true, OID_SERVER_AUTH),
        );
        input.key_path = Some(String::new());
        assert_eq!(detail_of(resolve(input.clone()).await).cause, None);

        input.key_path = write(dir.path(), "client-key.pem", &client.pem);
        let mismatch = detail_of(resolve(input.clone()).await);
        assert_eq!(
            mismatch.cause.as_deref(),
            Some("--tls-key does not match the public key in --tls-cert.")
        );

        input.key_path = write(dir.path(), "bad-key.pem", "not a key");
        assert_eq!(
            detail_of(resolve(input.clone()).await).cause.as_deref(),
            Some("The file does not hold a usable private key.")
        );

        input.key_path = write(dir.path(), "server-key.pem", &server.pem);
        let config = resolve(input.clone()).await.ok().unwrap();
        assert!(!config.is_managed_pki);
        assert_eq!(config.https_options.min_version, "TLSv1.3");
        assert!(config.https_options.request_cert && config.https_options.reject_unauthorized);
        assert_eq!(config.server_fingerprint256.split(':').count(), 32);
        assert_ne!(config.server_fingerprint256, config.ca_fingerprint256);

        input.cert_path = write(dir.path(), "server.pem", "not a certificate");
        assert!(detail_of(resolve(input).await).cause.is_some());
    }

    #[tokio::test]
    async fn without_custom_files_the_local_pki_is_used() {
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let sink = Arc::clone(&seen);
        let ensure: EnsureMaterialsFn = Arc::new(move |dir, host| {
            sink.lock().unwrap().push(host);
            Box::pin(async move {
                Ok(MtlsServerMaterials {
                    ca_cert_pem: "ca".into(),
                    ca_fingerprint256: "CA".into(),
                    server_cert_pem: "cert".into(),
                    server_key_pem: "key".into(),
                    server_fingerprint256: "SERVER".into(),
                    server_expires_at: "2036-01-01T00:00:00Z".into(),
                    sans: vec![],
                    paths: resolve_mtls_paths(&dir),
                })
            })
        });
        for host in [Some("box.local"), Some(""), None] {
            let config = resolve_mtls_server_config(
                &MtlsServerOptionsInput {
                    enabled: true,
                    mtls_dir: "/mtls".into(),
                    host: host.map(str::to_string),
                    ..MtlsServerOptionsInput::default()
                },
                &ensure,
            )
            .await
            .ok()
            .unwrap();
            assert!(config.is_managed_pki);
            assert_eq!(config.https_options.key, "key");
            assert_eq!(config.ca_fingerprint256, "CA");
        }
        assert_eq!(
            *seen.lock().unwrap(),
            [Some("box.local".to_string()), None, None]
        );
    }

    #[test]
    fn revoked_and_unidentified_peers_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mtls_dir = dir.path().to_string_lossy().into_owned();
        let revoked: Arc<Mutex<Vec<PeerCertificate>>> = Arc::default();
        let sink = Arc::clone(&revoked);
        let server = create_mtls_https_server(
            resolved(&mtls_dir, true),
            Some(Box::new(move |peer| {
                sink.lock().unwrap().push(peer.clone())
            })),
        );
        let peer = PeerCertificate {
            serial_number: Some("0A1B".into()),
            fingerprint256: Some("AA:BB".into()),
        };
        assert!(server.reject_if_revoked(false, Some(&peer)));
        assert!(server.reject_if_revoked(true, None));
        assert!(server.reject_if_revoked(
            true,
            Some(&PeerCertificate {
                fingerprint256: None,
                ..peer.clone()
            })
        ));
        assert!(!server.reject_if_revoked(true, Some(&peer)));

        // The registry is read again each time, so a revocation reaches open connections.
        let registry = resolve_mtls_paths(&mtls_dir).registry_path;
        std::fs::write(
            &registry,
            r#"{"version":1,"clients":[{"id":"1","label":"l","serialNumber":"a1b","fingerprint256":"CC","createdAt":"t","expiresAt":"t","revokedAt":"t"}]}"#,
        )
        .unwrap();
        assert!(server.reject_if_revoked(true, Some(&peer)));
        assert_eq!(*revoked.lock().unwrap(), std::slice::from_ref(&peer));

        std::fs::write(&registry, "unreadable").unwrap();
        assert!(server.reject_if_revoked(true, Some(&peer)), "fails closed");

        // Revocation is for certificates this server's own PKI issued.
        let custom = create_mtls_https_server(resolved(&mtls_dir, false), None);
        assert!(!custom.reject_if_revoked(true, Some(&peer)));
    }

    fn pki_host() -> EnsureLocalMtlsPkiHost {
        EnsureLocalMtlsPkiHost {
            hostname: Arc::new(|| "test-host".to_string()),
            network_interfaces: Arc::new(Vec::new),
            ..EnsureLocalMtlsPkiHost::live()
        }
    }

    async fn issue(mtls_dir: &str, label: &str) -> IssuedMtlsClientBundle {
        issue_mtls_client_certificate(
            &IssueDeps {
                ensure_materials: ensure_for_client(pki_host()),
                ..IssueDeps::live()
            },
            &IssueClientInput {
                mtls_dir,
                label,
                ttl_ms: None,
                out_dir: None,
                environment_id: None,
            },
        )
        .await
        .unwrap()
    }

    fn revoke(mtls_dir: &str, client: &IssuedMtlsClientBundle) {
        revoke_mtls_client_certificate(mtls_dir, &client.record.id, "2026-12-22T00:00:00.000Z")
            .unwrap()
            .unwrap();
    }

    /// A running server over a fresh local PKI.
    struct Live {
        dir: tempfile::TempDir,
        port: u16,
        options: HttpsServerOptions,
        handled: Arc<AtomicUsize>,
        revoked: Arc<Mutex<Vec<String>>>,
        serving: tokio::task::JoinHandle<io::Result<()>>,
    }

    impl Drop for Live {
        fn drop(&mut self) {
            self.serving.abort();
        }
    }

    impl Live {
        async fn start() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let config = resolve_mtls_server_config(
                &MtlsServerOptionsInput {
                    enabled: true,
                    mtls_dir: dir.path().to_string_lossy().into_owned(),
                    host: Some("127.0.0.1".into()),
                    ..MtlsServerOptionsInput::default()
                },
                &ensure_for_server(pki_host()),
            )
            .await
            .ok()
            .unwrap();
            let options = config.https_options.clone();
            let revoked: Arc<Mutex<Vec<String>>> = Arc::default();
            let sink = Arc::clone(&revoked);
            let server = create_mtls_https_server(
                config,
                Some(Box::new(move |peer| {
                    sink.lock().unwrap().extend(peer.fingerprint256.clone());
                })),
            );
            let handled: Arc<AtomicUsize> = Arc::default();
            let count = Arc::clone(&handled);
            let app = Router::new().fallback(
                move |ConnectInfo(Peer(peer)): ConnectInfo<Peer>, headers: HeaderMap| {
                    count.fetch_add(1, Ordering::SeqCst);
                    async move {
                        assert!(peer.ip().is_loopback());
                        let protocols = headers.get_all("x-forwarded-proto").iter();
                        assert!(protocols.eq(["https"]));
                        "ok"
                    }
                },
            );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let serving = tokio::spawn(server.serve(listener, app).unwrap());
            Self {
                dir,
                port,
                options,
                handled,
                revoked,
                serving,
            }
        }

        fn mtls_dir(&self) -> String {
            self.dir.path().to_string_lossy().into_owned()
        }

        fn handled(&self) -> usize {
            self.handled.load(Ordering::SeqCst)
        }

        /// `httpsGet`'s connection: trusts this server's CA and presents `identity`.
        async fn connect(
            &self,
            identity: Option<(&str, &str)>,
            version: &'static SupportedProtocolVersion,
        ) -> io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
            let mut roots = RootCertStore::empty();
            roots
                .add(CertificateDer::from_pem_slice(self.options.ca.as_bytes()).unwrap())
                .unwrap();
            let builder = ClientConfig::builder_with_provider(Arc::new(tls_provider()))
                .with_protocol_versions(&[version])
                .unwrap()
                .with_root_certificates(roots);
            let config = match identity {
                Some((cert, key)) => builder
                    .with_client_auth_cert(
                        vec![CertificateDer::from_pem_slice(cert.as_bytes()).unwrap()],
                        PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap(),
                    )
                    .unwrap(),
                None => builder.with_no_client_auth(),
            };
            let tcp = TcpStream::connect(("127.0.0.1", self.port)).await?;
            TlsConnector::from(Arc::new(config))
                .connect(ServerName::try_from("127.0.0.1").unwrap(), tcp)
                .await
        }

        /// One `GET /ping` on a new connection.
        async fn get(&self, identity: Option<(&str, &str)>) -> io::Result<String> {
            let mut stream = self.connect(identity, &version::TLS13).await?;
            assert_eq!(
                stream.get_ref().1.protocol_version(),
                Some(ProtocolVersion::TLSv1_3)
            );
            request(&mut stream, "").await
        }
    }

    /// Sends a request and reads one response; a closed connection is an error.
    async fn request<S: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut S,
        headers: &str,
    ) -> io::Result<String> {
        stream
            .write_all(format!("GET /ping HTTP/1.1\r\nhost: x\r\n{headers}\r\n").as_bytes())
            .await?;
        stream.flush().await?;
        let mut response = Vec::new();
        while !response.ends_with(b"\r\n\r\nok") {
            if stream.read_buf(&mut response).await? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    String::from_utf8_lossy(&response).into_owned(),
                ));
            }
        }
        Ok(String::from_utf8(response).unwrap())
    }

    fn identity(client: &IssuedMtlsClientBundle) -> Option<(&str, &str)> {
        Some((&client.cert_pem, &client.key_pem))
    }

    // TS: "enforces TLS 1.3 mutual authentication and immediately rejects revoked or untrusted
    // clients"
    #[tokio::test]
    async fn enforces_mutual_authentication_and_rejects_revoked_or_untrusted_clients() {
        let live = Live::start().await;
        let mtls_dir = live.mtls_dir();
        let other = tempfile::tempdir().unwrap();
        let valid = issue(&mtls_dir, "trusted-device").await;
        let foreign = issue(&other.path().to_string_lossy(), "foreign-device").await;

        // 1. Valid CA-signed client succeeds over TLS 1.3.
        let ok = live.get(identity(&valid)).await.unwrap();
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");

        // 2. Client with no certificate is rejected at TLS handshake.
        assert!(live.get(None).await.is_err());
        // 3. Client signed by a different CA is rejected at TLS handshake.
        assert!(live.get(identity(&foreign)).await.is_err());

        // 4. Local CLI ephemeral client fetch authenticates cleanly.
        let cli = create_local_cli_mtls_fetch(&mtls_dir).unwrap().unwrap();
        let response = cli
            .get(format!("https://127.0.0.1:{}/ping", live.port))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), "ok");

        // 5. The server certificate (EKU=serverAuth only) as a client cert is rejected.
        let server_identity = Some((live.options.cert.as_str(), live.options.key.as_str()));
        assert!(live.get(server_identity).await.is_err());
        assert_eq!(live.handled(), 2);

        // 6. Revoking the trusted client immediately drops subsequent connections.
        revoke(&mtls_dir, &valid);
        assert!(live.get(identity(&valid)).await.is_err());
        assert!(
            live.revoked
                .lock()
                .unwrap()
                .contains(&valid.record.fingerprint256)
        );
        assert_eq!(live.handled(), 2);

        // 7. A corrupted clients.json registry fails closed instead of allowing connections.
        let second = issue(&mtls_dir, "second-device").await;
        assert!(live.get(identity(&second)).await.is_ok());
        std::fs::write(
            resolve_mtls_paths(&mtls_dir).registry_path,
            "{corrupted-json",
        )
        .unwrap();
        assert!(live.get(identity(&second)).await.is_err());
        assert_eq!(live.handled(), 3);
    }

    #[tokio::test]
    async fn revoking_reaches_requests_and_upgrades_on_open_connections() {
        let live = Live::start().await;
        let client = issue(&live.mtls_dir(), "device").await;
        let mut plain = live
            .connect(identity(&client), &version::TLS13)
            .await
            .unwrap();
        let mut upgrading = live
            .connect(identity(&client), &version::TLS13)
            .await
            .unwrap();
        for stream in [&mut plain, &mut upgrading] {
            assert!(request(stream, "").await.is_ok());
            // What the client says of its protocol does not count.
            assert!(request(stream, "x-forwarded-proto: http\r\n").await.is_ok());
        }
        assert_eq!(live.handled(), 4);

        revoke(&live.mtls_dir(), &client);
        let websocket = "connection: Upgrade\r\nupgrade: websocket\r\nsec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
        for (stream, headers) in [(&mut plain, ""), (&mut upgrading, websocket)] {
            let error = request(stream, headers).await.unwrap_err().to_string();
            assert!(!error.contains("HTTP/1.1"), "nothing is answered: {error}");
        }
        assert_eq!(live.handled(), 4);
        assert_eq!(live.revoked.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn stalled_and_broken_handshakes_do_not_block_other_clients() {
        let live = Live::start().await;
        let client = issue(&live.mtls_dir(), "device").await;
        let _silent = TcpStream::connect(("127.0.0.1", live.port)).await.unwrap();
        let mut broken = TcpStream::connect(("127.0.0.1", live.port)).await.unwrap();
        broken.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        assert!(live.get(identity(&client)).await.is_ok());
        assert_eq!(live.handled(), 1);
    }

    #[tokio::test]
    async fn older_tls_is_refused() {
        let live = Live::start().await;
        let client = issue(&live.mtls_dir(), "device").await;
        assert!(
            live.connect(identity(&client), &version::TLS12)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn unusable_tls_settings_stop_the_server_before_it_accepts() {
        let live = Live::start().await;
        let error_of = async |change: fn(&mut HttpsServerOptions)| {
            let mut config = resolved("/mtls", true);
            config.https_options = live.options.clone();
            change(&mut config.https_options);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            create_mtls_https_server(config, None)
                .serve(listener, Router::new())
                .err()
        };
        assert_eq!(error_of(|_| ()).await, None);
        assert!(error_of(|o| o.ca = String::new()).await.is_some());
        assert!(error_of(|o| o.cert = String::new()).await.is_some());
        assert!(error_of(|o| o.request_cert = false).await.is_some());
        assert!(error_of(|o| o.reject_unauthorized = false).await.is_some());
        assert!(error_of(|o| o.min_version = "TLSv1.2").await.is_some());
        let bad_key = error_of(|o| o.key = "secret".into()).await.unwrap();
        assert!(!bad_key.contains("secret"));
        // A key of another certificate.
        assert!(error_of(|o| o.key = Key::new().pem).await.is_some());
    }

    #[tokio::test]
    async fn local_cli_fetch_needs_the_local_ca() {
        let dir = tempfile::tempdir().unwrap();
        let mtls_dir = dir.path().to_string_lossy().into_owned();
        assert!(create_local_cli_mtls_fetch(&mtls_dir).unwrap().is_none());
        issue(&mtls_dir, "device").await;
        assert!(create_local_cli_mtls_fetch(&mtls_dir).unwrap().is_some());
    }
}
