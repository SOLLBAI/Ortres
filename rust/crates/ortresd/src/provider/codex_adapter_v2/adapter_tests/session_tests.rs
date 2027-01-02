use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::FutureExt as _;
use futures::future::{BoxFuture, pending, ready};
use ortres_provider::codex_app_server::errors::{
    CodexAppServerError, CodexAppServerTransportOperation,
};
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_inference_gateway::{
    InferenceApiProtocol, ManagedInferenceServer, ManagedServerCredential, ManagedServerResolution,
};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use super::harness::{
    Entry, Gate, Harness, Setup, THREAD_TITLE, answer, caused_by, emit, ensure_input, expect, lock,
    of_type, preamble, refuse, turn_completed, with_id,
};
use crate::provider::codex_gateway::{
    CredentialLease, InferenceGatewayAccess, make_codex_gateway_source,
};
use crate::provider::drivers::codex_driver::check_compatibility;
use crate::provider::model_manifest::BUNDLED_MODEL_MANIFEST;
use crate::provider::provider_compatibility::{package_version, resolve_provider_compatibility};

/// Holds the script at `label`: `reached` gets a permit there, and `release` lets it go on.
struct Hold {
    reached: Arc<Semaphore>,
    release: Arc<Semaphore>,
}

impl Hold {
    fn at(label: &'static str) -> (Self, Gate) {
        let hold = Self {
            reached: Arc::new(Semaphore::new(0)),
            release: Arc::new(Semaphore::new(0)),
        };
        let (reached, release) = (Arc::clone(&hold.reached), Arc::clone(&hold.release));
        let gate: Gate = Arc::new(move |at| {
            if at != label {
                return ready(()).boxed();
            }
            reached.add_permits(1);
            let release = Arc::clone(&release);
            async move { release.acquire().await.unwrap().forget() }.boxed()
        });
        (hold, gate)
    }
}

/// The script stops at `initialize` for good.
fn never_initializes() -> Gate {
    Arc::new(|label| {
        if label == "initialize" {
            pending().boxed()
        } else {
            ready(()).boxed()
        }
    })
}

fn spawn_ensure(
    harness: &Harness,
    thread_id: &str,
) -> tokio::task::JoinHandle<Result<Value, ProviderAdapterV2Error>> {
    let session = Arc::clone(&harness.session);
    let input = ensure_input(thread_id);
    tokio::spawn(async move { session.ensure_thread(input).await })
}

fn initialize_requests(harness: &Harness) -> usize {
    harness.seen.params_of("initialize").len()
}

async fn open_error(setup: Setup) -> ProviderAdapterV2Error {
    match setup.open().await {
        Ok(_) => panic!("the session opened"),
        Err(error) => error,
    }
}

// CodexAdapterV2.test.ts:986
#[tokio::test]
async fn retires_the_shared_session_after_the_process_exits() {
    let numeric = CodexAppServerError::ProcessExited {
        code: Some(17),
        signal: None,
        pid: Some(52),
        stderr: None,
    };
    let killed = CodexAppServerError::Transport {
        operation: CodexAppServerTransportOperation::ReadProcessExitStatus,
        pid: Some(52),
        cause: "Process terminated by SIGKILL".to_owned(),
    };
    for (exit, cause) in [
        (
            numeric,
            json!({
                "code": 17,
                "pid": 52,
                "_tag": "CodexAppServerProcessExitedError",
                "message": "Codex App Server process exited with code 17",
            }),
        ),
        (
            killed,
            json!({
                "operation": "read-process-exit-status",
                "pid": 52,
                "cause": "Process terminated by SIGKILL",
                "_tag": "CodexAppServerTransportError",
                "message": "Codex App Server transport operation 'read-process-exit-status' failed.",
            }),
        ),
    ] {
        for active in [false, true] {
            let mut entries = preamble("native-exit", "turn-exit", "work");
            if !active {
                entries.push(turn_completed("native-exit", "turn-exit", "completed"));
            }
            entries.push(Entry::Exit);
            let mut setup = Setup::new("process-exit", entries);
            setup.termination_error = Some(exit.clone());
            let harness = setup.start().await;
            harness
                .session
                .start_turn(harness.turn("attempt-exit", "work"))
                .await
                .unwrap();

            let failure = harness.stream_failure().await;
            assert_eq!(
                serde_json::to_value(&failure).unwrap(),
                json!({
                    "_tag": "ProviderAdapterEventStreamError",
                    "driver": "codex",
                    "providerSessionId": harness.session_id(),
                    "cause": cause,
                })
            );
            // Readers take what is buffered before they see the failure.
            let events = harness.events();
            assert_eq!(events[0]["providerTurn"]["status"], "running");
            let terminals: Vec<_> = harness
                .terminals()
                .iter()
                .map(|event| event["status"].clone())
                .collect();
            let expected: &[&str] = if active { &[] } else { &["completed"] };
            assert_eq!(terminals, expected);
        }
    }
}

