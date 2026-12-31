//! Settings → Browser copy, verbatim from the web Browser settings panel and import wizard.

pub const NOT_SAVED: &str = "Could not save the setting";
pub const AGENT_ACCESS: &str = "Agent access";
pub const BROWSING: &str = "Browsing";
pub const RECORDINGS: &str = "Recordings";
pub const DESKTOP_ONLY: &str = "Only available in the desktop app.";
pub const AGENT_BROWSER_ACCESS: &str = "Agent browser access";
pub const AGENT_BROWSER_ACCESS_DESCRIPTION: &str =
    "Allow agents to use the shared browser. Projects can override it.";
pub const RESET_AGENT_BROWSER_ACCESS: &str = "Reset default browser access to default";
pub const AUTO_SHOW_FLOATING_PREVIEW: &str = "Auto-show floating preview";
pub const RESET_AUTO_SHOW_FLOATING_PREVIEW: &str = "Reset auto-show floating preview to default";
pub const SLEEP_HIDDEN_TABS: &str = "Sleep hidden tabs";
pub const RESET_SLEEPING_TABS: &str = "Reset sleeping tabs to default";
pub const DEFAULT: &str = "Default";
pub const INCOGNITO: &str = "Incognito";
pub const BROWSER_PROFILES: &str = "Browser profiles";
pub const PROFILES_DESCRIPTION: &str =
    "Profiles separate cookies and logins. Incognito data is cleared when the app closes.";
pub const SET_AS_DEFAULT: &str = "Set as default";
pub const OPEN_LINKS_IN: &str = "Open links in";
pub const LINKS_DESCRIPTION: &str = "Where links in the chat and terminal open. Hold ⌘ or Ctrl while clicking a link to open it in your default browser either way.";
pub const RESET_LINK_TARGET: &str = "Reset link target to default";
pub const YOUR_BROWSER: &str = "Your default browser";
pub const ORTRES: &str = "Ortres";
pub const PREVIEW_DESCRIPTION: &str = "Show the floating preview when an agent opens a browser or device unless the agent says otherwise.";
pub const SLEEP_DESCRIPTION: &str = "Hidden browser tabs stop their page to save memory and reload it when shown again. Tabs playing audio, recording or being driven stay awake.";
pub const NEVER: &str = "Never";
pub const AFTER_5: &str = "After 5 minutes";
pub const AFTER_10: &str = "After 10 minutes";
pub const AFTER_30: &str = "After 30 minutes";
pub const AFTER_60: &str = "After 1 hour";
pub const SEARCH_ENGINE: &str = "Search engine";
pub const SEARCH_DESCRIPTION: &str =
    "What the address bar searches when you type something that isn't a URL.";
pub const RESET_SEARCH_ENGINE: &str = "Reset search engine to default";
pub const CUSTOM: &str = "Custom";
pub const CUSTOM_URL: &str = "Custom search URL";
pub const CUSTOM_URL_DESCRIPTION: &str = "Use %s where the search terms go.";
pub const CUSTOM_URL_INVALID: &str =
    "Enter an http or https URL containing %s. Searches use DuckDuckGo until then.";
pub const CUSTOM_URL_EXAMPLE: &str = "https://example.com/search?q=%s";
pub const ADVANCED: &str = "Advanced";
pub const DEFAULT_VIEWPORT: &str = "Default browser viewport";
pub const VIEWPORT_DESCRIPTION: &str =
    "Tab size for you and agents. Fill fits the panel; other sizes show the device toolbar.";
pub const RESET_VIEWPORT: &str = "Reset default browser viewport to default";
pub const FILL_PANEL: &str = "Fill panel";
pub const RESPONSIVE: &str = "Responsive";
pub const VIEWPORT_WIDTH: &str = "Default viewport width";
pub const VIEWPORT_HEIGHT: &str = "Default viewport height";
pub const ROTATE_LANDSCAPE: &str = "Rotate to landscape";
pub const ROTATE_PORTRAIT: &str = "Rotate to portrait";
pub const DEFAULT_ZOOM: &str = "Default browser zoom";
pub const ZOOM_DESCRIPTION: &str = "Page zoom applied to new browser tabs.";
pub const RESET_ZOOM: &str = "Reset default browser zoom to default";
pub const DEFAULT_APPEARANCE: &str = "Default browser appearance";
pub const APPEARANCE_DESCRIPTION: &str =
    "The color scheme pages are told to prefer. System follows your OS setting.";
pub const RESET_APPEARANCE: &str = "Reset default browser appearance to default";
pub const SYSTEM: &str = "System";
pub const LIGHT: &str = "Light";
pub const DARK: &str = "Dark";
pub const FRAME_RATE: &str = "Browser recording frame rate";
pub const FRAME_RATE_DESCRIPTION: &str =
    "Maximum recording rate. 30 fps saves CPU and storage; 60 fps is smoother.";
pub const RESET_FRAME_RATE: &str = "Reset browser recording frame rate to default";
pub const KEY_PRESSES: &str = "Show key presses in recordings";
pub const KEY_PRESSES_DESCRIPTION: &str =
    "Show pressed keys and shortcuts in new recordings. Password fields are excluded.";
pub const MOUSE_PRESSES: &str = "Show mouse presses in recordings";
pub const MOUSE_PRESSES_DESCRIPTION: &str =
    "Highlight mouse presses and held buttons in new recordings.";
pub const LOADING: &str = "Loading…";
pub const ERROR: &str = "An error occurred.";
pub const DISCONNECTED: &str = "Disconnected";
pub const NEW_PROFILE: &str = "New profile";
pub const ADD_PROFILE: &str = "Add profile";
pub const PROFILE_LIMIT: &str = "You’ve reached the profile limit";
pub const CLEAR_PROFILE: &str = "Clear cookies and cache";
pub const REMOVE_WITH_DATA: &str = "Remove profile and data";
pub const CLEAR_DESCRIPTION: &str =
    "You are signed out of its sites. Server browser tabs open in this profile close now.";
pub const REMOVE_DESCRIPTION: &str = "Its cookies and logins are deleted. Desktop tabs already open in this profile stay open until you close them; server browser tabs close now.";
pub const DELETE_FAILED: &str = "Profile data could not be deleted. Try again.";
pub const CONNECT_TO_REMOVE: &str =
    "Connect to an environment to remove this profile and its data.";
pub const CANCEL: &str = "Cancel";
pub const REMOVE_PROFILE: &str = "Remove profile";
pub const REMOVING: &str = "Removing…";
pub const CLEAR_DATA: &str = "Clear data";
