#![allow(dead_code)]

//! Port of `apps/server/src/provider/CodexManagedTokenBroker.ts`: a server-owned private pipe or
//! Unix socket, never a public listener.

use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::sync::watch;

use crate::provider::codex_managed_token_protocol::{
    COMMAND_TIMEOUT_MS, REQUEST_BYTES, RESPONSE_BYTES, Request, Response, SOCKET_IDLE_MS,
    read_frame, write_frame,
};

const MAX_CONNECTIONS: usize = 32;
const MAX_JOBS: usize = 16;
/// Stay below macOS's 104-byte and Linux's 108-byte sockaddr_un limits, including NUL.
#[cfg(unix)]
const UNIX_SOCKET_PATH_BYTES: usize = 100;
const PROVIDER_SLUG_MAX_CHARS: usize = 64;
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(50);
const REQUEST_FIELDS: [&str; 4] = ["version", "instanceId", "environmentId", "profileKey"];

/// `BrokerStartError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerStartError {
    pub cause: String,
}

impl BrokerStartError {
    fn new(cause: impl fmt::Display) -> Self {
        Self {
            cause: cause.to_string(),
        }
    }
}

impl fmt::Display for BrokerStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Could not start the private managed token listener.")
    }
}

impl std::error::Error for BrokerStartError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexChatGptAuthInput {
    pub instance_id: String,
    pub expected_profile_key: String,
}

/// `makeCodexChatGptAuth(input)`, then `auth.access`, answering the access token. The broker drops
/// the future after `COMMAND_TIMEOUT_MS`, so a started token rotation must be saved by a task of
/// its own.
pub type CodexChatGptAuthAccess =
    Arc<dyn Fn(CodexChatGptAuthInput) -> BoxFuture<'static, Result<String, String>> + Send + Sync>;

/// A `FiberSet`'s size, with the `awaitEmpty` and admission limit built on it.
#[derive(Clone)]
struct Admitted(Arc<watch::Sender<usize>>);

struct AdmittedGuard(Admitted);

impl Drop for AdmittedGuard {
    fn drop(&mut self) {
        self.0.0.send_modify(|count| *count -= 1);
    }
}

impl Admitted {
    fn new() -> Self {
        Self(Arc::new(watch::Sender::new(0)))
    }

    fn admit(&self, limit: usize) -> Option<AdmittedGuard> {
        self.0
            .send_if_modified(|count| {
                let admitted = *count < limit;
                *count += usize::from(admitted);
                admitted
            })
            .then(|| AdmittedGuard(self.clone()))
    }

    async fn await_empty(&self) {
        // The sender is borrowed for the whole wait, so the channel cannot close.
        let _ = self.0.subscribe().wait_for(|count| *count == 0).await;
    }
}

async fn signalled(flag: &mut watch::Receiver<bool>) {
    // A dropped sender means the broker is gone, which closes it too.
    let _ = flag.wait_for(|set| *set).await;
}

