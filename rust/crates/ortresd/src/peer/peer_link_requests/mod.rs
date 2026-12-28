//! Port of `apps/server/src/peer/PeerLinkRequests.ts`.
//!
//! Links an agent asks the user to make. The user picks the machine and access in a card, and
//! their client answers with its addresses and a pairing code that goes straight to
//! `PeerLinks.link`, never into the transcript or the agent's context. Asking does not wait
//! (provider CLIs abandon a long tool call): the answer reaches the agent as a notification.

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_protocol::message::error_defect;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::peer_links::PeerLinkCreateInput;
use super::peer_mcp_client::{
    LINKED_ENVIRONMENTS_OFF, PeerLink, PeerLinkError, PeerLinkErrorReason, PeerLinks,
    encode_uri_component,
};
use crate::mcp::mcp_invocation_context::OrchestratorMcpFailure;
use crate::thread_management_input::latest_active_run;

/// The agent that asks. The card is shown in, and answered from, its own thread.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkAsker {
    pub thread_id: String,
    pub provider_instance_id: String,
    pub request_namespace: String,
}

/// `OrchestratorMcpEnvironmentLinkInput`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EnvironmentLinkInput {
    pub environment_id: Option<String>,
    pub url: Option<String>,
    pub hint: Option<String>,
    pub reason: Option<String>,
    /// An `AuthMcpClientAccess`.
    pub requested_access: Option<String>,
    pub client_request_id: Option<String>,
}

/// `OrchestratorMcpEnvironmentLinkResult`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum EnvironmentLinkResult {
    Pending {
        turn_item_id: String,
    },
    Linked {
        environment_id: String,
        label: String,
        access: String,
    },
    Declined,
    Cancelled,
    Failed {
        message: String,
    },
}

/// Node's error from a thread read or command.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadFailure {
    pub message: String,
    /// The error as `Schema.Defect` sends it. Boxed to keep the error small.
    pub defect: Box<Value>,
}

impl ThreadFailure {
    /// `OrchestratorProjectionError`.
    pub fn unread(thread_id: &str) -> Self {
        let message = format!("Failed to load orchestration projection for thread {thread_id}.");
        Self {
            defect: Box::new(error_defect("OrchestratorProjectionError", &message)),
            message,
        }
    }
}

impl fmt::Display for ThreadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for ThreadFailure {}

/// What a card needs of `ThreadManagementService`.
pub trait CardThreads: Send + Sync {
    /// `getThreadRecords`. The records are in their encoded form.
    fn records<'a>(
        &'a self,
        thread_id: &'a str,
        field: ProjectionRecordField,
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadFailure>>;

    /// `dispatch` of a `link_request.record` command.
    fn record(&self, command: Value) -> BoxFuture<'_, Result<(), ThreadFailure>>;
}

/// `PeerLinks.link`.
pub trait LinkPeer: Send + Sync {
    fn link(&self, input: PeerLinkCreateInput) -> BoxFuture<'_, Result<PeerLink, PeerLinkError>>;
}

/// `PeerLinkRequestAnswerInput["answer"]`. Its `Debug` names the kind of answer and no more.
#[derive(Clone)]
pub enum PeerLinkRequestAnswer {
    /// `expected_environment_id` and `expected_label` are the answer's `environmentId` and `label`;
    /// `url` and `alternate_urls` are its `urls`.
    Link(PeerLinkCreateInput),
    UseExisting {
        environment_id: String,
    },
    Decline,
}

impl fmt::Debug for PeerLinkRequestAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Link(_) => "Link(<redacted>)",
            Self::UseExisting { .. } => "UseExisting",
            Self::Decline => "Decline",
        })
    }
}

#[derive(Debug, Clone)]
pub struct PeerLinkRequestAnswerInput {
    pub thread_id: String,
    pub turn_item_id: String,
    pub answer: PeerLinkRequestAnswer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerLinkRequestFailureReason {
    LoadFailed,
    NotFound,
    AlreadyAnswered,
    RecordFailed,
}

impl PeerLinkRequestFailureReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LoadFailed => "load_failed",
            Self::NotFound => "not_found",
            Self::AlreadyAnswered => "already_answered",
            Self::RecordFailed => "record_failed",
        }
    }
}

/// `PeerLinkRequestError`.
#[derive(Debug)]
pub struct PeerLinkRequestError {
    pub reason: PeerLinkRequestFailureReason,
    pub cause: Option<ThreadFailure>,
}

impl PeerLinkRequestError {
    fn caused_by(reason: PeerLinkRequestFailureReason, cause: ThreadFailure) -> Self {
        Self {
            reason,
            cause: Some(cause),
        }
    }

