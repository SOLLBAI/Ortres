#![allow(dead_code)]

//! Who an MCP request acts for and what it may do, ported from
//! `apps/server/src/mcp/McpInvocationContext.ts`. The TS service is read from the request fiber;
//! here the scope is passed in.

use std::collections::HashSet;
use std::fmt;

use ortres_shared::thread_links::{
    ScopedThreadRef, ThreadLink, format_thread_link, hosted_thread_link,
};
use serde::{Deserialize, Serialize};

use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::managed_settings::RuntimeMode;

/// `McpCapability`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpCapability {
    Preview,
    Orchestration,
    Worktree,
    Device,
    PullRequests,
    Issues,
    BackgroundWait,
    /// The harness reads the server's `instructions`, so the initialize result carries the tool
    /// guidance.
    ServerInstructions,
    TeamMember,
}

/// `ALL_MCP_CAPABILITIES`.
pub const ALL_MCP_CAPABILITIES: [McpCapability; 9] = [
    McpCapability::Preview,
    McpCapability::Orchestration,
    McpCapability::Worktree,
    McpCapability::Device,
    McpCapability::PullRequests,
    McpCapability::Issues,
    McpCapability::BackgroundWait,
    McpCapability::ServerInstructions,
    McpCapability::TeamMember,
];

impl McpCapability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Orchestration => "orchestration",
            Self::Worktree => "worktree",
            Self::Device => "device",
            Self::PullRequests => "pull-requests",
            Self::Issues => "issues",
            Self::BackgroundWait => "background-wait",
            Self::ServerInstructions => "server-instructions",
            Self::TeamMember => "team-member",
        }
    }
}

/// `McpThreadCaller`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpThreadCaller {
    pub thread_id: String,
    pub provider_session_id: String,
    pub provider_instance_id: String,
    /// A delegated child task; its parent owns the work it hands back.
    #[serde(default)]
    pub subagent: bool,
}

/// `OrchestrationV2LinkedSender` from `packages/contracts/src/orchestrationV2.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationV2LinkedSender {
    pub environment_id: String,
    pub thread_id: String,
    pub title: String,
}

/// `McpClientCaller`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpClientCaller {
    pub session_id: String,
    pub label: String,
    pub access: AuthMcpClientAccess,
    /// Another Ortres environment's peer link. What it starts here carries its session as
    /// `linkOrigin`, and it changes only that work (`linkOrigin.ts`).
    #[serde(default)]
    pub linked: bool,
    /// When a peer link's session ends unless it is used again, in epoch milliseconds, answered as
    /// `T3-Link-Expires-At`.
    pub link_expires_at: Option<i64>,
    /// Narrower modes the client asked for on this request (`T3-Mode-Limit`): another environment
    /// passing on the limits of the agent it calls for.
    pub narrowed_to: Option<ClientModes>,
    /// A linked environment's thread this request is made for (`T3-Sender-Thread`).
    pub sender_thread: Option<OrchestrationV2LinkedSender>,
    /// An outside client's thread links go through this hosted app, as Copy thread's do.
    pub hosted_app_url: Option<String>,
}

/// `T3-Mode-Limit: <runtimeMode>/<interactionMode>` lets an OAuth client cap a request below what
/// it was approved with: another environment passes on the limits of the agent it calls for. It can
/// only narrow (see `client_mode_ceiling`), so a client gains nothing by sending a broad one.
pub const MODE_LIMIT_HEADER: &str = "t3-mode-limit";

/// `T3-Link-Expires-At: <ISO time>` answers a peer link's request with when its session now ends.
/// Using a link renews it, so the linking side keeps this.
pub const LINK_EXPIRES_AT_HEADER: &str = "t3-link-expires-at";

/// `T3-Sender-Thread: <environmentId>/<threadId>/<title>`, each URI-encoded: the thread another
/// environment makes a request for, so what it sends here can name it. Read only from a linked
/// client.
pub const SENDER_THREAD_HEADER: &str = "t3-sender-thread";

/// `ProviderInteractionMode` from `packages/contracts/src/providerPolicy.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderInteractionMode {
    Default,
    Plan,
}

impl ProviderInteractionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Plan => "plan",
        }
    }
}