pub(crate) fn is_provider_instance_id(value: &str) -> bool {
    value.len() <= PROVIDER_SLUG_MAX_CHARS
        && value.starts_with(|first: char| first.is_ascii_alphabetic())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `Protocol.Request` with its branded ids and `onExcessProperty: "error"`.
fn decode_request(frame: &str) -> Option<Request> {
    let value: Value = serde_json::from_str(frame).ok()?;
    let has_excess = value
        .as_object()?
        .keys()
        .any(|key| !REQUEST_FIELDS.contains(&key.as_str()));
    if has_excess {
        return None;
    }
    let mut request: Request = serde_json::from_value(value).ok()?;
    request.instance_id = js_trim(&request.instance_id).to_owned();
    request.environment_id = js_trim(&request.environment_id).to_owned();
    (is_provider_instance_id(&request.instance_id) && !request.environment_id.is_empty())
        .then_some(request)
}

#[cfg(unix)]
mod listener {
    use std::fs::{self, DirBuilder, Metadata, Permissions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use tokio::net::{UnixListener, UnixStream};

    use super::UNIX_SOCKET_PATH_BYTES;

    const DIRECTORY_ATTEMPTS: usize = 16;

    pub(super) struct OwnedEndpoint {
        pub endpoint: String,
        directory: PathBuf,
        created: Metadata,
    }

    /// Node's `os.tmpdir()`.
    fn tmpdir() -> PathBuf {
        ["TMPDIR", "TMP", "TEMP"]
            .into_iter()
            .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))
            .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
    }

    fn is_real_directory(metadata: &Metadata) -> bool {
        metadata.is_dir() && !metadata.file_type().is_symlink()
    }

    fn make_private_directory(parent: &Path) -> io::Result<PathBuf> {
        for _ in 0..DIRECTORY_ATTEMPTS {
            let suffix = uuid::Uuid::new_v4().simple().to_string();
            let directory = parent.join(format!("t3-token-{}", &suffix[..8]));
            match DirBuilder::new().mode(0o700).create(&directory) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                created => return created.map(|()| directory),
            }
        }
        Err(io::Error::other("Could not create the IPC directory"))
    }

    pub(super) fn acquire_directory(candidate: &Path, uid: u32) -> io::Result<OwnedEndpoint> {
        let parent = fs::canonicalize(candidate)?;
        let stat = fs::symlink_metadata(&parent)?;
        let closed_to_others = stat.mode() & 0o022 == 0;
        let trusted = (stat.uid() == uid && closed_to_others)
            || (stat.uid() == 0 && (closed_to_others || stat.mode() & 0o1000 != 0));
        if !is_real_directory(&stat) || !trusted {
            return Err(io::Error::other("Untrusted IPC parent"));
        }
        let directory = make_private_directory(&parent)?;
        protect_directory(&directory, uid).inspect_err(|_| {
            // The first failure is the one to report.
            let _ = fs::remove_dir(&directory);
        })
    }

    fn protect_directory(directory: &Path, uid: u32) -> io::Result<OwnedEndpoint> {
        fs::set_permissions(directory, Permissions::from_mode(0o700))?;
        let created = fs::symlink_metadata(directory)?;
        if !is_real_directory(&created) || created.uid() != uid || created.mode() & 0o777 != 0o700 {
            return Err(io::Error::other("Unprotected IPC directory"));
        }
        let endpoint = directory.join("s").to_string_lossy().into_owned();
        if endpoint.len() > UNIX_SOCKET_PATH_BYTES {
            return Err(io::Error::other("IPC path too long"));
        }
        Ok(OwnedEndpoint {
            endpoint,
            directory: directory.to_path_buf(),
            created,
        })
    }

    pub(super) fn own_endpoint() -> io::Result<OwnedEndpoint> {
        let uid = ortres_shared::host_process::user_id()
            .ok_or_else(|| io::Error::other("Missing IPC owner"))?;
        acquire_directory(&tmpdir(), uid).or_else(|_| acquire_directory(Path::new("/tmp"), uid))
    }

    impl OwnedEndpoint {
        /// Never recursively remove a replaced directory or another process's files.
        pub(super) fn release(&self) {
            let is_own = fs::symlink_metadata(&self.directory).is_ok_and(|current| {
                current.dev() == self.created.dev()
                    && current.ino() == self.created.ino()
                    && !current.file_type().is_symlink()
            });
            if is_own {
                let _ = fs::remove_dir(&self.directory);
            }
        }
    }

    pub(super) struct Listener {
        listener: UnixListener,
        endpoint: String,
    }

    impl Listener {
        pub(super) fn bind(endpoint: &str) -> io::Result<Self> {
            let bound = Self {
                listener: UnixListener::bind(endpoint)?,
                endpoint: endpoint.to_owned(),
            };
            fs::set_permissions(endpoint, Permissions::from_mode(0o600))?;
            Ok(bound)
        }

        pub(super) async fn accept(&mut self) -> io::Result<UnixStream> {
            Ok(self.listener.accept().await?.0)
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.endpoint);
        }
    }
}

#[cfg(windows)]
mod listener {
    use std::io;

    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    pub(super) struct OwnedEndpoint {
        pub endpoint: String,
    }

    pub(super) fn own_endpoint() -> io::Result<OwnedEndpoint> {
        Ok(OwnedEndpoint {
            endpoint: format!(r"\\.\pipe\t3-token-{}", uuid::Uuid::new_v4()),
        })
    }

