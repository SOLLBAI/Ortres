#![allow(dead_code)]

//! The `pullRequests.*` methods over `PullRequestService` and `PullRequestReviewGuideService`, as
//! `apps/server/src/ws.ts` wires them. `pullRequests.linkedThreads` reads threads instead and is
//! not here.
//!
//! A payload is decoded as the contract's `Schema.Struct` decodes it: unknown fields are dropped,
//! `null` in an optional field is `undefined`, and trimmed text is trimmed. One the schema would
//! reject goes back to Node, which answers with its own schema error.

use std::future::Future;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use ortres_store::pull_request_review_guides::ThreadPullRequestKey;
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::effect_cache::Read;
use super::pull_request_merge_event::PullRequestService;
use super::refresh_after_turn::{StackOptions, SummaryOptions};
use super::verdict_labels::wire_error;
use crate::forge::source_control_core::server_source_control_rate_limit::interactively;
use crate::methods::hand_back;
use crate::pull_request::pull_request_review_guide_service::PullRequestReviewGuideService;
use crate::pull_request::pull_request_sync_key::{PullRequestRef, pull_request_sync_key};

/// Each method that answers once, with the scope its caller needs.
///
/// `generateReviewGuide` and `reviewGuide` are mounted apart from the rest, in `live::guides`.
pub const METHODS: [(&str, &str); 32] = [
    ("pullRequests.activity", "orchestration:read"),
    ("pullRequests.changeBreakdown", "orchestration:read"),
    ("pullRequests.checks", "orchestration:read"),
    ("pullRequests.comment", "source-control:write"),
    ("pullRequests.detail", "orchestration:read"),
    ("pullRequests.diffFileContents", "orchestration:read"),
    ("pullRequests.filesViewed", "orchestration:read"),
    ("pullRequests.filterOptions", "orchestration:read"),
    ("pullRequests.generateReviewGuide", "orchestration:operate"),
    ("pullRequests.invalidate", "orchestration:read"),
    ("pullRequests.labelCandidates", "orchestration:read"),
    ("pullRequests.list", "orchestration:read"),
    ("pullRequests.listStats", "orchestration:read"),
    ("pullRequests.preview", "orchestration:read"),
    ("pullRequests.replyToThread", "source-control:write"),
    ("pullRequests.reportState", "orchestration:read"),
    ("pullRequests.requestReviewers", "source-control:write"),
    ("pullRequests.reviewGuide", "orchestration:read"),
    ("pullRequests.reviewerCandidates", "orchestration:read"),
    ("pullRequests.routing", "orchestration:read"),
    ("pullRequests.routingIdentity", "orchestration:read"),
    ("pullRequests.runAction", "source-control:write"),
    ("pullRequests.setFilesViewed", "source-control:write"),
    ("pullRequests.setLabels", "source-control:write"),
    ("pullRequests.setReaction", "source-control:write"),
    ("pullRequests.setThreadResolution", "source-control:write"),
    ("pullRequests.stack", "orchestration:read"),
    ("pullRequests.submitReview", "source-control:write"),
    ("pullRequests.summary", "orchestration:read"),
    ("pullRequests.threadComments", "orchestration:read"),
    ("pullRequests.update", "source-control:write"),
    ("pullRequests.updateComment", "source-control:write"),
];

/// Each method that answers with a stream, with the scope its caller needs.
pub const STREAMS: [(&str, &str); 2] = [
    (
        "pullRequests.subscribeLinkedThreadRefreshes",
        "orchestration:read",
    ),
    ("pullRequests.subscribeRefreshes", "orchestration:read"),
];

/// `PullRequestSyncReactor`, which runs in Node.
pub trait PullRequestSyncReactor: Send + Sync {
    /// `requestSync`.
    fn request_sync(&self, key: ThreadPullRequestKey) -> BoxFuture<'_, ()>;
}

/// What the handlers of `ws.ts` close over.
#[derive(Clone)]
pub struct PullRequestRpc {
    pub pull_requests: PullRequestService,
    /// `None` while their methods stay with Node.
    pub review_guides: Option<PullRequestReviewGuideService>,
    pub sync: Option<Arc<dyn PullRequestSyncReactor>>,
}

type Decode = fn(&Value) -> Option<Value>;

struct Field {
    name: &'static str,
    required: bool,
    decode: Decode,
}

