#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `packages/provider-acp-registry/src/server/auth.test.ts`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::StreamExt;
use ortres_shared::pty_adapter::{PtyExitEvent, PtySpawnError};
use pretty_assertions::assert_eq;

use super::*;
use crate::provider_core::server_provider_auth_flow::{
    ProviderAuthBrowserAction, ProviderAuthRespondInput, ProviderAuthStartOptions,
    ProviderAuthState, ProviderAuthTerminalSize,
};

const INSTANCE_ID: &str = "acp-auth-test";
/// Only bounds a hanging test.
const HANG: Duration = Duration::from_secs(20);

fn browser_method() -> Value {
    json!({ "id": "browser", "name": "Browser", "type": "agent" })
}

fn terminal_method() -> Value {
    json!({
        "id": "terminal",
        "name": "Terminal",
        "type": "terminal",
        "args": ["login"],
        "env": { "LOGIN": "yes", "OVERRIDE": "method" },
    })
}

fn strings(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

type DataCallback = Box<dyn Fn(Vec<u8>) + Send + Sync>;
type ExitCallback = Box<dyn Fn(PtyExitEvent) + Send + Sync>;

struct Shared {
    method: Value,
    fail_verification: bool,
    authenticate_error: Option<AcpError>,
    logout_error: Mutex<Option<AcpError>>,
    verify: watch::Sender<bool>,
    changed: Mutex<Vec<bool>>,
    closed: Mutex<Vec<usize>>,
    authenticated: Mutex<Vec<String>>,
    started: Mutex<Vec<usize>>,
    runtimes: AtomicUsize,
    version: Mutex<String>,
    terminal_spawn: Mutex<Option<PtySpawnInput>>,
    data: Mutex<Option<DataCallback>>,
    exit: Mutex<Option<ExitCallback>>,
    killed: AtomicBool,
    closed_before_terminal: AtomicBool,
    written: Mutex<Vec<Vec<u8>>>,
    sizes: Mutex<Vec<(u16, u16)>>,
}

struct FakeRuntime {
    shared: Arc<Shared>,
    id: usize,
    elicitation: Mutex<Option<ElicitationHandler>>,
}

impl Runtime for FakeRuntime {
    fn initialize(&self) -> BoxFuture<'_, Result<Value, AcpError>> {
        let mut method = self.shared.method.clone();
        let name = format!(
            "{} {}",
            method["name"].as_str().unwrap(),
            lock(&self.shared.version)
        );
        method["name"] = Value::String(name);
        Box::pin(std::future::ready(Ok(json!({
            "protocolVersion": 2,
            "agentCapabilities": {},
            "authMethods": [method],
        }))))
    }

    fn authenticate<'a>(
        &'a self,
        method_id: &'a str,
    ) -> Option<BoxFuture<'a, Result<(), AcpError>>> {
        Some(Box::pin(async move {
            lock(&self.shared.authenticated).push(method_id.to_owned());
            if let Some(error) = &self.shared.authenticate_error {
                return Err(error.clone());
            }
            let elicitation = lock(&self.elicitation).clone();
            if let Some(elicitation) = elicitation {
                elicitation(json!({
                    "mode": "url",
                    "url": "https://example.com/login",
                    "elicitationId": "consent",
                    "requestId": "login",
                    "message": "Sign in",
                }))
                .await;
            }
            Ok(())
        }))
    }

    fn start(&self) -> BoxFuture<'_, Result<AcpSessionRuntimeStartResult, AcpError>> {
        Box::pin(async move {
            lock(&self.shared.started).push(self.id);
            self.shared
                .verify
                .subscribe()
                .wait_for(|verified| *verified)
                .await
                .unwrap();
            if self.shared.fail_verification {
                return Err(request_error("Authentication required"));
            }
            Ok(AcpSessionRuntimeStartResult {
                session_id: "verified".to_owned(),
                initialize_result: json!({}),
                session_setup_result: json!({ "sessionId": "verified" }),
            })
        })
    }

    fn handle_elicitation(&self, handler: ElicitationHandler) {
        *lock(&self.elicitation) = Some(handler);
    }

    fn logout(&self) -> BoxFuture<'_, Result<(), AcpError>> {
        let refused = lock(&self.shared.logout_error).clone();
        Box::pin(std::future::ready(refused.map_or(Ok(()), Err)))
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        lock(&self.shared.closed).push(self.id);
        Box::pin(std::future::ready(()))
    }
}

