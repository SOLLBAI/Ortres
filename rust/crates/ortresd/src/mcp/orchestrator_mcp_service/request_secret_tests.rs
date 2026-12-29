//! The `requestSecret` cases of `OrchestratorMcpService.activity.test.ts`, over one card kept in
//! memory and the real `SecretRequests`.

use std::collections::HashMap;
use std::sync::Mutex;

use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use pretty_assertions::assert_eq;
use tempfile::TempDir;
use tokio::sync::Notify;

use super::*;
use crate::auth_server_secret_store::ServerSecretStore;
use crate::mcp::orchestrator_mcp_service::OrchestratorMcpError;
use crate::mcp::orchestrator_mcp_service::tests::scope;
use crate::secrets::secret_requests::{
    SecretRequestAnswer, SecretRequestAnswerInput, SecretRequestsDependencies, make,
};
use crate::server_secret_resolver;
use crate::thread_management_input;

const PASTED: &str = "482916";

#[derive(Default)]
struct Card {
    item: Value,
    root: &'static str,
    recorded: Vec<String>,
}

#[derive(Default)]
struct Thread {
    card: Mutex<Card>,
    /// What the user has answered by the time the pending card is recorded.
    answer: Mutex<Option<&'static str>>,
    values: Mutex<Option<(Arc<SecretRequests>, SecretRequestAnswer)>>,
    steers: bool,
    /// Holds the record of the pending card back until notified.
    hold: Option<Notify>,
    pending: Notify,
    closed: Notify,
}

impl Thread {
    fn records(&self) -> ThreadRecords {
        let card = self.card.lock().unwrap();
        ThreadRecords {
            thread: json!({ "id": "parent", "projectId": "project-1" }),
            runs: vec![json!({
                "id": "run-1",
                "status": "running",
                "providerInstanceId": "codex",
                "rootNodeId": card.root,
            })],
            turn_items: Some(card.item.clone())
                .filter(|item| !item.is_null())
                .into_iter()
                .collect(),
            ..ThreadRecords::default()
        }
    }

    fn apply(&self, command: &Value) {
        let mut card = self.card.lock().unwrap();
        let status = command["secretStatus"].as_str().unwrap().to_owned();
        let mut item = command.clone();
        item["id"] = command["turnItemId"].clone();
        item["type"] = json!("secret_request");
        card.recorded.push(status);
        card.item = item;
    }

    fn recorded(&self) -> Vec<String> {
        self.card.lock().unwrap().recorded.clone()
    }
}

impl SecretCardThreads for Thread {
    fn card_records(
        self: Arc<Self>,
        _thread_id: String,
    ) -> BoxFuture<'static, std::result::Result<ThreadRecords, String>> {
        async move { Ok(self.records()) }.boxed()
    }

    fn record_card(
        self: Arc<Self>,
        command: Value,
    ) -> BoxFuture<'static, std::result::Result<(), String>> {
        async move {
            self.apply(&command);
            if command["secretStatus"] != "pending" {
                self.closed.notify_one();
                return Ok(());
            }
            if self.steers {
                self.card.lock().unwrap().root = "node-steered";
            }
            if let Some(answer) = *self.answer.lock().unwrap() {
                self.card.lock().unwrap().item["secretStatus"] = json!(answer);
            }
            let values = self.values.lock().unwrap().take();
            if let Some((secrets, answer)) = values {
                let input = SecretRequestAnswerInput {
                    thread_id: "parent".to_owned(),
                    turn_item_id: command["turnItemId"].as_str().unwrap().to_owned(),
                    answer,
                };
                secrets.answer(input).await.unwrap();
            }
            self.pending.notify_one();
            if let Some(hold) = &self.hold {
                hold.notified().await;
            }
            Ok(())
        }
        .boxed()
    }
}

