//! Copy for the Settings → General screen, copied verbatim from the web app. The `ortres-i18n`
//! build step embeds these source strings as catalog keys; no new wording is written here.

pub const GENERAL: &str = "General";
pub const NOTIFICATIONS: &str = "Notifications";
pub const THREAD_NOTIFICATIONS: &str = "Thread notifications";
pub const THREAD_NOTIFICATIONS_DESCRIPTION: &str = "System alerts when a thread finishes, fails, or needs input or approval. Applies to this device while Ortres is open.";
pub const IN_APP_NOTIFICATIONS: &str = "In-app notifications";
pub const IN_APP_NOTIFICATIONS_DESCRIPTION: &str = "Show a toast when another thread finishes, fails, or needs input or approval while this app has focus.";
pub const SIDEBAR: &str = "Sidebar";
pub const PROJECT_GROUPING: &str = "Project grouping";
pub const PROJECT_GROUPING_DESCRIPTION: &str = "Combine matching repositories across environments.";
pub const PROJECT_ORDER: &str = "Project order";
pub const PROJECT_ORDER_DESCRIPTION: &str =
    "Order of projects in the sidebar project picker and command palette.";
pub const WORKING_SECTION: &str = "Working section";
pub const WORKING_SECTION_DESCRIPTION: &str = "Fold working and monitoring threads into a Working section. They return to the top of the inbox when they need you. The boring sidebar in Labs has no Working section.";
pub const CONFIRMATIONS: &str = "Confirmations";
pub const KEEP_RUNNING: &str = "Keep running in the background";
pub const KEEP_RUNNING_DESCRIPTION: &str = "Closing the window keeps agents running and frees the window's memory. Reopen or quit Ortres from the tray icon.";
pub const KEEP_RUNNING_NO_TRAY: &str =
    "This desktop has no system tray, so closing the window quits Ortres.";
pub const UNPIN_CONFIRMATION: &str = "Unpin confirmation";
pub const UNPIN_CONFIRMATION_DESCRIPTION: &str =
    "Ask before unpinning a thread from the pinned section.";
pub const ARCHIVE_CONFIRMATION: &str = "Archive confirmation";
pub const ARCHIVE_CONFIRMATION_DESCRIPTION: &str =
    "Require a second click on the inline archive action before a thread is archived.";
pub const DELETE_CONFIRMATION: &str = "Delete confirmation";
pub const DELETE_CONFIRMATION_DESCRIPTION: &str =
    "Ask before deleting a thread and its chat history.";
pub const TERMINAL_CLOSE_CONFIRMATION: &str = "Terminal close confirmation";
pub const TERMINAL_CLOSE_CONFIRMATION_DESCRIPTION: &str =
    "Ask before closing terminals and stopping their running processes.";
pub const QUIT_SHORTCUT_BEHAVIOR: &str = "Quit shortcut behavior";
pub const QUIT_SHORTCUT_BEHAVIOR_DESCRIPTION: &str = "Hold mode also quits on two quick presses.";
pub const DISPLAY: &str = "Display";
pub const LANGUAGE: &str = "Language";
pub const LANGUAGE_DESCRIPTION: &str = "System default follows your browser or OS language.";
pub const TIME_FORMAT: &str = "Time format";
pub const TIME_FORMAT_DESCRIPTION: &str =
    "System default follows your browser or OS clock preference.";
pub const SYSTEM_DEFAULT: &str = "System default";
pub const OFF: &str = "Off";
pub const NOTIFICATIONS_ONLY: &str = "Notifications only";
pub const SOUND_ONLY: &str = "Sound only";
pub const NOTIFICATIONS_WITH_SOUND: &str = "Notifications with sound";
pub const LAST_USER_MESSAGE: &str = "Last user message";
pub const CREATED_AT: &str = "Created at";
pub const MANUAL: &str = "Manual";
pub const DIRECT: &str = "Direct";
pub const HOLD: &str = "Hold";
pub const DOUBLE_PRESS: &str = "Double press";
pub const HOUR_12: &str = "12-hour";
pub const HOUR_24: &str = "24-hour";
pub const RESET_PROJECT_GROUPING: &str = "Reset project grouping to default";
pub const RESET_PROJECT_ORDER: &str = "Reset project order to default";
pub const RESET_WORKING_SECTION: &str = "Reset working section to default";
pub const RESET_UNPIN: &str = "Reset unpin confirmation to default";
pub const RESET_ARCHIVE: &str = "Reset archive confirmation to default";
pub const RESET_DELETE: &str = "Reset delete confirmation to default";
pub const RESET_TERMINAL: &str = "Reset terminal close confirmation to default";
pub const RESET_QUIT: &str = "Reset quit shortcut behavior to default";