struct FakeRuntimes(Arc<Shared>);

impl AcpAuthRuntimeFactory for FakeRuntimes {
    fn build(
        &self,
        _options: AcpSessionRuntimeOptions,
    ) -> BoxFuture<'_, Result<Arc<dyn Runtime>, AcpError>> {
        let runtime: Arc<dyn Runtime> = Arc::new(FakeRuntime {
            shared: Arc::clone(&self.0),
            id: self.0.runtimes.fetch_add(1, Ordering::SeqCst) + 1,
            elicitation: Mutex::new(None),
        });
        Box::pin(std::future::ready(Ok(runtime)))
    }
}

struct FakeCatalog(Arc<Shared>);

impl AcpRegistryCatalog for FakeCatalog {
    fn resolve<'a>(
        &'a self,
        _settings: &'a AcpRegistrySettings,
        _cwd: &'a str,
        _environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        Box::pin(std::future::ready(Ok(ResolvedAcpRegistryAgent {
            agent: None,
            distribution: "binary".to_owned(),
            spawn: AcpSpawnInput {
                command: "/managed/agent".to_owned(),
                args: vec!["--acp".to_owned()],
                cwd: "/workspace".to_owned(),
                env: Some(strings(&[
                    ("OVERRIDE", "spawn"),
                    ("AGENT_HOME", "/custom/home"),
                ])),
                extend_env: None,
                shell: None,
            },
        })))
    }
}

impl AcpRegistryAuthCatalog for FakeCatalog {
    fn inspect<'a>(
        &'a self,
        _settings: &'a AcpRegistrySettings,
        _environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<AcpRegistryInspection, AcpRegistryError>> {
        Box::pin(std::future::ready(Ok(AcpRegistryInspection::Ready {
            agent_id: "test-agent".to_owned(),
            version: Some(lock(&self.0.version).clone()),
            distribution: "binary".to_owned(),
            documentation_url: None,
        })))
    }
}

struct FakePty(Arc<Shared>);
struct FakeProcess(Arc<Shared>);

impl PtyAdapter for FakePty {
    fn spawn(&self, input: &PtySpawnInput) -> Result<Box<dyn PtyProcess>, PtySpawnError> {
        *lock(&self.0.terminal_spawn) = Some(input.clone());
        let runtimes = self.0.runtimes.load(Ordering::SeqCst);
        self.0
            .closed_before_terminal
            .store(lock(&self.0.closed).contains(&runtimes), Ordering::SeqCst);
        Ok(Box::new(FakeProcess(Arc::clone(&self.0))))
    }
}

impl PtyProcess for FakeProcess {
    fn pid(&self) -> i64 {
        123
    }
    fn write(&self, data: &[u8]) {
        lock(&self.0.written).push(data.to_vec());
    }
    fn resize(&self, cols: u16, rows: u16) {
        lock(&self.0.sizes).push((cols, rows));
    }
    fn kill(&self, _signal: Option<&str>) {
        self.0.killed.store(true, Ordering::SeqCst);
    }
    fn on_data(&self, callback: DataCallback) -> Box<dyn Fn() + Send + Sync> {
        *lock(&self.0.data) = Some(callback);
        let shared = Arc::clone(&self.0);
        Box::new(move || *lock(&shared.data) = None)
    }
    fn on_exit(&self, callback: ExitCallback) -> Box<dyn Fn() + Send + Sync> {
        *lock(&self.0.exit) = Some(callback);
        let shared = Arc::clone(&self.0);
        Box::new(move || *lock(&shared.exit) = None)
    }
}