    impl OwnedEndpoint {
        pub(super) fn release(&self) {}
    }

    pub(super) struct Listener {
        endpoint: String,
        /// The instance the next client connects to; the name exists only while one is open.
        next: Option<NamedPipeServer>,
    }

    impl Listener {
        pub(super) fn bind(endpoint: &str) -> io::Result<Self> {
            let first = ServerOptions::new()
                .first_pipe_instance(true)
                .create(endpoint)?;
            Ok(Self {
                endpoint: endpoint.to_owned(),
                next: Some(first),
            })
        }

        pub(super) async fn accept(&mut self) -> io::Result<NamedPipeServer> {
            let server = match self.next.take() {
                Some(server) => server,
                None => ServerOptions::new().create(&self.endpoint)?,
            };
            let connected = server.connect().await;
            self.next = ServerOptions::new().create(&self.endpoint).ok();
            connected.map(|()| server)
        }
    }
}

use listener::{Listener, OwnedEndpoint, own_endpoint};

#[derive(Clone)]
struct Broker {
    environment_id: Arc<str>,
    access: CodexChatGptAuthAccess,
    connections: Admitted,
    jobs: Admitted,
    closing: watch::Receiver<bool>,
}

impl Broker {
    async fn serve<S>(mut self, mut socket: S, connection: AdmittedGuard)
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        // Windows pipes permit read-only peers by default; send no bytes until a complete request.
        let frame = tokio::select! {
            biased;
            () = signalled(&mut self.closing) => return,
            frame = read_frame(&mut socket, REQUEST_BYTES, SOCKET_IDLE_MS) => frame,
        };
        let Some(request) = frame.ok().and_then(|frame| decode_request(&frame)) else {
            return;
        };
        if *self.closing.borrow() || request.environment_id != *self.environment_id {
            return;
        }
        let Some(job) = self.jobs.admit(MAX_JOBS) else {
            return;
        };
        tokio::spawn(self.run_job(socket, connection, request, job));
    }

    async fn run_job<S>(
        mut self,
        mut socket: S,
        connection: AdmittedGuard,
        request: Request,
        _job: AdmittedGuard,
    ) where
        S: AsyncRead + AsyncWrite + Unpin + Send,
    {
        // Retire abandoned permit waits.
        let access = tokio::time::timeout(
            Duration::from_millis(COMMAND_TIMEOUT_MS),
            (self.access)(CodexChatGptAuthInput {
                instance_id: request.instance_id,
                expected_profile_key: request.profile_key,
            }),
        );
        tokio::pin!(access);
        let token = tokio::select! {
            token = &mut access => token,
            () = peer_gone(&mut socket, &mut self.closing) => {
                // The peer's slot is free again, but an accepted rotation still runs to its end.
                drop(socket);
                drop(connection);
                let _ = access.await;
                return;
            }
        };
        let Ok(Ok(token)) = token else { return };
        if token.is_empty() {
            return;
        }
        let Ok(frame) = serde_json::to_string(&Response { token }) else {
            return;
        };
        tokio::select! {
            biased;
            () = signalled(&mut self.closing) => {}
            _ = write_frame(&mut socket, &frame, RESPONSE_BYTES) => {}
        }
    }

    async fn listen(mut self, mut listener: Listener) {
        loop {
            let accepted = tokio::select! {
                biased;
                () = signalled(&mut self.closing) => return,
                accepted = listener.accept() => accepted,
            };
            match accepted {
                Ok(socket) => {
                    if let Some(connection) = self.connections.admit(MAX_CONNECTIONS) {
                        tokio::spawn(self.clone().serve(socket, connection));
                    }
                }
                Err(_) => tokio::time::sleep(ACCEPT_RETRY_DELAY).await,
            }
        }
    }
}

/// Ends when the peer closes its side or the broker closes; bytes after the request are ignored.
async fn peer_gone<S: AsyncRead + Unpin>(socket: &mut S, closing: &mut watch::Receiver<bool>) {
    let mut ignored = [0u8; 256];
    let hung_up = async { while matches!(socket.read(&mut ignored).await, Ok(1..)) {} };
    tokio::select! {
        () = signalled(closing) => {}
        () = hung_up => {}
    }
}