const fn required(name: &'static str, decode: Decode) -> Field {
    Field {
        name,
        required: true,
        decode,
    }
}

const fn optional(name: &'static str, decode: Decode) -> Field {
    Field {
        name,
        required: false,
        decode,
    }
}

fn record(value: &Value, fields: &[&[Field]]) -> Option<Value> {
    let given = value.as_object()?;
    let mut decoded = Map::new();
    for field in fields.iter().copied().flatten() {
        match given.get(field.name).filter(|value| !value.is_null()) {
            Some(value) => {
                decoded.insert(field.name.to_owned(), (field.decode)(value)?);
            }
            None if field.required => return None,
            None => {}
        }
    }
    Some(Value::Object(decoded))
}

/// `String.length`, which the contract's bounds count in.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `TrimmedNonEmptyString`, at most `MOST` long.
fn words_up_to<const MOST: usize>(value: &Value) -> Option<Value> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty() && length(text) <= MOST).then(|| json!(text))
}

const WORDS: Decode = words_up_to::<{ usize::MAX }>;

/// Text whose edges matter, between `LEAST` and `MOST` long.
fn verbatim<const LEAST: usize, const MOST: usize>(value: &Value) -> Option<Value> {
    (LEAST..=MOST)
        .contains(&length(value.as_str()?))
        .then(|| value.clone())
}

const FILE_PATH: Decode = verbatim::<1, 4_096>;
const NOT_EMPTY: Decode = verbatim::<1, { usize::MAX }>;
const COMMENT_BODY: Decode = verbatim::<1, 65_536>;
const OPTIONAL_BODY: Decode = verbatim::<0, 65_536>;

fn flag(value: &Value) -> Option<Value> {
    value.is_boolean().then(|| value.clone())
}

fn integer<const LEAST: u64, const MOST: u64>(value: &Value) -> Option<Value> {
    (LEAST..=MOST)
        .contains(&value.as_u64()?)
        .then(|| value.clone())
}

const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
const POSITIVE: Decode = integer::<1, MAX_SAFE_INTEGER>;
const COUNT: Decode = integer::<0, MAX_SAFE_INTEGER>;

fn literal(value: &Value, allowed: &[&str]) -> Option<Value> {
    allowed.contains(&value.as_str()?).then(|| value.clone())
}

fn list(value: &Value, least: usize, most: usize, decode: Decode) -> Option<Value> {
    let items = value.as_array()?;
    if !(least..=most).contains(&items.len()) {
        return None;
    }
    items.iter().map(decode).collect::<Option<_>>()
}

/// `PullRequestRef`.
const REFERENCE: &[Field] = &[
    required("projectId", WORDS),
    optional("host", WORDS),
    optional("expectedAccountId", WORDS),
    optional("allowStale", flag),
    required("repository", WORDS),
    required("number", POSITIVE),
];

fn reference(value: &Value) -> Option<Value> {
    record(value, &[REFERENCE])
}

const FILTERS: &[Field] = &[
    optional("draft", |value| literal(value, &["only", "hide"])),
    optional("review", |value| {
        literal(
            value,
            &[
                "approved",
                "changes-requested",
                "review-required",
                "none",
                "undecided",
            ],
        )
    }),
    optional("checks", |value| literal(value, &["passing", "failing"])),
    optional("labels", |value| list(value, 0, 10, qualifiers)),
    optional("excludedLabels", qualifiers),
    optional("author", words_up_to::<200>),
    optional("assignee", words_up_to::<200>),
];

/// `PullRequestQualifierValues`.
fn qualifiers(value: &Value) -> Option<Value> {
    list(value, 0, 10, words_up_to::<200>)
}

fn project_ids(value: &Value) -> Option<Value> {
    list(value, 0, 100, WORDS)
}

/// `PullRequestListCursors`.
fn cursors(value: &Value) -> Option<Value> {
    value
        .as_object()?
        .iter()
        .map(|(name, cursor)| {
            let name = js_trim(name);
            let cursor = words_up_to::<4_096>(cursor)?;
            (!name.is_empty()).then(|| (name.to_owned(), cursor))
        })
        .collect::<Option<Map<_, _>>>()
        .map(Value::Object)
}

