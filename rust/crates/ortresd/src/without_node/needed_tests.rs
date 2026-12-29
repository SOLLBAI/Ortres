//! Whether [`TAGS`] is whole: every tag that the source asks Node for is in it or in [`OTHERS`].
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use pretty_assertions::assert_eq;
use regex::Regex;

use super::*;

/// What a client or another part of the server asks for, or what does something as soon as it is
/// asked. The threads run without an answer to these.
const OTHERS: &[&str] = &[
    "acpManagementClose",
    "acpManagementCloseSessions",
    "acpManagementConfigured",
    "acpManagementDeleteLease",
    "acpManagementDeleteLeaseRelease",
    "acpManagementDeleteLeaseRenew",
    "acpManagementInstance",
    "acpManagementOpen",
    "acpManagementRefresh",
    "acpManagementUrlAuth",
    "acpRegistryPrepareLease",
    "acpRegistryPrepareLeaseRelease",
    "acpRegistryPrepareLeaseRenew",
    "acpRegistrySearchHost",
    "acpRegistryUninstallLease",
    "acpRegistryUninstallLeaseRelease",
    "acpRegistryUninstallLeaseRenew",
    "applySecret",
    "databaseStorageRestart",
    "deviceSecrets",
    "deviceSettingsUpdate",
    "environmentThemeApply",
    "githubAppSaveSignIn",
    "githubAppToken",
    "inferenceSettings",
    "localEngineSettings",
    "peerLinkProbeFailure",
    "peerLinksEnabled",
    "previewClearProfile",
    "projectCloneCreate",
    "projectCloneDone",
    "providerInstallChanged",
    "providerInstallPlan",
    "providerRefreshPrepare",
    "providerRefreshRun",
    "providerResetCreditConfirm",
    "providerResetCreditPlan",
    "providerUpdateFinish",
    "providerUpdateRenew",
    "providerUpdateStart",
    "pullRequestActed",
    "pullRequestDetailRead",
    "pullRequestEpochs",
    "pullRequestListingEpochs",
    "pullRequestStateChanged",
    "pullRequestWritten",
    "pullRequestsInvalidated",
    "reviewGuidePlan",
    "reviewGuidePullRequest",
    "reviewGuideWrite",
    "scheduledTaskConsumeSecret",
    "scheduledTaskProjectFolder",
    "scheduledTaskReady",
    "scheduledTaskWebhookOrigin",
    "selfUpdateDesktopControl",
    "selfUpdateFacts",
    "selfUpdateInstallHold",
    "selfUpdateInstallHoldRelease",
    "selfUpdateInstallHoldRenew",
    "selfUpdateRequestLauncher",
    "serverConfigFacts",
    "sourceControlPublished",
    "sourceControlRefreshPath",
    "sourceControlRescanned",
    "stackedActionCommitText",
    "stackedActionPullRequestText",
    "storageCleanupIsLive",
    "storageCleanupPaths",
    "storageCleanupPullRequest",
    "storageCleanupReconcileBranch",
    "storageCleanupSettings",
    "storageCleanupThreadRecords",
    "teamWorkflowWriteRefusal",
    "triageHost",
    "usageLimitSettings",
    "usageSummaryPlan",
    "workflowBuild",
    "workflowCall",
    "workflowCheckOutput",
    "workflowClose",
    "workflowEncode",
    "workflowHookKey",
    "workflowJob",
    "workflowJobStop",
    "workflowLoad",
    "workflowMilestone",
    "workflowSkippedRunsKept",
];

/// The feeds of pull requests, one of which is only opened for a named one, and the ops of `orchestrationDispatch`.
const TOPICS_AND_OPS: &[&str] = &[
    "pullRequestChanges",
    "pullRequestStates",
    "scheduledTaskLaunch",
    "scheduledTaskSend",
    "stackedActionFinished",
];

/// Settings and members that begin as a tag does.
const WORDS: &[&str] = &[
    "inferenceServerId",
    "inferenceServers",
    "mcpApps",
    "mcpSignIn",
    "providerCatalogsOnDemand",
    "providerHealthRefreshInterval",
    "providerInstanceId",
    "providerInstances",
    "providerModelPreferences",
    "pullRequestCredentialNamespace",
    "pullRequestMergeMethod",
    "reviewGuideInstructions",
    "reviewGuideModelSelection",
    "reviewGuidesEnabled",
    "sourceControlAuthorizedRepositories",
    "sourceControlHosts",
    "sourceControlWriterModelSelection",
    "sourceControlWritingStyle",
    "terminalId",
    "usageHistoryRetentionDays",
    "usageLimitSources",
    "usageLimits",
    "usageLimitsCommand",
    "usageModelAliases",
    "usageModelFilter",
    "usagePriceOverrides",
    "workflowLocked",
    "workflowRun",
    "workflowsEnabled",
];

/// How the tags begin, and those that begin as no other does. The second group is there for the name
/// of a member, which is no tag.
const TAG: &str = concat!(
    r#""((?:acpManagement|acpRegistry|databaseStorage|environmentTheme|githubApp|inference"#,
    "|localEngine|mcp|orchestration|peerLink|preview|projectClone|provider|pullRequest",
    "|reviewGuide|scheduledTask|selfUpdate|serverConfig|sourceControl|stackedAction",
    "|storageCleanup|taskFolder|team|terminal|triage|usage|vcs|workflow)s?[A-Z][A-Za-z]*",
    "|applySecret|autoPull|deviceSecrets|deviceSettingsUpdate|fetchForStatus|invalidateStatus",
    r#"|refreshWorkspaceEntries|statusPolicy)"(\s*[:\])])?"#,
);

