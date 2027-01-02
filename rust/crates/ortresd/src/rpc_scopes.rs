#![allow(dead_code)]

//! `RPC_REQUIRED_SCOPES` from `apps/server/src/auth/RpcAuthorization.ts` (which spreads
//! `CLIENT_GUARDED_RPC_SCOPES` from `packages/contracts/src/clientRpcPermissions.ts` first),
//! with every method and scope constant resolved from the contracts.

/// `RPC_REQUIRED_SCOPES`, one `(method, scope)` pair per method, sorted by method (byte order).
pub const RPC_REQUIRED_SCOPES: &[(&str, &str)] = &[
    ("agentProfiles.create", "providers:manage"),
    ("agentProfiles.delete", "providers:manage"),
    ("agentProfiles.setArchived", "providers:manage"),
    ("agentProfiles.subscribe", "orchestration:read"),
    ("agentProfiles.update", "providers:manage"),
    ("agentSessions.import", "orchestration:operate"),
    ("agentSessions.scan", "orchestration:read"),
    ("assets.createUrl", "orchestration:read"),
    ("assets.persistChatAttachments", "orchestration:operate"),
    ("attachments.createUploadUrl", "orchestration:operate"),
    ("attachments.delete", "orchestration:operate"),
    ("cloud.getRelayClientStatus", "relay:read"),
    ("cloud.installRelayClient", "relay:write"),
    ("device.action", "orchestration:operate"),
    ("device.close", "orchestration:operate"),
    ("device.configure", "settings:write"),
    ("device.detail", "orchestration:read"),
    ("device.easAccount", "settings:write"),
    ("device.list", "orchestration:read"),
    ("device.open", "orchestration:operate"),
    ("device.shutdown", "orchestration:operate"),
    ("device.simlockIdentity", "settings:write"),
    ("device.testHost", "settings:write"),
    ("filesystem.browse", "filesystem:read"),
    ("filesystem.getMetadata", "filesystem:read"),
    ("git.preparePullRequestThread", "source-control:write"),
    ("git.resolvePullRequest", "orchestration:read"),
    ("git.runStackedAction", "source-control:write"),
    ("guestShare.create", "access:write"),
    ("issueTrackers.bindProject", "settings:write"),
    ("issueTrackers.connect", "settings:write"),
    ("issueTrackers.list", "orchestration:read"),
    ("issues.candidates", "orchestration:read"),
    ("issues.comment", "source-control:write"),
    ("issues.comments", "orchestration:read"),
    ("issues.create", "source-control:write"),
    ("issues.detail", "orchestration:read"),
    ("issues.linkedThreads", "orchestration:read"),
    ("issues.list", "orchestration:read"),
    ("issues.react", "source-control:write"),
    ("issues.setState", "source-control:write"),
    ("issues.templates", "orchestration:read"),
    ("issues.update", "source-control:write"),
    ("localEngines.control", "providers:manage"),
    ("localEngines.getLogs", "orchestration:read"),
    ("localEngines.list", "orchestration:read"),
    ("localEngines.manageModel", "providers:manage"),
    ("localEngines.saveConfig", "settings:write"),
    ("localEngines.update", "providers:manage"),
    ("marketplace.assign", "orchestration:operate"),
    ("marketplace.configure", "orchestration:operate"),
    ("marketplace.install", "orchestration:operate"),
    ("marketplace.list", "orchestration:read"),
    ("marketplace.setEnabled", "orchestration:operate"),
    ("marketplace.setTool", "orchestration:operate"),
    ("marketplace.subscribe", "orchestration:read"),
    ("marketplace.test", "orchestration:operate"),
    ("marketplace.uninstall", "orchestration:operate"),
    ("marketplace.update", "orchestration:operate"),
    ("mcpApps.callTool", "orchestration:operate"),
    ("mcpApps.readResource", "orchestration:read"),
    ("mcpApps.toolInfo", "orchestration:read"),
    ("mcpApps.updateModelContext", "orchestration:operate"),
    ("orchestration.dispatchCommand", "orchestration:operate"),
    ("orchestration.forceStopThread", "orchestration:operate"),
    (
        "orchestration.getArchivedShellSnapshot",
        "orchestration:read",
    ),
    ("orchestration.getFullThreadDiff", "orchestration:read"),
    ("orchestration.getNativeChildWork", "orchestration:read"),
    ("orchestration.getOlderSettledThreads", "orchestration:read"),
    ("orchestration.getThreadFamily", "orchestration:read"),
    ("orchestration.getThreadLinkMetadata", "orchestration:read"),
    ("orchestration.getThreadProjection", "orchestration:read"),
    ("orchestration.getThreadTitles", "orchestration:read"),
    ("orchestration.getTurnDiff", "orchestration:read"),
    ("orchestration.getTurnItem", "orchestration:read"),
    ("orchestration.getWorkflowScript", "orchestration:read"),
    ("orchestration.getWorktreeThreadIds", "orchestration:read"),
    ("orchestration.launchThread", "orchestration:operate"),
    ("orchestration.searchThread", "orchestration:read"),
    ("orchestration.searchThreadStream", "orchestration:read"),
    ("orchestration.searchThreads", "orchestration:read"),
    ("orchestration.stopWorkflow", "orchestration:operate"),
    ("orchestration.subscribeCommandOutput", "orchestration:read"),
    (
        "orchestration.subscribePromptSuggestion",
        "orchestration:read",
    ),
    ("orchestration.subscribeShell", "orchestration:read"),
    ("orchestration.subscribeThread", "orchestration:read"),
    ("peerLinks.answerRequest", "access:write"),
    ("peerLinks.link", "access:write"),
    ("peerLinks.list", "access:read"),
    ("peerLinks.names", "orchestration:read"),
    ("peerLinks.pairClient", "access:write"),
    ("peerLinks.pairLink", "access:write"),
    ("peerLinks.subscribeThread", "orchestration:read"),
    ("peerLinks.threadHistoryPage", "orchestration:read"),
    ("peerLinks.threadItem", "orchestration:read"),
    ("peerLinks.unlink", "access:write"),
    ("preview.adjust", "preview:operate"),
    ("preview.clearProfile", "preview:operate"),
    ("preview.close", "preview:operate"),
    ("preview.list", "orchestration:read"),
    ("preview.open", "preview:operate"),
    ("preview.reportProfiles", "preview:operate"),
    ("preview.reportStatus", "preview:operate"),
    ("preview.resize", "preview:operate"),
    ("preview.stopLocalServer", "terminal:operate"),
    ("projectClone.cancel", "source-control:write"),
    ("projectClone.retry", "source-control:write"),
    ("projectClone.start", "source-control:write"),
    ("projects.createFromThread", "orchestration:operate"),
    ("projects.createNew", "orchestration:operate"),
    ("projects.ensureScratch", "orchestration:operate"),
    ("projects.listEntries", "filesystem:read"),
    ("projects.listIgnoredFiles", "filesystem:read"),
    ("projects.mutate", "orchestration:operate"),
    ("projects.readFile", "filesystem:read"),
    ("projects.searchContents", "filesystem:read"),
    ("projects.searchEntries", "filesystem:read"),
    ("projects.writeFile", "filesystem:write"),
    ("provider.auth.cancel", "providers:manage"),
    ("provider.auth.complete", "providers:manage"),
    ("provider.auth.logout", "providers:manage"),
    ("provider.auth.removeMethod", "providers:manage"),
    ("provider.auth.respond", "providers:manage"),
    ("provider.auth.start", "providers:manage"),
    ("provider.auth.subscribe", "providers:manage"),
    ("provider.chatgpt.handoff.subscribe", "providers:manage"),
    ("provider.chatgpt.import-profile", "providers:manage"),
    ("provider.chatgpt.reconnect-profile", "providers:manage"),
    ("provider.consumeResetCredit", "providers:manage"),
    ("provider.install.cancel", "providers:manage"),
    ("provider.install.remove", "providers:manage"),
    ("provider.install.start", "providers:manage"),
    ("provider.install.subscribe", "orchestration:read"),
    ("provider.mcpSignIn.complete", "providers:manage"),
    ("provider.mcpSignIn.start", "providers:manage"),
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
    ("pullRequests.linkedThreads", "orchestration:read"),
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
    (
        "pullRequests.subscribeLinkedThreadRefreshes",
        "orchestration:read",
    ),
    ("pullRequests.subscribeRefreshes", "orchestration:read"),
    ("pullRequests.summary", "orchestration:read"),
    ("pullRequests.threadComments", "orchestration:read"),
    ("pullRequests.update", "source-control:write"),
    ("pullRequests.updateComment", "source-control:write"),
    ("review.getBranchCommits", "filesystem:read"),
    ("review.getDiffFileContents", "filesystem:read"),
    ("review.getDiffPreview", "filesystem:read"),
    ("scheduledTasks.delete", "orchestration:operate"),
    ("scheduledTasks.getWebhookDelivery", "orchestration:operate"),
    (
        "scheduledTasks.listWebhookDeliveries",
        "orchestration:operate",
    ),
    ("scheduledTasks.rotateWebhookToken", "orchestration:operate"),
    ("scheduledTasks.runNow", "orchestration:operate"),
    ("scheduledTasks.setEnabled", "orchestration:operate"),
    ("scheduledTasks.subscribe", "orchestration:read"),
    ("scheduledTasks.upsert", "orchestration:operate"),
    ("secrets.answerRequest", "orchestration:operate"),
    ("secrets.storePasted", "orchestration:operate"),
    ("server.acceptAcpRegistryUrlAuth", "providers:manage"),
    ("server.checkInferenceModelImages", "settings:write"),
    ("server.checkSecretSource", "settings:write"),
    ("server.commitDesktopUpdate", "environment:maintain"),
    ("server.deleteAcpRegistrySession", "orchestration:operate"),
    ("server.disableAcpRegistryProvider", "providers:manage"),
    ("server.discoverHarnesses", "providers:manage"),
    ("server.discoverInferenceServers", "settings:write"),
    ("server.discoverSourceControl", "orchestration:read"),
    ("server.getConfig", "orchestration:read"),
    ("server.getDatabaseStorage", "orchestration:read"),
    ("server.getHostResources", "orchestration:read"),
    ("server.getInferenceUsage", "orchestration:read"),
    ("server.getNpmRelease", "orchestration:read"),
    ("server.getProcessDiagnostics", "diagnostics:read"),
    ("server.getProcessResourceHistory", "diagnostics:read"),
    ("server.getResourceMonitorHistory", "diagnostics:read"),
    ("server.getSettings", "orchestration:read"),
    ("server.getStorageCleanupReport", "orchestration:read"),
    ("server.getThreadInferenceRequest", "orchestration:read"),
    ("server.getThreadInferenceStop", "orchestration:read"),
    ("server.getUsageSummary", "diagnostics:read"),
    ("server.importAcpRegistrySession", "orchestration:operate"),
    ("server.installAgentSkill", "orchestration:operate"),
    ("server.listAcpRegistryProviders", "orchestration:read"),
    ("server.listAcpRegistrySessions", "orchestration:read"),
    ("server.listAgentAssets", "orchestration:read"),
    ("server.listTextGeneratorModels", "settings:write"),
    ("server.logoutAcpRegistry", "providers:manage"),
    ("server.prepareAcpRegistryAgent", "providers:manage"),
    ("server.prepareTriage", "orchestration:operate"),
    ("server.probe", "orchestration:read"),
    ("server.reclaimDatabaseSpace", "environment:maintain"),
    ("server.refreshInferenceServers", "orchestration:read"),
    ("server.refreshProviders", "orchestration:read"),
    ("server.refreshUsageRates", "diagnostics:read"),
    ("server.removeAgentMcpServer", "orchestration:operate"),
    ("server.removeAgentSkill", "orchestration:operate"),
    ("server.removeKeybinding", "settings:write"),
    ("server.reportClientActivity", "orchestration:read"),
    ("server.retryResourceMonitor", "diagnostics:read"),
    ("server.runStorageCleanup", "settings:write"),
    ("server.searchAcpRegistry", "orchestration:read"),
    ("server.setAcpRegistryProvider", "providers:manage"),
    ("server.setAgentMcpServerEnabled", "orchestration:operate"),
    ("server.signalProcess", "environment:maintain"),
    (
        "server.uninstallAcpRegistryManagedBinary",
        "providers:manage",
    ),
    ("server.updateAgentSkill", "orchestration:operate"),
    ("server.updateProvider", "providers:manage"),
    ("server.updateServer", "environment:maintain"),
    ("server.updateServerWithProgress", "environment:maintain"),
    ("server.updateSettings", "settings:write"),
    ("server.upsertKeybinding", "settings:write"),
    ("shell.openInEditor", "orchestration:operate"),
    ("sourceControl.appAccess", "orchestration:read"),
    ("sourceControl.appRepositories", "orchestration:read"),
    ("sourceControl.cloneRepository", "source-control:write"),
    ("sourceControl.lookupRepository", "orchestration:read"),
    ("sourceControl.publishRepository", "source-control:write"),
    ("sourceControl.signInCancel", "settings:write"),
    ("sourceControl.signInStart", "settings:write"),
    ("sourceControl.signInWait", "settings:write"),
    ("sourceControl.signOut", "settings:write"),
    ("sourceControl.star", "source-control:write"),
    ("sourceControl.starred", "orchestration:read"),
    ("subscribeAuthAccess", "access:read"),
    ("subscribeDeviceState", "orchestration:read"),
    ("subscribeDiscoveredLocalServers", "orchestration:read"),
    ("subscribePreviewEvents", "orchestration:read"),
    ("subscribeProjectClones", "orchestration:read"),
    ("subscribeResourceMonitor", "diagnostics:read"),
    ("subscribeServerConfig", "orchestration:read"),
    ("subscribeServerLifecycle", "orchestration:read"),
    ("subscribeTerminalMetadata", "terminal:read"),
    ("subscribeVcsBranch", "orchestration:read"),
    ("subscribeVcsStatus", "orchestration:read"),
    ("subscribeWorktreeSetup", "orchestration:read"),
    ("tasks.addUpdate", "orchestration:operate"),
    ("tasks.assign", "orchestration:operate"),
    ("tasks.claim", "orchestration:operate"),
    ("tasks.confirm", "orchestration:operate"),
    ("tasks.create", "orchestration:operate"),
    ("tasks.delete", "orchestration:operate"),
    ("tasks.getDetail", "orchestration:read"),
    ("tasks.setStatus", "orchestration:operate"),
    ("tasks.subscribe", "orchestration:read"),
    ("tasks.update", "orchestration:operate"),
    ("teamWorkspace.claimRequest", "orchestration:operate"),
    ("teamWorkspace.get", "orchestration:read"),
    ("teamWorkspace.moveTeam", "orchestration:operate"),
    ("teamWorkspace.releaseRequest", "orchestration:operate"),
    ("teamWorkspace.save", "orchestration:operate"),
    ("terminal.attach", "terminal:operate"),
    ("terminal.clear", "terminal:operate"),
    ("terminal.close", "terminal:operate"),
    ("terminal.observe", "terminal:read"),
    ("terminal.open", "terminal:operate"),
    ("terminal.resize", "terminal:operate"),
    ("terminal.write", "terminal:operate"),
    ("vcs.createRef", "source-control:write"),
    ("vcs.createWorktree", "source-control:write"),
    ("vcs.init", "source-control:write"),
    ("vcs.listRefs", "orchestration:read"),
    ("vcs.pull", "source-control:write"),
    ("vcs.refreshBranch", "orchestration:read"),
    ("vcs.refreshStatus", "orchestration:read"),
    ("vcs.removeWorktree", "source-control:write"),
    ("vcs.switchRef", "source-control:write"),
    ("workflows.answer", "orchestration:operate"),
    ("workflows.cancel", "orchestration:operate"),
    ("workflows.counts", "orchestration:read"),
    ("workflows.deleteDefinition", "terminal:operate"),
    ("workflows.get", "orchestration:read"),
    ("workflows.getDefinition", "filesystem:read"),
    ("workflows.resume", "orchestration:operate"),
    ("workflows.saveDefinition", "terminal:operate"),
    ("workflows.subscribe", "orchestration:read"),
    ("workspace.addTaskFolderRepository", "source-control:write"),
    ("workspace.approveLayoutCommands", "terminal:operate"),
    ("workspace.layoutCommands", "filesystem:read"),
    ("workspace.listFolders", "filesystem:read"),
    ("workspace.scanFolders", "filesystem:read"),
    ("workspace.taskFolder", "filesystem:read"),
    ("worktreeSetup.cancel", "orchestration:operate"),
];

