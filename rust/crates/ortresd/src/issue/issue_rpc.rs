#![allow(dead_code)]

//! The `issues.*` and `issueTrackers.*` methods over `IssueService` and
//! `IssueTrackerConnections`, as `apps/server/src/ws.ts` wires them.
//!
//! A payload the contract schema would reject, or would rewrite by trimming, goes back to Node,
//! which answers with its own schema error.

use futures::future::BoxFuture;
use ortres_protocol::Failure;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::issue::issue_service::{IssueError, IssueListInput, IssueService};
use crate::issue::issue_tracker_connections::IssueTrackerConnections;
use crate::methods::hand_back;

/// Each method with the scope its caller needs.
pub const METHODS: [(&str, &str); 13] = [
    ("issueTrackers.bindProject", "settings:write"),
    ("issueTrackers.connect", "settings:write"),
    ("issueTrackers.list", "orchestration:read"),
    ("issues.candidates", "orchestration:read"),
    ("issues.comment", "source-control:write"),
    ("issues.comments", "orchestration:read"),
    ("issues.create", "source-control:write"),
    ("issues.detail", "orchestration:read"),
    ("issues.list", "orchestration:read"),
    ("issues.react", "source-control:write"),
    ("issues.setState", "source-control:write"),
    ("issues.templates", "orchestration:read"),
    ("issues.update", "source-control:write"),
];

const MAX_BODY: usize = 65_536;
const MAX_TEXT: usize = 4_096;
const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

/// `String.length`, which the contract's bounds count in.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn is_trimmed(text: &str) -> bool {
    let edge = |c: char| c.is_whitespace() || c == '\u{feff}';
    !text.is_empty() && !text.starts_with(edge) && !text.ends_with(edge)
}

/// `^[a-z0-9][a-z0-9-]*$`, at most 64 long; a tracker kind also starts with a letter.
fn is_slug(text: &str, digit_first: bool) -> bool {
    let mut characters = text.chars();
    let starts = characters
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || (digit_first && c.is_ascii_digit()));
    starts
        && text.len() <= 64
        && characters.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The bounds of one field. `listing` marks `issues.list`, whose labels are bounded apart.
fn is_field_valid(method: &str, key: &str, value: &Value) -> bool {
    let listing = method == "issues.list";
    match value {
        Value::String(text) => match key {
            "body" => length(text) <= MAX_BODY && (method != "issues.comment" || !text.is_empty()),
            "tracker" => is_slug(text, false),
            "accountId" => is_slug(text, true),
            "title" => is_trimmed(text) && length(text) <= 1_024,
            "query" => is_trimmed(text) && length(text) <= 200,
            "assignee" => is_trimmed(text) && length(text) <= 320,
            "baseUrl" => is_trimmed(text) && length(text) <= 2_048,
            _ => is_trimmed(text) && length(text) <= MAX_TEXT,
        },
        Value::Array(items) => {
            let (most, longest) = match key {
                "labels" if listing => (20, 200),
                "labels" => (50, MAX_TEXT),
                "assignees" => (25, MAX_TEXT),
                "removedNames" => (1_000, MAX_TEXT),
                "excludeProjectIds" => (1_000, MAX_TEXT),
                "additionalScopes" => (250, MAX_TEXT),
                _ => return false,
            };
            items.len() <= most
                && items.iter().all(|item| {
                    item.as_str()
                        .is_some_and(|text| is_trimmed(text) && length(text) <= longest)
                })
        }
        Value::Object(fields) => fields.iter().all(|(name, field)| {
            if key == "cursors" {
                is_trimmed(name)
                    && field
                        .as_str()
                        .is_some_and(|text| is_trimmed(text) && length(text) <= MAX_TEXT)
            } else if key == "labelChanges" {
                match name.as_str() {
                    "add" => is_field_valid(method, "labels", field),
                    "remove" => is_field_valid(method, "removedNames", field),
                    _ => false,
                }
            } else if key == "assigneeChanges" {
                match name.as_str() {
                    "add" => field.as_array().is_some_and(|items| {
                        items.len() <= 25
                            && items.iter().all(|item| {
                                item.as_object().is_some_and(|person| {
                                    person.len() == 2
                                        && ["id", "login"].iter().all(|field| {
                                            person.get(*field).and_then(Value::as_str).is_some_and(
                                                |text| is_trimmed(text) && length(text) <= MAX_TEXT,
                                            )
                                        })
                                })
                            })
                    }),
                    "remove" => is_field_valid(method, "removedNames", field),
                    _ => false,
                }
            } else {
                is_field_valid(method, name, field)
            }
        }),
        Value::Number(number) => match key {
            "limit" => number
                .as_u64()
                .is_some_and(|limit| (1..=200).contains(&limit)),
            "since" => number
                .as_u64()
                .is_some_and(|since| since <= MAX_SAFE_INTEGER),
            _ => true,
        },
        Value::Null | Value::Bool(_) => true,
    }
}

