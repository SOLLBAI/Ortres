#![allow(dead_code)]

//! Port of `apps/server/src/mcp/teammateSend.ts`.

use std::error::Error;

use futures::future::BoxFuture;
use serde::de::IgnoredAny;
use serde_json::Value;

use crate::mcp::mcp_invocation_context::McpInvocationScope;
use crate::mcp::thread_access::{ThreadAccessReads, read_caller};
use crate::team_document::{TeamDocument, member_for_thread, parse_team_document};

/// `TeamWorkspaceService.get`, as far as its `state`.
pub trait TeamWorkspaceState: Send + Sync {
    fn get<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Box<dyn Error + Send + Sync>>>;
}

/// A stored document that Node reads and this cannot decode: only Node can say who is on a team.
#[derive(Debug, PartialEq, Eq)]
pub struct NodeReadsDocument;

/// Whether Node's `parseTeamDocument`, which checks only that the four lists are lists, takes
/// what `parse_team_document` did not.
fn node_takes(raw: &str) -> bool {
    match serde_json::from_str::<Value>(raw) {
        Ok(value) => ["agents", "edges", "groups", "tasks"]
            .iter()
            .all(|key| value.get(key).is_some_and(Value::is_array)),
        // JSON that only `JSON.parse` takes, such as a lone surrogate.
        Err(_) => serde_json::from_str::<IgnoredAny>(raw).is_ok(),
    }
}

/// `teammateSendRefusal`: a member's message into a teammate's session starts a run the team chat
/// does not track, so teammates talk through the team chat instead. Any failure refuses nothing.
pub async fn teammate_send_refusal<T: ThreadAccessReads + ?Sized>(
    scope: &McpInvocationScope,
    threads: &T,
    store: Option<&dyn TeamWorkspaceState>,
    thread_id: &str,
) -> Result<Option<String>, NodeReadsDocument> {
    let read = async {
        let caller = read_caller(scope, threads).await.ok()?;
        let shell = caller.shell?;
        let store = store?;
        let state = store.get(shell.get("projectId")?.as_str()?).await.ok()?;
        Some((shell, state?))
    };
    let Some((shell, state)) = read.await else {
        return Ok(None);
    };
    match parse_team_document(Some(&state)) {
        Some(doc) => Ok(refusal(&doc, &shell, thread_id)),
        None if node_takes(&state) => Err(NodeReadsDocument),
        None => Ok(None),
    }
}

fn refusal(doc: &TeamDocument, shell: &Value, thread_id: &str) -> Option<String> {
    let (member, group) = member_for_thread(doc, shell.get("id")?.as_str()?)?;
    let teammate = doc.agents.iter().find(|agent| {
        agent.thread_id.as_deref() == Some(thread_id)
            && agent.group_id.as_deref() == Some(group.id.as_str())
    })?;
    if teammate.id == member.id {
        return None;
    }
    Some(format!(
        "Not sent: {} is on your team, and teammates reach each other through the team chat. Hand it work with team_send (along the team's workflow links), or put what it should know in your answer: that goes back through the team chat when your turn ends.",
        teammate.name
    ))
}
