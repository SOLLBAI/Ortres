//! What a launch claims and stores before its workspace is prepared.

use serde_json::json;

use super::fixture::{FakeGit, Harness, Options, input, ok};
use crate::dispatch_mode_limit::{ProviderInteractionMode, RuntimeMode};
use crate::orchestrator::prelude::list;
use crate::thread_launch_service::*;

#[tokio::test]
async fn records_the_checkout_s_branch_on_a_root_launch_that_names_none() {
    let harness = Harness::with(Options {
        git: FakeGit {
            current_branch: Box::new(|_| ok(Some("fix/checkout-total".to_owned()))),
            ..FakeGit::default()
        },
        ..Options::default()
    })
    .await;
    let launch = input(
        "command:launch:root-branch",
        "thread:launch:root-branch",
        None,
    );
    let launched = harness.launch(launch).await.unwrap();
    let thread = harness.thread(&launched.thread_id).await;
    assert_eq!(thread["branch"], json!("fix/checkout-total"));
}

#[tokio::test]
async fn an_agent_s_launch_never_starts_work_above_the_modes_it_asks_for() {
    let harness = Harness::new().await;
    // The first launch, at full access, creates the thread without a message.
    let (command, thread) = ("command:launch:narrowed-retry", "thread:narrowed");
    let created = harness.launch(input(command, thread, None)).await.unwrap();
    // The same key comes back from a narrower agent, now carrying a message, as a retry or a
    // concurrent launch that lost the create would.
    let failed = harness.launch(ThreadLaunchInput {
        runtime_mode: RuntimeMode::ApprovalRequired,
        interaction_mode: ProviderInteractionMode::Plan,
        created_by: "agent".to_owned(),
        creation_source: "mcp".to_owned(),
        ..input(command, thread, Some("Run this"))
    });
    let failed = failed.await.unwrap_err();
    let ThreadLaunchFailure::Launch(failed) = failed else {
        panic!("expected ThreadLaunchError, got {failed:?}");
    };
    assert_eq!(failed.operation, ThreadLaunchOperation::DispatchMessage);
    let projection = harness.world.projection(&created.thread_id).await;
    assert!(list(&projection, "runs").is_empty());
    assert!(list(&projection, "messages").is_empty());
}