/// `ClientModes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientModes {
    pub runtime_mode: RuntimeMode,
    pub interaction_mode: ProviderInteractionMode,
}

fn runtime_mode_rank(mode: RuntimeMode) -> u8 {
    match mode {
        RuntimeMode::ApprovalRequired => 0,
        RuntimeMode::AutoAcceptEdits => 1,
        RuntimeMode::Auto => 2,
        RuntimeMode::FullAccess => 3,
    }
}

fn interaction_mode_rank(mode: ProviderInteractionMode) -> u8 {
    match mode {
        ProviderInteractionMode::Plan => 0,
        ProviderInteractionMode::Default => 1,
    }
}

/// `clientModeCeiling`: the modes a client caller's writes are capped at: what it was approved
/// with, narrowed by what it asked for on this request. A read-only client never reaches a write
/// (`McpToolAccess` refuses it first), so it maps to the lowest runtime mode rather than to nothing.
pub fn client_mode_ceiling(client: Option<&McpClientCaller>) -> ClientModes {
    let approved = ClientModes {
        runtime_mode: match client.map(|client| client.access) {
            None | Some(AuthMcpClientAccess::ReadOnly | AuthMcpClientAccess::ApprovalRequired) => {
                RuntimeMode::ApprovalRequired
            }
            Some(AuthMcpClientAccess::AutoAcceptEdits) => RuntimeMode::AutoAcceptEdits,
            Some(AuthMcpClientAccess::Auto) => RuntimeMode::Auto,
            Some(AuthMcpClientAccess::FullAccess) => RuntimeMode::FullAccess,
        },
        interaction_mode: ProviderInteractionMode::Default,
    };
    let Some(asked) = client.and_then(|client| client.narrowed_to) else {
        return approved;
    };
    ClientModes {
        runtime_mode: if runtime_mode_rank(asked.runtime_mode)
            < runtime_mode_rank(approved.runtime_mode)
        {
            asked.runtime_mode
        } else {
            approved.runtime_mode
        },
        interaction_mode: if interaction_mode_rank(asked.interaction_mode)
            < interaction_mode_rank(approved.interaction_mode)
        {
            asked.interaction_mode
        } else {
            approved.interaction_mode
        },
    }
}

/// `withRuntimeModeCeiling`: a client approved above an administrator's runtime-mode ceiling acts
/// as if it had narrowed itself to the ceiling, so what it starts and schedules is not refused for
/// a mode it never chose.
pub fn with_runtime_mode_ceiling(
    mut scope: McpInvocationScope,
    ceiling: Option<RuntimeMode>,
) -> McpInvocationScope {
    let Some(ceiling) = ceiling else {
        return scope;
    };
    scope.runtime_mode_ceiling = Some(ceiling);
    if let Some(client) = &mut scope.client {
        let asked = client.narrowed_to;
        client.narrowed_to = Some(ClientModes {
            runtime_mode: asked
                .map(|asked| asked.runtime_mode)
                .filter(|mode| runtime_mode_rank(*mode) < runtime_mode_rank(ceiling))
                .unwrap_or(ceiling),
            interaction_mode: asked.map_or(ProviderInteractionMode::Default, |asked| {
                asked.interaction_mode
            }),
        });
    }
    scope
}

/// `McpInvocationScope`. Thread callers default to their own thread; client callers need `thread`
/// for tools that act as the caller.
///
/// Read from what Node says of a request. A field unknown here could narrow what the caller may do,
/// so a scope with one is not read.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpInvocationScope {
    pub environment_id: String,
    pub capabilities: HashSet<McpCapability>,
    pub issued_at: f64,
    pub request_namespace: String,
    pub thread: Option<McpThreadCaller>,
    pub client: Option<McpClientCaller>,
    /// `Some(false)` while the Linked environments beta is off here; `/mcp` reads it per request.
    pub linked_environments: Option<bool>,
    /// The broadest runtime mode an administrator lets a thread run in here. Unset is full access.
    pub runtime_mode_ceiling: Option<RuntimeMode>,
    /// True while Labs → Workflows is on here; `/mcp` reads it per request.
    #[serde(default)]
    pub workflows: bool,
    /// The origin this `/mcp` request reached, e.g. an Ortres Connect tunnel. Hosted clients cannot
    /// see the URL they were configured with, so links they must fetch carry it. Unset in-process.
    pub origin: Option<String>,
    /// `Some(false)` when the calling thread's project is on no forge T3 reads; `/mcp` reads it per
    /// request.
    pub forge: Option<bool>,
}