// CodexAdapterV2.test.ts:1203
#[tokio::test]
async fn a_linked_instance_opens_one_session_per_thread() {
    for linked in [false, true] {
        let mut setup = Setup::new("linked", Vec::new());
        setup.change_options = Some(Box::new(move |options| {
            options.linked_to_inference_server = linked;
        }));
        let (adapter, _) = setup.adapter();
        assert_eq!(
            adapter.capabilities()["sessions"]["supportsMultipleProviderThreadsPerSession"],
            !linked
        );
        assert!(!adapter.checks_version_at_handshake());
    }
}

/// A linked inference server that is not ready.
struct ServerDown;

impl InferenceGatewayAccess for ServerDown {
    fn resolve<'a>(
        &'a self,
        _: &'a str,
        _: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<ManagedServerResolution>> {
        ready(Some(ManagedServerResolution::Unmanaged {
            reason: "Inference server rtx is not ready.".to_owned(),
            local: Some(true),
        }))
        .boxed()
    }

    fn managed_server<'a>(
        &'a self,
        _: &'a str,
        _: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<ManagedInferenceServer>> {
        ready(None).boxed()
    }

    fn background_credential<'a>(
        &'a self,
        _: &'a str,
        _: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<(ManagedServerCredential, CredentialLease)>> {
        ready(None).boxed()
    }
}