/// `CodexManagedTokenBroker`. Dropping it closes the listener in the background; `close` also
/// waits until accepted rotations are done.
pub struct CodexManagedTokenBroker {
    endpoint: Result<String, BrokerStartError>,
    jobs: Admitted,
    closing: watch::Sender<bool>,
    closed: watch::Receiver<bool>,
}

impl CodexManagedTokenBroker {
    /// `make`. `environment_id` is `ServerEnvironmentIdentity.getEnvironmentId`. Must run inside a
    /// Tokio runtime.
    pub fn make(environment_id: &str, access: CodexChatGptAuthAccess) -> Self {
        let acquired = own_endpoint().and_then(|owned| match Listener::bind(&owned.endpoint) {
            Ok(listener) => Ok((owned, listener)),
            Err(error) => {
                owned.release();
                Err(error)
            }
        });
        Self::start(environment_id, access, acquired)
    }

    fn start(
        environment_id: &str,
        access: CodexChatGptAuthAccess,
        acquired: io::Result<(OwnedEndpoint, Listener)>,
    ) -> Self {
        let jobs = Admitted::new();
        let (closing, closing_rx) = watch::channel(false);
        let (closed_tx, closed) = watch::channel(false);
        let endpoint = match acquired {
            Err(error) => {
                closed_tx.send_replace(true);
                Err(BrokerStartError::new(error))
            }
            Ok((owned, listener)) => {
                let broker = Broker {
                    environment_id: environment_id.into(),
                    access,
                    connections: Admitted::new(),
                    jobs: jobs.clone(),
                    closing: closing_rx,
                };
                let endpoint = owned.endpoint.clone();
                tokio::spawn(async move {
                    let (connections, jobs) = (broker.connections.clone(), broker.jobs.clone());
                    broker.listen(listener).await;
                    // A connection admits its job before it ends, so this order misses none.
                    connections.await_empty().await;
                    jobs.await_empty().await;
                    owned.release();
                    closed_tx.send_replace(true);
                });
                Ok(endpoint)
            }
        };
        Self {
            endpoint,
            jobs,
            closing,
            closed,
        }
    }

    pub fn endpoint(&self) -> Result<String, BrokerStartError> {
        self.endpoint.clone()
    }

    pub async fn await_idle(&self) {
        self.jobs.await_empty().await;
    }