/// The table's scope for `method`, or `None` when the method is not in it.
pub fn required_scope(method: &str) -> Option<&'static str> {
    RPC_REQUIRED_SCOPES
        .binary_search_by(|(name, _)| name.cmp(&method))
        .ok()
        .and_then(|index| RPC_REQUIRED_SCOPES.get(index).map(|(_, scope)| *scope))
}

/// Methods whose scopes Node decides from the payload, sorted. For these the table's scope is
/// not the whole answer; Claude hands them to Node.
pub const PAYLOAD_SCOPED_METHODS: &[&str] = &[
    "assets.createUrl",
    "device.easAccount",
    "device.simlockIdentity",
    "git.preparePullRequestThread",
    "git.runStackedAction",
    "guestShare.create",
    "orchestration.dispatchCommand",
    "orchestration.launchThread",
    "peerLinks.pairLink",
    "projects.mutate",
    "secrets.answerRequest",
    "server.listTextGeneratorModels",
    "server.retryResourceMonitor",
    "server.updateSettings",
];

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Map, Value};

    use super::*;

    fn table_pairs() -> Vec<(String, String)> {
        RPC_REQUIRED_SCOPES
            .iter()
            .map(|(method, scope)| ((*method).to_string(), (*scope).to_string()))
            .collect()
    }

    #[test]
    fn matches_the_node_fixture_exactly() {
        let raw = include_str!("../../../fixtures/auth/rpc-required-scopes.json");
        let fixture: Map<String, Value> = serde_json::from_str(raw).unwrap();
        let expected: Vec<(String, String)> = fixture
            .into_iter()
            .map(|(method, scope)| (method, scope.as_str().unwrap().to_string()))
            .collect();
        assert_eq!(table_pairs(), expected);
    }

    #[test]
    fn is_sorted_without_duplicate_methods() {
        assert!(
            RPC_REQUIRED_SCOPES
                .windows(2)
                .all(|pair| pair[0].0 < pair[1].0),
            "RPC_REQUIRED_SCOPES must be sorted with no duplicates"
        );
    }

    #[test]
    fn looks_up_the_documented_scopes() {
        assert_eq!(
            required_scope("vcs.switchRef"),
            Some("source-control:write")
        );
        assert_eq!(required_scope("vcs.listRefs"), Some("orchestration:read"));
        assert_eq!(required_scope("terminal.write"), Some("terminal:operate"));
        assert_eq!(required_scope("filesystem.browse"), Some("filesystem:read"));
        assert_eq!(
            required_scope("server.getSettings"),
            Some("orchestration:read")
        );
        assert_eq!(
            required_scope("server.updateSettings"),
            Some("settings:write")
        );
        assert_eq!(required_scope("guestShare.create"), Some("access:write"));
        assert_eq!(required_scope("nope.method"), None);
    }

    #[test]
    fn payload_scoped_methods_are_sorted_and_known() {
        assert!(
            PAYLOAD_SCOPED_METHODS
                .windows(2)
                .all(|pair| pair[0] < pair[1]),
            "PAYLOAD_SCOPED_METHODS must be sorted"
        );
        for method in PAYLOAD_SCOPED_METHODS {
            assert!(
                required_scope(method).is_some(),
                "{method} must be in RPC_REQUIRED_SCOPES"
            );
        }
    }
}
