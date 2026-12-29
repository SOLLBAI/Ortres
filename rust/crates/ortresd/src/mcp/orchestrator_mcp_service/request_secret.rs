//! `requestSecret` of `OrchestratorMcpService.ts`. The value the user types never comes through
//! here: a caller gets a one-use ref or the path of an owner-only file.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::thread_management_service::{
    ThreadManagement, is_terminal_run_status, latest_active_run,
};
use ortres_shared::agent_awareness::encode_uri_component;
use ortres_shared::js_text::js_trim;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Map, Value, json};
use tokio::task::JoinHandle;

use super::{Result, failure, field, owned, request_key, stable_command_id, text_of};
use crate::mcp::mcp_invocation_context::McpInvocationScope;
use crate::secrets::secret_requests::{SavePastedInput, SavedFiles, SecretRequests};

const DEFAULT_SECRET_REQUEST_TIMEOUT_MS: u64 = 10 * 60 * 1_000;
const SECRET_REQUEST_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// `SECRET_REQUEST_UNSAVED_NOTE`.
fn unsaved_note(status: &str) -> &'static str {
    match status {
        "declined" => {
            "The user declined. Don't ask for it in chat or another way; say what's blocked and go on without it."
        }
        "cancelled" => {
            "The card closed with the run. Ask again with a new clientRequestId only if the secret is still needed."
        }
        _ => {
            "No answer in time. Don't ask in chat; ask again with a new clientRequestId only if it is still needed."
        }
    }
}

/// `OrchestratorMcpRequestSecretInput`. No `Debug`: `value` is a secret.
#[derive(Clone, Default)]
pub struct RequestSecretInput {
    pub label: String,
    pub reason: String,
    pub url: Option<String>,
    pub placeholder: Option<String>,
    /// `"secretRef"` or `"file"`.
    pub delivery: Option<String>,
    pub fields: Option<Vec<Value>>,
    pub value: Option<String>,
    pub timeout_ms: Option<u64>,
    pub client_request_id: Option<String>,
}

fn trimmed(value: &Value) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

fn optional<T>(
    object: &Map<String, Value>,
    key: &str,
    decode: impl FnOnce(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match object.get(key) {
        None => Some(None),
        Some(value) => decode(value).map(Some),
    }
}

/// One of `RequestSecretFields`, with the keys the schema keeps.
fn secret_field(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let name = trimmed(object.get("name")?)?;
    let mut bytes = name.bytes();
    let named = name.len() <= 32
        && bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if !named {
        return None;
    }
    let mut field = json!({ "name": name, "label": trimmed(object.get("label")?)? });
    if let Some(placeholder) = optional(object, "placeholder", trimmed)? {
        field["placeholder"] = json!(placeholder);
    }
    if let Some(secret) = optional(object, "secret", Value::as_bool)? {
        field["secret"] = json!(secret);
    }
    Some(field)
}

fn secret_fields(value: &Value) -> Option<Vec<Value>> {
    let items = value.as_array()?;
    if !(1..=8).contains(&items.len()) {
        return None;
    }
    let fields = items.iter().map(secret_field).collect::<Option<Vec<_>>>()?;
    let names: std::collections::HashSet<_> =
        fields.iter().map(|field| field["name"].as_str()).collect();
    (names.len() == fields.len()).then_some(fields)
}

/// `secretRequestPageUrl`.
fn page_url(value: &Value) -> Option<String> {
    let text = trimmed(value)?;
    let url = reqwest::Url::parse(&text).ok()?;
    let web = matches!(url.scheme(), "https" | "http") && url.host_str().is_some();
    web.then_some(text)
}

impl RequestSecretInput {
    /// `None` is what the schema refuses.
    pub fn decode(arguments: &Map<String, Value>) -> Option<Self> {
        let delivery = |value: &Value| {
            let delivery = value.as_str()?;
            matches!(delivery, "secretRef" | "file").then(|| delivery.to_owned())
        };
        let pasted = |value: &Value| {
            let value = value.as_str()?;
            (!value.is_empty()).then(|| value.to_owned())
        };
        let timeout = |value: &Value| {
            let number = value.as_f64()?;
            (number.fract() == 0.0 && (1_000.0..=3_600_000.0).contains(&number))
                .then_some(number as u64)
        };
        let client_request_id =
            |value: &Value| trimmed(value).filter(|id| id.encode_utf16().count() <= 256);
        Some(Self {
            label: trimmed(arguments.get("label")?)?,
            reason: trimmed(arguments.get("reason")?)?,
            url: optional(arguments, "url", page_url)?,
            placeholder: optional(arguments, "placeholder", trimmed)?,
            delivery: optional(arguments, "delivery", delivery)?,
            fields: optional(arguments, "fields", secret_fields)?,
            value: optional(arguments, "value", pasted)?,
            timeout_ms: optional(arguments, "timeoutMs", timeout)?,
            client_request_id: optional(arguments, "clientRequestId", client_request_id)?,
        })
    }
}

/// What the request asks of `ThreadManagementService`. Errors are the error's message.
pub trait SecretCardThreads: Send + Sync + 'static {
    /// `getThreadRecords`, of the runs and the secret request cards.
    fn card_records(
        self: Arc<Self>,
        thread_id: String,
    ) -> BoxFuture<'static, std::result::Result<ThreadRecords, String>>;

    /// `dispatch` of `secret_request.record`.
    fn record_card(
        self: Arc<Self>,
        command: Value,
    ) -> BoxFuture<'static, std::result::Result<(), String>>;
}