const LIST: &[Field] = &[
    required("state", |value| {
        literal(value, &["all", "open", "closed", "merged"])
    }),
    optional("involvement", |value| {
        literal(value, &["all", "reviewing", "authored"])
    }),
    optional("filters", |value| record(value, &[FILTERS])),
    optional("projectId", WORDS),
    optional("projectIds", project_ids),
    optional("host", WORDS),
    optional("limit", integer::<1, 500>),
    optional("cursors", cursors),
    optional("query", words_up_to::<200>),
    optional("since", COUNT),
];

const FILTER_OPTIONS: &[Field] = &[
    required("kind", |value| {
        literal(value, &["labels", "authors", "references"])
    }),
    optional("projectId", WORDS),
    optional("projectIds", project_ids),
    optional("host", WORDS),
    optional("query", words_up_to::<100>),
    optional("sigil", |value| literal(value, &["#", "!"])),
];

const REPORT_STATE: &[Field] = &[
    required("reference", reference),
    required("state", |value| {
        literal(value, &["open", "closed", "merged"])
    }),
    optional("isDraft", flag),
];

const DIFF_FILE_CONTENTS: &[Field] = &[
    optional("commit", WORDS),
    required("changeType", |value| {
        literal(
            value,
            &["change", "rename-pure", "rename-changed", "new", "deleted"],
        )
    }),
    required("oldPath", NOT_EMPTY),
    required("newPath", NOT_EMPTY),
];

const DIFF_PAGE: &[Field] = &[
    optional("cursor", WORDS),
    optional("commit", WORDS),
    optional("path", WORDS),
];

const FILE_VIEWED: &[Field] = &[
    required("path", FILE_PATH),
    required("viewed", flag),
    optional("revision", words_up_to::<256>),
];

const STACK_HEAD: &[Field] = &[required("number", POSITIVE), required("headSha", WORDS)];

const ACTION: &[Field] = &[
    optional("stackNumber", POSITIVE),
    optional("expectedStackHeads", |value| {
        list(value, 0, usize::MAX, |head| record(head, &[STACK_HEAD]))
    }),
    optional("expectedHeadSha", WORDS),
    required("action", |value| {
        literal(
            value,
            &[
                "merge",
                "ready",
                "draft",
                "close",
                "reopen",
                "delete-branch",
                "update-branch",
                "enable-auto-merge",
                "disable-auto-merge",
                "revert",
                "approve-workflows",
            ],
        )
    }),
    optional("mergeMethod", |value| {
        literal(value, &["merge", "squash", "rebase", "fast-forward"])
    }),
    optional("updateMethod", |value| literal(value, &["merge", "rebase"])),
    optional("replyWithSummary", |value| {
        (value == true).then(|| value.clone())
    }),
];

const KIND: &[Field] = &[required("kind", WORDS)];
const OLD_LINE: &[Field] = &[required("oldLine", POSITIVE)];
const NEW_LINE: &[Field] = &[required("newLine", POSITIVE)];
const SIDE: &[Field] = &[required("side", |value| literal(value, &["left", "right"]))];

/// `PullRequestReviewPosition`.
fn position(value: &Value) -> Option<Value> {
    match value.get("kind")?.as_str()? {
        "added" => record(value, &[KIND, NEW_LINE]),
        "deleted" => record(value, &[KIND, OLD_LINE]),
        "context" => record(value, &[KIND, OLD_LINE, NEW_LINE, SIDE]),
        _ => None,
    }
}

const REVIEW_COMMENT: &[Field] = &[
    required("path", WORDS),
    optional("oldPath", WORDS),
    required("position", position),
    optional("startPosition", position),
    required("body", COMMENT_BODY),
];

const SUBMIT_REVIEW: &[Field] = &[
    optional("expectedHeadSha", WORDS),
    required("verdict", |value| {
        literal(value, &["comment", "approve", "request-changes"])
    }),
    required("body", OPTIONAL_BODY),
    required("comments", |value| {
        list(value, 0, usize::MAX, |comment| {
            record(comment, &[REVIEW_COMMENT])
        })
    }),
];

const REACTION: &[Field] = &[
    optional("subjectId", WORDS),
    required("content", |value| {
        literal(
            value,
            &[
                "thumbs-up",
                "thumbs-down",
                "laugh",
                "hooray",
                "confused",
                "heart",
                "rocket",
                "eyes",
            ],
        )
    }),
    required("reacted", flag),
];

const REVIEWER: &[Field] = &[
    required("id", WORDS),
    required("kind", |value| literal(value, &["user", "team"])),
];

