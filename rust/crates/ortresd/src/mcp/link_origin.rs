#![allow(dead_code)]

//! Port of `apps/server/src/mcp/linkOrigin.ts`.
//!
//! Below full access, work a link starts here (all of it carries that session in `linkOrigin`)
//! may change only work from the same link: not the user's threads, projects or settings, nor
//! this environment's links. Reads are not fenced. Thread records are in their encoded form.

use serde::Serialize;
use serde_json::Value;

use crate::mcp::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use crate::mcp::thread_access::{Caller, assert_full_access};

/// `OrchestrationV2LinkOrigin`. `access` stays a text: anything but `full-access` fences.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2LinkOrigin {
    pub session_id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access: Option<String>,
}

/// A thread record's `linkOrigin`. One that is there but incomplete still counts, so it fences.
fn recorded_link_origin(thread: &Value) -> Option<OrchestrationV2LinkOrigin> {
    let origin = thread
        .get("linkOrigin")
        .filter(|origin| !origin.is_null())?;
    let text = |key: &str| origin.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(OrchestrationV2LinkOrigin {
        session_id: text("sessionId").unwrap_or_default(),
        label: text("label").unwrap_or_default(),
        access: text("access"),
    })
}

/// `callerLinkOrigin`: the link a caller acts for, its own session or the link that started its
/// thread.
pub fn caller_link_origin(
    scope: &McpInvocationScope,
    caller: Option<&Value>,
) -> Option<OrchestrationV2LinkOrigin> {
    caller.and_then(recorded_link_origin).or_else(|| {
        scope
            .client
            .as_ref()
            .filter(|client| client.linked)
            .map(|client| OrchestrationV2LinkOrigin {
                session_id: client.session_id.clone(),
                label: client.label.clone(),
                access: Some(client.access.as_str().to_owned()),
            })
    })
}

/// `fencingLinkOrigin`: the link that fences a caller, if any (`linkOriginIsFenced`).
pub fn fencing_link_origin(
    scope: &McpInvocationScope,
    caller: Option<&Value>,
) -> Option<OrchestrationV2LinkOrigin> {
    caller_link_origin(scope, caller)
        .filter(|origin| origin.access.as_deref() != Some("full-access"))
}

fn outside_link_message(origin: &OrchestrationV2LinkOrigin, message: &str) -> String {
    format!(
        "This work was started from {} through a linked environment, so {message} A link paired with full access is not limited this way.",
        origin.label
    )
}

fn outside_link(origin: &OrchestrationV2LinkOrigin, message: &str) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code: "capability_denied",
        message: outside_link_message(origin, message),
    }
}

/// `assertSameLink`: a fenced caller may change only a thread its own link started.
pub fn assert_same_link(
    scope: &McpInvocationScope,
    caller: Option<&Value>,
    target: &Value,
) -> Result<(), OrchestratorMcpFailure> {
    let Some(origin) = fencing_link_origin(scope, caller) else {
        return Ok(());
    };
    if recorded_link_origin(target).is_some_and(|target| target.session_id == origin.session_id) {
        return Ok(());
    }
    Err(outside_link(
        &origin,
        "it may change only threads that link started.",
    ))
}

/// `assertNotLinked`: fenced work never changes what the environment already has.
pub fn assert_not_linked(
    scope: &McpInvocationScope,
    caller: Option<&Value>,
    what: &str,
) -> Result<(), OrchestratorMcpFailure> {
    match fencing_link_origin(scope, caller) {
        None => Ok(()),
        Some(origin) => Err(outside_link(&origin, &format!("it cannot {what}."))),
    }
}

/// `assertFullAccessNamingLink`: a fenced caller is held below full access by its link, not its
/// thread, so the refusal names the link.
pub fn assert_full_access_naming_link(
    context: &Caller<'_>,
    message: &str,
    what: &str,
) -> Result<(), OrchestratorMcpFailure> {
    match fencing_link_origin(context.scope, context.shell.as_ref()) {
        None => assert_full_access(context, message),
        Some(origin) => {
            let access = origin
                .access
                .as_ref()
                .map_or_else(String::new, |access| format!("{access} "));
            let message = outside_link_message(
                &origin,
                &format!(
                    "it has that link's {access}access, which is below the full access needed to {what}."
                ),
            );
            assert_full_access(context, &message)
        }
    }
}
