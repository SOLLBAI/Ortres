//! Port of `apps/server/src/orchestration-v2/CheckpointRestoreSafety.ts`.
//!
//! NOT DONE: `is_checkpoint_restore_isolated` is left out per stop-at-unported-call.
//! It depends on contract types not yet generated in `rust/crates/ortres-types`
//! (`OrchestrationV2AppThread`, `OrchestrationV2CheckpointScope`,
//! `OrchestrationV2ProviderThread`, `OrchestrationV2ThreadShell`, `TaskFolder`) and on
//! unported helpers and services (`isLiveSubagentShell`,
//! `isProviderNativeSubagentThread`, `ProjectionStoreV2`, `ProjectStoreV2`, Effect
//! `FileSystem`, Effect `Path`). No local contract copies per #967.

pub const UNFINISHED_RUN_STATUSES: [&str; 5] =
    ["queued", "preparing", "starting", "running", "waiting"];

pub const SHARED_WORKSPACE_RESTORE_MESSAGE: &str = "File restore requires an isolated worktree. This workspace may contain changes from another thread or a side chat. Rewind the conversation without restoring files instead, or delete side chats you no longer need.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_and_statuses_match_the_ts() {
        assert_eq!(
            UNFINISHED_RUN_STATUSES,
            ["queued", "preparing", "starting", "running", "waiting"]
        );
        assert_eq!(
            SHARED_WORKSPACE_RESTORE_MESSAGE,
            "File restore requires an isolated worktree. This workspace may contain changes from another thread or a side chat. Rewind the conversation without restoring files instead, or delete side chats you no longer need."
        );
    }
}
