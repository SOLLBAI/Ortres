//! Port of `apps/server/src/orchestration-v2/CheckpointRestoreSafety.ts`.
//!
//! `isCheckpointRestoreIsolated` is not ported yet: it depends on contract and
//! projection types that are not generated in `rust/crates/ortres-types` on `main`.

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