/// `threadLinkFor`. Ortres renders `t3-thread://` links as thread chips. Other MCP clients cannot
/// open them, so they get the hosted link Copy thread copies, which opens the thread in either app
/// or a browser. A known `title` labels the chip for clients that cannot load this environment's
/// threads.
///
/// Fails only when the client's `hosted_app_url` is not a URL.
pub fn thread_link_for(
    environment_id: &str,
    client: Option<&McpClientCaller>,
    thread_id: &str,
    title: Option<&str>,
) -> Result<String, String> {
    match client.and_then(|client| client.hosted_app_url.as_deref()) {
        None => Ok(format_thread_link(
            &ThreadLink {
                environment_id: Some(environment_id.to_string()),
                thread_id: thread_id.to_string(),
            },
            title,
        )),
        Some(hosted_app_url) => hosted_thread_link(
            &ScopedThreadRef {
                environment_id: environment_id.to_string(),
                thread_id: thread_id.to_string(),
            },
            Some(hosted_app_url),
        )
        .map_err(|error| error.to_string()),
    }
}

/// `McpInvocationContext`: the scope of the current request, absent outside one.
pub type McpInvocationContext<'a> = Option<&'a McpInvocationScope>;

/// `hiddenFromSubagents`: `McpSchema.EnabledWhen` for tools a delegated child must not see or call.
pub fn hidden_from_subagents(context: McpInvocationContext<'_>) -> bool {
    !context
        .and_then(|scope| scope.thread.as_ref())
        .is_some_and(|thread| thread.subagent)
}

/// `hiddenFromOutsideClients`: `McpSchema.EnabledWhen` for tools that act as the calling thread: a
/// client from outside has none. Discovery only; `McpToolAccess` still refuses the call, and
/// `toLayer` requires this on every thread-bound declaration.
pub fn hidden_from_outside_clients(context: McpInvocationContext<'_>) -> bool {
    context.is_none_or(|scope| scope.thread.is_some())
}

/// `hiddenWithoutBackgroundWait`: `hidden_from_outside_clients`, and hidden from a thread whose
/// provider cannot hold for background work.
pub fn hidden_without_background_wait(context: McpInvocationContext<'_>) -> bool {
    context.is_none_or(|scope| {
        scope.thread.is_some() && scope.capabilities.contains(&McpCapability::BackgroundWait)
    })
}

/// `hiddenOutsideTeams`: `hidden_from_outside_clients`, and hidden from a thread outside every
/// agent team.
pub fn hidden_outside_teams(context: McpInvocationContext<'_>) -> bool {
    context.is_none_or(|scope| {
        scope.thread.is_some() && scope.capabilities.contains(&McpCapability::TeamMember)
    })
}

/// `hiddenOutsideThreadsAndFromTeamMembers`: `hidden_from_outside_clients`, and hidden from a team
/// member: a team hands work to its members through the team chat, so a member never starts child
/// agents of its own.
pub fn hidden_outside_threads_and_from_team_members(context: McpInvocationContext<'_>) -> bool {
    context.is_none_or(|scope| {
        scope.thread.is_some() && !scope.capabilities.contains(&McpCapability::TeamMember)
    })
}

/// `hiddenFromTeamMembers`: `McpSchema.EnabledWhen` for tools a team member must not use: its team
/// goes through the team chat.
pub fn hidden_from_team_members(context: McpInvocationContext<'_>) -> bool {
    context.is_none_or(|scope| !scope.capabilities.contains(&McpCapability::TeamMember))
}

/// `hiddenFromThreads`: `McpSchema.EnabledWhen` for tools only a client outside a thread drives,
/// such as the CLI.
pub fn hidden_from_threads(context: McpInvocationContext<'_>) -> bool {
    context.is_none_or(|scope| scope.thread.is_none())
}

