//! The words of `ThreadTerminalDrawer.tsx`.

pub const NO_SESSIONS: &str = "No terminal sessions for this thread yet.";
pub const NEW_TERMINAL: &str = "New Terminal";
pub const CLOSE_TERMINAL: &str = "Close {terminal}";
pub const PROCESS_EXITED: &str = "Process exited";
pub const TERMINAL_CLOSED: &str = "Terminal closed";
pub const MESSAGE: &str = "[terminal] {message}";
pub const TERMINAL_LABEL: &str = "Terminal {number}";
pub const WRITE_FAILED: &str = "Terminal write failed";
pub const NO_PERMISSION: &str = "This session cannot use the terminal.";
pub const DISCONNECTED: &str = "Not connected";
pub const LOADING: &str = "Loading terminal…";
pub const CLOSE_FAILED: &str = "Failed to close terminal";
pub const SPLIT: &str = "Split Terminal Horizontally";
pub const SPLIT_FULL: &str = "Split Terminal Horizontally (max {max} per group)";
pub const SPLIT_VERTICAL: &str = "Split Terminal Vertically";
pub const SPLIT_VERTICAL_FULL: &str = "Split Terminal Vertically (max {max} per group)";
pub const MAXIMIZE: &str = "Maximize terminal";
pub const RESTORE_SIZE: &str = "Restore terminal size";
pub const CLOSE_ALL: &str = "Close all terminals";
pub const SINGLE: &str = "Single";
pub const STACKED: &str = "Stacked";
pub const SIDE_BY_SIDE: &str = "Side by side";
pub const ADD_TO_CHAT: &str = "Add to chat";
pub const SELECT_ALL: &str = "Select all";
pub const QUOTED_LINE: &str = "{terminal} line {start}";
pub const QUOTED_LINES: &str = "{terminal} lines {start}-{end}";
pub const COPY: &str = "Copy";
pub const PASTE: &str = "Paste";
pub const JUMP_TO_LATEST: &str = "Jump to latest";
pub const CANCEL: &str = "Cancel";
pub const CONFIRM: &str = "Confirm";
const CLOSE_ONE: &str = "Close terminal \"{label}\"?";
const CLOSE_ONE_DETAIL: &str = "This stops the running process and clears its history.";
const CLOSE_MANY: &str = "Close {count} terminals?";
const CLOSE_MANY_DETAIL: &str =
    "This stops their running processes and clears their histories: {labels}.";

/// The title and the words of the question before closing these.
pub fn confirm(labels: &[String]) -> (String, String) {
    if let [label] = labels {
        return (
            CLOSE_ONE.replace("{label}", label),
            CLOSE_ONE_DETAIL.to_owned(),
        );
    }
    let quoted: Vec<String> = labels.iter().map(|label| format!("\"{label}\"")).collect();
    (
        CLOSE_MANY.replace("{count}", &labels.len().to_string()),
        CLOSE_MANY_DETAIL.replace("{labels}", &quoted.join(", ")),
    )
}