struct Harness {
    controller: Controller,
    shared: Arc<Shared>,
    scope: ProviderAuthScope,
}

impl Harness {
    async fn state(&self, predicate: impl Fn(&ProviderAuthState) -> bool) -> ProviderAuthState {
        let mut states = std::pin::pin!(self.controller.subscribe("owner"));
        tokio::time::timeout(HANG, async {
            loop {
                let state = states.next().await.expect("the state stream ended");
                if predicate(&state) {
                    return state;
                }
            }
        })
        .await
        .expect("the test hangs")
    }

    async fn phase(&self, phase: &str) -> ProviderAuthState {
        self.state(|state| state.phase == phase).await
    }

    async fn start(&self, method_id: Option<&str>) -> String {
        let options = ProviderAuthStartOptions {
            method_id: method_id.map(str::to_owned),
            ..ProviderAuthStartOptions::default()
        };
        self.controller
            .start("owner", options)
            .await
            .unwrap()
            .flow_id
            .unwrap()
    }

    async fn respond(
        &self,
        flow_id: &str,
        interaction_id: &str,
        response: ProviderAuthResponse,
    ) -> Result<ProviderAuthState, ProviderSetupError> {
        self.controller
            .respond(
                "owner",
                ProviderAuthRespondInput {
                    instance_id: INSTANCE_ID.to_owned(),
                    flow_id: flow_id.to_owned(),
                    interaction_id: interaction_id.to_owned(),
                    response,
                },
            )
            .await
    }

    fn verify(&self) {
        self.shared.verify.send_replace(true);
    }
    fn data(&self, value: &str) {
        if let Some(callback) = lock(&self.shared.data).as_ref() {
            callback(value.as_bytes().to_vec());
        }
    }
    fn exit(&self, exit_code: i64) {
        if let Some(callback) = lock(&self.shared.exit).as_ref() {
            callback(PtyExitEvent {
                exit_code,
                signal: None,
            });
        }
    }
    fn killed(&self) -> bool {
        self.shared.killed.load(Ordering::SeqCst)
    }
}

async fn harness_with(
    method: Value,
    fail_verification: bool,
    settings: Value,
    instance_id: &str,
    authenticate_error: Option<AcpError>,
) -> Harness {
    let shared = Arc::new(Shared {
        method,
        fail_verification,
        authenticate_error,
        logout_error: Mutex::new(None),
        verify: watch::channel(false).0,
        changed: Mutex::new(Vec::new()),
        closed: Mutex::new(Vec::new()),
        authenticated: Mutex::new(Vec::new()),
        started: Mutex::new(Vec::new()),
        runtimes: AtomicUsize::new(0),
        version: Mutex::new("1.0.0".to_owned()),
        terminal_spawn: Mutex::new(None),
        data: Mutex::new(None),
        exit: Mutex::new(None),
        killed: AtomicBool::new(false),
        closed_before_terminal: AtomicBool::new(false),
        written: Mutex::new(Vec::new()),
        sizes: Mutex::new(Vec::new()),
    });
    let scope = ProviderAuthScope::make();
    let changes = Arc::clone(&shared);
    let controller = make_acp_registry_auth(
        AcpRegistryAuthOptions {
            instance_id: instance_id.to_owned(),
            settings: serde_json::from_value(settings).unwrap(),
            cwd: "/workspace".to_owned(),
            environment: strings(&[("PATH", "/tools"), ("OVERRIDE", "base")]),
            on_changed: Arc::new(move |value| {
                lock(&changes.changed).push(value);
                Box::pin(std::future::ready(()))
            }),
        },
        AcpRegistryAuthServices {
            catalog: Arc::new(FakeCatalog(Arc::clone(&shared))),
            runtimes: Arc::new(FakeRuntimes(Arc::clone(&shared))),
            pty: Some(Arc::new(FakePty(Arc::clone(&shared)))),
            coordinator: None,
        },
        &scope,
    );
    let harness = Harness {
        controller,
        shared,
        scope,
    };
    harness
        .state(|state| {
            state
                .methods
                .as_ref()
                .is_some_and(|methods| !methods.is_empty())
        })
        .await;
    harness
}

