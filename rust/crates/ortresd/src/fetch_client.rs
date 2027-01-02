//! Node's `fetch` over `reqwest`: its redirects, its refusals, its error codes, and the
//! certificates Node trusts beside the built-in ones (`outbound_client`).

use std::error::Error as StdError;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::FutureExt as _;
use ortres_provider::outbound_client::extra_certificates;
use reqwest::Url;
use tokio_rustls::rustls::client::danger::{
    HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
};
use tokio_rustls::rustls::client::verify_server_name;
use tokio_rustls::rustls::crypto::{
    CryptoProvider, verify_tls12_signature, verify_tls13_signature,
};
use tokio_rustls::rustls::pki_types::pem::PemObject as _;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use tokio_rustls::rustls::server::ParsedCertificate;
use tokio_rustls::rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
};

use crate::auth_mtls_pki::x509_certificate::{X509Certificate, tls_provider};
use crate::forge::source_control_github::server_git_hub_rest::{
    HttpClient, fetch_http_client, reqwest_http_describing,
};
use crate::preview::port_scanner::live::is_fetchable;

/// The connect timeout of Node's `fetch`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// As many as `fetch` follows.
const MAX_REDIRECTS: usize = 20;

const SELF_SIGNED: &str = "DEPTH_ZERO_SELF_SIGNED_CERT";
const UNKNOWN_ISSUER: &str = "UNABLE_TO_VERIFY_LEAF_SIGNATURE";

/// `FetchHttpClient`. A request that could not be sent fails with Node's error code when there is
/// one.
pub fn fetch_client() -> HttpClient {
    follow_fetch_rules(direct_client())
}

/// [`fetch_client`] that returns a redirect instead of following it.
pub fn direct_client() -> HttpClient {
    refuse_what_fetch_does(trusting(extra_certificates))
}

/// Redirects are followed, and no hop goes where `fetch` refuses to.
pub fn follow_fetch_rules(transport: HttpClient) -> HttpClient {
    fetch_http_client(refuse_what_fetch_does(transport))
}

fn refuse_what_fetch_does(transport: HttpClient) -> HttpClient {
    Arc::new(move |request| {
        if Url::parse(&request.url).is_ok_and(|url| is_fetchable(&url)) {
            transport(request)
        } else {
            futures::future::ready(Err("bad port".to_owned())).boxed()
        }
    })
}

/// The clients for one list of extra certificates.
#[derive(Clone)]
struct Clients {
    pem: Arc<str>,
    usual: HttpClient,
    /// Trusts the listed certificates themselves, as OpenSSL does and rustls does not.
    listed: Option<HttpClient>,
}

fn trusting(certificates: impl Fn() -> Arc<str> + Send + Sync + 'static) -> HttpClient {
    let built: Mutex<Option<Clients>> = Mutex::default();
    Arc::new(move |request| {
        let pem = certificates();
        let clients = {
            let mut built = built.lock().unwrap_or_else(PoisonError::into_inner);
            match &*built {
                Some(clients) if clients.pem == pem => clients.clone(),
                _ => built.insert(clients(pem)).clone(),
            }
        };
        async move {
            let Some(listed) = clients.listed else {
                return (clients.usual)(request).await;
            };
            match (clients.usual)(request.clone()).await {
                // Nothing was sent: the handshake failed.
                Err(code) if code == SELF_SIGNED || code == UNKNOWN_ISSUER => listed(request).await,
                answer => answer,
            }
        }
        .boxed()
    })
}

/// The body as it arrives, of a `GET` that [`fetch_client`] would send. `Err` when nothing answered.
pub async fn download(url: &str, range: Option<&str>) -> Result<reqwest::Response, String> {
    if !Url::parse(url).is_ok_and(|url| is_fetchable(&url)) {
        return Err("bad port".to_owned());
    }
    let (usual, listed) = trusted_builders(&extra_certificates());
    match send_download(usual, url, range).await {
        Err(code) if code == SELF_SIGNED || code == UNKNOWN_ISSUER => match listed {
            Some(Ok(listed)) => send_download(listed, url, range).await,
            _ => Err(code),
        },
        answer => answer,
    }
}

