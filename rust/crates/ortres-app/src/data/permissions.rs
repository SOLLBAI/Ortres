//! Incremental client enforcement of RPC scopes, ported from
//! `packages/contracts/src/clientRpcPermissions.ts`.
//!
//! The server still authorizes every request. A screen calls this before a request to avoid a
//! round trip it knows will be refused, and [crate::data::Data] checks it in one place for every
//! call that comes with known grant scopes.

use serde_json::Value;

pub const ORCHESTRATION_READ: &str = "orchestration:read";
pub const ORCHESTRATION_OPERATE: &str = "orchestration:operate";
pub const SETTINGS_WRITE: &str = "settings:write";
pub const PROVIDERS_MANAGE: &str = "providers:manage";
pub const ENVIRONMENT_MAINTAIN: &str = "environment:maintain";
pub const PREVIEW_OPERATE: &str = "preview:operate";
pub const TERMINAL_OPERATE: &str = "terminal:operate";
pub const SOURCE_CONTROL_WRITE: &str = "source-control:write";
pub const ACCESS_WRITE: &str = "access:write";

/// `mcpClientScopes` from `packages/contracts/src/auth.ts`.
fn mcp_client_scopes(access: &str) -> &'static [&'static str] {
    match access {
        "read-only" => &[ORCHESTRATION_READ],
        "full-access" => &[
            ORCHESTRATION_READ,
            ORCHESTRATION_OPERATE,
            SETTINGS_WRITE,
            SOURCE_CONTROL_WRITE,
        ],
        _ => &[ORCHESTRATION_READ, ORCHESTRATION_OPERATE],
    }
}

