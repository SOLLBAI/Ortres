//! What the threads ask of the server around them. Each of these has to be answered in this process
//! before the first thread runs, so that a gap shows at the start and never in the middle of a turn.

use serde_json::{Value, json};

use crate::node_calls::NodeCalls;
use crate::orchestrator_host_ports::host_events::{FOLLOW, UNFOLLOW};

/// Asked with an empty payload and dropped before anything runs. A tag whose question alone does
/// something is not here, but in the list of the test.
const TAGS: [&str; 52] = [
    "autoPull",
    "fetchForStatus",
    "invalidateStatus",
    "mcpCaller",
    "orchestrationAgentEvents",
    "orchestrationAgentResolve",
    "orchestrationAntigravity",
    "orchestrationBranchName",
    "orchestrationBranchPullRequest",
    "orchestrationClaude",
    "orchestrationClaudeModels",
    "orchestrationCleanup",
    "orchestrationCodex",
    "orchestrationCredentials",
    "orchestrationCursorKey",
    "orchestrationDispatch",
    "orchestrationPromptCommand",
    "orchestrationProviderRefresh",
    "orchestrationPullRequestForget",
    "orchestrationPullRequestRead",
    "orchestrationSdkWorker",
    "orchestrationSettings",
    "orchestrationSignInChanging",
    "orchestrationTitle",
    "orchestrationTurnEnded",
    "orchestrationUpdateSettings",
    "orchestrationUsageLimitResetAt",
    "previewBeforeClose",
    "previewCommandStop",
    "previewServerState",
    "providerExecutionHold",
    "providerExecutionHoldRelease",
    "providerExecutionHoldRenew",
    "providerInstallHold",
    "providerInstallHoldRelease",
    "providerInstallHoldRenew",
    "pullRequestStatus",
    "refreshWorkspaceEntries",
    "statusPolicy",
    "taskFolderContext",
    "terminalPorts",
    "terminalPrepareLaunch",
    "terminalProviderEnvironment",
    "terminalRestoreWorktree",
    "vcsCheckoutIdle",
    "vcsClearCaches",
    "vcsCreateWorktreePlan",
    "vcsRemoveWorktreePlan",
    "vcsShareBranchBase",
    "vcsWriteLease",
    "vcsWriteLeaseRenew",
    "vcsWriteRelease",
];

/// The feeds behind `orchestrationFollow`.
const TOPICS: [&str; 5] = [
    "branches",
    "gitPullRequestStates",
    "merges",
    "pullRequestStates",
    "settings",
];

/// What has no answer here. Has to be asked inside a tokio runtime.
pub fn missing(node: &NodeCalls) -> Vec<String> {
    let tags = TAGS.iter().copied();
    let tags = tags.filter(|tag| node.ask_here(tag, &Value::Null).is_none());
    let topics = TOPICS.iter().filter(|topic| !is_told(node, topic));
    tags.map(str::to_owned)
        .chain(topics.map(|topic| format!("{FOLLOW} {topic}")))
        .collect()
}

fn is_told(node: &NodeCalls, topic: &str) -> bool {
    let id = format!("start:{topic}");
    let feed = json!({ "id": id, "feed": { "topic": topic } });
    let told = node.ask_here(FOLLOW, &feed).is_some();
    // Already over where the feed has found that nobody follows it.
    drop(node.ask_here(UNFOLLOW, &json!({ "id": id })));
    told
}

#[cfg(test)]
#[path = "needed_tests.rs"]
mod tests;