async fn send_download(
    builder: reqwest::ClientBuilder,
    url: &str,
    range: Option<&str>,
) -> Result<reqwest::Response, String> {
    let redirects = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error("redirect count exceeded")
        } else if is_fetchable(attempt.url()) {
            attempt.follow()
        } else {
            attempt.error("bad port")
        }
    });
    let client = builder.redirect(redirects).build().map_err(describe)?;
    let mut request = client.get(url);
    if let Some(range) = range {
        request = request.header(reqwest::header::RANGE, range);
    }
    request.send().await.map_err(describe)
}

/// What Node's `fetch` allows between two pieces of an answer, and before the first. One second
/// over it: a caller with the same limit of its own has to notice first, as in Node, where a slow
/// timer measures this one.
const READ_TIMEOUT: Duration = Duration::from_secs(301);

#[derive(Clone)]
struct StreamingClients {
    pem: Arc<str>,
    usual: Result<reqwest::Client, String>,
    listed: Option<Result<reqwest::Client, String>>,
}

/// [`direct_client`] for bodies that are read as they arrive.
#[derive(Default)]
pub struct StreamingClient(Mutex<Option<StreamingClients>>);

impl StreamingClient {
    fn clients(&self, pem: Arc<str>) -> StreamingClients {
        let mut built = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(clients) = built.as_ref().filter(|clients| clients.pem == pem) {
            return clients.clone();
        }
        let (usual, listed) = trusted_builders(&pem);
        let build = |builder: reqwest::ClientBuilder| {
            let client = builder.read_timeout(READ_TIMEOUT).build();
            client.map_err(describe)
        };
        let listed = listed.map(|listed| {
            let listed = listed.map_err(|error| error.to_string());
            listed.and_then(build)
        });
        let clients = StreamingClients {
            pem,
            usual: build(usual),
            listed,
        };
        built.insert(clients).clone()
    }

    /// Fails with Node's error code when there is one.
    pub async fn send(&self, request: reqwest::Request) -> Result<reqwest::Response, String> {
        if !is_fetchable(request.url()) {
            return Err("bad port".to_owned());
        }
        let clients = self.clients(extra_certificates());
        let again = request.try_clone();
        let code = match clients.usual?.execute(request).await {
            Ok(answer) => return Ok(answer),
            Err(error) => describe(error),
        };
        match (again, clients.listed) {
            // Nothing was sent: the handshake failed.
            (Some(again), Some(listed)) if code == SELF_SIGNED || code == UNKNOWN_ISSUER => {
                listed?.execute(again).await.map_err(describe)
            }
            _ => Err(code),
        }
    }
}

/// Sends a request of an `outbound_client` client as Node's `fetch` does, so also to a server that
/// shows a listed certificate itself.
pub async fn send(request: reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
    send_trusting(request, &extra_certificates()).await
}

async fn send_trusting(
    request: reqwest::RequestBuilder,
    pem: &str,
) -> reqwest::Result<reqwest::Response> {
    let (client, request) = request.build_split();
    let request = request?;
    let again = request.try_clone();
    let refused = match client.execute(request).await {
        // Nothing was sent: the handshake failed.
        Err(error) if matches!(node_error_code(&error), Some(SELF_SIGNED | UNKNOWN_ISSUER)) => {
            error
        }
        answer => return answer,
    };
    let (_, listed) = trusted_builders(pem);
    match (again, listed) {
        (Some(again), Some(Ok(listed))) => {
            let client = listed.user_agent("node").build()?;
            client.execute(again).await
        }
        _ => Err(refused),
    }
}

type TrustedBuilder = Result<reqwest::ClientBuilder, Error>;

