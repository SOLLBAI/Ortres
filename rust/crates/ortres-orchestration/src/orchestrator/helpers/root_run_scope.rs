//! `CheckpointService.makeRootRunScope`.

use ortres_provider::provider_core::server_id_allocator::allocate;
use serde_json::{Value, json};

/// `ROOT_CHECKPOINT_SCOPE_NAME`.
const ROOT_CHECKPOINT_SCOPE_NAME: &str = "root";

/// The input of `makeRootRunScope`.
#[derive(Debug, Clone, Copy)]
pub struct RootRunScopeInput<'a> {
    pub thread_id: &'a str,
    pub run_id: &'a str,
    pub root_node_id: &'a str,
    pub provider_thread_id: &'a str,
    pub cwd: &'a str,
    pub created_at: &'a str,
}

/// `makeRootRunScope`. Its id depends only on the thread, so allocating it cannot fail.
pub fn make_root_run_scope(input: RootRunScopeInput<'_>) -> Value {
    json!({
        "id": allocate::checkpoint_scope(input.thread_id, ROOT_CHECKPOINT_SCOPE_NAME),
        "threadId": input.thread_id,
        "runId": input.run_id,
        "nodeId": input.root_node_id,
        "parentScopeId": null,
        "providerThreadId": input.provider_thread_id,
        "kind": "root_run",
        "ordinalWithinParent": 0,
        "advancesAppRunCount": true,
        "cwd": input.cwd,
        "createdAt": input.created_at,
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn every_run_of_a_thread_names_the_same_root_scope() {
        let scope = |run_id| {
            make_root_run_scope(RootRunScopeInput {
                thread_id: "thread:1",
                run_id,
                root_node_id: "node",
                provider_thread_id: "provider-thread",
                cwd: "/work",
                created_at: "2026-10-06T14:00:00.000Z",
            })
        };
        assert_eq!(
            scope("run:1")["id"],
            "checkpoint-scope:thread:thread%3A1:name:root"
        );
        assert_eq!(scope("run:1")["id"], scope("run:2")["id"]);
        assert_eq!(scope("run:2")["runId"], "run:2");
    }
}