async fn harness(method: Value, fail_verification: bool) -> Harness {
    harness_with(
        method,
        fail_verification,
        json!({ "agentId": "test-agent" }),
        INSTANCE_ID,
        None,
    )
    .await
}

fn accept() -> ProviderAuthResponse {
    ProviderAuthResponse::Browser {
        action: ProviderAuthBrowserAction::Accept,
    }
}

fn input(
    data: &str,
    binary: Option<bool>,
    size: Option<ProviderAuthTerminalSize>,
) -> ProviderAuthResponse {
    ProviderAuthResponse::Terminal {
        data: data.to_owned(),
        binary,
        size,
    }
}

fn request_error(message: &str) -> AcpError {
    AcpError {
        tag: "AcpRequestError".to_owned(),
        message: message.to_owned(),
        code: Some(-32000),
        detail: None,
        reply: None,
    }
}

// auth.test.ts:169
#[tokio::test]
async fn keeps_local_credentials_separate_from_a_matching_registry_agent_id() {
    let registry = harness(browser_method(), false).await;
    let local = harness_with(
        browser_method(),
        false,
        json!({ "source": "local", "commandPath": "/different/agent" }),
        "test-agent",
        None,
    )
    .await;
    assert_eq!(
        *registry.controller.credential_binding(),
        CredentialBinding {
            owner: "provider".to_owned(),
            key: "acp:test-agent".to_owned(),
        }
    );
    assert_eq!(
        *local.controller.credential_binding(),
        CredentialBinding {
            owner: "provider".to_owned(),
            key: "acp:local:test-agent".to_owned(),
        }
    );
    registry.scope.close().await;
    local.scope.close().await;
}

// auth.test.ts:189
#[tokio::test]
async fn discovers_methods_then_waits_for_browser_consent_and_session_verification() {
    let h = harness(browser_method(), false).await;
    assert_eq!(*lock(&h.shared.authenticated), Vec::<String>::new());
    assert_eq!(*lock(&h.shared.started), Vec::<usize>::new());
    assert_eq!(*lock(&h.shared.closed), vec![1]);
    let flow_id = h.start(Some("browser")).await;
    let waiting = h.phase("waiting").await;
    assert_eq!(
        waiting.interaction,
        Some(ProviderAuthInteraction::Browser {
            id: "consent".to_owned(),
            url: "https://example.com/login".to_owned(),
            requires_consent: true,
            accepts_callback: None,
        })
    );
    h.respond(&flow_id, "consent", accept()).await.unwrap();
    h.phase("verifying").await;
    assert_eq!(*lock(&h.shared.changed), Vec::<bool>::new());
    h.verify();
    h.phase("succeeded").await;
    assert_eq!(*lock(&h.shared.authenticated), vec!["browser".to_owned()]);
    assert_eq!(*lock(&h.shared.changed), vec![true]);
    assert_eq!(*lock(&h.shared.closed), vec![1, 2]);
    h.controller
        .logout(Box::pin(std::future::ready(Ok(()))))
        .await
        .unwrap();
    assert_eq!(*lock(&h.shared.changed), vec![true, false]);
    h.scope.close().await;
}