/// The usual client, and the one that trusts the listed certificates themselves.
fn trusted_builders(pem: &str) -> (reqwest::ClientBuilder, Option<TrustedBuilder>) {
    let certificates: Vec<_> = CertificateDer::pem_slice_iter(pem.as_bytes())
        .filter_map(Result::ok)
        .collect();
    let mut usual = builder();
    for certificate in &certificates {
        // One that rustls cannot use would fail the whole client.
        let usable = RootCertStore::empty().add(certificate.clone()).is_ok();
        if usable && let Ok(root) = reqwest::Certificate::from_der(certificate) {
            usual = usual.add_root_certificate(root);
        }
    }
    let listed = (!certificates.is_empty())
        .then(|| listed_only(certificates).map(|tls| builder().use_preconfigured_tls(tls)));
    (usual, listed)
}

fn clients(pem: Arc<str>) -> Clients {
    let (usual, listed) = trusted_builders(&pem);
    let listed = listed.map(|listed| match listed {
        Ok(listed) => sender(listed),
        Err(error) => failing(error.to_string()),
    });
    Clients {
        pem,
        usual: sender(usual),
        listed,
    }
}

fn builder() -> reqwest::ClientBuilder {
    ortres_provider::outbound_client::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        // As `keepOutboundFetchOnHttp1` has it.
        .http1_only()
}

fn sender(builder: reqwest::ClientBuilder) -> HttpClient {
    match builder.build() {
        Ok(client) => reqwest_http_describing(client, describe),
        Err(error) => failing(error.to_string()),
    }
}

fn describe(error: reqwest::Error) -> String {
    let code = node_error_code(&error).map(str::to_owned);
    code.unwrap_or_else(|| error.without_url().to_string())
}

fn failing(reason: String) -> HttpClient {
    Arc::new(move |_| futures::future::ready(Err(reason.clone())).boxed())
}

/// The `code` Node's `fetch` gives the cause of a request it could not send.
fn node_error_code(error: &reqwest::Error) -> Option<&'static str> {
    let source = StdError::source(error);
    let code = source.and_then(code_of);
    code.or_else(|| (error.is_connect() && error.is_timeout()).then_some("UND_ERR_CONNECT_TIMEOUT"))
}

fn code_of(error: &(dyn StdError + 'static)) -> Option<&'static str> {
    if let Some(Error::InvalidCertificate(reason)) = error.downcast_ref::<Error>() {
        return certificate_code(reason);
    }
    if let Some(error) = error.downcast_ref::<std::io::Error>() {
        // `source` skips the error an `io::Error` was made from.
        if let Some(code) = error.get_ref().and_then(|inner| code_of(inner)) {
            return Some(code);
        }
        match error.kind() {
            ErrorKind::ConnectionRefused => return Some("ECONNREFUSED"),
            ErrorKind::ConnectionReset => return Some("ECONNRESET"),
            ErrorKind::HostUnreachable => return Some("EHOSTUNREACH"),
            ErrorKind::NetworkUnreachable => return Some("ENETUNREACH"),
            ErrorKind::TimedOut => return Some("UND_ERR_CONNECT_TIMEOUT"),
            _ => {}
        }
    }
    if error.to_string().contains("dns error") {
        return Some("ENOTFOUND");
    }
    error.source().and_then(code_of)
}

fn certificate_code(reason: &CertificateError) -> Option<&'static str> {
    match reason {
        CertificateError::UnknownIssuer => Some(UNKNOWN_ISSUER),
        CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
            Some("CERT_HAS_EXPIRED")
        }
        CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
            Some("CERT_NOT_YET_VALID")
        }
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
            Some("ERR_TLS_CERT_ALTNAME_INVALID")
        }
        // webpki has no case of its own for it in rustls.
        CertificateError::Other(other) if format!("{other:?}").contains("CaUsedAsEndEntity") => {
            Some(SELF_SIGNED)
        }
        _ => None,
    }
}