    /// The scope's finalizer: refuse new work, then drain accepted rotations.
    pub async fn close(&self) {
        self.closing.send_replace(true);
        signalled(&mut self.closed.clone()).await;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures::FutureExt as _;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use tokio::io::AsyncWriteExt as _;
    use tokio::sync::{Semaphore, mpsc};

    use super::*;

    const ENVIRONMENT: &str = "00000000-0000-4000-8000-000000000001";

    #[cfg(windows)]
    pub(crate) type Client = tokio::net::windows::named_pipe::NamedPipeClient;
    #[cfg(unix)]
    pub(crate) type Client = tokio::net::UnixStream;

    #[cfg(windows)]
    pub(crate) async fn connect(endpoint: &str) -> Client {
        const ERROR_PIPE_BUSY: i32 = 231;
        loop {
            match tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint) {
                Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tokio::task::yield_now().await;
                }
                client => return client.expect("connect"),
            }
        }
    }

    #[cfg(unix)]
    pub(crate) async fn connect(endpoint: &str) -> Client {
        Client::connect(endpoint).await.expect("connect")
    }

    fn request() -> Value {
        json!({
            "version": 1,
            "instanceId": "codex_work",
            "environmentId": ENVIRONMENT,
            "profileKey": "a".repeat(64),
        })
    }

    /// Everything the broker answers until it hangs up.
    async fn answer(client: &mut Client) -> String {
        let mut bytes = Vec::new();
        // A pipe or socket closed by the broker may end with an error instead of an EOF.
        let _ = client.read_to_end(&mut bytes).await;
        String::from_utf8(bytes).expect("utf-8 answer")
    }

    pub(crate) async fn ask(endpoint: &str, request: &str) -> String {
        let mut client = connect(endpoint).await;
        client
            .write_all(format!("{request}\n").as_bytes())
            .await
            .expect("send");
        answer(&mut client).await
    }

    fn answering(token: Result<&str, &str>) -> (CodexChatGptAuthAccess, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let token = token.map(str::to_owned).map_err(str::to_owned);
        let access: CodexChatGptAuthAccess = Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            std::future::ready(token.clone()).boxed()
        });
        (access, calls)
    }

    /// An `access` that announces itself, then waits for a permit.
    fn gated() -> (
        CodexChatGptAuthAccess,
        mpsc::UnboundedReceiver<()>,
        Arc<Semaphore>,
    ) {
        let (entered, entries) = mpsc::unbounded_channel();
        let gate = Arc::new(Semaphore::new(0));
        let release = Arc::clone(&gate);
        let access: CodexChatGptAuthAccess = Arc::new(move |_| {
            let (entered, release) = (entered.clone(), Arc::clone(&release));
            async move {
                entered.send(()).map_err(|error| error.to_string())?;
                release
                    .acquire()
                    .await
                    .map_err(|error| error.to_string())?
                    .forget();
                Ok("late".to_owned())
            }
            .boxed()
        });
        (access, entries, gate)
    }

    #[tokio::test]
    async fn answers_the_access_token_of_the_requested_profile() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let access: CodexChatGptAuthAccess = Arc::new(move |input| {
            seen.lock().unwrap().push(input);
            std::future::ready(Ok("access".to_owned())).boxed()
        });
        let broker = CodexManagedTokenBroker::make(ENVIRONMENT, access);
        let endpoint = broker.endpoint().expect("endpoint");
        assert_eq!(
            ask(&endpoint, &request().to_string()).await,
            "{\"token\":\"access\"}\n"
        );
        assert_eq!(
            *asked.lock().unwrap(),
            [CodexChatGptAuthInput {
                instance_id: "codex_work".to_owned(),
                expected_profile_key: "a".repeat(64),
            }]
        );
        broker.close().await;
    }

    #[tokio::test]
    async fn hangs_up_on_invalid_requests_without_reading_credentials() {
        let (access, calls) = answering(Ok("access"));
        let broker = CodexManagedTokenBroker::make(ENVIRONMENT, access);
        let endpoint = broker.endpoint().expect("endpoint");
        let with = |key: &str, value: Value| {
            let mut changed = request();
            changed[key] = value;
            changed.to_string()
        };
        for invalid in [
            "not json".to_owned(),
            "[]".to_owned(),
            with("extra", json!(true)),
            with("version", json!(2)),
            with("instanceId", json!("9codex")),
            with("instanceId", json!("codex work")),
            with("instanceId", json!("c".repeat(65))),
            with("environmentId", json!("  ")),
            with("environmentId", json!("another-environment")),
            with("profileKey", json!("short")),
        ] {
            assert_eq!(ask(&endpoint, &invalid).await, "", "{invalid}");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        // Ids are trimmed the way `TrimmedString` decodes them.
        let padded = with("environmentId", json!(format!(" {ENVIRONMENT} ")));
        assert_eq!(ask(&endpoint, &padded).await, "{\"token\":\"access\"}\n");
        broker.close().await;
    }

    #[tokio::test]
    async fn sends_nothing_when_access_fails_or_has_no_token() {
        for outcome in [Err("signed out"), Ok("")] {
            let (access, calls) = answering(outcome);
            let broker = CodexManagedTokenBroker::make(ENVIRONMENT, access);
            let endpoint = broker.endpoint().expect("endpoint");
            assert_eq!(ask(&endpoint, &request().to_string()).await, "");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            broker.close().await;
        }
    }

    #[tokio::test]
    async fn closing_hangs_up_at_once_but_drains_the_accepted_rotation() {
        let (access, mut entries, gate) = gated();
        let broker = CodexManagedTokenBroker::make(ENVIRONMENT, access);
        let mut client = connect(&broker.endpoint().expect("endpoint")).await;
        client
            .write_all(format!("{}\n", request()).as_bytes())
            .await
            .expect("send");
        entries.recv().await.expect("access started");
        let close = broker.close();
        tokio::pin!(close);
        assert!(close.as_mut().now_or_never().is_none());
        assert_eq!(answer(&mut client).await, "");
        assert!(close.as_mut().now_or_never().is_none());
        gate.add_permits(1);
        close.await;
        broker.await_idle().await;
    }

    #[tokio::test]
    async fn a_peer_that_hangs_up_does_not_stop_its_rotation() {
        let (access, mut entries, gate) = gated();
        let broker = CodexManagedTokenBroker::make(ENVIRONMENT, access);
        let mut client = connect(&broker.endpoint().expect("endpoint")).await;
        client
            .write_all(format!("{}\n", request()).as_bytes())
            .await
            .expect("send");
        entries.recv().await.expect("access started");
        drop(client);
        let idle = broker.await_idle();
        tokio::pin!(idle);
        assert!(idle.as_mut().now_or_never().is_none());
        gate.add_permits(1);
        idle.await;
        broker.close().await;
    }

    #[tokio::test]
    async fn refuses_a_job_past_the_limit() {
        let (access, mut entries, gate) = gated();
        let broker = CodexManagedTokenBroker::make(ENVIRONMENT, access);
        let endpoint = broker.endpoint().expect("endpoint");
        let frame = format!("{}\n", request());
        let mut clients = Vec::new();
        for _ in 0..MAX_JOBS {
            let mut client = connect(&endpoint).await;
            client.write_all(frame.as_bytes()).await.expect("send");
            entries.recv().await.expect("access started");
            clients.push(client);
        }
        assert_eq!(ask(&endpoint, &request().to_string()).await, "");
        gate.add_permits(MAX_JOBS);
        for client in &mut clients {
            assert_eq!(answer(client).await, "{\"token\":\"late\"}\n");
        }
        broker.close().await;
    }

    #[test]
    fn admits_no_more_than_the_limit_and_frees_a_slot_on_drop() {
        let connections = Admitted::new();
        let mut held: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| connections.admit(MAX_CONNECTIONS).expect("slot"))
            .collect();
        assert!(connections.admit(MAX_CONNECTIONS).is_none());
        held.pop();
        assert!(connections.admit(MAX_CONNECTIONS).is_some());
    }

    #[tokio::test]
    async fn a_listener_that_cannot_start_fails_the_endpoint_only() {
        let (access, _) = answering(Ok("access"));
        let broker = CodexManagedTokenBroker::start(
            ENVIRONMENT,
            access,
            Err(io::Error::other("Untrusted IPC parent")),
        );
        let error = broker.endpoint().expect_err("no listener");
        assert_eq!(error.cause, "Untrusted IPC parent");
        assert_eq!(
            error.to_string(),
            "Could not start the private managed token listener."
        );
        broker.await_idle().await;
        broker.close().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_pipe_name_that_is_taken_cannot_be_bound_again() {
        let owned = own_endpoint().expect("endpoint");
        let _first = Listener::bind(&owned.endpoint).expect("first");
        assert!(Listener::bind(&owned.endpoint).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_socket_is_private_and_removed_with_its_directory() {
        use std::os::unix::fs::PermissionsExt as _;

        let (access, _) = answering(Ok("access"));
        let broker = CodexManagedTokenBroker::make(ENVIRONMENT, access);
        let endpoint = std::path::PathBuf::from(broker.endpoint().expect("endpoint"));
        let directory = endpoint.parent().expect("directory").to_path_buf();
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&directory), mode(&endpoint)), (0o700, 0o600));
        broker.close().await;
        assert!(!directory.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_parent_others_can_write_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;

        let uid = ortres_shared::host_process::user_id().expect("uid");
        let parent = tempfile::tempdir().expect("temp dir");
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let error = listener::acquire_directory(parent.path(), uid)
            .err()
            .expect("refused");
        assert_eq!(error.to_string(), "Untrusted IPC parent");
        let long = parent.path().join("d".repeat(UNIX_SOCKET_PATH_BYTES));
        std::fs::create_dir(&long).unwrap();
        std::fs::set_permissions(&long, std::fs::Permissions::from_mode(0o700)).unwrap();
        let error = listener::acquire_directory(&long, uid)
            .err()
            .expect("refused");
        assert_eq!(error.to_string(), "IPC path too long");
        assert_eq!(std::fs::read_dir(&long).unwrap().count(), 0);
    }
}