    pub fn encode(&self) -> Value {
        let mut error = json!({ "_tag": "PeerLinkRequestError", "reason": self.reason.as_str() });
        if let Some(cause) = &self.cause {
            error["cause"] = (*cause.defect).clone();
        }
        error
    }
}

impl From<PeerLinkRequestFailureReason> for PeerLinkRequestError {
    fn from(reason: PeerLinkRequestFailureReason) -> Self {
        Self {
            reason,
            cause: None,
        }
    }
}

impl fmt::Display for PeerLinkRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.reason {
            PeerLinkRequestFailureReason::LoadFailed => "Could not load the link request.",
            PeerLinkRequestFailureReason::NotFound => "This link request no longer exists.",
            PeerLinkRequestFailureReason::AlreadyAnswered => {
                "This link request was already answered."
            }
            PeerLinkRequestFailureReason::RecordFailed => "Could not update the link request.",
        })
    }
}

impl Error for PeerLinkRequestError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.cause
            .as_ref()
            .map(|cause| cause as &(dyn Error + 'static))
    }
}

fn text<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

fn owned(record: &Value, key: &str) -> Option<String> {
    text(record, key).map(str::to_owned)
}

/// The request as it was asked, which every update of its card repeats.
struct LinkRequestAsk {
    id: String,
    thread_id: String,
    run_id: String,
    node_id: String,
    url: Option<String>,
    reason: String,
    environment_id: Option<String>,
    hint: Option<String>,
    requested_access: Option<String>,
}

impl LinkRequestAsk {
    /// `None` for a card without a run or a node.
    fn of(card: &Value) -> Option<Self> {
        Some(Self {
            id: owned(card, "id")?,
            thread_id: owned(card, "threadId")?,
            run_id: owned(card, "runId")?,
            node_id: owned(card, "nodeId")?,
            url: owned(card, "url"),
            reason: owned(card, "reason").unwrap_or_default(),
            environment_id: owned(card, "environmentId"),
            hint: owned(card, "hint"),
            requested_access: owned(card, "requestedAccess"),
        })
    }

    /// `linkTarget`.
    fn target(&self) -> &str {
        link_target(self.url.as_deref(), self.environment_id.as_deref())
    }
}

/// What the agent's words call the target: its address, its id, or the user's pick.
fn link_target<'a>(url: Option<&'a str>, environment_id: Option<&'a str>) -> &'a str {
    url.or(environment_id).unwrap_or("a machine")
}

/// What a card update may change.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LinkRequestOutcome {
    Pending,
    Linked {
        environment_id: String,
        label: String,
        access: String,
    },
    Failed(String),
    Declined,
}

impl From<PeerLink> for LinkRequestOutcome {
    /// `linkedOutcome`.
    fn from(linked: PeerLink) -> Self {
        Self::Linked {
            environment_id: linked.environment_id,
            label: linked.label,
            access: linked.access,
        }
    }
}

impl From<PeerLinkError> for LinkRequestOutcome {
    fn from(error: PeerLinkError) -> Self {
        Self::Failed(error.message)
    }
}

impl LinkRequestOutcome {
    fn link_status(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Linked { .. } => "linked",
            Self::Failed(_) => "failed",
            Self::Declined => "declined",
        }
    }

    /// `outcomeNotice`: what the card says, and what to do next. It carries the outcome only,
    /// never the pairing code.
    fn notice(&self, card: &LinkRequestAsk) -> Value {
        let target = card.target();
        let (text, outcome, summary) = match self {
            Self::Linked {
                environment_id,
                label,
                access,
            } => (
                format!(
                    "The user linked {label} with {access} access. Pass environmentId {environment_id} to act there."
                ),
                "completed",
                format!("Linked {label}"),
            ),
            Self::Failed(failure) => (
                format!(
                    "Linking {target} failed: {failure}. Call t3_environment_link again if the user still wants it."
                ),
                "failed",
                format!("Could not link {target}"),
            ),
            Self::Pending | Self::Declined => (
                format!("The user declined to link {target}."),
                "cancelled",
                format!("Declined to link {target}"),
            ),
        };
        json!({
            "messageId": format!("message:link-request:{}", card.id),
            "text": text,
            "notification": {
                "source": { "kind": "background_task" },
                "outcome": outcome,
                "summary": summary,
            },
        })
    }
}

