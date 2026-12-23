#![allow(dead_code)]
//! Port of `packages/provider-opencode/src/server/v2/OpenCode2Server.ts`.
//! One OpenCode 2 process serves all directories; share it across instance threads.
//! Process start/exit/close and the random source are passed in.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ortres_shared::js_text::js_trim;
use reqwest::StatusCode;
use reqwest::header::AUTHORIZATION;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use crate::provider_opencode::server_open_code_server_owner::{
    CloseServerFn, EnvironmentKeyFn, IsRunningFn, OpenCodeServerOwner, OpenCodeServerOwnerInput,
    PrepareEnvironment, StartServerProcessFn, TreeError, WaitExitFn,
};
use crate::provider_opencode::server_v2_open_code2_client::{
    OpenCode2Api, OpenCode2Client, basic_authorization,
};
use crate::server_status::resolve_provider_probe_timeout_ms;

const INFO_TIMEOUT_MS: u64 = 5_000;

pub type ProcessExit = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// A server that answered `/api/info`.
#[derive(Clone)]
pub struct OpenCode2Connection {
    pub url: String,
    pub version: String,
    pub external: bool,
    /// Its API; shared by every borrow of one verification.
    pub api: Arc<OpenCode2Api>,
    /// Only owned processes have an authoritative lifetime signal.
    pub process_exit: Option<ProcessExit>,
}

impl fmt::Debug for OpenCode2Connection {
    // The URL and the API carry credentials.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenCode2Connection")
            .field("version", &self.version)
            .field("external", &self.external)
            .finish_non_exhaustive()
    }
}

fn base64_url(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut group = [0_u8; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for index in 0..=chunk.len() {
            out.push(TABLE[(bits >> (18 - 6 * index) & 0x3f) as usize] as char);
        }
    }
    out
}

/// Fills the buffer from a cryptographically secure source.
pub type RandomBytes = Arc<dyn Fn(&mut [u8]) + Send + Sync>;

/// OpenCode 2 always requires one and prints a generated one to stdout
/// otherwise, so T3 supplies its own and keeps it in memory.
fn generate_password(random: &RandomBytes) -> String {
    let mut bytes = [0_u8; 32];
    random(&mut bytes);
    base64_url(&bytes)
}

/// OPENCODE_PASSWORD overrides OPENCODE_SERVER_PASSWORD; drop the inherited 1.x variable.
pub fn server_environment(environment: &ProcessEnv, password: &str) -> ProcessEnv {
    let mut rest = environment.clone();
    rest.remove("OPENCODE_SERVER_PASSWORD");
    rest.insert("OPENCODE_PASSWORD".to_string(), Some(password.to_string()));
    rest
}

/// What `httpFailureOf` finds in a failed `server.info`.
enum InfoFailure {
    Transport,
    Status(StatusCode),
    Undecodable,
}

// Empty 401s still reject passwords; undecodable 2xx may be 1.x HTML, not OpenCode 2.
fn describe_info_failure(failure: &InfoFailure) -> String {
    match failure {
        InfoFailure::Transport => "Could not reach the OpenCode server.".to_string(),
        InfoFailure::Status(StatusCode::UNAUTHORIZED) => {
            "The OpenCode server rejected the server password.".to_string()
        }
        InfoFailure::Status(status) if !status.is_success() => {
            format!("The OpenCode server returned HTTP {}.", status.as_u16())
        }
        InfoFailure::Status(_) | InfoFailure::Undecodable => {
            "The server is not an OpenCode 2 server.".to_string()
        }
    }
}

