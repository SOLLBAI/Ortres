#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::future::ready;
use std::sync::Mutex;

use ortres_orchestration::orchestrator::OrchestratorError;
use pretty_assertions::assert_eq;

use super::super::secret_requests::SecretRequestFailureReason as Reason;
use super::*;

const SECRET: &str = "ghp_super_secret";

/// Answers once with `result` and keeps what it was asked.
struct Requests {
    result: Mutex<Option<Result<(), SecretRequestError>>>,
    asked: Mutex<Vec<SecretRequestAnswerInput>>,
}

impl Requests {
    fn answering(result: Result<(), SecretRequestError>) -> Self {
        Self {
            result: Mutex::new(Some(result)),
            asked: Mutex::default(),
        }
    }
}

impl SecretRequestAnswering for Requests {
    fn answer(
        &self,
        input: SecretRequestAnswerInput,
    ) -> impl Future<Output = Result<(), SecretRequestError>> {
        self.asked.lock().unwrap().push(input);
        ready(self.result.lock().unwrap().take().expect("one answer"))
    }
}

fn payload(answer: Value) -> Value {
    json!({ "threadId": " thread-1 ", "turnItemId": "item-1", "answer": answer })
}

fn read(answer: Value) -> SecretRequestAnswer {
    read_answer(&payload(answer)).expect("accepted").answer
}

fn save() -> SecretRequestAnswerInput {
    read_answer(&payload(json!({ "type": "save", "secret": SECRET }))).expect("accepted")
}

async fn failed(error: SecretRequestError) -> String {
    let requests = Requests::answering(Err(error));
    match answer_request(&requests, save()).await {
        Err(Failure::Fail(error)) => error.to_string(),
        other => panic!("expected a typed failure, got {other:?}"),
    }
}

#[test]
fn reads_each_kind_of_answer_trimmed() {
    let input = save();
    assert_eq!(input.thread_id, "thread-1");
    assert_eq!(input.turn_item_id, "item-1");
    let padded = format!("  {SECRET}\n");
    let answer = read(json!({ "type": "save", "secret": padded }));
    assert!(matches!(answer, SecretRequestAnswer::Secret(secret) if secret == SECRET));
    let answer = read(json!({ "type": "save", "values": { "user": " ada " } }));
    let expected = HashMap::from([("user".to_owned(), "ada".to_owned())]);
    assert!(matches!(answer, SecretRequestAnswer::Values(values) if values == expected));
    let answer = read(json!({ "type": "decline" }));
    assert!(matches!(answer, SecretRequestAnswer::Decline));
    let answer = read(json!({
        "type": "reference",
        "reference": { "provider": " 1Password ", "reference": " op://vault/item " }
    }));
    let SecretRequestAnswer::Reference(reference) = answer else {
        panic!("expected a reference");
    };
    assert_eq!(reference.provider, "1Password");
    assert_eq!(reference.reference, "op://vault/item");
}

/// The union tries `{ secret }` first and falls back to `{ values }`.
#[test]
fn a_blank_secret_beside_values_reads_as_values() {
    let answer = read(json!({ "type": "save", "secret": " ", "values": { "a": "b" } }));
    assert!(matches!(answer, SecretRequestAnswer::Values(_)));
}

#[test]
fn refuses_the_payloads_node_refuses() {
    let reference = |provider: &str, path: &str| json!({ "type": "reference", "reference": { "provider": provider, "reference": path } });
    for answer in [
        json!({ "type": "save" }),
        json!({ "type": "save", "secret": "   " }),
        json!({ "type": "save", "secret": null }),
        json!({ "type": "save", "values": { "a": "b", "c": " " } }),
        json!({ "type": "save", "values": ["b"] }),
        json!({ "type": "other" }),
        json!({ "type": "reference" }),
        reference("-op", "op://a"),
        reference(&"a".repeat(65), "op://a"),
        reference("op", "op://a\nb"),
        reference("op", &"a".repeat(1025)),
    ] {
        assert!(read_answer(&payload(answer.clone())).is_none(), "{answer}");
    }
    let blank_thread =
        json!({ "threadId": " ", "turnItemId": "item-1", "answer": { "type": "decline" } });
    assert!(read_answer(&blank_thread).is_none());
}