#[tokio::test]
async fn keeps_the_agents_refusal_as_the_cause_of_a_failed_sign_out() {
    let h = harness(browser_method(), false).await;
    *lock(&h.shared.logout_error) = Some(AcpError {
        tag: "AcpRequestError".to_owned(),
        message: "logout is not supported".to_owned(),
        code: Some(-32601),
        detail: None,
        reply: Some(json!({ "code": -32601, "message": "logout is not supported" })),
    });
    let error = h
        .controller
        .logout(Box::pin(std::future::ready(Ok(()))))
        .await
        .unwrap_err();
    assert_eq!(error.operation, "logout");
    assert_eq!(
        error.cause.as_deref(),
        Some(&json!({
            "name": "AcpRequestError",
            "message": "logout is not supported",
            "cause": { "code": -32601, "message": "logout is not supported" },
        }))
    );
    h.scope.close().await;
}

// auth.test.ts:221
#[tokio::test]
async fn runs_terminal_auth_with_the_resolved_environment_and_reconnects_to_verify() {
    let h = harness(terminal_method(), false).await;
    let flow_id = h.start(Some("terminal")).await;
    h.phase("waiting").await;
    assert!(h.shared.closed_before_terminal.load(Ordering::SeqCst));
    assert_eq!(
        *lock(&h.shared.terminal_spawn),
        Some(PtySpawnInput {
            shell: "/managed/agent".to_owned(),
            args: Some(vec!["--acp".to_owned(), "login".to_owned()]),
            cwd: "/workspace".to_owned(),
            cols: 80,
            rows: 24,
            env: strings(&[
                ("PATH", "/tools"),
                ("OVERRIDE", "method"),
                ("AGENT_HOME", "/custom/home"),
                ("LOGIN", "yes"),
            ]),
        })
    );
    h.data("Enter code: ");
    let output = h
        .state(|state| {
            matches!(&state.interaction, Some(ProviderAuthInteraction::Terminal { output, .. })
                if output == "Enter code: ")
        })
        .await;
    assert!(matches!(
        output.interaction,
        Some(ProviderAuthInteraction::Terminal {
            output_offset: Some(12),
            ..
        })
    ));
    let size = ProviderAuthTerminalSize {
        cols: 100,
        rows: 30,
    };
    h.respond(&flow_id, "terminal", input("123\r", None, Some(size)))
        .await
        .unwrap();
    h.respond(
        &flow_id,
        "terminal",
        input("\u{1b}[M \u{80}(", Some(true), None),
    )
    .await
    .unwrap();
    assert_eq!(
        *lock(&h.shared.written),
        vec![b"123\r".to_vec(), vec![0x1b, 0x5b, 0x4d, 0x20, 0x80, 0x28]]
    );
    assert_eq!(*lock(&h.shared.sizes), vec![(100, 30)]);
    h.exit(0);
    h.phase("verifying").await;
    assert!(h.killed());
    assert_eq!(*lock(&h.shared.authenticated), Vec::<String>::new());
    h.verify();
    h.phase("succeeded").await;
    assert_eq!(*lock(&h.shared.started), vec![3]);
    assert_eq!(*lock(&h.shared.changed), vec![true]);
    h.scope.close().await;
}

// auth.test.ts:268
#[tokio::test]
async fn cancels_the_login_pty_and_rejects_further_terminal_input() {
    let h = harness(terminal_method(), false).await;
    let flow_id = h.start(None).await;
    h.phase("waiting").await;
    h.controller.cancel("owner", &flow_id).await.unwrap();
    assert!(h.killed());
    assert_eq!(*lock(&h.shared.started), Vec::<usize>::new());
    assert_eq!(*lock(&h.shared.changed), Vec::<bool>::new());
    assert!(
        h.respond(&flow_id, "terminal", input("late\r", None, None))
            .await
            .is_err()
    );
    h.scope.close().await;
}

