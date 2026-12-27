#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::future::ready;
use std::sync::Mutex;

use futures::stream;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::super::codex_installation::{CodexSource, ProviderInstallPhase};
use super::*;

const INSTANCE: &str = "codex";

/// Answers every method with `result` and records the call.
struct Installation {
    result: Result<ProviderInstallState, ProviderSetupError>,
    calls: Mutex<Vec<String>>,
}

impl Installation {
    fn answering(result: Result<ProviderInstallState, ProviderSetupError>) -> Self {
        Self {
            result,
            calls: Mutex::default(),
        }
    }

    fn call(&self, call: String) -> Result<ProviderInstallState, ProviderSetupError> {
        self.calls.lock().unwrap().push(call);
        self.result.clone()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl ProviderInstallationMethods for Installation {
    fn start(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<ProviderInstallState, ProviderSetupError>> {
        ready(self.call(format!("start {instance_id}")))
    }

    fn cancel(
        &self,
        instance_id: &str,
        operation_id: &str,
    ) -> impl Future<Output = Result<ProviderInstallState, ProviderSetupError>> {
        ready(self.call(format!("cancel {instance_id} {operation_id}")))
    }

    fn subscribe(
        &self,
        instance_id: &str,
    ) -> BoxStream<'static, Result<ProviderInstallState, ProviderSetupError>> {
        let state = self.call(format!("subscribe {instance_id}"));
        stream::iter([state]).boxed()
    }

    fn remove(
        &self,
        instance_id: &str,
    ) -> impl Future<Output = Result<ProviderInstallState, ProviderSetupError>> {
        ready(self.call(format!("remove {instance_id}")))
    }
}

fn downloading() -> ProviderInstallState {
    ProviderInstallState {
        driver: "codex",
        operation_id: Some("operation-1".to_owned()),
        phase: ProviderInstallPhase::Downloading,
        downloaded_bytes: 5,
        total_bytes: Some(10),
        version: Some("1.0.0".to_owned()),
        installed_version: None,
        executable_path: Some(None),
        source: Some(Some(CodexSource::Managed)),
        can_remove: false,
        message: None,
    }
}

const DOWNLOADING: &str = r#"{"driver":"codex","operationId":"operation-1","phase":"downloading","downloadedBytes":5,"totalBytes":10,"version":"1.0.0","installedVersion":null,"executablePath":null,"source":"managed","canRemove":false,"message":null}"#;

fn refused(operation: &str, detail: &str) -> ProviderSetupError {
    ProviderSetupError {
        instance_id: INSTANCE.to_owned(),
        operation: operation.to_owned(),
        detail: detail.to_owned(),
        cause: None,
    }
}

fn failed(result: Result<Value, Failure>) -> String {
    match result {
        Err(Failure::Fail(error)) => error.to_string(),
        other => panic!("expected a typed failure, got {other:?}"),
    }
}

#[test]
fn reads_the_payloads_node_accepts() {
    let payload = json!({ "instanceId": " codex ", "operationId": " operation-1 " });
    assert_eq!(read_instance(&payload), Some(INSTANCE.to_owned()));
    assert_eq!(
        read_cancel(&payload),
        Some((INSTANCE.to_owned(), "operation-1".to_owned()))
    );
    let longest = "a".repeat(OPERATION_ID_MAX_LENGTH);
    let payload = json!({ "instanceId": INSTANCE, "operationId": longest });
    assert!(read_cancel(&payload).is_some());
}

#[test]
fn refuses_the_payloads_node_refuses() {
    for payload in [
        json!({ "instanceId": INSTANCE }),
        json!({ "operationId": "operation-1" }),
        json!({ "instanceId": INSTANCE, "operationId": null }),
        json!({ "instanceId": INSTANCE, "operationId": "  " }),
        json!({ "instanceId": INSTANCE, "operationId": "a".repeat(129) }),
        json!({ "instanceId": "no spaces", "operationId": "operation-1" }),
    ] {
        assert_eq!(read_cancel(&payload), None, "{payload}");
    }
}

#[tokio::test]
async fn start_answers_the_state_in_the_order_of_the_contract() {
    let service = Installation::answering(Ok(downloading()));
    let state = start(&service, INSTANCE.to_owned()).await.unwrap();
    assert_eq!(state.to_string(), DOWNLOADING);
    assert_eq!(service.calls(), ["start codex"]);
}

#[tokio::test]
async fn cancel_leaves_out_the_keys_an_antigravity_state_does_not_have() {
    let service = Installation::answering(Ok(ProviderInstallState {
        driver: "antigravity",
        phase: ProviderInstallPhase::Cancelled,
        executable_path: None,
        source: None,
        ..downloading()
    }));
    let input = (INSTANCE.to_owned(), "operation-1".to_owned());
    let state = cancel(&service, input).await.unwrap();
    assert_eq!(
        state.to_string(),
        r#"{"driver":"antigravity","operationId":"operation-1","phase":"cancelled","downloadedBytes":5,"totalBytes":10,"version":"1.0.0","installedVersion":null,"canRemove":false,"message":null}"#
    );
    assert_eq!(service.calls(), ["cancel codex operation-1"]);
}

#[tokio::test]
async fn remove_answers_the_setup_error_of_a_custom_executable() {
    let detail = "This instance uses a custom executable. Clear its binary path to manage installation in Ortres.";
    let service = Installation::answering(Err(refused("remove-install", detail)));
    assert_eq!(
        failed(remove(&service, INSTANCE.to_owned()).await),
        r#"{"_tag":"ProviderSetupError","instanceId":"codex","operation":"remove-install","detail":"This instance uses a custom executable. Clear its binary path to manage installation in Ortres."}"#
    );
    assert_eq!(service.calls(), ["remove codex"]);
}

#[tokio::test]
async fn subscribe_sends_each_state_as_its_own_batch() {
    let service = Installation::answering(Ok(downloading()));
    let mut states = subscribe(&service, INSTANCE);
    let batch = states.next().await.expect("a batch").unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].to_string(), DOWNLOADING);
    assert!(states.next().await.is_none());
    assert_eq!(service.calls(), ["subscribe codex"]);
}

#[tokio::test]
async fn subscribe_fails_with_the_setup_error() {
    let detail = "Managed installation is not available for this provider instance.";
    let service = Installation::answering(Err(refused("observe-install", detail)));
    let mut states = subscribe(&service, INSTANCE);
    let first = states.next().await.expect("an item");
    assert_eq!(
        first,
        Err(setup_failure(&refused("observe-install", detail)))
    );
}