/// `cardId`. Turn item ids are global; scope the key to this thread and provider session, since a
/// later session may reuse it.
fn card_id(thread_id: &str, request_namespace: &str, key: &str) -> String {
    format!(
        "turn-item:link-request:{}:{}:{}",
        encode_uri_component(thread_id),
        encode_uri_component(request_namespace),
        encode_uri_component(key)
    )
}

/// `resultOf`: what a retry hears, which is the card's outcome without anything the user typed.
fn result_of(card: &Value) -> EnvironmentLinkResult {
    let text = |key: &str| owned(card, key);
    match text("linkStatus").as_deref() {
        Some("pending") => EnvironmentLinkResult::Pending {
            turn_item_id: text("id").unwrap_or_default(),
        },
        Some("linked") => EnvironmentLinkResult::Linked {
            environment_id: text("linkedEnvironmentId").unwrap_or_default(),
            label: text("linkedLabel").unwrap_or_else(|| {
                let (url, environment_id) = (text("url"), text("environmentId"));
                link_target(url.as_deref(), environment_id.as_deref()).to_owned()
            }),
            access: text("linkedAccess").unwrap_or_default(),
        },
        Some("failed") => EnvironmentLinkResult::Failed {
            message: text("failure").unwrap_or_else(|| "The link could not be made.".to_owned()),
        },
        Some("declined") => EnvironmentLinkResult::Declined,
        _ => EnvironmentLinkResult::Cancelled,
    }
}

fn failure(code: &'static str, message: impl Into<String>) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code,
        message: message.into(),
    }
}

fn unreadable(error: ThreadFailure) -> OrchestratorMcpFailure {
    failure(
        "orchestration_error",
        format!("Unable to read the link request: {error}"),
    )
}

pub struct PeerLinkRequestsDependencies {
    pub threads: Arc<dyn CardThreads>,
    pub peer_links: Arc<dyn PeerLinks>,
    pub link_peer: Arc<dyn LinkPeer>,
    /// Epoch milliseconds.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

/// `PeerLinkRequests`.
pub struct PeerLinkRequests {
    dependencies: PeerLinkRequestsDependencies,
    /// One answer per card at a time: two answers racing on one card must not both link. Other
    /// cards go on while a slow peer holds one.
    answer_locks: KeyedLock<String>,
    /// Per thread, held only to read a card before answering and to record the answer, never while
    /// linking. A link ends older cards for the same machine, but not one already being answered
    /// (its key is in `answer_locks`); an answer that starts after that reads the ended card and
    /// links nothing.
    lifecycle_locks: KeyedLock<String>,
}

pub fn make(dependencies: PeerLinkRequestsDependencies) -> PeerLinkRequests {
    PeerLinkRequests {
        dependencies,
        answer_locks: keyed_lock::make(),
        lifecycle_locks: keyed_lock::make(),
    }
}

impl PeerLinkRequests {
    async fn read_card(
        &self,
        thread_id: &str,
        turn_item_id: &str,
    ) -> Result<Option<Value>, ThreadFailure> {
        let records = self
            .dependencies
            .threads
            .records(
                thread_id,
                ProjectionRecordField::TurnItems,
                ProjectionRecordFilter {
                    turn_item_types: Some(vec!["link_request".to_owned()]),
                    message_roles: Some(Vec::new()),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await?;
        // A deleted thread's cards went with it.
        let deleted = !records.thread["deletedAt"].is_null();
        Ok(records
            .turn_items
            .into_iter()
            .find(|item| text(item, "id") == Some(turn_item_id))
            .filter(|item| text(item, "type") == Some("link_request") && !deleted))
    }

    /// The stored link to `environment_id`, or nothing once it has expired: an expired link needs a
    /// new pairing code, which only the card asks for.
    async fn usable_link(&self, environment_id: &str) -> Result<Option<PeerLink>, PeerLinkError> {
        let linked = self.dependencies.peer_links.get(environment_id).await?;
        let now = (self.dependencies.now)();
        Ok(linked.filter(|link| link.expires_at > now))
    }

    async fn record(
        &self,
        card: &LinkRequestAsk,
        outcome: &LinkRequestOutcome,
        command_id: String,
        wake: Option<Value>,
        answering_turn_item_ids: Option<Vec<String>>,
    ) -> Result<(), ThreadFailure> {
        let mut command = Map::new();
        let mut set = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                command.insert(key.to_owned(), value);
            }
        };
        set("type", Some(json!("link_request.record")));
        set("commandId", Some(json!(command_id)));
        set("threadId", Some(json!(card.thread_id)));
        set("runId", Some(json!(card.run_id)));
        set("nodeId", Some(json!(card.node_id)));
        set("turnItemId", Some(json!(card.id)));
        set("url", card.url.as_ref().map(|url| json!(url)));
        set("reason", Some(json!(card.reason)));
        set(
            "environmentId",
            card.environment_id.as_ref().map(|id| json!(id)),
        );
        set("hint", card.hint.as_ref().map(|hint| json!(hint)));
        set(
            "requestedAccess",
            card.requested_access.as_ref().map(|access| json!(access)),
        );
        set("linkStatus", Some(json!(outcome.link_status())));
        match outcome {
            LinkRequestOutcome::Linked {
                environment_id,
                label,
                access,
            } => {
                set("linkedEnvironmentId", Some(json!(environment_id)));
                set("linkedLabel", Some(json!(label)));
                set("linkedAccess", Some(json!(access)));
            }
            LinkRequestOutcome::Failed(failure) => set("failure", Some(json!(failure))),
            LinkRequestOutcome::Pending | LinkRequestOutcome::Declined => {}
        }
        set("wake", wake);
        set(
            "answeringTurnItemIds",
            answering_turn_item_ids.map(|ids| json!(ids)),
        );
        self.dependencies
            .threads
            .record(Value::Object(command))
            .await
    }

