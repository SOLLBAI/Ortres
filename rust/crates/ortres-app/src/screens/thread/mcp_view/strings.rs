//! Text of `McpAppFrame.tsx`, `HtmlRenderFrame.tsx` and `McpSignInAction.tsx`.

pub const OPEN_FULL_SCREEN: &str = "Open full screen";
pub const PAGE_UNAVAILABLE: &str = "Page unavailable. Reconnect to the environment and try again.";
pub const SIGN_IN: &str = "Sign in";
pub const SIGNED_IN: &str = "Signed in";
pub const TURN_OFF: &str = "Turn off";
pub const TURNED_OFF: &str = "Turned off";
pub const SIGN_IN_WORDS: &str = "Approve access in your browser. It then opens a page that may not load: copy that page's address and paste it here.";
pub const STARTING: &str = "Starting the sign-in…";
pub const OPEN_PAGE: &str = "Open sign-in page";
pub const COPY_LINK: &str = "Copy link";
pub const ADDRESS: &str = "Address of the page your browser opened";
pub const CANCEL: &str = "Cancel";
pub const TRY_AGAIN: &str = "Try again";
pub const FINISH: &str = "Finish sign-in";

pub fn unable_to_load_app(server: &str) -> String {
    format!("Unable to load the {server} app")
}

pub fn sign_in_to(server: &str) -> String {
    format!("Sign in to {server}")
}