async fn server_info(
    http: &reqwest::Client,
    base_url: &str,
    authorization: &str,
) -> Result<String, InfoFailure> {
    let mut url = reqwest::Url::parse(base_url).map_err(|_| InfoFailure::Transport)?;
    let path = format!("{}/api/info", url.path().trim_end_matches('/'));
    url.set_path(&path);
    // The password header is the only credential; userinfo would replace it.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let response = http
        .get(url)
        .header(AUTHORIZATION, authorization)
        .send()
        .await
        .map_err(|_| InfoFailure::Transport)?;
    let status = response.status();
    if status != StatusCode::OK {
        return Err(InfoFailure::Status(status));
    }
    let body = response.bytes().await.map_err(|_| InfoFailure::Transport)?;
    serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|info| {
            info.get("version")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .ok_or(InfoFailure::Undecodable)
}

async fn verify_server_within(
    http: &reqwest::Client,
    base_url: &str,
    authorization: &str,
    timeout: Duration,
) -> Result<String, OpenCodeRuntimeError> {
    let error = |detail: String| OpenCodeRuntimeError::new("server.info", detail);
    // Only server info proves readiness; keep credential-bearing failure details out of client text,
    // so the transport error (it carries the URL) is not kept as the cause.
    tokio::time::timeout(timeout, server_info(http, base_url, authorization))
        .await
        .map_err(|_| error("Timed out waiting for the OpenCode server.".to_string()))?
        .map_err(|failure| error(describe_info_failure(&failure)))
}

fn info_timeout(environment: &ProcessEnv) -> Duration {
    let set = environment
        .iter()
        .filter_map(|(key, value)| Some((key.clone(), value.clone()?)))
        .collect();
    Duration::from_millis(resolve_provider_probe_timeout_ms(
        "opencode",
        INFO_TIMEOUT_MS,
        &set,
    ))
}

/// Resolves to the server's version.
pub async fn verify_server(
    http: &reqwest::Client,
    base_url: &str,
    password: &str,
    environment: &ProcessEnv,
) -> Result<String, OpenCodeRuntimeError> {
    verify_server_within(
        http,
        base_url,
        &basic_authorization(password),
        info_timeout(environment),
    )
    .await
}

/// The owner's runtime slices, used when no server URL is configured.
pub struct OpenCode2Runtime {
    pub start: StartServerProcessFn,
    pub wait_exit: WaitExitFn,
    pub is_running: IsRunningFn,
    pub close_server: CloseServerFn,
}

pub struct OpenCode2ServerInput {
    pub binary_path: String,
    pub server_url: String,
    pub server_password: String,
    pub directory: String,
    pub environment: ProcessEnv,
    pub prepare_environment: Option<PrepareEnvironment>,
    pub environment_key: Option<EnvironmentKeyFn>,
}

struct Verified {
    latest: Mutex<Option<OpenCode2Connection>>,
    connections: broadcast::Sender<OpenCode2Connection>,
    opencode: OpenCode2Client,
    http: reqwest::Client,
    timeout: Duration,
}

impl Verified {
    fn latest(&self) -> Option<OpenCode2Connection> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_latest(&self, connection: Option<OpenCode2Connection>) {
        *self.latest.lock().unwrap_or_else(PoisonError::into_inner) = connection;
    }

    async fn connect_to(
        &self,
        url: &str,
        password: &str,
        external: bool,
    ) -> Result<OpenCode2Connection, OpenCodeRuntimeError> {
        let api = Arc::new(self.opencode.connect(url, password));
        let authorization = basic_authorization(password);
        let version = verify_server_within(&self.http, url, &authorization, self.timeout).await?;
        let connection = OpenCode2Connection {
            url: url.to_string(),
            version,
            external,
            api,
            process_exit: None,
        };
        self.set_latest(Some(connection.clone()));
        // No subscriber is not an error.
        let _ = self.connections.send(connection.clone());
        Ok(connection)
    }
}

enum Kind {
    External {
        url: String,
        password: String,
    },
    Owned {
        owner: Arc<OpenCodeServerOwner>,
        wait_exit: WaitExitFn,
    },
}

pub struct OpenCode2Server {
    verified: Arc<Verified>,
    kind: Kind,
}

/// A process is lent only after `/api/info` accepts it; a rejected one is closed.
fn verifying_start(
    runtime: &OpenCode2Runtime,
    verified: Arc<Verified>,
    password: String,
) -> StartServerProcessFn {
    let start = Arc::clone(&runtime.start);
    let close_server = Arc::clone(&runtime.close_server);
    Arc::new(
        move |binary, directory, server_password, environment, verify| {
            let started = start(binary, directory, server_password, environment, verify);
            let close_server = Arc::clone(&close_server);
            let verified = Arc::clone(&verified);
            let password = password.clone();
            Box::pin(async move {
                let mut process = started.await?;
                match verified.connect_to(&process.url, &password, false).await {
                    Ok(connection) => {
                        process.version = connection.version;
                        Ok(process)
                    }
                    Err(error) => {
                        close_server(&process).await;
                        Err(error)
                    }
                }
            })
        },
    )
}

impl OpenCode2Server {
    pub fn make(
        input: OpenCode2ServerInput,
        opencode: OpenCode2Client,
        http: reqwest::Client,
        random: &RandomBytes,
        runtime: OpenCode2Runtime,
    ) -> Self {
        let verified = Arc::new(Verified {
            latest: Mutex::new(None),
            connections: broadcast::channel(16).0,
            opencode,
            http,
            timeout: info_timeout(&input.environment),
        });
        let server_url = js_trim(&input.server_url);
        if !server_url.is_empty() {
            let kind = Kind::External {
                url: server_url.to_string(),
                password: input.server_password,
            };
            return Self { verified, kind };
        }
        let password = generate_password(random);
        let start = verifying_start(&runtime, Arc::clone(&verified), password.clone());
        let owner = Arc::new(OpenCodeServerOwner::make(
            OpenCodeServerOwnerInput {
                binary_path: input.binary_path,
                directory: input.directory,
                server_password: None,
                environment: Some(server_environment(&input.environment, &password)),
                prepare_environment: input.prepare_environment,
                environment_key: input.environment_key,
                verify: None,
            },
            start,
            Arc::clone(&runtime.wait_exit),
            runtime.is_running,
            runtime.close_server,
        ));
        let kind = Kind::Owned {
            owner,
            wait_exit: runtime.wait_exit,
        };
        Self { verified, kind }
    }

    pub async fn with_connection<F, Fut, A, E>(&self, use_: F) -> Result<A, TreeError<E>>
    where
        F: FnOnce(OpenCode2Connection) -> Fut,
        Fut: Future<Output = Result<A, E>>,
    {
        match &self.kind {
            Kind::External { url, password } => {
                let connection = match self.verified.latest() {
                    Some(connection) => connection,
                    None => self
                        .verified
                        .connect_to(url, password, true)
                        .await
                        .map_err(TreeError::Runtime)?,
                };
                use_(connection).await.map_err(TreeError::Use)
            }
            Kind::Owned { owner, wait_exit } => owner
                .with_server(|process| async move {
                    let Some(mut connection) = self
                        .verified
                        .latest()
                        .filter(|connection| connection.url == process.url)
                    else {
                        return Err(TreeError::Runtime(OpenCodeRuntimeError::new(
                            "OpenCode2Server.withConnection",
                            "OpenCode 2 server was lent before verification.",
                        )));
                    };
                    let wait_exit = Arc::clone(wait_exit);
                    connection.process_exit = Some(Arc::new(move || {
                        let exit = wait_exit(&process);
                        Box::pin(async move {
                            exit.await;
                        })
                    }));
                    use_(connection).await.map_err(TreeError::Use)
                })
                .await
                .map_err(|error| match error {
                    TreeError::Runtime(error) => TreeError::Runtime(error),
                    TreeError::Use(error) => error,
                }),
        }
    }

    /// Drops a configured server's verified connection, so the next use reads its version again.
    pub fn forget(&self) {
        if matches!(self.kind, Kind::External { .. }) {
            self.verified.set_latest(None);
        }
    }

    /// Each newly verified connection; borrowing a running server publishes nothing.
    pub fn connections(&self) -> broadcast::Receiver<OpenCode2Connection> {
        self.verified.connections.subscribe()
    }

    /// The layer scope's finalizer.
    pub async fn close(&self) {
        if let Kind::Owned { owner, .. } = &self.kind {
            owner.close_owner().await;
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_opencode::server_open_code_server_owner::OpenCodeServerProcess;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const UNAUTHORIZED_BODY: &str =
        r#"{"_tag":"UnauthorizedError","message":"Authentication required"}"#;
    const SPA_BODY: &str = "<!doctype html><html><head><title>OpenCode</title></head></html>";

    type Reply = Arc<dyn Fn(&str) -> (u16, &'static str, String) + Send + Sync>;

    /// A local HTTP server; `reply` gets the request head.
    async fn serve(reply: Reply) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("address"));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let reply = Arc::clone(&reply);
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    while !head.windows(4).any(|end| end == b"\r\n\r\n") {
                        match stream.read(&mut chunk).await {
                            Ok(read) if read > 0 => head.extend_from_slice(&chunk[..read]),
                            _ => return,
                        }
                    }
                    let (status, content_type, body) = reply(&String::from_utf8_lossy(&head));
                    let response = format!(
                        "HTTP/1.1 {status} Status\r\ncontent-type: {content_type}\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        url
    }

    async fn serve_fixed(status: u16, content_type: &'static str, body: &'static str) -> String {
        serve(Arc::new(move |_| (status, content_type, body.to_string()))).await
    }

    fn client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("client")
    }

    async fn rejection(url: &str) -> String {
        verify_server(&client(), url, "secret", &ProcessEnv::new())
            .await
            .expect_err("rejected")
            .detail
    }

    #[tokio::test]
    async fn reports_a_rejected_password_not_a_wrong_server() {
        let url = serve_fixed(401, "application/json", UNAUTHORIZED_BODY).await;
        assert!(
            rejection(&url)
                .await
                .contains("rejected the server password")
        );
    }

    // 1.x rejects a wrong password with an empty 401, which the client cannot decode.
    #[tokio::test]
    async fn reports_an_empty_body_401_as_a_rejected_password() {
        let url = serve_fixed(401, "text/plain", "").await;
        assert!(
            rejection(&url)
                .await
                .contains("rejected the server password")
        );
    }

    #[tokio::test]
    async fn reports_a_server_error_as_a_server_error_not_as_unreachable() {
        for status in [500, 502] {
            let url = serve_fixed(status, "text/plain", "upstream failed").await;
            assert!(
                rejection(&url)
                    .await
                    .contains(&format!("returned HTTP {status}"))
            );
        }
    }

    #[tokio::test]
    async fn rejects_a_server_that_answers_with_the_web_uis_html() {
        let url = serve_fixed(200, "text/html", SPA_BODY).await;
        assert!(
            rejection(&url)
                .await
                .contains("is not an OpenCode 2 server")
        );
    }

    fn no_runtime() -> OpenCode2Runtime {
        OpenCode2Runtime {
            start: Arc::new(|_, _, _, _, _| {
                Box::pin(async { Err(OpenCodeRuntimeError::new("start", "not expected")) })
            }),
            wait_exit: Arc::new(|_| Box::pin(std::future::pending())),
            is_running: Arc::new(|_| Box::pin(async { true })),
            close_server: Arc::new(|_| Box::pin(async {})),
        }
    }

    /// Answers every API read with the URL and the header it was asked with.
    fn api_client() -> OpenCode2Client {
        OpenCode2Client::make(Arc::new(|url, _params, headers| {
            Box::pin(async move {
                let asked = format!("{url} {}", headers["Authorization"]);
                let body = serde_json::json!({
                    "data": [{
                        "kind": "shell",
                        "shellID": "sh_1",
                        "sessionID": "ses_1",
                        "command": asked,
                        "status": "running",
                    }],
                });
                Ok((200, body.to_string().into_bytes()))
            })
        }))
    }

    fn fixed_random() -> RandomBytes {
        Arc::new(|bytes: &mut [u8]| bytes.fill(7))
    }

    fn make_server(
        url: &str,
        environment: ProcessEnv,
        runtime: OpenCode2Runtime,
    ) -> OpenCode2Server {
        OpenCode2Server::make(
            OpenCode2ServerInput {
                binary_path: "opencode".to_string(),
                server_url: url.to_string(),
                server_password: "secret".to_string(),
                directory: "/project".to_string(),
                environment,
                prepare_environment: None,
                environment_key: None,
            },
            api_client(),
            client(),
            &fixed_random(),
            runtime,
        )
    }

    async fn version_of(server: &OpenCode2Server) -> Result<String, String> {
        server
            .with_connection(|connection| async move { Ok::<_, String>(connection.version) })
            .await
            .map_err(|error| match error {
                TreeError::Runtime(error) => error.detail,
                TreeError::Use(error) => error,
            })
    }

    #[tokio::test]
    async fn error_details_never_include_the_server_url() {
        let with_secrets = |url: &str| {
            format!(
                "{}/?token=query-secret",
                url.replace("http://", "http://user:url-secret@")
            )
        };
        let mut hanging = make_server(
            &with_secrets(&{
                // Accepts and never answers.
                let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
                let url = format!("http://{}", listener.local_addr().expect("address"));
                tokio::spawn(async move {
                    let mut held = Vec::new();
                    while let Ok((stream, _)) = listener.accept().await {
                        held.push(stream);
                    }
                });
                url
            }),
            ProcessEnv::new(),
            no_runtime(),
        );
        Arc::get_mut(&mut hanging.verified)
            .expect("unshared")
            .timeout = Duration::from_millis(20);
        let mut details = Vec::new();
        for url in [
            "http://127.0.0.1:1".to_string(),
            serve_fixed(401, "text/plain", "").await,
            serve_fixed(502, "text/plain", "").await,
            serve_fixed(200, "text/html", SPA_BODY).await,
        ] {
            let server = make_server(&with_secrets(&url), ProcessEnv::new(), no_runtime());
            details.push(version_of(&server).await.expect_err("fails"));
        }
        details.push(version_of(&hanging).await.expect_err("times out"));
        assert_eq!(
            details,
            [
                "Could not reach the OpenCode server.",
                "The OpenCode server rejected the server password.",
                "The OpenCode server returned HTTP 502.",
                "The server is not an OpenCode 2 server.",
                "Timed out waiting for the OpenCode server.",
            ]
        );
        for detail in details {
            assert!(!detail.contains("url-secret"));
            assert!(!detail.contains("query-secret"));
            assert!(!detail.contains("127.0.0.1"));
        }
    }

    #[tokio::test]
    async fn reverifies_after_forgetting_so_a_replaced_services_version_is_seen() {
        let version = Arc::new(Mutex::new("2.2.4"));
        let answered = Arc::clone(&version);
        let url = serve(Arc::new(move |_| {
            let version = *answered.lock().expect("version");
            let body =
                format!(r#"{{"version":"{version}","pid":1,"urls":[],"paths":{{"tmp":"/tmp"}}}}"#);
            (200, "application/json", body)
        }))
        .await;
        let server = make_server(&url, ProcessEnv::new(), no_runtime());
        let mut connections = server.connections();
        let before = version_of(&server).await.expect("first");
        *version.lock().expect("version") = "2.2.5";
        let cached = version_of(&server).await.expect("cached");
        server.forget();
        let after = version_of(&server).await.expect("after");
        assert_eq!([before, cached, after], ["2.2.4", "2.2.4", "2.2.5"]);
        assert_eq!(connections.try_recv().expect("first").version, "2.2.4");
        assert_eq!(connections.try_recv().expect("second").version, "2.2.5");
        assert!(connections.try_recv().is_err());
    }

    #[test]
    fn hands_the_spawned_server_only_the_t3_password() {
        let ambient = |value: &str| Some(value.to_string());
        let environment = server_environment(
            &HashMap::from([
                ("PATH".to_string(), ambient("/bin")),
                ("OPENCODE_SERVER_PASSWORD".to_string(), ambient("ambient")),
                ("OPENCODE_PASSWORD".to_string(), ambient("ambient")),
            ]),
            "t3-generated",
        );
        assert_eq!(
            environment,
            HashMap::from([
                ("PATH".to_string(), ambient("/bin")),
                ("OPENCODE_PASSWORD".to_string(), ambient("t3-generated")),
            ])
        );
    }

    #[test]
    fn encodes_passwords_as_unpadded_base64url() {
        assert_eq!(base64_url(&[0xfb, 0xff]), "-_8");
        assert_eq!(base64_url(b"f"), "Zg");
        assert_eq!(generate_password(&fixed_random()).len(), 43);
    }

    // The TS case spawns a fake `opencode` script; here the start slice brings up the same
    // server in-process, taking the password from the environment it is handed.
    #[tokio::test]
    async fn is_ready_once_api_info_accepts_the_generated_password() {
        let starts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&starts);
        let mut runtime = no_runtime();
        runtime.start = Arc::new(move |_, _, _, environment, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let environment = environment.expect("environment");
                assert!(!environment.contains_key("OPENCODE_SERVER_PASSWORD"));
                let password = environment["OPENCODE_PASSWORD"].clone().expect("password");
                let expected = basic_authorization(&password);
                let url = serve(Arc::new(move |head: &str| {
                    if head.contains(&expected) {
                        let body =
                            r#"{"version":"2.0.18","pid":1,"urls":[],"paths":{"tmp":"/tmp"}}"#;
                        (200, "application/json", body.to_string())
                    } else {
                        (401, "application/json", UNAUTHORIZED_BODY.to_string())
                    }
                }))
                .await;
                Ok(OpenCodeServerProcess {
                    url,
                    server_password: None,
                    version: String::new(),
                })
            })
        });
        let server = make_server(
            "",
            HashMap::from([(
                "OPENCODE_SERVER_PASSWORD".to_string(),
                Some("ambient".to_string()),
            )]),
            runtime,
        );
        let lend =
            || server.with_connection(|connection| async move { Ok::<_, String>(connection) });
        let first = lend().await.expect("first");
        let second = lend().await.expect("second");
        assert_eq!(first.version, "2.0.18");
        assert!(!first.external);
        assert!(Arc::ptr_eq(&first.api, &second.api));
        let jobs = first.api.shell_jobs("ses_1").await.expect("jobs");
        let generated = generate_password(&fixed_random());
        assert_eq!(
            jobs.data[0].command,
            format!(
                "{}/api/experimental/job {}",
                first.url,
                basic_authorization(&generated)
            )
        );
        assert!(first.process_exit.is_some());
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        server.close().await;
    }
}