impl SecretCardThreads for ThreadManagement {
    fn card_records(
        self: Arc<Self>,
        thread_id: String,
    ) -> BoxFuture<'static, std::result::Result<ThreadRecords, String>> {
        async move {
            let fields = [
                ProjectionRecordField::Runs,
                ProjectionRecordField::TurnItems,
            ];
            let filter = ProjectionRecordFilter {
                turn_item_types: owned(&["secret_request"]),
                message_roles: owned(&[]),
                ..ProjectionRecordFilter::default()
            };
            let records = self.get_thread_records(&thread_id, &fields, filter).await;
            records.map_err(|error| error.to_string())
        }
        .boxed()
    }

    fn record_card(
        self: Arc<Self>,
        command: Value,
    ) -> BoxFuture<'static, std::result::Result<(), String>> {
        async move {
            let dispatched = self.dispatch(&command).await;
            dispatched.map(drop).map_err(|error| error.to_string())
        }
        .boxed()
    }
}

fn card_status<'a>(records: &'a ThreadRecords, turn_item_id: &str) -> Option<&'a str> {
    let item = records.turn_items.iter().find(|item| {
        field(item, "id") == Some(turn_item_id) && field(item, "type") == Some("secret_request")
    })?;
    field(item, "secretStatus")
}

/// Only this call can hand the agent its ref, so the card must not outlive it: a timeout, a failed
/// wait or a dropped call closes it as cancelled.
struct CloseCard {
    threads: Arc<dyn SecretCardThreads>,
    cancel: Option<Value>,
    /// The record of the pending card, which ends also when the call is dropped.
    pending: Option<JoinHandle<std::result::Result<(), String>>>,
}

impl CloseCard {
    fn closing(&mut self) -> Option<JoinHandle<()>> {
        let cancel = self.cancel.take()?;
        let threads = Arc::clone(&self.threads);
        let pending = self.pending.take();
        Some(tokio::spawn(async move {
            if let Some(pending) = pending
                && !matches!(pending.await, Ok(Ok(())))
            {
                return;
            }
            if let Err(error) = threads.record_card(cancel).await {
                tracing::warn!(%error, "Could not close a secret request card");
            }
        }))
    }
}

impl Drop for CloseCard {
    fn drop(&mut self) {
        drop(self.closing());
    }
}

/// The card of one call, once its thread has a run that may ask.
struct Card {
    thread_id: String,
    run_id: String,
    node_id: String,
    turn_item_id: String,
    key: String,
}

impl Card {
    fn record(
        &self,
        scope: &McpInvocationScope,
        input: &RequestSecretInput,
        status: &str,
    ) -> Value {
        let operation = format!("secret-{status}");
        let mut command = json!({
            "type": "secret_request.record",
            "commandId": stable_command_id(scope, &self.key, &operation, None),
            "threadId": self.thread_id,
            "runId": self.run_id,
            "nodeId": self.node_id,
            "turnItemId": self.turn_item_id,
            "label": input.label,
            "reason": input.reason,
            "secretStatus": status,
        });
        if let Some(url) = &input.url {
            command["url"] = json!(url);
        }
        if let Some(placeholder) = &input.placeholder {
            command["placeholder"] = json!(placeholder);
        }
        if input.fields.is_some() || input.delivery.as_deref() == Some("file") {
            command["delivery"] = json!("file");
        }
        if let Some(fields) = &input.fields {
            command["fields"] = json!(fields);
        }
        command
    }

    /// The status the card got, once it is no longer pending.
    async fn answered(
        &self,
        threads: &Arc<dyn SecretCardThreads>,
        cancel: &Value,
    ) -> Result<String> {
        loop {
            let records = Arc::clone(threads).card_records(self.thread_id.clone());
            let records = records.await.map_err(|error| {
                failure(
                    "orchestration_error",
                    format!("Unable to read the secret request: {error}"),
                )
            })?;
            if let Some(status) = card_status(&records, &self.turn_item_id)
                && status != "pending"
            {
                return Ok(status.to_owned());
            }
            let current = records
                .runs
                .iter()
                .find(|run| field(run, "id") == Some(self.run_id.as_str()));
            // A steering restart replaced the run's root: the card can never be answered into
            // that attempt, and the call must stop blocking the agent's turn.
            let over = current.is_none_or(|run| {
                is_terminal_run_status(text_of(run, "status"))
                    || field(run, "rootNodeId") != Some(self.node_id.as_str())
            });
            if over {
                let recorded = Arc::clone(threads).record_card(cancel.clone()).await;
                recorded.map_err(|error| record_failure(&error))?;
                return Ok("cancelled".to_owned());
            }
            tokio::time::sleep(SECRET_REQUEST_POLL_INTERVAL).await;
        }
    }
}