/// The single scope in `CLIENT_GUARDED_RPC_SCOPES`, before the input-dependent cases of
/// `clientRpcRequiredScopes`.
fn guarded_scope(method: &str) -> Option<&'static str> {
    match method {
        "agentProfiles.create" => Some("providers:manage"),
        "agentProfiles.delete" => Some("providers:manage"),
        "agentProfiles.setArchived" => Some("providers:manage"),
        "agentProfiles.update" => Some("providers:manage"),
        "git.preparePullRequestThread" => Some("source-control:write"),
        "git.runStackedAction" => Some("source-control:write"),
        "guestShare.create" => Some("access:write"),
        "issues.comment" => Some("source-control:write"),
        "issues.create" => Some("source-control:write"),
        "issues.react" => Some("source-control:write"),
        "issues.setState" => Some("source-control:write"),
        "issues.update" => Some("source-control:write"),
        "issueTrackers.bindProject" => Some("settings:write"),
        "issueTrackers.connect" => Some("settings:write"),
        "localEngines.control" => Some("providers:manage"),
        "localEngines.getLogs" => Some("orchestration:read"),
        "localEngines.list" => Some("orchestration:read"),
        "localEngines.manageModel" => Some("providers:manage"),
        "localEngines.saveConfig" => Some("settings:write"),
        "localEngines.update" => Some("providers:manage"),
        "marketplace.assign" => Some("orchestration:operate"),
        "marketplace.configure" => Some("orchestration:operate"),
        "marketplace.install" => Some("orchestration:operate"),
        "marketplace.setEnabled" => Some("orchestration:operate"),
        "marketplace.setTool" => Some("orchestration:operate"),
        "marketplace.test" => Some("orchestration:operate"),
        "marketplace.uninstall" => Some("orchestration:operate"),
        "marketplace.update" => Some("orchestration:operate"),
        "orchestration.forceStopThread" => Some("orchestration:operate"),
        "orchestration.stopWorkflow" => Some("orchestration:operate"),
        "peerLinks.answerRequest" => Some("access:write"),
        "peerLinks.link" => Some("access:write"),
        "peerLinks.pairClient" => Some("access:write"),
        "peerLinks.pairLink" => Some("access:write"),
        "peerLinks.unlink" => Some("access:write"),
        "preview.close" => Some("preview:operate"),
        "preview.stopLocalServer" => Some("terminal:operate"),
        "projectClone.cancel" => Some("source-control:write"),
        "projectClone.retry" => Some("source-control:write"),
        "projectClone.start" => Some("source-control:write"),
        "projects.createFromThread" => Some("orchestration:operate"),
        "provider.auth.removeMethod" => Some("providers:manage"),
        "provider.mcpSignIn.complete" => Some("providers:manage"),
        "provider.mcpSignIn.start" => Some("providers:manage"),
        "pullRequests.comment" => Some("source-control:write"),
        "pullRequests.generateReviewGuide" => Some("orchestration:operate"),
        "pullRequests.replyToThread" => Some("source-control:write"),
        "pullRequests.requestReviewers" => Some("source-control:write"),
        "pullRequests.runAction" => Some("source-control:write"),
        "pullRequests.setFilesViewed" => Some("source-control:write"),
        "pullRequests.setLabels" => Some("source-control:write"),
        "pullRequests.setReaction" => Some("source-control:write"),
        "pullRequests.setThreadResolution" => Some("source-control:write"),
        "pullRequests.submitReview" => Some("source-control:write"),
        "pullRequests.update" => Some("source-control:write"),
        "pullRequests.updateComment" => Some("source-control:write"),
        "scheduledTasks.delete" => Some("orchestration:operate"),
        "scheduledTasks.rotateWebhookToken" => Some("orchestration:operate"),
        "scheduledTasks.runNow" => Some("orchestration:operate"),
        "scheduledTasks.setEnabled" => Some("orchestration:operate"),
        "scheduledTasks.upsert" => Some("orchestration:operate"),
        "server.checkInferenceModelImages" => Some("settings:write"),
        "server.checkSecretSource" => Some("settings:write"),
        "server.discoverInferenceServers" => Some("settings:write"),
        "server.getInferenceUsage" => Some("orchestration:read"),
        "server.getThreadInferenceRequest" => Some("orchestration:read"),
        "server.getThreadInferenceStop" => Some("orchestration:read"),
        "server.installAgentSkill" => Some("orchestration:operate"),
        "server.listTextGeneratorModels" => Some("settings:write"),
        "server.prepareTriage" => Some("orchestration:operate"),
        "server.reclaimDatabaseSpace" => Some("environment:maintain"),
        "server.refreshInferenceServers" => Some("orchestration:read"),
        "server.refreshProviders" => Some("orchestration:read"),
        "server.removeAgentMcpServer" => Some("orchestration:operate"),
        "server.removeAgentSkill" => Some("orchestration:operate"),
        "server.runStorageCleanup" => Some("settings:write"),
        "server.setAgentMcpServerEnabled" => Some("orchestration:operate"),
        "server.updateAgentSkill" => Some("orchestration:operate"),
        "sourceControl.cloneRepository" => Some("source-control:write"),
        "sourceControl.publishRepository" => Some("source-control:write"),
        "sourceControl.signInCancel" => Some("settings:write"),
        "sourceControl.signInStart" => Some("settings:write"),
        "sourceControl.signInWait" => Some("settings:write"),
        "sourceControl.signOut" => Some("settings:write"),
        "sourceControl.star" => Some("source-control:write"),
        "tasks.addUpdate" => Some("orchestration:operate"),
        "tasks.assign" => Some("orchestration:operate"),
        "tasks.claim" => Some("orchestration:operate"),
        "tasks.confirm" => Some("orchestration:operate"),
        "tasks.create" => Some("orchestration:operate"),
        "tasks.delete" => Some("orchestration:operate"),
        "tasks.setStatus" => Some("orchestration:operate"),
        "tasks.update" => Some("orchestration:operate"),
        "teamWorkspace.claimRequest" => Some("orchestration:operate"),
        "teamWorkspace.get" => Some("orchestration:read"),
        "teamWorkspace.moveTeam" => Some("orchestration:operate"),
        "teamWorkspace.releaseRequest" => Some("orchestration:operate"),
        "teamWorkspace.save" => Some("orchestration:operate"),
        "vcs.createRef" => Some("source-control:write"),
        "vcs.createWorktree" => Some("source-control:write"),
        "vcs.init" => Some("source-control:write"),
        "vcs.pull" => Some("source-control:write"),
        "vcs.removeWorktree" => Some("source-control:write"),
        "vcs.switchRef" => Some("source-control:write"),
        "workflows.answer" => Some("orchestration:operate"),
        "workflows.cancel" => Some("orchestration:operate"),
        "workflows.deleteDefinition" => Some("terminal:operate"),
        "workflows.resume" => Some("orchestration:operate"),
        "workflows.saveDefinition" => Some("terminal:operate"),
        "workspace.addTaskFolderRepository" => Some("source-control:write"),
        "workspace.approveLayoutCommands" => Some("terminal:operate"),
        _ => None,
    }
}

/// `clientRpcRequiredScopes(method, input)`.
pub fn required_scopes(method: &str, input: &Value) -> Vec<&'static str> {
    if method == "git.preparePullRequestThread"
        && input.get("mode").and_then(Value::as_str) == Some("worktree")
        && input.get("threadId").is_some_and(|value| !value.is_null())
    {
        return vec![SOURCE_CONTROL_WRITE, ORCHESTRATION_OPERATE];
    }
    if method == "git.runStackedAction"
        && input.get("threadId").is_some_and(|value| !value.is_null())
        && matches!(
            input.get("action").and_then(Value::as_str),
            Some("create_pr" | "commit_push_pr")
        )
    {
        return vec![SOURCE_CONTROL_WRITE, ORCHESTRATION_READ];
    }
    if method == "peerLinks.pairLink"
        && let Some(access) = input.get("access").and_then(Value::as_str).or_else(|| {
            input
                .get("access")
                .and_then(|v| v.get("_tag"))
                .and_then(Value::as_str)
        })
    {
        let mut scopes = vec![ACCESS_WRITE];
        scopes.extend_from_slice(mcp_client_scopes(access));
        return scopes;
    }
    if method == "guestShare.create" {
        return vec![ACCESS_WRITE, ORCHESTRATION_READ];
    }
    guarded_scope(method).into_iter().collect()
}