/// `hiddenWhileLinksOff`: `McpSchema.EnabledWhen` for tools that only serve links, hidden while the
/// beta is off.
pub fn hidden_while_links_off(context: McpInvocationContext<'_>) -> bool {
    context.is_none_or(|scope| scope.linked_environments != Some(false))
}

/// `hiddenUnlessWorkflowEvents`: `McpSchema.EnabledWhen` for workflow event types: outside clients
/// only, while Workflows is on.
pub fn hidden_unless_workflow_events(context: McpInvocationContext<'_>) -> bool {
    context.is_some_and(|scope| scope.thread.is_none() && scope.workflows)
}

/// `hiddenWithoutForge`: `McpSchema.EnabledWhen` for tools that act on the thread's forge, hidden
/// where it has none.
pub fn hidden_without_forge(context: McpInvocationContext<'_>) -> bool {
    context.is_none_or(|scope| scope.forge != Some(false))
}

/// `McpCapabilityErrorFields` from `packages/contracts/src/previewAutomation.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpCapabilityErrorFields {
    pub capability: &'static str,
    pub environment_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_instance_id: Option<String>,
}

/// `McpCapabilityError`: which error a missing capability fails with depends on the capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag")]
pub enum McpCapabilityError {
    #[serde(rename = "PreviewAutomationUnavailableError")]
    PreviewAutomationUnavailable(McpCapabilityErrorFields),
    #[serde(rename = "McpCapabilityUnavailableError")]
    McpCapabilityUnavailable(McpCapabilityErrorFields),
}

impl McpCapabilityError {
    pub fn fields(&self) -> &McpCapabilityErrorFields {
        match self {
            Self::PreviewAutomationUnavailable(fields) | Self::McpCapabilityUnavailable(fields) => {
                fields
            }
        }
    }
}

impl fmt::Display for McpCapabilityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PreviewAutomationUnavailable(fields) => write!(
                formatter,
                "MCP credential does not grant the {} capability: browser preview tools are off for this thread. Do not retry them. To check a page, use a headless browser from the shell, such as Playwright, or curl. The user can turn on \"Agent browser access\" in Settings; it applies when the agent session next starts.",
                fields.capability
            ),
            Self::McpCapabilityUnavailable(fields) => write!(
                formatter,
                "MCP credential does not grant the {} capability.",
                fields.capability
            ),
        }
    }
}

impl std::error::Error for McpCapabilityError {}

fn missing_capability(
    invocation: &McpInvocationScope,
    capability: McpCapability,
) -> McpCapabilityError {
    let thread = invocation.thread.as_ref();
    let fields = McpCapabilityErrorFields {
        capability: capability.as_str(),
        environment_id: invocation.environment_id.clone(),
        thread_id: thread.map(|thread| thread.thread_id.clone()),
        provider_session_id: thread.map(|thread| thread.provider_session_id.clone()),
        provider_instance_id: thread.map(|thread| thread.provider_instance_id.clone()),
    };
    if capability == McpCapability::Preview {
        McpCapabilityError::PreviewAutomationUnavailable(fields)
    } else {
        McpCapabilityError::McpCapabilityUnavailable(fields)
    }
}

/// `requireMcpCapability`.
pub fn require_mcp_capability(
    invocation: &McpInvocationScope,
    capability: McpCapability,
) -> Result<&McpInvocationScope, McpCapabilityError> {
    if invocation.capabilities.contains(&capability) {
        Ok(invocation)
    } else {
        Err(missing_capability(invocation, capability))
    }
}

/// `McpThreadInvocationScope`: a scope whose `thread` is known to be set.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct McpThreadInvocationScope<'a> {
    pub scope: &'a McpInvocationScope,
    pub thread: &'a McpThreadCaller,
}

/// `requireThreadMcpCapability`, called for `preview` and `device`.
pub fn require_thread_mcp_capability(
    invocation: &McpInvocationScope,
    capability: McpCapability,
) -> Result<McpThreadInvocationScope<'_>, McpCapabilityError> {
    match &invocation.thread {
        Some(thread) if invocation.capabilities.contains(&capability) => {
            Ok(McpThreadInvocationScope {
                scope: invocation,
                thread,
            })
        }
        _ => Err(missing_capability(invocation, capability)),
    }
}