fn input<T: DeserializeOwned>(method: &str, payload: Value) -> Result<T, Failure> {
    let valid = payload.is_object()
        && is_field_valid(method, "", &payload)
        && (method != "issues.list" || payload.get("state").is_some_and(Value::is_string));
    if !valid {
        return Err(hand_back());
    }
    serde_json::from_value(payload).map_err(|_| hand_back())
}

/// A write has already happened by now, so an answer that cannot be encoded is a defect rather
/// than a hand-back that would run it twice.
fn encode<T: Serialize>(value: &T) -> Result<Value, Failure> {
    serde_json::to_value(value)
        .map_err(|error| Failure::Die(json!({ "name": "Error", "message": error.to_string() })))
}

fn answer<T: Serialize, E: Serialize>(result: Result<T, E>) -> Result<Value, Failure> {
    match result {
        Ok(value) => encode(&value),
        Err(error) => Err(Failure::Fail(encode(&error)?)),
    }
}

/// Builds and boxes a method's future in a frame of its own. Built in [`call`], all of them would
/// share its stack frame, and ortresd answers on its main thread, which has 1 MiB on Windows.
#[inline(never)]
fn boxed<'a, F: Future + Send + 'a>(work: impl FnOnce() -> F) -> BoxFuture<'a, F::Output> {
    Box::pin(work())
}