    /// Closes a card still waiting when its agent retries naming a machine linked meanwhile.
    /// Nothing wakes the agent: the retry itself returns the link.
    async fn close_as_linked(
        &self,
        thread_id: &str,
        turn_item_id: &str,
        linked: PeerLink,
    ) -> Result<(), ThreadFailure> {
        let _answering = self.answer_locks.lock(turn_item_id.to_owned()).await;
        let _lifecycle = self.lifecycle_locks.lock(thread_id.to_owned()).await;
        let card = self
            .read_card(thread_id, turn_item_id)
            .await?
            .filter(|card| text(card, "linkStatus") == Some("pending"));
        let Some(card) = card.as_ref().and_then(LinkRequestAsk::of) else {
            return Ok(());
        };
        self.record(
            &card,
            &linked.into(),
            format!("link-request:{}:linked-on-retry", card.id),
            None,
            Some(self.answer_locks.active_keys()),
        )
        .await
    }

    /// Shows a link card in the calling thread and returns at once. A retry with the same
    /// clientRequestId and MCP credential returns the card's current outcome. The caller checked
    /// that `asker` is an agent of its own thread (`requireThreadScope`).
    pub async fn request(
        &self,
        asker: &LinkAsker,
        input: EnvironmentLinkInput,
    ) -> Result<EnvironmentLinkResult, OrchestratorMcpFailure> {
        let thread_id = asker.thread_id.as_str();
        if !self.dependencies.peer_links.enabled().await {
            return Err(failure("capability_denied", LINKED_ENVIRONMENTS_OFF));
        }
        if input.url.is_some() && input.environment_id.is_some() {
            return Err(failure(
                "invalid_request",
                "Pass either environmentId or url, not both. Pass neither to let the user pick the machine.",
            ));
        }
        let namespace = asker.request_namespace.as_str();
        // A machine already linked needs no card: the agent can use it now.
        if let Some(environment_id) = &input.environment_id {
            let linked = self
                .usable_link(environment_id)
                .await
                .map_err(|error| failure("orchestration_error", error.message))?;
            if let Some(linked) = linked {
                if let Some(key) = &input.client_request_id {
                    let asked = card_id(thread_id, namespace, key);
                    self.close_as_linked(thread_id, &asked, linked.clone())
                        .await
                        .map_err(|error| {
                            failure(
                                "orchestration_error",
                                format!("Could not close the link request: {error}"),
                            )
                        })?;
                }
                return Ok(EnvironmentLinkResult::Linked {
                    environment_id: linked.environment_id,
                    label: linked.label,
                    access: linked.access,
                });
            }
        }
        // A retry with the same clientRequestId finds this card and records nothing.
        let (key, retried) = match input.client_request_id {
            Some(key) => (key, true),
            None => (uuid::Uuid::new_v4().to_string(), false),
        };
        let turn_item_id = card_id(thread_id, namespace, &key);
        if retried {
            let existing = self
                .read_card(thread_id, &turn_item_id)
                .await
                .map_err(unreadable)?;
            if let Some(existing) = existing {
                return Ok(result_of(&existing));
            }
        }
        let parent = self
            .dependencies
            .threads
            .records(
                thread_id,
                ProjectionRecordField::Runs,
                ProjectionRecordFilter {
                    message_roles: Some(Vec::new()),
                    ..ProjectionRecordFilter::default()
                },
            )
            .await
            .map_err(unreadable)?;
        let run = latest_active_run(&parent.runs).filter(|run| {
            text(run, "providerInstanceId") == Some(asker.provider_instance_id.as_str())
        });
        let ids = run.and_then(|run| Some((owned(run, "id")?, owned(run, "rootNodeId")?)));
        let Some((run_id, node_id)) = ids else {
            return Err(failure(
                "parent_not_active",
                "Asking to link an environment requires an active run owned by this MCP provider session.",
            ));
        };
        // Anything can answer at an address as any machine, so a card for an address names none. The
        // client names it from addresses it already has.
        let card = LinkRequestAsk {
            id: turn_item_id,
            thread_id: asker.thread_id.clone(),
            run_id,
            node_id,
            url: input.url,
            reason: input.reason.unwrap_or_default(),
            environment_id: input.environment_id,
            hint: input.hint,
            requested_access: input.requested_access,
        };
        let command_id = format!(
            "command:mcp:{}:link-pending:{}",
            encode_uri_component(namespace),
            encode_uri_component(&key)
        );
        self.record(&card, &LinkRequestOutcome::Pending, command_id, None, None)
            .await
            .map_err(|error| {
                failure(
                    "orchestration_error",
                    format!("Could not record the link request: {error}"),
                )
            })?;
        Ok(EnvironmentLinkResult::Pending {
            turn_item_id: card.id,
        })
    }