impl thread_management_input::ThreadManagement for Thread {
    fn get_thread_records<'a>(
        &'a self,
        _thread_id: &'a str,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, std::result::Result<ThreadRecords, OrchestratorError>> {
        async move { Ok(self.records()) }.boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, std::result::Result<OrchestratorV2DispatchResult, ThreadManagementFailure>>
    {
        self.apply(command);
        async move { Ok(OrchestratorV2DispatchResult::default()) }.boxed()
    }
}

fn thread(thread: Thread) -> (Arc<Thread>, Arc<SecretRequests>, TempDir) {
    let home = TempDir::new().unwrap();
    thread.card.lock().unwrap().root = "node-root";
    let thread = Arc::new(thread);
    let secrets = make(SecretRequestsDependencies {
        store: Arc::new(ServerSecretStore::open(home.path().join("secrets")).unwrap()),
        thread_management: thread.clone(),
        resolver: server_secret_resolver::make(Vec::new(), HashMap::new),
        now: Arc::new(|| 0),
        sleep: Arc::new(|_| std::future::pending().boxed()),
    })
    .unwrap();
    (thread, Arc::new(secrets), home)
}

fn input(arguments: Value) -> RequestSecretInput {
    RequestSecretInput::decode(arguments.as_object().unwrap()).unwrap()
}

async fn ask(
    thread: &Arc<Thread>,
    secrets: &SecretRequests,
    input: RequestSecretInput,
) -> Result<Value> {
    let parent = thread.records();
    let caller = scope(Some("parent"));
    request_secret(thread.clone(), secrets, &caller, &parent, input).await
}

fn refusal(result: Result<Value>) -> (&'static str, String) {
    match result {
        Err(OrchestratorMcpError::Failure(failure)) => (failure.code, failure.message),
        _ => panic!("expected a refusal"),
    }
}

#[tokio::test]
async fn request_secret_saves_a_pasted_value_to_a_file_without_opening_a_card() {
    let (thread, secrets, _home) = thread(Thread::default());
    let pasted = json!({
        "label": "Pixel PIN",
        "reason": "Unlocks the test phone.",
        "value": PASTED,
        "clientRequestId": "pin-1",
    });
    let saved = ask(&thread, &secrets, input(pasted.clone())).await.unwrap();
    assert_eq!(saved["status"], "saved");
    assert!(!saved.to_string().contains(PASTED));
    let file = saved["file"].as_str().unwrap();
    assert_eq!(std::fs::read_to_string(file).ok().as_deref(), Some(PASTED));
    let mut as_ref = pasted;
    as_ref["delivery"] = json!("secretRef");
    let (code, message) = refusal(ask(&thread, &secrets, input(as_ref)).await);
    assert_eq!(code, "invalid_request");
    assert!(!message.contains(PASTED));
    assert_eq!(thread.recorded(), Vec::<String>::new());
}

#[tokio::test]
async fn request_secret_returns_the_unsaved_note_for_a_declined_cancelled_or_timed_out_card() {
    for (answer, status, recorded) in [
        (Some("declined"), "declined", vec!["pending"]),
        (Some("cancelled"), "cancelled", vec!["pending"]),
        (None, "timed_out", vec!["pending", "cancelled"]),
    ] {
        let (thread, secrets, _home) = thread(Thread::default());
        *thread.answer.lock().unwrap() = answer;
        let mut request = input(json!({
            "label": "Staging password",
            "reason": "Signs in the QA account.",
            "delivery": "file",
        }));
        if answer.is_none() {
            request.timeout_ms = Some(1);
        }
        let result = ask(&thread, &secrets, request).await.unwrap();
        assert_eq!(
            result,
            json!({ "status": status, "note": unsaved_note(status) })
        );
        assert_eq!(thread.recorded(), recorded);
    }
}