/// Answers one of [`METHODS`]; the caller has checked the scope.
pub async fn call(
    method: &str,
    payload: Value,
    issues: &IssueService,
    trackers: &IssueTrackerConnections,
) -> Result<Value, Failure> {
    match method {
        "issueTrackers.list" => answer(boxed(|| trackers.list()).await),
        "issueTrackers.connect" => {
            let input = input(method, payload)?;
            answer(boxed(|| trackers.connect(input)).await)
        }
        "issueTrackers.bindProject" => {
            let input = input(method, payload)?;
            answer(boxed(|| trackers.bind_project(input)).await)
        }
        "issues.list" => {
            let input = input::<IssueListInput>(method, payload)?;
            answer(boxed(|| issues.list(&input)).await)
        }
        "issues.detail" => {
            let input = input(method, payload)?;
            answer(boxed(|| issues.detail(&input)).await)
        }
        "issues.comments" => {
            let input = input(method, payload)?;
            answer(boxed(|| issues.comments(&input)).await)
        }
        "issues.templates" => {
            let input = input(method, payload)?;
            answer(boxed(|| issues.templates(&input)).await)
        }
        "issues.candidates" => {
            let input = input(method, payload)?;
            answer(boxed(|| issues.candidates(&input)).await)
        }
        "issues.create" => {
            let input = input(method, payload)?;
            answer(boxed(|| issues.create(&input)).await)
        }
        "issues.comment" => {
            let input = input(method, payload)?;
            answer::<(), IssueError>(boxed(|| issues.comment(&input)).await)
        }
        "issues.update" => {
            let input = input(method, payload)?;
            answer(boxed(|| issues.update(&input)).await)
        }
        "issues.setState" => {
            let input = input(method, payload)?;
            answer(boxed(|| issues.set_state(&input)).await)
        }
        "issues.react" => {
            let input = input(method, payload)?;
            answer(boxed(|| issues.react(&input)).await)
        }
        _ => Err(hand_back()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::forge::source_control_definitions::registry::built_in_source_control_definitions;
    use crate::issue::issue_service::{IssueProject, IssueProjects, IssueRepositoryIdentities};
    use crate::issue::issue_tracker_connections::{
        IssueTrackerSecretStore, SqliteIssueTrackerBindings,
    };
    use crate::issue::issue_tracker_registry::IssueTrackerRegistry;
    use crate::server_source_control_provider::RepositoryIdentity;

    struct Nothing;

    impl IssueProjects for Nothing {
        fn list_shells(&self) -> BoxFuture<'_, Result<Vec<IssueProject>, String>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn get_shell<'a>(
            &'a self,
            _: &'a str,
        ) -> BoxFuture<'a, Result<Option<IssueProject>, String>> {
            Box::pin(async { Ok(None) })
        }
    }

    impl IssueRepositoryIdentities for Nothing {
        fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Option<RepositoryIdentity>> {
            Box::pin(async { None })
        }
    }

    impl IssueTrackerSecretStore for Nothing {
        fn get(&self, _: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(None)
        }
        fn set(&self, _: &str, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn remove(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    async fn run(method: &str, payload: Value) -> Result<Value, Failure> {
        let registry = Arc::new(IssueTrackerRegistry::from_standalone(Vec::new()));
        let bindings = Arc::new(SqliteIssueTrackerBindings::new(
            rusqlite::Connection::open_in_memory().expect("database"),
        ));
        let issues = IssueService::new(
            Arc::clone(&registry),
            Arc::new(Nothing),
            Arc::new(Nothing),
            bindings.clone(),
            built_in_source_control_definitions().expect("definitions"),
            0,
        );
        let trackers = IssueTrackerConnections::new(registry, Arc::new(Nothing), bindings);
        call(method, payload, &issues, &trackers).await
    }

    fn reference(extra: Value) -> Value {
        let mut payload = json!({
            "projectId": "p", "tracker": "github", "scope": "owner/name", "key": "1",
        });
        for (name, value) in extra.as_object().expect("object") {
            payload[name] = value.clone();
        }
        payload
    }

    #[tokio::test]
    async fn a_service_failure_is_the_contract_error() {
        let Err(Failure::Fail(error)) = run("issues.detail", reference(json!({}))).await else {
            panic!("expected a contract error");
        };
        assert_eq!(error["_tag"], "IssueUnavailableError");
    }

    #[tokio::test]
    async fn what_the_schema_would_reject_or_trim_goes_back_to_node() {
        for (method, payload) in [
            ("issues.detail", reference(json!({ "key": " 1" }))),
            ("issues.detail", reference(json!({ "tracker": "GitHub" }))),
            ("issues.comment", reference(json!({ "body": "" }))),
            (
                "issues.comment",
                reference(json!({ "body": "x".repeat(MAX_BODY + 1) })),
            ),
            ("issues.list", json!({})),
            ("issues.list", json!({ "state": "open", "limit": 201 })),
            ("issues.list", json!({ "state": "open", "labels": [""] })),
            ("issues.unknown", json!({})),
        ] {
            assert_eq!(run(method, payload).await, Err(hand_back()), "{method}");
        }
    }

    /// ortresd answers on the main thread, whose stack is 1 MiB on Windows.
    #[test]
    fn every_method_fits_the_stack_of_the_main_thread() {
        let scope = json!({ "projectId": "p", "tracker": "github", "scope": "owner/name" });
        let mut create = scope.clone();
        for (name, value) in [
            ("title", json!("t")),
            ("body", json!("b")),
            ("labels", json!([])),
            ("assignees", json!([])),
        ] {
            create[name] = value;
        }
        for (method, _) in METHODS {
            let payload = match method {
                "issueTrackers.list" => json!({}),
                "issueTrackers.connect" => json!({ "tracker": "linear", "token": "test-token" }),
                "issueTrackers.bindProject" => json!({ "projectId": "p", "binding": null }),
                "issues.list" => json!({ "state": "open" }),
                "issues.templates" | "issues.candidates" => scope.clone(),
                "issues.create" => create.clone(),
                "issues.comments" => reference(json!({ "cursor": "c" })),
                "issues.comment" => reference(json!({ "body": "b" })),
                "issues.update" => reference(json!({ "title": "t" })),
                "issues.setState" => reference(json!({ "state": "closed" })),
                "issues.react" => reference(json!({ "content": "heart", "reacted": true })),
                _ => reference(json!({})),
            };
            let answer = std::thread::Builder::new()
                .stack_size(1 << 20)
                .spawn(move || {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("runtime")
                        .block_on(run(method, payload))
                })
                .expect("thread")
                .join()
                .unwrap_or_else(|_| panic!("{method} panicked"));
            assert_ne!(answer, Err(hand_back()), "{method}");
        }
    }

    #[test]
    fn a_body_keeps_its_leading_spaces() {
        assert!(is_field_valid("issues.comment", "body", &json!("    code")));
    }

    #[test]
    fn every_method_names_a_scope_the_server_grants() {
        for (method, scope) in METHODS {
            assert_eq!(
                crate::rpc_scopes::RPC_REQUIRED_SCOPES
                    .iter()
                    .find(|(name, _)| *name == method)
                    .map(|(_, scope)| *scope),
                Some(scope),
                "{method}"
            );
        }
    }
}
