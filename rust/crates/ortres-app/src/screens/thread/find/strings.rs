//! The words of the search and the minimap, as in the web app.

pub const FIND: &str = "Find in thread";
pub const PREVIOUS: &str = "Previous match";
pub const NEXT: &str = "Next match";
pub const CLOSE: &str = "Close find";
pub const RETRY: &str = "Retry";
pub const SEARCHING: &str = "Searching…";
pub const FAILED: &str = "Search failed";
pub const PREVIOUS_TURN: &str = "Previous turn";
pub const NEXT_TURN: &str = "Next turn";
pub const USER_MESSAGE: &str = "User message";

pub fn jump(text: &str) -> String {
    format!("Jump to message: {text}")
}
