//! The words of the timeline, as in the web app.

pub const LOAD_EARLIER: &str = "Load earlier turns";
pub const LOADING_EARLIER: &str = "Loading earlier turns…";
pub const EMPTY: &str = "Send a message to start the conversation.";
pub const LOADING: &str = "Loading messages...";
pub const SYNCING: &str = "Syncing messages...";
pub const SYNC_FAILED: &str = "Could not sync messages";
pub const DELETED: &str = "This thread is no longer available.";
pub const NOT_CONNECTED: &str = "The environment is not connected.";
pub const SCROLL_TO_END: &str = "Scroll to end";
pub const TIMELINE: &str = "Messages";
pub const DISMISS: &str = "Dismiss";

pub const SENT_BY_ORTRES: &str = "Sent by Ortres";
pub const AGENT: &str = "Agent";
pub const AUTOMATION: &str = "Automation";
pub const STEER: &str = "Steer";
pub const UNREAD: &str = "Steer · waiting to be read";
pub const UNREAD_HINT: &str = "Waiting for the agent to read this. It reads steers between steps, after a running command finishes.";
pub const STEERED: &str = "Steered the active turn";
pub const PROMOTED: &str = "Originally queued, then promoted to steer the active turn";
pub const SHOW_MORE: &str = "Show full message";
pub const SHOW_LESS: &str = "Show less";
pub const COPY_MESSAGE: &str = "Copy message";
pub const FORK: &str = "Fork from this response";
pub const FORK_FAILED: &str = "Failed to fork this response.";
pub const EMPTY_RESPONSE: &str = "(empty response)";
pub const IMAGE_UNAVAILABLE: &str = "Image unavailable";

pub const LOADING_WORK: &str = "Loading work history";
pub const WORK_FAILED: &str = "Couldn't load work. Click to retry.";
pub const OPEN_CHAT: &str = "Open chat";
pub const LOADING_OUTPUT: &str = "Loading output…";
pub const OUTPUT_GONE: &str = "Output is no longer available.";
pub const UNKNOWN_ANSWER: &str = "The server sent an unknown answer.";

pub fn guest(name: &str) -> String {
    format!("{name} (guest)")
}

pub fn more_work(count: u64) -> String {
    format!("Show {count} more")
}

pub fn output_failed(error: &str) -> String {
    format!("Couldn't load output: {error}")
}

pub fn failed_step(label: &str) -> String {
    format!("{label}, tool call failed")
}

pub fn open_thread(title: &str) -> String {
    format!("Open {title}")
}

pub fn link_failed(url: &str) -> String {
    format!("Unable to open link: {url}")
}

pub const WORKING: &str = "Working...";
pub const CUT_OFF: &str = "Cut off by a steer";
pub const OPEN_THREAD: &str = "Open thread";
pub const OPEN_AUTOMATION: &str = "Open automation";
pub const COPY_PROMPT_LINK: &str = "Copy prompt link";

pub fn working_for(time: &str) -> String {
    format!("Working for {time}")
}

pub const FILE: &str = "File";
pub const OPEN_DIFF: &str = "Open diff";

pub fn preview(label: &str) -> String {
    format!("Preview {label}")
}

pub fn download(label: &str) -> String {
    format!("Download {label}")
}

pub fn download_failed(name: &str) -> String {
    format!("Could not download {name}")
}

pub const ATTACHMENT_UNAVAILABLE: &str = "The attachment is unavailable.";
pub const REPLY: &str = "Reply to this response";
pub const QUOTE: &str = "Quote";
pub const EDIT_FROM_HERE: &str = "Edit from here";
pub const REWIND_TITLE: &str = "Edit from here?";
pub const REWIND_DESCRIPTION: &str = "Rewind chat to before this message. Your prompt and attachments return to the composer. “Revert files too” also undoes your own edits.";
pub const CANCEL: &str = "Cancel";
pub const REVERT_FILES: &str = "Revert files too";
pub const REVERT_KEEP: &str = "Revert and keep changes";
pub const THREAD_CHANGED: &str = "The thread has changed. Select a message to rewind again.";
pub const REWIND_TIMED_OUT: &str = "Timed out waiting for the thread to rewind.";
pub const ATTACHMENT_UNRESTORABLE: &str = "This message has an attachment that cannot be restored.";

pub fn unrestored(repositories: &[&str]) -> String {
    let keeps = if repositories.len() == 1 {
        "it keeps"
    } else {
        "they keep"
    };
    format!(
        "Some repositories were not rewound. {} had no snapshot from before these turns, so {keeps} the changes. Check the uncommitted changes there.",
        repositories.join(", ")
    )
}
pub const RETRY: &str = "Retry";
pub const CHOOSE_FOLDER: &str = "Choose folder…";
pub const CREATE_FOLDER: &str = "Create empty folder";
pub const FOLDER_FAILED: &str = "Could not restore the project folder";

pub fn project_uses(folder: &str) -> String {
    format!("The project now uses {folder}. Send your message again.")
}

pub fn usage_limit(reset: Option<&str>) -> String {
    match reset {
        Some(reset) => format!("Usage limit reached. Retry after {reset}."),
        None => "Usage limit reached.".to_owned(),
    }
}

/// The card of a proposed plan.
pub const PLAN_BADGE: &str = "Plan";
pub const PROPOSED_PLAN: &str = "Proposed plan";
pub const PLAN_ACTIONS: &str = "Plan actions";
pub const COPY_PLAN: &str = "Copy to clipboard";
pub const DOWNLOAD_PLAN: &str = "Download as markdown";
pub const EXPAND_PLAN: &str = "Expand plan";
pub const COLLAPSE_PLAN: &str = "Collapse plan";
pub const PLAN_PREVIEW_UNAVAILABLE: &str = "Plan preview unavailable.";
pub const REWIND_REPOSITORIES: &str = "Rewind chat to before this message. Your prompt and attachments return to the composer. “Revert repositories too” also undoes your own edits in this thread’s repository worktrees. Files in the project folder itself stay as they are.";
pub const REVERT_REPOSITORIES: &str = "Revert repositories too";