const COMMENT: &[Field] = &[required("body", COMMENT_BODY)];

const INVALIDATE: &[Field] = &[
    optional("reference", reference),
    optional("filesViewedOnly", flag),
];

const LIST_STATS: &[Field] = &[required("refs", |value| list(value, 0, 500, reference))];

const REVIEWER_CANDIDATES: &[Field] = &[optional("query", words_up_to::<100>)];

const REVIEWER_REQUEST: &[Field] = &[
    required("reviewers", |value| {
        list(value, 1, 25, |reviewer| record(reviewer, &[REVIEWER]))
    }),
    required("requested", flag),
];

const ROUTING_IDENTITY_INPUT: &[Field] = &[required("host", WORDS)];

const SET_FILES_VIEWED: &[Field] = &[required("files", |value| {
    list(value, 0, 500, |file| record(file, &[FILE_VIEWED]))
})];

const LABEL_CHANGE: &[Field] = &[
    required("labels", |value| list(value, 1, 25, WORDS)),
    required("applied", flag),
];

const THREAD_COMMENTS: &[Field] = &[required("threadId", WORDS), required("cursor", WORDS)];

const THREAD_REPLY: &[Field] = &[required("threadId", WORDS), required("body", COMMENT_BODY)];

const THREAD_RESOLUTION: &[Field] = &[required("threadId", WORDS), required("resolved", flag)];

const UPDATE: &[Field] = &[
    optional("title", words_up_to::<1_024>),
    optional("body", OPTIONAL_BODY),
    optional("maintainerCanModify", flag),
];

const COMMENT_UPDATE: &[Field] = &[
    required("commentId", WORDS),
    required("kind", |value| {
        literal(value, &["issue-comment", "review-comment"])
    }),
    required("body", COMMENT_BODY),
];

/// The fields of a method's payload in `packages/contracts/src/pullRequest.ts`.
fn payload_fields(method: &str) -> Option<Vec<&'static [Field]>> {
    let own = match method {
        "pullRequests.filterOptions" => return Some(vec![FILTER_OPTIONS]),
        "pullRequests.invalidate" => return Some(vec![INVALIDATE]),
        "pullRequests.list" => return Some(vec![LIST]),
        "pullRequests.listStats" => return Some(vec![LIST_STATS]),
        "pullRequests.reportState" => return Some(vec![REPORT_STATE]),
        "pullRequests.routingIdentity" => return Some(vec![ROUTING_IDENTITY_INPUT]),
        "pullRequests.activity"
        | "pullRequests.changeBreakdown"
        | "pullRequests.checks"
        | "pullRequests.detail"
        | "pullRequests.filesViewed"
        | "pullRequests.generateReviewGuide"
        | "pullRequests.labelCandidates"
        | "pullRequests.preview"
        | "pullRequests.reviewGuide"
        | "pullRequests.routing"
        | "pullRequests.stack"
        | "pullRequests.summary" => &[],
        "pullRequests.comment" => COMMENT,
        "pullRequests.diffFileContents" => DIFF_FILE_CONTENTS,
        "pullRequests.replyToThread" => THREAD_REPLY,
        "pullRequests.requestReviewers" => REVIEWER_REQUEST,
        "pullRequests.reviewerCandidates" => REVIEWER_CANDIDATES,
        "pullRequests.runAction" => ACTION,
        "pullRequests.setFilesViewed" => SET_FILES_VIEWED,
        "pullRequests.setLabels" => LABEL_CHANGE,
        "pullRequests.setReaction" => REACTION,
        "pullRequests.setThreadResolution" => THREAD_RESOLUTION,
        "pullRequests.submitReview" => SUBMIT_REVIEW,
        "pullRequests.threadComments" => THREAD_COMMENTS,
        "pullRequests.update" => UPDATE,
        "pullRequests.updateComment" => COMMENT_UPDATE,
        _ => return None,
    };
    Some(vec![REFERENCE, own])
}

pub fn decode_payload(method: &str, payload: &Value) -> Option<Value> {
    record(payload, &payload_fields(method)?)
}

/// `PullRequestDiffInput`, which only comes over HTTP.
pub fn decode_diff(payload: &Value) -> Option<Value> {
    record(payload, &[REFERENCE, DIFF_PAGE])
}