/// Whether `scopes` grants everything `method` needs for `input`.
pub fn has_required_scopes(method: &str, input: &Value, scopes: &[String]) -> bool {
    required_scopes(method, input)
        .into_iter()
        .all(|scope| scopes.iter().any(|held| held.as_str() == scope))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn guards_provider_and_server_writes_like_the_web_client() {
        assert_eq!(
            required_scopes("provider.auth.removeMethod", &json!({})),
            vec![PROVIDERS_MANAGE]
        );
        assert_eq!(
            required_scopes("provider.mcpSignIn.start", &json!({})),
            vec![PROVIDERS_MANAGE]
        );
        assert_eq!(
            required_scopes("server.runStorageCleanup", &json!({})),
            vec![SETTINGS_WRITE]
        );
        assert_eq!(
            required_scopes("server.reclaimDatabaseSpace", &json!({})),
            vec![ENVIRONMENT_MAINTAIN]
        );
        assert_eq!(
            required_scopes("preview.close", &json!({})),
            vec![PREVIEW_OPERATE]
        );
        assert_eq!(
            required_scopes("preview.stopLocalServer", &json!({})),
            vec![TERMINAL_OPERATE]
        );
        assert_eq!(
            required_scopes("orchestration.stopWorkflow", &json!({})),
            vec![ORCHESTRATION_OPERATE]
        );
        assert_eq!(
            required_scopes("orchestration.forceStopThread", &json!({})),
            vec![ORCHESTRATION_OPERATE]
        );
        assert_eq!(
            required_scopes("vcs.pull", &json!({})),
            vec![SOURCE_CONTROL_WRITE]
        );
        assert!(required_scopes("orchestration.subscribeShell", &json!({})).is_empty());
    }

    #[test]
    fn keeps_the_input_dependent_rules() {
        assert_eq!(
            required_scopes(
                "git.preparePullRequestThread",
                &json!({ "mode": "worktree", "threadId": "t1" })
            ),
            vec![SOURCE_CONTROL_WRITE, ORCHESTRATION_OPERATE]
        );
        assert_eq!(
            required_scopes(
                "git.preparePullRequestThread",
                &json!({ "mode": "same-thread" })
            ),
            vec![SOURCE_CONTROL_WRITE]
        );
        assert_eq!(
            required_scopes(
                "git.runStackedAction",
                &json!({ "threadId": "t1", "action": "create_pr" })
            ),
            vec![SOURCE_CONTROL_WRITE, ORCHESTRATION_READ]
        );
        assert_eq!(
            required_scopes(
                "git.runStackedAction",
                &json!({ "threadId": "t1", "action": "commit" })
            ),
            vec![SOURCE_CONTROL_WRITE]
        );
        assert_eq!(
            required_scopes(
                "git.runStackedAction",
                &json!({ "action": "commit_push_pr" })
            ),
            vec![SOURCE_CONTROL_WRITE]
        );
        assert_eq!(
            required_scopes("peerLinks.pairLink", &json!({ "access": "read-only" })),
            vec![ACCESS_WRITE, ORCHESTRATION_READ]
        );
        assert_eq!(
            required_scopes("peerLinks.pairLink", &json!({ "access": "auto" })),
            vec![ACCESS_WRITE, ORCHESTRATION_READ, ORCHESTRATION_OPERATE]
        );
        assert_eq!(
            required_scopes("peerLinks.pairLink", &json!({ "access": "full-access" })),
            vec![
                ACCESS_WRITE,
                ORCHESTRATION_READ,
                ORCHESTRATION_OPERATE,
                SETTINGS_WRITE,
                SOURCE_CONTROL_WRITE
            ]
        );
        assert_eq!(
            required_scopes("guestShare.create", &json!({})),
            vec![ACCESS_WRITE, ORCHESTRATION_READ]
        );
    }

    #[test]
    fn checks_a_grant_against_every_required_scope() {
        let held = vec![
            ORCHESTRATION_READ.to_owned(),
            ORCHESTRATION_OPERATE.to_owned(),
        ];
        assert!(has_required_scopes(
            "orchestration.stopWorkflow",
            &json!({}),
            &held
        ));
        assert!(!has_required_scopes("vcs.pull", &json!({}), &held));
    }
}