#[tokio::test]
async fn request_secret_cancels_its_card_when_a_steering_restart_supersedes_the_request() {
    let (thread, secrets, _home) = thread(Thread {
        steers: true,
        ..Thread::default()
    });
    let request = input(json!({
        "label": "Booking details",
        "reason": "To check the passenger in.",
    }));
    let result = ask(&thread, &secrets, request).await.unwrap();
    assert_eq!(result["status"], "cancelled");
    assert_eq!(thread.recorded(), ["pending", "cancelled"]);
    assert_eq!(thread.card.lock().unwrap().item["nodeId"], "node-root");
}

#[tokio::test]
async fn request_secret_closes_its_card_when_the_call_is_aborted_while_the_card_is_being_recorded()
{
    let (thread, secrets, _home) = thread(Thread {
        hold: Some(Notify::new()),
        ..Thread::default()
    });
    let request = input(json!({
        "label": "Staging password",
        "reason": "Signs in the QA account.",
    }));
    {
        let asking = ask(&thread, &secrets, request);
        tokio::select! {
            biased;
            () = thread.pending.notified() => {}
            _ = asking => panic!("the card was not answered"),
        }
    }
    thread.hold.as_ref().unwrap().notify_one();
    thread.closed.notified().await;
    assert_eq!(thread.recorded(), ["pending", "cancelled"]);
}

#[tokio::test]
async fn request_secret_delivers_a_fields_card_as_one_file_per_field() {
    let (thread, secrets, _home) = thread(Thread::default());
    let values = HashMap::from([
        ("email".to_owned(), "qa@example.com".to_owned()),
        ("password".to_owned(), "hunter2".to_owned()),
    ]);
    let answer = SecretRequestAnswer::Values(values);
    *thread.values.lock().unwrap() = Some((secrets.clone(), answer));
    let request = input(json!({
        "label": "QA account",
        "reason": "Signs in.",
        "fields": [
            { "name": "email", "label": "Email", "secret": false },
            { "name": "password", "label": "Password" },
        ],
    }));
    let result = ask(&thread, &secrets, request).await.unwrap();
    assert_eq!(result["status"], "saved");
    assert!(!result.to_string().contains("hunter2"));
    let file = result["files"]["password"].as_str().unwrap();
    assert_eq!(
        std::fs::read_to_string(file).ok().as_deref(),
        Some("hunter2")
    );
}

#[tokio::test]
async fn request_secret_hands_a_saved_card_back_as_a_one_use_ref() {
    let (thread, secrets, _home) = thread(Thread::default());
    let answer = SecretRequestAnswer::Secret("hunter2".to_owned());
    *thread.values.lock().unwrap() = Some((secrets.clone(), answer));
    let request = input(json!({ "label": "Token", "reason": "For the API." }));
    let result = ask(&thread, &secrets, request).await.unwrap();
    let secret_ref = result["secretRef"].as_str().unwrap();
    assert!(!result.to_string().contains("hunter2"));
    assert_eq!(
        secrets.consume(secret_ref, "project-1").ok().as_deref(),
        Some("hunter2")
    );
}

#[tokio::test]
async fn request_secret_requires_an_active_run_of_this_session() {
    let (thread, secrets, _home) = thread(Thread::default());
    let mut parent = thread.records();
    parent.runs.clear();
    let request = input(json!({ "label": "Secret", "reason": "requires a run" }));
    let caller = scope(Some("parent"));
    let refused = request_secret(thread.clone(), &secrets, &caller, &parent, request).await;
    assert_eq!(refusal(refused).0, "parent_not_active");
}

#[test]
fn arguments_the_schema_refuses_are_left_to_node() {
    let base = json!({ "label": "Secret", "reason": "why" });
    for (key, value) in [
        ("url", json!("ftp://example.com")),
        ("value", json!("")),
        ("timeoutMs", json!(10)),
        ("fields", json!([{ "name": "1x", "label": "X" }])),
        (
            "fields",
            json!([{ "name": "x", "label": "X" }, { "name": "x", "label": "Y" }]),
        ),
    ] {
        let mut arguments = base.clone();
        arguments[key] = value;
        assert!(RequestSecretInput::decode(arguments.as_object().unwrap()).is_none());
    }
}
