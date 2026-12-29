use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::mcp::mcp_tool_access::check_here;
use crate::mcp::orchestrator_mcp_service::tests::{World, scope};

fn input(value: Value) -> Option<ThreadMetadataMcpUpdateInput> {
    decode(value.as_object().unwrap())
}

#[test]
fn refuses_a_t3_thread_update_whose_fields_do_not_fit_its_action() {
    assert_eq!(input(json!({ "action": "rename" })), None);
    assert_eq!(
        input(json!({ "action": "regenerate_title", "title": "New" })),
        None
    );
    assert!(input(json!({ "action": "rename", "title": "New" })).is_some());
}

#[tokio::test]
async fn a_thread_renames_itself() {
    let world = World::new().await;
    world.thread("parent", "Parent", "full-access").await;
    world.start_run("parent", "go").await;
    let input = input(json!({ "action": "rename", "title": " New " })).unwrap();
    let threads = Arc::clone(&world.service.threads);
    let updated = renamed(threads, Arc::new(scope(Some("parent"))), input)
        .await
        .unwrap();
    assert_eq!(updated["threadId"], "parent");
    assert_eq!(updated["title"], "New");
}

#[tokio::test]
async fn a_thread_above_the_callers_modes_is_not_renamed() {
    let world = World::new().await;
    world.thread("parent", "Parent", "auto").await;
    world.start_run("parent", "go").await;
    world.thread("other", "Other", "full-access").await;
    let threads = world.service.threads.as_ref();
    let named = [Some("other")];
    let access = Access::WritesThreads { threads: &named };
    let caller = scope(Some("parent"));
    let refused = check_here(&access, &caller, threads).await;
    assert_eq!(refused.unwrap_err().code, "runtime_mode_escalation_denied");
}