/// Accepts a server that shows one of these certificates itself.
#[derive(Debug)]
struct Listed {
    certificates: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
}

fn listed_only(certificates: Vec<CertificateDer<'static>>) -> Result<ClientConfig, Error> {
    let provider = Arc::new(tls_provider());
    let verifier = Listed {
        certificates,
        provider: Arc::clone(&provider),
    };
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth())
}

impl ServerCertVerifier for Listed {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let unknown = Error::InvalidCertificate(CertificateError::UnknownIssuer);
        if !self.certificates.iter().any(|listed| listed == end_entity) {
            return Err(unknown);
        }
        let valid_to = X509Certificate::from_der(end_entity).and_then(|found| found.valid_to());
        let valid_to = valid_to.and_then(|at| u64::try_from(at.as_second()).ok());
        if valid_to.ok_or(unknown)? < now.as_secs() {
            return Err(Error::InvalidCertificate(CertificateError::Expired));
        }
        verify_server_name(&ParsedCertificate::try_from(end_entity)?, server_name)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, certificate, signature, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        let algorithms = &self.provider.signature_verification_algorithms;
        algorithms.supported_schemes()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::rustls::pki_types::PrivateKeyDer;

    use super::*;
    use crate::auth_mtls_pki::sign_x509_certificate::{
        SignX509CertificateInput, generate_ec_key_pair,
    };
    use crate::auth_mtls_pki::x509_certificate::{PrivateKey, sign_with_key};
    use crate::forge::source_control_github::server_git_hub_rest::HttpRequest;

    struct Certificate {
        spki: Vec<u8>,
        key: String,
        pem: String,
    }

    /// One for `host`, signed by `issuer` or by itself.
    fn certificate(
        host: &str,
        issuer: Option<&Certificate>,
        is_ca: bool,
        until: &str,
    ) -> Certificate {
        let (_, spki, key) = generate_ec_key_pair().unwrap();
        let (issuer_name, issuer_spki, issuer_key) = match issuer {
            Some(issuer) => ("authority", &issuer.spki, &issuer.key),
            None => (host, &spki, &key),
        };
        let signed = sign_with_key(
            &SignX509CertificateInput {
                subject_common_name: host,
                issuer_common_name: issuer_name,
                subject_spki_der: &spki,
                issuer_public_key_spki_der: issuer_spki,
                not_before: "2020-01-01T00:00:00Z".parse().unwrap(),
                not_after: until.parse().unwrap(),
                is_ca,
                extended_key_usages: None,
                sans: Some(&[host]),
            },
            &PrivateKey::from_pem(issuer_key).ok().unwrap(),
        );
        let pem = signed.unwrap().pem;
        Certificate { spki, key, pem }
    }

    const LATER: &str = "2126-01-01T00:00:00Z";