/// A write has already happened by now, so an answer that cannot be encoded is a defect rather
/// than a hand-back that would run it twice.
fn answer<T: Serialize>(result: Read<T>) -> Result<Value, Failure> {
    match result {
        Ok(value) => serde_json::to_value(value).map_err(|error| {
            Failure::Die(json!({ "name": "Error", "message": error.to_string() }))
        }),
        Err(error) => Err(Failure::Fail(wire_error(error))),
    }
}

/// Encoding drops what the contract does not name, such as a host's own identity fields.
fn only(value: Value, fields: &[&str]) -> Value {
    match value {
        Value::Object(mut given) => {
            given.retain(|name, _| fields.contains(&name.as_str()));
            Value::Object(given)
        }
        other => other,
    }
}

/// Each operation's future is large. Built in the dispatcher, all of them would share its stack
/// frame, which is more than the 1 MiB main thread of ortresd on Windows holds.
#[inline(never)]
fn boxed<'a, F: Future + Send + 'a>(work: impl FnOnce() -> F) -> BoxFuture<'a, F::Output> {
    Box::pin(work())
}

impl PullRequestRpc {
    /// `withPullRequestViewer`: `work` runs as the account `input` expects.
    fn as_viewer<'a, T, F>(
        &'a self,
        input: &'a Value,
        work: impl FnOnce() -> F,
    ) -> BoxFuture<'a, Result<Value, Failure>>
    where
        T: Serialize + Send + 'a,
        F: Future<Output = Read<T>> + Send + 'a,
    {
        let work = boxed(work);
        Box::pin(async move {
            answer(
                self.pull_requests
                    .with_routing_credential(input, work)
                    .await,
            )
        })
    }

    /// `resolvePullRequestSyncKey`.
    pub(super) async fn resolve_sync_key(&self, reference: &Value) -> Option<ThreadPullRequestKey> {
        let text = |key: &str| reference[key].as_str().map(str::to_owned);
        let wanted = PullRequestRef {
            project_id: text("projectId")?,
            host: text("host"),
            repository: text("repository")?,
            number: reference["number"].as_i64()?,
        };
        let dependencies = &self.pull_requests.0.dependencies;
        let identity = if wanted.host.is_some() && wanted.repository.contains('/') {
            None
        } else {
            let shell = dependencies
                .projects
                .get_shell(wanted.project_id.clone())
                .await
                .ok()?;
            let identity = match shell {
                // The shells ortresd reads from the database carry no identity.
                Some(shell) if shell["repositoryIdentity"].is_null() => {
                    let root = shell["workspaceRoot"].as_str().unwrap_or_default();
                    (dependencies.resolve_repository_identity)(root.to_owned()).await
                }
                shell => shell.map(|shell| shell["repositoryIdentity"].clone()),
            };
            identity.and_then(|identity| serde_json::from_value(identity).ok())
        };
        pull_request_sync_key(&dependencies.definitions, &wanted, identity.as_ref())
    }

    async fn request_sync(&self, reference: &Value) {
        if let Some(sync) = &self.sync
            && let Some(key) = self.resolve_sync_key(reference).await
        {
            sync.request_sync(key).await;
        }
    }

    /// Answers one of [`METHODS`]; the caller has checked the scope.
    pub async fn call(&self, method: &str, payload: Value) -> Result<Value, Failure> {
        let input = &decode_payload(method, &payload).ok_or_else(hand_back)?;
        let service = &self.pull_requests;
        // Settings only Node can read must not reach the client as an error.
        (service.0.dependencies.get_settings)()
            .await
            .map_err(|_| hand_back())?;
        match method {
            "pullRequests.list" => answer(boxed(|| service.list(input)).await),
            "pullRequests.listStats" => answer(boxed(|| service.list_stats(input)).await),
            "pullRequests.filterOptions" => answer(boxed(|| service.filter_options(input)).await),
            "pullRequests.routingIdentity" => answer(
                boxed(|| service.routing_identity(input))
                    .await
                    .map(|identity| only(identity, ROUTING_IDENTITY)),
            ),
            "pullRequests.routing" => answer(
                boxed(|| service.routing(input))
                    .await
                    .map(|routing| only(routing, ROUTING)),
            ),
            "pullRequests.reportState" => answer(boxed(|| service.report_state(input)).await),
            "pullRequests.invalidate" => {
                boxed(|| service.invalidate(input, true)).await;
                if let Some(reference) = input.get("reference")
                    && input["filesViewedOnly"] != true
                {
                    self.request_sync(reference).await;
                }
                Ok(Value::Null)
            }
            "pullRequests.summary" => {
                self.as_viewer(input, || service.summary(input, SummaryOptions::default()))
                    .await
            }
            "pullRequests.stack" => {
                self.as_viewer(input, || service.stack(input, StackOptions::default()))
                    .await
            }
            "pullRequests.detail" => {
                self.as_viewer(input, || interactively(service.detail(input)))
                    .await
            }
            "pullRequests.preview" => self.as_viewer(input, || service.preview(input)).await,
            "pullRequests.checks" => self.as_viewer(input, || service.checks(input)).await,
            "pullRequests.activity" => {
                self.as_viewer(input, || interactively(service.activity(input)))
                    .await
            }
            "pullRequests.reviewGuide" => {
                let guides = self.review_guides.as_ref().ok_or_else(hand_back)?;
                self.as_viewer(input, || guides.get(input)).await
            }
            "pullRequests.generateReviewGuide" => {
                let guides = self.review_guides.as_ref().ok_or_else(hand_back)?;
                self.as_viewer(input, || guides.generate(input)).await
            }
            "pullRequests.threadComments" => {
                self.as_viewer(input, || service.thread_comments(input))
                    .await
            }
            "pullRequests.diffFileContents" => {
                self.as_viewer(input, || service.diff_file_contents(input))
                    .await
            }
            "pullRequests.filesViewed" => {
                self.as_viewer(input, || service.files_viewed(input)).await
            }
            "pullRequests.changeBreakdown" => {
                self.as_viewer(input, || service.change_breakdown(input))
                    .await
            }
            "pullRequests.setFilesViewed" => {
                self.as_viewer(input, || service.set_files_viewed(input))
                    .await
            }
            "pullRequests.runAction" => {
                let outcome = self.as_viewer(input, || service.run_action(input)).await?;
                self.request_sync(input).await;
                Ok(outcome)
            }
            "pullRequests.update" => self.as_viewer(input, || service.update(input)).await,
            "pullRequests.comment" => self.as_viewer(input, || service.comment(input)).await,
            "pullRequests.updateComment" => {
                self.as_viewer(input, || service.update_comment(input))
                    .await
            }
            "pullRequests.submitReview" => {
                self.as_viewer(input, || service.submit_review(input)).await
            }
            "pullRequests.replyToThread" => {
                self.as_viewer(input, || service.reply_to_thread(input))
                    .await
            }
            "pullRequests.setThreadResolution" => {
                self.as_viewer(input, || service.set_thread_resolution(input))
                    .await
            }
            "pullRequests.setReaction" => {
                self.as_viewer(input, || service.set_reaction(input)).await
            }
            "pullRequests.reviewerCandidates" => {
                self.as_viewer(input, || service.reviewer_candidates(input))
                    .await
            }
            "pullRequests.requestReviewers" => {
                self.as_viewer(input, || service.request_reviewers(input))
                    .await
            }
            "pullRequests.labelCandidates" => {
                self.as_viewer(input, || service.label_candidates(input))
                    .await
            }
            "pullRequests.setLabels" => self.as_viewer(input, || service.set_labels(input)).await,
            _ => Err(hand_back()),
        }
    }

    /// Answers one of [`STREAMS`] with its revisions; the caller has checked the scope.
    pub fn subscribe(&self, method: &str) -> Option<BoxStream<'static, Value>> {
        let revisions = match method {
            "pullRequests.subscribeRefreshes" => self.pull_requests.subscribe_refreshes(),
            "pullRequests.subscribeLinkedThreadRefreshes" => {
                self.pull_requests.subscribe_linked_thread_refreshes()
            }
            _ => return None,
        };
        Some(revisions.map(Value::from).boxed())
    }
}

/// `PullRequestRoutingIdentityResult`.
const ROUTING_IDENTITY: &[&str] = &["accountId", "host", "provider", "viewer"];
/// `PullRequestRoutingResult`.
const ROUTING: &[&str] = &[
    "accountId",
    "host",
    "provider",
    "viewer",
    "projectTitle",
    "workspaceRoot",
];

#[cfg(test)]
#[path = "pull_request_rpc_tests.rs"]
mod tests;