// CodexAdapterV2.test.ts:1241
#[tokio::test]
async fn a_local_instance_whose_server_is_down_refuses_to_open() {
    let mut setup = Setup::new("local-down", Vec::new());
    setup.change_options = Some(Box::new(|options| {
        options.linked_to_inference_server = true;
        options.gateway = Some(make_codex_gateway_source(
            Some(Arc::new(ServerDown)),
            "codex",
            None,
        ));
    }));
    let (adapter, seen) = setup.adapter();
    let Err(error) = adapter.open_session(setup.open_input()).await else {
        panic!("the session opened");
    };
    assert_eq!(error.tag(), "ProviderAdapterOpenSessionError");
    assert!(
        error.to_cause()["cause"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Inference server rtx is not ready.")
    );
    assert_eq!(seen.opened.load(Ordering::SeqCst), 0);
}

// CodexAdapterV2.test.ts:1369
#[tokio::test]
async fn sends_one_initialize_when_two_threads_start_on_a_fresh_session_at_once() {
    let first = preamble("concurrent-first", "unused", "unused");
    let second = preamble("concurrent-second", "unused", "unused");
    let mut entries = first[..3].to_vec();
    for id in [2, 3] {
        entries.push(expect(id, "config/read", json!({ "includeLayers": false })));
        entries.push(answer(
            id,
            "config/read",
            json!({ "config": {}, "origins": {} }),
        ));
    }
    entries.extend(first[3..5].iter().map(|entry| with_id(entry, 4)));
    entries.extend(second[3..5].iter().map(|entry| with_id(entry, 5)));
    let (hold, gate) = Hold::at("initialize");
    let harness = Setup::new("concurrent-initialize", entries)
        .gate(gate)
        .open()
        .await
        .unwrap();

    let first = spawn_ensure(&harness, "thread-concurrent-first");
    hold.reached.acquire().await.unwrap().forget();
    let second = spawn_ensure(&harness, "thread-concurrent-second");
    tokio::task::yield_now().await;
    hold.release.add_permits(1);

    let mut native_ids = Vec::new();
    for ensured in [first, second] {
        let provider_thread = ensured.await.unwrap().unwrap();
        native_ids.push(provider_thread["nativeThreadRef"]["nativeId"].clone());
    }
    native_ids.sort_by_key(Value::to_string);
    assert_eq!(native_ids, ["concurrent-first", "concurrent-second"]);
    assert_eq!(initialize_requests(&harness), 1);
}

// CodexAdapterV2.test.ts:1436
#[tokio::test]
async fn retries_initialize_after_a_failed_handshake() {
    let script = preamble("initialize-retry", "unused", "unused");
    let mut entries = vec![
        script[0].clone(),
        refuse(1, "initialize", -32603, "Codex is not ready."),
    ];
    entries.extend(script[..2].iter().map(|entry| with_id(entry, 2)));
    entries.push(script[2].clone());
    entries.extend(script[3..5].iter().map(|entry| with_id(entry, 3)));
    let harness = Setup::new("initialize-retry", entries)
        .open()
        .await
        .unwrap();

    let failure = harness
        .ensure_thread("thread-initialize-retry")
        .await
        .unwrap_err();
    assert_eq!(failure.tag(), "ProviderAdapterEnsureThreadError");
    let provider_thread = harness
        .ensure_thread("thread-initialize-retry")
        .await
        .unwrap();
    assert_eq!(
        provider_thread["nativeThreadRef"]["nativeId"],
        "initialize-retry"
    );
    assert_eq!(initialize_requests(&harness), 2);
}

// CodexAdapterV2.test.ts:1472. Node's case fails: it uses 0.144.3, which the manifest no longer marks
// broken.
#[tokio::test]
async fn refuses_to_open_a_session_on_a_codex_version_marked_broken() {
    let entries = vec![
        preamble("broken-version", "unused", "unused")[0].clone(),
        answer(
            1,
            "initialize",
            json!({ "userAgent": "Ortres/0.141.0 (Mac OS 15.5.0; x86_64) unknown (Ortres; 0.1.5)" }),
        ),
    ];
    let mut setup = Setup::new("broken-version", entries);
    setup.change_options = Some(Box::new(|options| {
        options.compatibility = Some(check_compatibility(Arc::new(|version| {
            let manifest = BUNDLED_MODEL_MANIFEST.as_ref().unwrap();
            resolve_provider_compatibility(
                manifest.compatibility.as_deref(),
                "codex",
                Some(version),
                package_version(),
            )
        })));
    }));
    let error = open_error(setup).await.to_cause();
    assert_eq!(error["_tag"], "ProviderAdapterOpenSessionError");
    assert_eq!(error["cause"]["_tag"], "ProviderSetupError");
    assert_eq!(
        error["cause"]["message"],
        "Codex 0.141.0 does not work with this Ortres release. Update Codex to >=0.159.0, then retry."
    );
}

// CodexAdapterV2.test.ts:1525. Paused time moves on once the app-server is known to be silent.
#[tokio::test(start_paused = true)]
async fn fails_the_open_when_initialize_never_answers_during_open() {
    let entries = preamble("initialize-hung-open", "unused", "unused")[..2].to_vec();
    let mut setup = Setup::new("initialize-hung-open", entries).gate(never_initializes());
    setup.change_options = Some(Box::new(|options| {
        options.compatibility = Some(check_compatibility(Arc::new(|_| {
            panic!("initialize never answers")
        })));
    }));
    let error = open_error(setup).await;
    assert_eq!(error.tag(), "ProviderAdapterOpenSessionError");
    assert_eq!(
        error.to_cause()["cause"]["cause"],
        "Codex app-server did not answer initialize within 30 seconds."
    );
}

// CodexAdapterV2.test.ts:1559
#[tokio::test(start_paused = true)]
async fn retires_the_shared_session_when_initialize_never_answers() {
    let entries = preamble("initialize-hung", "unused", "unused")[..2].to_vec();
    let harness = Setup::new("initialize-hung", entries)
        .gate(never_initializes())
        .open()
        .await
        .unwrap();
    let ensured = spawn_ensure(&harness, "thread-initialize-hung");
    let waiting = spawn_ensure(&harness, "thread-initialize-hung-waiting");
    // A waiter fails at once instead of re-sending initialize to the hung app-server.
    for refused in [ensured, waiting] {
        let error = refused.await.unwrap().unwrap_err();
        assert_eq!(error.tag(), "ProviderAdapterEnsureThreadError");
    }
    assert_eq!(initialize_requests(&harness), 1);
    let failure = harness.stream_failure().await;
    assert_eq!(failure.tag(), "ProviderAdapterEventStreamError");
}

// CodexAdapterV2.test.ts:1608
#[tokio::test]
async fn completes_the_handshake_after_a_caller_is_interrupted_mid_initialize() {
    let script = preamble("initialize-interrupted", "unused", "unused");
    let mut entries = script[..2].to_vec();
    entries.push(with_id(&script[0], 2));
    entries.push(emit(
        "initialize-rejected",
        json!({ "id": 2, "error": { "code": -32600, "message": "Already initialized" } }),
    ));
    entries.push(script[2].clone());
    entries.extend(script[3..5].iter().map(|entry| with_id(entry, 3)));
    let (hold, gate) = Hold::at("initialize");
    let harness = Setup::new("initialize-interrupted", entries)
        .gate(gate)
        .open()
        .await
        .unwrap();

    let interrupted = spawn_ensure(&harness, "thread-initialize-interrupted");
    hold.reached.acquire().await.unwrap().forget();
    interrupted.abort();
    assert!(interrupted.await.unwrap_err().is_cancelled());
    hold.release.add_permits(1);

    let provider_thread = harness
        .ensure_thread("thread-initialize-interrupted")
        .await
        .unwrap();
    assert_eq!(
        provider_thread["nativeThreadRef"]["nativeId"],
        "initialize-interrupted"
    );
    assert_eq!(initialize_requests(&harness), 2);
}

// CodexAdapterV2.test.ts:1687
#[tokio::test(start_paused = true)]
async fn fails_and_retires_a_shared_app_server_that_never_answers_thread_start() {
    let entries = preamble("thread-start-unanswered", "unused", "unused")[..4].to_vec();
    let harness = Setup::new("thread-start-unanswered", entries)
        .open()
        .await
        .unwrap();
    let error = harness
        .ensure_thread("thread-start-unanswered")
        .await
        .unwrap_err();
    assert!(caused_by(&error, "CodexAppServerUnresponsiveError"));
    assert_eq!(
        error.to_cause()["cause"]["message"],
        "Codex app-server did not answer thread/start within 2 minutes."
    );
    let failure = harness.stream_failure().await;
    assert!(caused_by(&failure, "CodexAppServerUnresponsiveError"));
    let refused = harness
        .ensure_thread("thread-start-after-retire")
        .await
        .unwrap_err();
    assert!(caused_by(&refused, "CodexAppServerRetiredError"));
}

// CodexAdapterV2.test.ts:1749
#[tokio::test(start_paused = true)]
async fn fails_a_turn_whose_request_the_shared_app_server_never_answers() {
    let native_thread_id = "turn-start-unanswered";
    let script = preamble(native_thread_id, "turn-unanswered", "Hello");
    let mut unanswered_read = script[..5].to_vec();
    unanswered_read.extend([
        expect(
            3,
            "thread/name/set",
            json!({ "threadId": native_thread_id, "name": THREAD_TITLE }),
        ),
        answer(3, "thread/name/set", json!({})),
        expect(4, "config/read", json!({ "includeLayers": false })),
    ]);
    for (method, entries) in [
        ("config/read", unanswered_read),
        ("turn/start", script[..6].to_vec()),
    ] {
        let harness = Setup::new("turn-start-unanswered", entries).start().await;
        let error = harness
            .session
            .start_turn(harness.turn("turn-start-unanswered-attempt", "Hello"))
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "ProviderAdapterTurnStartError");
        assert_eq!(
            error.to_cause()["cause"]["message"],
            format!("Codex app-server did not answer {method} within 2 minutes.")
        );
        assert!(caused_by(&error, "CodexAppServerUnresponsiveError"));
    }
}

/// No Node case: closing the scope ends the app-server and what waits for it.
#[tokio::test]
async fn closing_the_session_stops_its_calls_and_ends_its_events() {
    let entries = preamble("closed", "unused", "unused")[..4].to_vec();
    let harness = Setup::new("closed", entries).open().await.unwrap();
    let ensured = spawn_ensure(&harness, "thread-closed");
    harness_sent(&harness, "thread/start").await;
    harness.session.close().await;
    let error = ensured.await.unwrap().unwrap_err();
    assert!(caused_by(&error, "CodexAppServerInputStreamEndedError"));
    assert!(lock(&harness.collected.failure).is_none());
    assert_eq!(
        of_type(&harness.events(), "turn.terminal"),
        Vec::<Value>::new()
    );
}

async fn harness_sent(harness: &Harness, method: &str) {
    while harness.seen.params_of(method).is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
}