/// `OrchestratorMcpFailure` from `packages/contracts/src/orchestratorMcp.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag", rename = "OrchestratorMcpFailure")]
pub struct OrchestratorMcpFailure {
    pub code: &'static str,
    pub message: String,
}

impl fmt::Display for OrchestratorMcpFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for OrchestratorMcpFailure {}

fn thread_caller_required(operation: &str) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code: "thread_credential_required",
        message: format!(
            "{operation} acts as the calling Ortres thread, so it needs an agent running inside Ortres. This MCP client signed in from outside a thread."
        ),
    }
}

/// `requireThreadScope`.
pub fn require_thread_scope<'a>(
    scope: &'a McpInvocationScope,
    operation: &str,
) -> Result<McpThreadInvocationScope<'a>, OrchestratorMcpFailure> {
    match &scope.thread {
        Some(thread) => Ok(McpThreadInvocationScope { scope, thread }),
        None => Err(thread_caller_required(operation)),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn thread_scope(capabilities: &[McpCapability]) -> McpInvocationScope {
        McpInvocationScope {
            environment_id: "environment-1".to_string(),
            capabilities: capabilities.iter().copied().collect(),
            issued_at: 1.0,
            request_namespace: "provider-session-1".to_string(),
            thread: Some(McpThreadCaller {
                thread_id: "thread-1".to_string(),
                provider_session_id: "provider-session-1".to_string(),
                provider_instance_id: "codex".to_string(),
                subagent: false,
            }),
            client: None,
            linked_environments: None,
            runtime_mode_ceiling: None,
            workflows: false,
            origin: None,
            forge: None,
        }
    }

    fn client_scope(
        access: AuthMcpClientAccess,
        narrowed_to: Option<ClientModes>,
        capabilities: &[McpCapability],
    ) -> McpInvocationScope {
        McpInvocationScope {
            request_namespace: "client:session-1".to_string(),
            thread: None,
            client: Some(McpClientCaller {
                session_id: "session-1".to_string(),
                label: "Claude Code".to_string(),
                access,
                linked: false,
                link_expires_at: None,
                narrowed_to,
                sender_thread: None,
                hosted_app_url: None,
            }),
            ..thread_scope(capabilities)
        }
    }

    #[test]
    fn reports_other_missing_capabilities_with_the_neutral_error() {
        let invocation = thread_scope(&[McpCapability::Preview]);
        let error = require_mcp_capability(&invocation, McpCapability::PullRequests).unwrap_err();
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            json!({
                "_tag": "McpCapabilityUnavailableError",
                "capability": "pull-requests",
                "environmentId": "environment-1",
                "threadId": "thread-1",
                "providerSessionId": "provider-session-1",
                "providerInstanceId": "codex",
            })
        );
        assert_eq!(
            error.to_string(),
            "MCP credential does not grant the pull-requests capability."
        );
        let scope = require_mcp_capability(&invocation, McpCapability::Preview).unwrap();
        assert!(std::ptr::eq(scope, &invocation));
    }

    #[test]
    fn refuses_thread_owned_capabilities_to_a_caller_signed_in_from_outside_a_thread() {
        let invocation = client_scope(
            AuthMcpClientAccess::Auto,
            None,
            &[McpCapability::Preview, McpCapability::Orchestration],
        );
        let error = require_thread_mcp_capability(&invocation, McpCapability::Preview).unwrap_err();
        assert!(matches!(
            error,
            McpCapabilityError::PreviewAutomationUnavailable(_)
        ));
        assert_eq!(error.fields().capability, "preview");
        assert_eq!(error.fields().environment_id, "environment-1");
        assert_eq!(error.fields().thread_id, None);
    }

    #[test]
    fn acts_at_an_administrators_ceiling_for_a_client_approved_above_it() {
        let scope = |access, narrowed_to| {
            client_scope(access, narrowed_to, &[McpCapability::Orchestration])
        };
        let modes = |invocation, ceiling| {
            client_mode_ceiling(
                with_runtime_mode_ceiling(invocation, ceiling)
                    .client
                    .as_ref(),
            )
        };
        let auto = Some(RuntimeMode::Auto);
        assert_eq!(
            modes(scope(AuthMcpClientAccess::FullAccess, None), auto),
            ClientModes {
                runtime_mode: RuntimeMode::Auto,
                interaction_mode: ProviderInteractionMode::Default,
            }
        );
        // A narrower request and the approved mode still win below the ceiling.
        let narrower = ClientModes {
            runtime_mode: RuntimeMode::ApprovalRequired,
            interaction_mode: ProviderInteractionMode::Plan,
        };
        assert_eq!(
            modes(scope(AuthMcpClientAccess::FullAccess, Some(narrower)), auto),
            narrower
        );
        assert_eq!(
            modes(scope(AuthMcpClientAccess::AutoAcceptEdits, None), auto).runtime_mode,
            RuntimeMode::AutoAcceptEdits
        );
        assert_eq!(
            modes(scope(AuthMcpClientAccess::FullAccess, None), None).runtime_mode,
            RuntimeMode::FullAccess
        );
        // The scope says what the ceiling is, for a thread caller too.
        assert_eq!(
            with_runtime_mode_ceiling(scope(AuthMcpClientAccess::FullAccess, None), auto)
                .runtime_mode_ceiling,
            auto
        );
        let without_client = McpInvocationScope {
            client: None,
            ..scope(AuthMcpClientAccess::FullAccess, None)
        };
        assert_eq!(
            with_runtime_mode_ceiling(without_client, auto).runtime_mode_ceiling,
            auto
        );
    }

    #[test]
    fn links_a_thread_through_the_hosted_app_only_for_an_outside_client() {
        let mut client = client_scope(AuthMcpClientAccess::Auto, None, &[]).client;
        assert_eq!(
            thread_link_for("env", client.as_ref(), "thread-1", Some("Title")),
            Ok("[Title](t3-thread://v2/env/thread-1)".to_string())
        );
        if let Some(client) = &mut client {
            client.hosted_app_url = Some("https://app.example".to_string());
        }
        assert_eq!(
            thread_link_for("env", client.as_ref(), "thread-1", Some("Title")),
            Ok("https://app.example/threads/env/thread-1".to_string())
        );
    }

    #[test]
    fn shows_each_tool_group_to_the_callers_it_serves() {
        type Predicate = fn(McpInvocationContext<'_>) -> bool;
        let thread = thread_scope(&[]);
        let member = thread_scope(&[McpCapability::TeamMember, McpCapability::BackgroundWait]);
        let mut subagent = thread_scope(&[]);
        if let Some(caller) = &mut subagent.thread {
            caller.subagent = true;
        }
        subagent.forge = Some(false);
        let mut client = client_scope(AuthMcpClientAccess::Auto, None, &[]);
        client.workflows = true;
        client.linked_environments = Some(false);
        // Without a request, a thread, a team member, a subagent without a forge, an outside client
        // with workflows on and links off.
        let rows: [(&str, Predicate, [bool; 5]); 10] = [
            (
                "subagents",
                hidden_from_subagents,
                [true, true, true, false, true],
            ),
            (
                "outside",
                hidden_from_outside_clients,
                [true, true, true, true, false],
            ),
            (
                "wait",
                hidden_without_background_wait,
                [true, false, true, false, false],
            ),
            (
                "teams",
                hidden_outside_teams,
                [true, false, true, false, false],
            ),
            (
                "threads outside teams",
                hidden_outside_threads_and_from_team_members,
                [true, true, false, true, false],
            ),
            (
                "members",
                hidden_from_team_members,
                [true, true, false, true, true],
            ),
            (
                "threads",
                hidden_from_threads,
                [true, false, false, false, true],
            ),
            (
                "links",
                hidden_while_links_off,
                [true, true, true, true, false],
            ),
            (
                "workflows",
                hidden_unless_workflow_events,
                [false, false, false, false, true],
            ),
            (
                "forge",
                hidden_without_forge,
                [true, true, true, false, true],
            ),
        ];
        for (name, enabled, expected) in rows {
            let shown = [
                None,
                Some(&thread),
                Some(&member),
                Some(&subagent),
                Some(&client),
            ]
            .map(enabled);
            assert_eq!(shown, expected, "{name}");
        }
    }
}
