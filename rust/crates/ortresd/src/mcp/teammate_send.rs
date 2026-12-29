#![allow(dead_code)]

//! Port of `apps/server/src/mcp/teammateSend.ts`.

use std::error::Error;

use futures::future::BoxFuture;

use crate::mcp::mcp_invocation_context::McpInvocationScope;
use crate::mcp::thread_access::{ThreadAccessReads, read_caller};
use crate::team_document::{member_for_thread, parse_team_document};

/// `TeamWorkspaceService.get`, as far as its `state`.
pub trait TeamWorkspaceState: Send + Sync {
    fn get<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, Box<dyn Error + Send + Sync>>>;
}

/// `teammateSendRefusal`: a member's message into a teammate's session starts a run the team chat
/// does not track, so teammates talk through the team chat instead. Any failure refuses nothing.
pub async fn teammate_send_refusal<T: ThreadAccessReads + ?Sized>(
    scope: &McpInvocationScope,
    threads: &T,
    store: Option<&dyn TeamWorkspaceState>,
    thread_id: &str,
) -> Option<String> {
    let caller = read_caller(scope, threads).await.ok()?;
    let shell = caller.shell?;
    let store = store?;
    let state = store.get(shell.get("projectId")?.as_str()?).await.ok()?;
    let doc = parse_team_document(state.as_deref())?;
    let (member, group) = member_for_thread(&doc, shell.get("id")?.as_str()?)?;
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