    /// `answerOutcome`: links the machine the user picked, or finds the link they chose to keep.
    async fn answer_outcome(&self, answer: PeerLinkRequestAnswer) -> LinkRequestOutcome {
        let linked = match answer {
            PeerLinkRequestAnswer::Decline => return LinkRequestOutcome::Declined,
            PeerLinkRequestAnswer::UseExisting { environment_id } => {
                self.usable_link(&environment_id).await.and_then(|linked| {
                    linked.ok_or_else(|| PeerLinkError::new(PeerLinkErrorReason::UnknownLink, "That environment is no longer linked here, or its link expired. Link it again.".to_owned()))
                })
            }
            PeerLinkRequestAnswer::Link(link) => self.dependencies.link_peer.link(link).await,
        };
        linked.map_or_else(LinkRequestOutcome::from, LinkRequestOutcome::from)
    }

    /// Answers a pending card and tells the agent. Linking uses the pairing code once; a link the
    /// other environment refuses closes the card as failed, with its reason.
    pub async fn answer(
        &self,
        input: PeerLinkRequestAnswerInput,
    ) -> Result<(), PeerLinkRequestError> {
        use PeerLinkRequestFailureReason as Reason;
        let PeerLinkRequestAnswerInput {
            thread_id,
            turn_item_id,
            answer,
        } = input;
        let _answering = self.answer_locks.lock(turn_item_id.clone()).await;
        let card = {
            let _lifecycle = self.lifecycle_locks.lock(thread_id.clone()).await;
            self.read_card(&thread_id, &turn_item_id)
                .await
                .map_err(|cause| PeerLinkRequestError::caused_by(Reason::LoadFailed, cause))?
                .ok_or(Reason::NotFound)?
        };
        let ask = LinkRequestAsk::of(&card).ok_or(Reason::NotFound)?;
        // Any time while the card is open: the agent hears the answer as a notification, whether or
        // not its run is still going.
        if text(&card, "linkStatus") != Some("pending") {
            return Err(Reason::AlreadyAnswered.into());
        }
        // An id beside an address is what answered there, recorded by an older server. Linking that
        // machine could send its pairing code to the address.
        let names_what_answered = ask.url.is_some() && ask.environment_id.is_some();
        let outcome = match answer {
            PeerLinkRequestAnswer::Link(link)
                if names_what_answered && link.expected_environment_id.is_some() =>
            {
                LinkRequestOutcome::Failed(
                    "This request is from before an update. Ask for the link again.".to_owned(),
                )
            }
            answer => self.answer_outcome(answer).await,
        };
        // If Stop closed the card while linking, the card keeps that; the link itself stands and
        // Settings lists it.
        let _lifecycle = self.lifecycle_locks.lock(thread_id).await;
        self.record(
            &ask,
            &outcome,
            format!("link-request:{}:{}", ask.id, outcome.link_status()),
            Some(outcome.notice(&ask)),
            Some(self.answer_locks.active_keys()),
        )
        .await
        .map_err(|cause| PeerLinkRequestError::caused_by(Reason::RecordFailed, cause))
    }
}

#[cfg(test)]
mod tests;