fn record_failure(error: &str) -> super::OrchestratorMcpError {
    failure(
        "orchestration_error",
        format!("Could not record the secret request: {error}"),
    )
}

/// `requestSecret`, after `loadThreadCaller`: `parent` is the calling thread with its runs.
pub async fn request_secret(
    threads: Arc<dyn SecretCardThreads>,
    secrets: &SecretRequests,
    scope: &McpInvocationScope,
    parent: &ThreadRecords,
    input: RequestSecretInput,
) -> Result<Value> {
    let thread = scope.thread.as_ref();
    let instance = thread.map(|thread| thread.provider_instance_id.as_str());
    let run = latest_active_run(&parent.runs).and_then(|run| {
        let node_id = field(run, "rootNodeId")?;
        let owned = field(run, "providerInstanceId") == instance;
        owned.then(|| (field(run, "id"), node_id))
    });
    let (Some(thread), Some((Some(run_id), node_id))) = (thread, run) else {
        return Err(failure(
            "parent_not_active",
            "Asking for a secret requires an active run owned by this MCP provider session.",
        ));
    };
    let thread_id = thread.thread_id.as_str();
    let to_secret_ref = input.delivery.as_deref() == Some("secretRef");
    if input.fields.is_some() && (input.value.is_some() || to_secret_ref) {
        return Err(failure(
            "invalid_request",
            "`fields` values are saved as files. Leave out `value` and `delivery: \"secretRef\"`.",
        ));
    }
    let to_file = input.fields.is_some() || input.delivery.as_deref() == Some("file");
    // A secret the user already pasted needs no card: it goes straight to a file.
    if let Some(value) = &input.value {
        if to_secret_ref {
            return Err(failure(
                "invalid_request",
                "A pasted `value` is saved as a file. Leave out `delivery: \"secretRef\"`.",
            ));
        }
        let file = secrets
            .save_pasted(SavePastedInput {
                thread_id,
                request_namespace: &scope.request_namespace,
                request_key: &request_key(input.client_request_id.as_deref()),
                value,
            })
            .map_err(|error| failure("orchestration_error", error.to_string()))?;
        return Ok(json!({ "status": "saved", "file": file }));
    }
    let key = format!(
        "{run_id}:{}",
        request_key(input.client_request_id.as_deref())
    );
    let card = Card {
        thread_id: thread_id.to_owned(),
        run_id: run_id.to_owned(),
        node_id: node_id.to_owned(),
        turn_item_id: format!(
            "turn-item:secret-request:{}:{}",
            encode_uri_component(thread_id),
            encode_uri_component(&key)
        ),
        key,
    };
    let cancel = card.record(scope, &input, "cancelled");
    let pending = card.record(scope, &input, "pending");
    let mut close = CloseCard {
        threads: Arc::clone(&threads),
        cancel: Some(cancel.clone()),
        pending: Some(tokio::spawn(Arc::clone(&threads).record_card(pending))),
    };
    if let Some(pending) = close.pending.as_mut() {
        let recorded = pending.await.map_err(|error| error.to_string());
        close.pending = None;
        if let Err(error) = recorded.and_then(|recorded| recorded) {
            close.cancel = None;
            return Err(record_failure(&error));
        }
    }
    let timeout = input
        .timeout_ms
        .unwrap_or(DEFAULT_SECRET_REQUEST_TIMEOUT_MS);
    let timeout = Duration::from_millis(timeout);
    let status = match tokio::time::timeout(timeout, card.answered(&threads, &cancel)).await {
        Ok(answered) => {
            let status = answered?;
            close.cancel = None;
            status
        }
        Err(_) => {
            if let Some(closed) = close.closing() {
                let _ = closed.await;
            }
            let records = Arc::clone(&threads).card_records(card.thread_id.clone());
            let records = records.await.ok();
            let answer = records
                .as_ref()
                .and_then(|records| card_status(records, &card.turn_item_id))
                .filter(|status| matches!(*status, "saved" | "declined"));
            answer.unwrap_or("timed_out").to_owned()
        }
    };
    if status != "saved" {
        return Ok(json!({ "status": status, "note": unsaved_note(&status) }));
    }
    if to_file {
        let saved = secrets.save_to_file(thread_id, &card.turn_item_id).await;
        let saved = saved.map_err(|error| failure("orchestration_error", error.to_string()))?;
        return Ok(match saved {
            SavedFiles::File(file) => json!({ "status": "saved", "file": file }),
            SavedFiles::Files(files) => json!({ "status": "saved", "files": files }),
        });
    }
    match secrets.saved_ref(thread_id, &card.turn_item_id) {
        Some(secret_ref) => Ok(json!({ "status": "saved", "secretRef": secret_ref })),
        None => Err(failure(
            "orchestration_error",
            "The user saved the secret, but it could not be read. Ask again with a new clientRequestId.",
        )),
    }
}

#[cfg(test)]
#[path = "request_secret_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