// auth.test.ts:287
#[tokio::test]
async fn does_not_report_authentication_when_post_login_verification_fails() {
    let h = harness(terminal_method(), true).await;
    h.start(None).await;
    h.phase("waiting").await;
    h.exit(0);
    h.phase("verifying").await;
    h.verify();
    let failed = h.phase("failed").await;
    assert_eq!(*lock(&h.shared.changed), Vec::<bool>::new());
    assert!(h.killed());
    assert_eq!(
        failed.message.as_deref(),
        Some(
            "The provider could not create a session after terminal sign-in. Authentication required"
        )
    );
    h.scope.close().await;
}

// auth.test.ts:304
#[tokio::test]
async fn surfaces_what_the_login_command_printed_when_it_exits_non_zero() {
    let h = harness(terminal_method(), false).await;
    h.start(Some("terminal")).await;
    h.phase("waiting").await;
    h.data("Connect to the VPN, then sign in again.\r\n");
    h.exit(1);
    let failed = h.phase("failed").await;
    assert_eq!(
        failed.message.as_deref(),
        Some(
            "The provider login command did not finish successfully. Connect to the VPN, then sign in again."
        )
    );
    assert_eq!(*lock(&h.shared.changed), Vec::<bool>::new());
    h.scope.close().await;
}

// auth.test.ts:319
#[tokio::test]
async fn surfaces_the_agent_error_message_when_authenticate_fails() {
    let h = harness_with(
        browser_method(),
        false,
        json!({ "agentId": "test-agent" }),
        INSTANCE_ID,
        Some(request_error("Connect to the VPN, then sign in again.")),
    )
    .await;
    h.start(Some("browser")).await;
    let failed = h.phase("failed").await;
    assert_eq!(
        failed.message.as_deref(),
        Some("The ACP agent could not complete sign-in. Connect to the VPN, then sign in again.")
    );
    assert_eq!(*lock(&h.shared.changed), Vec::<bool>::new());
    h.scope.close().await;
}

// auth.test.ts:342
#[tokio::test]
async fn surfaces_the_agent_error_message_when_post_sign_in_verification_fails() {
    let h = harness(browser_method(), true).await;
    let flow_id = h.start(Some("browser")).await;
    h.phase("waiting").await;
    h.respond(&flow_id, "consent", accept()).await.unwrap();
    h.phase("verifying").await;
    h.verify();
    let failed = h.phase("failed").await;
    assert_eq!(
        failed.message.as_deref(),
        Some("The provider could not create a session after sign-in. Authentication required")
    );
    assert_eq!(*lock(&h.shared.changed), Vec::<bool>::new());
    h.scope.close().await;
}

// auth.test.ts:366
#[test]
fn format_failure_detail_handles_all_cause_types_and_formatting_edge_cases() {
    let with_period = "The ACP agent could not complete sign-in.";
    let without_period = "The ACP agent could not complete sign-in";
    let with = |cause: &AcpError| format_failure_detail(with_period, Some(cause));

    assert_eq!(format_failure_detail(with_period, None), with_period);

    let plain = std::io::Error::other("Something broke");
    let text = "string error";
    let object = json!({ "foo": "bar" });
    for cause in [&plain as &dyn Any, &text, &object] {
        assert_eq!(format_failure_detail(with_period, Some(cause)), with_period);
    }

    assert_eq!(with(&request_error("")), with_period);
    assert_eq!(with(&request_error("   \t\n  ")), with_period);

    let valid = request_error("Connect to the VPN, then sign in again.");
    let expected =
        "The ACP agent could not complete sign-in. Connect to the VPN, then sign in again.";
    assert_eq!(with(&valid), expected);
    assert_eq!(
        format_failure_detail(without_period, Some(&valid)),
        expected
    );

    assert_eq!(
        with(&request_error("  Invalid credentials  ")),
        "The ACP agent could not complete sign-in. Invalid credentials"
    );

    assert_eq!(
        with(&request_error(&"A".repeat(600))),
        format!(
            "The ACP agent could not complete sign-in. {}…",
            "A".repeat(500)
        )
    );
}
