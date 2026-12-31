//! Copy of `ArchivedThreadsPanel.tsx` and of the question in `useThreadActions.ts`.

pub const ARCHIVED_THREADS: &str = "Archived threads";
pub const UNARCHIVE: &str = "Unarchive";
pub const DELETE: &str = "Delete";
pub const UNARCHIVE_FAILED: &str = "Failed to unarchive thread";
pub const DELETE_FAILED: &str = "Failed to delete thread";
pub const LOADING: &str = "Loading archived threads";
pub const LOADING_NOTE: &str = "Checking connected environments.";
pub const FAILED: &str = "Could not load archived threads";
pub const FAILED_NOTE: &str = "Failed to load archived threads.";
pub const EMPTY: &str = "No archived threads";
pub const EMPTY_NOTE: &str = "Archived threads will appear here.";
pub const DELETE_NOTE: &str = "This permanently clears conversation history, removes its harness session state, and deletes its worktree when worktree cleanup allows.";
pub const CONFIRM: &str = "Confirm";
pub const CANCEL: &str = "Cancel";

pub fn delete_question(title: &str) -> String {
    format!("Delete thread \"{title}\"?")
}

/// `relativeElapsedLabel`
pub fn ago(elapsed_ms: i64) -> String {
    let minutes = elapsed_ms / 60_000;
    match minutes {
        ..=0 => "just now".to_owned(),
        1..=59 => format!("{minutes}m ago"),
        60..=1439 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}