fn read_tags(folder: &Path, tag: &Regex, tests: &Regex, found: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.contains("test") || name == "without_node" {
            continue;
        }
        if path.is_dir() {
            read_tags(&path, tag, tests, found);
        } else if name.ends_with(".rs") {
            let source = std::fs::read_to_string(&path)
                .unwrap()
                .replace("\r\n", "\n");
            let source = tests.split(&source).next().unwrap();
            if [".call(", ".ask_here(", "node_calls::"]
                .iter()
                .any(|asks| source.contains(asks))
            {
                let tags = tag.captures_iter(source).filter(|tag| tag.get(2).is_none());
                found.extend(tags.map(|tag| tag[1].to_owned()));
            }
        }
    }
}

#[test]
fn every_tag_of_the_source_is_in_a_list() {
    let tag = Regex::new(TAG).unwrap();
    let tests =
        Regex::new(r"\n#\[cfg\(test\)\]\n(?:#\[[^\n]*\n)*(?:pub(?:\(crate\))? )?mod ").unwrap();
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = BTreeSet::new();
    for of in ["ortresd/src", "ortres-forge/src"] {
        read_tags(&crates.join(of), &tag, &tests, &mut found);
    }
    let with_ops = OPS.iter().map(|(tag, _)| tag);
    let listed = TAGS.iter().chain([&FOLLOW, &UNFOLLOW]).chain(OTHERS);
    let listed = listed.chain(with_ops);
    let listed = listed.chain(TOPICS_AND_OPS).chain(WORDS);
    let listed: BTreeSet<String> = listed.map(|&tag| tag.to_owned()).collect();
    let unknown: Vec<_> = found.difference(&listed).collect();
    let empty: Vec<&String> = Vec::new();
    assert_eq!(
        unknown, empty,
        "say in needed.rs whether the threads need these"
    );
    let gone: Vec<_> = listed.difference(&found).collect();
    assert_eq!(gone, empty, "nothing asks for these any more");
}

fn ops_of(tag: &str) -> BTreeSet<&'static str> {
    let of_tag = OPS.iter().find(|(with_ops, _)| *with_ops == tag);
    of_tag.unwrap().1.iter().copied().collect()
}

#[test]
fn every_op_of_the_source_is_in_its_list() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let read = |file: &str| std::fs::read_to_string(source.join(file)).unwrap();
    let op = Regex::new(r#""op": "([A-Za-z]+)""#).unwrap();
    for (tag, file) in [
        (
            "orchestrationClaude",
            "provider/claude_adapter_v2/node_host.rs",
        ),
        (
            "orchestrationCodex",
            "provider/codex_adapter_v2/node_host.rs",
        ),
        (
            "orchestrationCredentials",
            "orchestrator_runtime/node_credentials.rs",
        ),
    ] {
        let asks = read(file);
        let asked: BTreeSet<&str> = op
            .captures_iter(&asks)
            .map(|op| op.extract::<1>().1[0])
            .collect();
        assert_eq!(asked, ops_of(tag), "{file}");
    }

    let dispatched = Regex::new(r#"dispatch\(\s*&[a-z_.]*node,\s*"([A-Za-z]+)""#).unwrap();
    for file in [
        "guest/node_guest_shares.rs",
        "peer/rpc.rs",
        "project/node_projects.rs",
    ] {
        let asks = read(file);
        for op in dispatched.captures_iter(&asks) {
            let op = op.extract::<1>().1[0];
            // The scheduled tasks of this process move those of a thread themselves.
            let listed = ops_of("orchestrationDispatch").contains(op) || op == "moveThreadTasks";
            assert!(listed, "{file} dispatches {op}");
        }
    }
    for op in ops_of("orchestrationDispatch") {
        assert!(super::super::thread_dispatch::is_dispatched(
            &json!({ "op": op })
        ));
    }
}

#[tokio::test]
async fn names_each_tag_and_feed_without_an_answer() {
    let node = NodeCalls::default();
    let everything = missing(&node);
    let ops: usize = OPS.iter().map(|(_, ops)| ops.len()).sum();
    assert_eq!(everything.len(), TAGS.len() + ops + TOPICS.len());
    assert!(everything.contains(&"orchestrationFollow merges".to_owned()));

    let node = Arc::<NodeCalls>::default();
    node.answer_here(Box::new(|tag, payload| {
        let answered = match tag {
            "vcsWriteLease" => false,
            "orchestrationCodex" => payload["op"] != "gatewayRelease",
            FOLLOW => payload["feed"]["topic"] != "branches",
            _ => true,
        };
        answered.then(|| Box::pin(std::future::ready(Ok(Value::Null))) as _)
    }));
    assert_eq!(
        missing(&node),
        [
            "vcsWriteLease",
            "orchestrationCodex gatewayRelease",
            "orchestrationFollow branches",
        ]
    );
}
