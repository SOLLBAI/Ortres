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
