//! Text of the browser tab, as in `PreviewView.tsx` and `ServerBrowserSurface.tsx`.

pub const CONNECTING: &str = "Connecting...";
pub const READ_ONLY: &str = "Read-only";
pub const YOU_HAVE_CONTROL: &str = "You have control";
pub const AGENT_HAS_CONTROL: &str = "Agent has control";
pub const ANOTHER_HAS_CONTROL: &str = "Another viewer has control";
pub const WATCHING: &str = "Watching";
pub const TAKE_CONTROL: &str = "Take control";
pub const RELEASE_CONTROL: &str = "Release control";

pub const BACK: &str = "Back";
pub const FORWARD: &str = "Forward";
pub const REFRESH: &str = "Refresh";
pub const STOP: &str = "Stop";
pub const ADDRESS: &str = "Search or enter URL";
pub const OPEN_EXTERNAL: &str = "Open in system browser";

pub const MENU: &str = "Preview menu";
pub const MORE: &str = "More";
pub const HARD_RELOAD: &str = "Hard reload";
pub const SHOW_TOOLBAR: &str = "Show device toolbar";
pub const HIDE_TOOLBAR: &str = "Hide device toolbar";
pub const APPEARANCE: &str = "Appearance";
pub const SYSTEM: &str = "System";
pub const LIGHT: &str = "Light";
pub const DARK: &str = "Dark";
pub const ZOOM: &str = "Zoom";
pub const ZOOM_OUT: &str = "Zoom out";
pub const ZOOM_IN: &str = "Zoom in";
pub const RESET_ZOOM: &str = "Reset zoom";
pub const PROFILE: &str = "Profile: {name}";
pub const DEFAULT_PROFILE: &str = "Default";
pub const INCOGNITO_PROFILE: &str = "Incognito";
pub const REMOVED_PROFILE: &str = "Removed profile";
pub const CLEAR_COOKIES: &str = "Clear cookies";
pub const CLEAR_CACHE: &str = "Clear cache";

pub const DIMENSIONS: &str = "Dimensions";
pub const RESPONSIVE: &str = "Responsive";
pub const DEVICE_PRESET: &str = "Browser device preset";
pub const WIDTH: &str = "Viewport width";
pub const HEIGHT: &str = "Viewport height";
pub const ROTATE: &str = "Rotate viewport";
pub const CLOSE_TOOLBAR: &str = "Close device toolbar";

pub const EMPTY_TITLE: &str = "No preview yet";
pub const EMPTY_TEXT: &str = "Type a URL above, or run a dev script. Local servers this thread starts will show up here automatically.";
pub const LOCAL_SERVERS: &str = "Local servers";
pub const JUST_NOW: &str = "just now";
pub const RECENTLY_USED: &str = "Recently used";
pub const REMOVE_RECENT: &str = "Remove {url} from history";
pub const LISTENING: &str = "Listening";
pub const SELECT_SERVER: &str = "Select a live local server to open it in this browser tab.";

pub const UNREACHABLE: &str = "This site can’t be reached";
pub const UNREACHABLE_HOST: &str = "{host}: {reason}.";
pub const TRY: &str = "Try:";
pub const CHECK_CONNECTION: &str = "Checking your connection";
pub const CHECK_SERVER: &str = "Confirming the dev server is running";
pub const CHECK_PROXY: &str = "Checking the proxy and the firewall";
pub const DETAILS: &str = "Details";
pub const HIDE_DETAILS: &str = "Hide details";
pub const RELOAD: &str = "Reload";
pub const NETWORK_ERROR: &str = "Network error";
pub const NOT_SHOWN: &str = "This file can’t be shown here";
pub const NOT_SHOWN_TEXT: &str = "{fileName} from {host} was downloaded instead.";
pub const OPEN_IN_BROWSER: &str = "Open in browser";
pub const DOWNLOAD: &str = "Download";

pub const PAGE: &str = "Browser page";
pub const NOT_DRAWING: &str = "The server's browser loaded this page but is not drawing it. Try reloading, or open the page in a browser on this computer.";
pub const ASKS_FILE: &str = "The page asks for a file.";
pub const ASKS_FILES: &str = "The page asks for files.";
pub const CHOOSE_FILE: &str = "Choose file";
pub const CHOOSE_FILES: &str = "Choose files";
pub const CANCEL: &str = "Cancel";
pub const UPLOAD_FAILED: &str = "Could not send the files to the page";
pub const DIALOG: &str = "Browser dialog";
pub const DIALOG_RESPONSE: &str = "Dialog response";
pub const DISMISS: &str = "Dismiss";
pub const ACCEPT: &str = "Accept";
pub const RESPOND: &str = "Take control to respond.";
pub const HOST_SANDBOX: &str = "This server's host blocks the sandbox its browser runs in. Run this once on the host, then try again:";
pub const HOST_LIBRARIES: &str = "This server's host is missing libraries its browser needs. Run this once on the host, then try again:";
pub const TRY_AGAIN: &str = "Try again";
pub const REFUSED: &str = "Browser connection was refused.";
pub const RECONNECT: &str = "Reconnect";
pub const DOWNLOADED: &str = "Downloaded {fileName}";
pub const SAVE: &str = "Save";
pub const DOWNLOAD_FAILED: &str = "Could not download the file";

pub const DESKTOP_TAB: &str = "This tab is open in the Ortres desktop app.";
pub const UNAVAILABLE: &str = "Preview is only available in the Ortres desktop app.";
pub const NO_PERMISSION: &str =
    "Pair this client again with preview access to control browser previews.";
pub const NOT_CONNECTED: &str = "This environment is not connected.";

pub const BAD_ADDRESS_TITLE: &str = "Could not open this address";
pub const BAD_ADDRESS: &str = "Enter an http or https URL.";
pub const OPEN_FAILED: &str = "Unable to open browser";
pub const CHANGE_FAILED: &str = "Unable to change the browser tab";