#[test]
fn debug_output_never_holds_the_secret() {
    assert!(!format!("{:?}", save()).contains(SECRET));
}

#[tokio::test]
async fn a_recorded_answer_is_void() {
    let requests = Requests::answering(Ok(()));
    assert_eq!(answer_request(&requests, save()).await, Ok(Value::Null));
    assert_eq!(requests.asked.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_error_without_a_cause_has_only_its_reason() {
    assert_eq!(
        failed(Reason::AlreadyAnswered.into()).await,
        r#"{"_tag":"SecretRequestError","reason":"already_answered"}"#
    );
}

#[tokio::test]
async fn an_unreadable_reference_names_its_provider() {
    let error = SecretRequestError {
        provider: Some("1Password".to_owned()),
        ..Reason::ReferenceUnreadable.into()
    };
    assert_eq!(
        failed(error).await,
        r#"{"_tag":"SecretRequestError","reason":"reference_unreadable","provider":"1Password"}"#
    );
}

#[tokio::test]
async fn a_cause_is_encoded_as_its_name_and_message() {
    let store = SecretStoreError::Persist {
        resource: "secret secret-request-1".to_owned(),
        cause: "disk full".to_owned(),
        already_exists: false,
    };
    let error = SecretRequestError {
        cause: Some(store.into()),
        ..Reason::StoreFailed.into()
    };
    assert_eq!(
        failed(error).await,
        r#"{"_tag":"SecretRequestError","reason":"store_failed","cause":{"name":"SecretStorePersistError","message":"Failed to persist secret secret-request-1.","cause":{"name":"PlatformError","message":"disk full"}}}"#
    );
    let orchestrator = OrchestratorError::Projection {
        thread_id: "thread-1".to_owned(),
        cause: None,
    };
    let error = SecretRequestError {
        cause: Some(orchestrator.into()),
        ..Reason::LoadFailed.into()
    };
    assert_eq!(
        failed(error).await,
        r#"{"_tag":"SecretRequestError","reason":"load_failed","cause":{"name":"OrchestratorProjectionError","message":"Failed to load orchestration projection for thread thread-1."}}"#
    );
}

#[test]
fn asks_to_manage_providers_only_for_a_reference_answer() {
    let scopes = |answer: serde_json::Value| {
        let payload = serde_json::json!({ "threadId": "t", "turnItemId": "i", "answer": answer });
        required_scopes(&read_answer(&payload).expect("answer"))
    };
    let reference = serde_json::json!({ "provider": "op", "reference": "vault/item" });
    assert_eq!(
        scopes(serde_json::json!({ "type": "reference", "reference": reference })),
        ["orchestration:operate", "providers:manage"]
    );
    assert_eq!(
        scopes(serde_json::json!({ "type": "save", "values": { "reference": "x" } })),
        ["orchestration:operate"]
    );
}

#[tokio::test]
async fn a_cause_keeps_what_caused_it_in_turn() {
    let orchestrator = OrchestratorError::Projection {
        thread_id: "thread-1".to_owned(),
        cause: Some(Box::new(rusqlite::Error::QueryReturnedNoRows)),
    };
    let error = SecretRequestError {
        cause: Some(orchestrator.into()),
        ..Reason::LoadFailed.into()
    };
    let told: serde_json::Value = serde_json::from_str(&failed(error).await).unwrap();
    assert_eq!(told["cause"]["cause"]["name"], "effect/sql/SqlError");
}

#[test]
fn reads_a_pasted_value_and_refuses_empty_or_oversized_ones() {
    assert!(
        read_store_pasted(&serde_json::json!({
            "threadId": "t1",
            "value": "ghp_key",
        }))
        .is_some()
    );
    assert!(read_store_pasted(&serde_json::json!({ "threadId": "t1", "value": "  " })).is_none());
    assert!(
        read_store_pasted(&serde_json::json!({ "threadId": "t1", "value": "x".repeat(4097) }))
            .is_none()
    );
}