    /// Answers every request on `https://localhost` with an empty 200.
    async fn serve(certificate: &Certificate) -> String {
        let config = ServerConfig::builder_with_provider(Arc::new(tls_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from_pem_slice(certificate.pem.as_bytes()).unwrap()],
                PrivateKeyDer::from_pem_slice(certificate.key.as_bytes()).unwrap(),
            );
        let acceptor = TlsAcceptor::from(Arc::new(config.unwrap()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "https://localhost:{}/",
            listener.local_addr().unwrap().port()
        );
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let mut socket = acceptor.accept(socket).await.ok()?;
                    let asked = socket.read(&mut [0; 4096]).await.ok()?;
                    (asked > 0).then_some(())?;
                    let answer =
                        b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                    socket.write_all(answer).await.ok()?;
                    socket.shutdown().await.ok()
                });
            }
        });
        url
    }

    async fn get(client: &HttpClient, url: &str) -> Result<u16, String> {
        let request = HttpRequest {
            method: reqwest::Method::GET,
            url: url.to_owned(),
            headers: Vec::new(),
            body: None,
        };
        client(request).await.map(|response| response.status)
    }

    #[tokio::test]
    async fn trusts_the_extra_certificates_of_now() {
        let authority = certificate("authority", None, true, LATER);
        let signed = serve(&certificate("localhost", Some(&authority), false, LATER)).await;
        let own = certificate("localhost", None, true, LATER);
        let self_signed = serve(&own).await;
        let trusted: Arc<Mutex<String>> = Arc::default();
        let read = Arc::clone(&trusted);
        let client = trusting(move || read.lock().unwrap().as_str().into());
        let trust = |pem: &str| *trusted.lock().unwrap() = pem.to_owned();

        let refused = |code: &str| Err(code.to_owned());
        assert_eq!(get(&client, &signed).await, refused(UNKNOWN_ISSUER));
        assert_eq!(get(&client, &self_signed).await, refused(SELF_SIGNED));

        trust(&format!("not one\n{}", authority.pem));
        assert_eq!(get(&client, &signed).await, Ok(200));
        assert_eq!(get(&client, &self_signed).await, refused(UNKNOWN_ISSUER));

        trust(&own.pem);
        assert_eq!(get(&client, &signed).await, refused(UNKNOWN_ISSUER));
        assert_eq!(get(&client, &self_signed).await, Ok(200));

        trust("");
        assert_eq!(get(&client, &self_signed).await, refused(SELF_SIGNED));
    }

    #[tokio::test]
    async fn sends_a_request_to_a_server_that_shows_a_listed_certificate() {
        let own = certificate("localhost", None, true, LATER);
        let url = serve(&own).await;
        let client = builder().build().unwrap();
        let request = || client.post(&url).body("{}");
        let answer = send_trusting(request(), &own.pem).await.unwrap();
        assert_eq!(answer.status(), 200);
        let other = certificate("localhost", None, true, LATER);
        for pem in ["", other.pem.as_str()] {
            let refused = send_trusting(request(), pem).await.unwrap_err();
            assert!(refused.is_connect(), "{refused:?}");
        }
    }

    const SIGNED_SERVER: &str = "ORTRES_SIGNED_SERVER";

    #[tokio::test]
    async fn every_client_trusts_the_file_that_node_is_told_of() {
        use ortres_provider::outbound_client::client;

        if let Ok(url) = std::env::var(SIGNED_SERVER) {
            assert_eq!(client().get(&url).send().await.unwrap().status(), 200);
            assert_eq!(get(&fetch_client(), &url).await, Ok(200));
            return;
        }
        let authority = certificate("authority", None, true, LATER);
        let url = serve(&certificate("localhost", Some(&authority), false, LATER)).await;
        assert!(client().get(&url).send().await.unwrap_err().is_connect());

        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("company.pem");
        std::fs::write(&file, &authority.pem).unwrap();
        // Read once in a process, so this needs one of its own.
        let (_, module) = module_path!().split_once("::").unwrap();
        let name = format!("{module}::every_client_trusts_the_file_that_node_is_told_of");
        let second = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--nocapture"])
            .env(SIGNED_SERVER, &url)
            .env("NODE_EXTRA_CA_CERTS", &file)
            .output();
        let second = second.await.unwrap();
        let output = String::from_utf8_lossy(&second.stdout);
        assert!(
            second.status.success() && output.contains("1 passed"),
            "{output}{}",
            String::from_utf8_lossy(&second.stderr)
        );
    }

    #[tokio::test]
    async fn a_listed_certificate_must_still_name_the_server_and_be_valid() {
        for (host, until, code) in [
            ("other.test", LATER, "ERR_TLS_CERT_ALTNAME_INVALID"),
            ("localhost", "2021-01-01T00:00:00Z", "CERT_HAS_EXPIRED"),
        ] {
            let own = certificate(host, None, true, until);
            let listed: Arc<str> = own.pem.as_str().into();
            let client = trusting(move || Arc::clone(&listed));
            assert_eq!(get(&client, &serve(&own).await).await, Err(code.to_owned()));
        }
    }

    const SYSTEM_SERVER: &str = "ORTRES_SYSTEM_SERVER";
    const SYSTEM_CERTS: &str = "ORTRES_SYSTEM_CERTS";

    fn load_system_certs() -> Vec<Vec<u8>> {
        use tokio_rustls::rustls::pki_types::pem::PemObject as _;
        let paths = std::env::var(SYSTEM_CERTS).unwrap_or_default();
        paths
            .split(';')
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .flat_map(|pem| {
                CertificateDer::pem_slice_iter(pem.as_bytes())
                    .filter_map(Result::ok)
                    .map(|certificate| certificate.to_vec())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[tokio::test]
    async fn trusts_a_system_store_root_and_skips_an_expired_one() {
        if let Ok(url) = std::env::var(SYSTEM_SERVER) {
            ortres_provider::outbound_client::trust_system_certificates(load_system_certs);
            assert_eq!(
                ortres_provider::outbound_client::system_certificates().len(),
                1
            );
            let answer = ortres_provider::outbound_client::client()
                .get(&url)
                .send()
                .await
                .unwrap();
            assert_eq!(answer.status(), 200);
            assert_eq!(get(&fetch_client(), &url).await, Ok(200));
            return;
        }

        let authority = certificate("authority", None, true, LATER);
        let expired = {
            let signed = sign_with_key(
                &SignX509CertificateInput {
                    subject_common_name: "authority",
                    issuer_common_name: "authority",
                    subject_spki_der: &authority.spki,
                    issuer_public_key_spki_der: &authority.spki,
                    not_before: "2020-01-01T00:00:00Z".parse().unwrap(),
                    not_after: "2021-01-01T00:00:00Z".parse().unwrap(),
                    is_ca: true,
                    extended_key_usages: None,
                    sans: None,
                },
                &PrivateKey::from_pem(&authority.key).ok().unwrap(),
            )
            .unwrap();
            signed.pem
        };
        let url = serve(&certificate("localhost", Some(&authority), false, LATER)).await;
        let folder = tempfile::tempdir().unwrap();
        let valid_file = folder.path().join("valid.pem");
        std::fs::write(&valid_file, &authority.pem).unwrap();
        let expired_file = folder.path().join("expired.pem");
        std::fs::write(&expired_file, &expired).unwrap();
        let cases = [
            valid_file.display().to_string(),
            format!("{};{}", expired_file.display(), valid_file.display()),
        ];
        for certs in cases {
            let (_, module) = module_path!().split_once("::").unwrap();
            let name = format!("{module}::trusts_a_system_store_root_and_skips_an_expired_one");
            let second = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name, "--nocapture"])
                .env(SYSTEM_SERVER, &url)
                .env(SYSTEM_CERTS, certs)
                .env_remove("NODE_EXTRA_CA_CERTS")
                .output()
                .await
                .unwrap();
            let output = String::from_utf8_lossy(&second.stdout);
            assert!(
                second.status.success() && output.contains("1 passed"),
                "{output}{}",
                String::from_utf8_lossy(&second.stderr)
            );
        }
    }

    #[tokio::test]
    async fn names_node_s_code_and_refuses_what_fetch_refuses() {
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = closed.local_addr().unwrap();
        drop(closed);
        let client = follow_fetch_rules(trusting(|| "".into()));
        let refused = get(&client, &format!("http://{address}/")).await;
        assert_eq!(refused, Err("ECONNREFUSED".to_owned()));
        for url in ["http://127.0.0.1:6000/", "http://name:word@127.0.0.1:1234/"] {
            assert_eq!(get(&client, url).await, Err("bad port".to_owned()));
        }
    }
}
