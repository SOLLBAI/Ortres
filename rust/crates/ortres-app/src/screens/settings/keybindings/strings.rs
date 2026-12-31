//! Copy for Settings → Keybindings, copied verbatim from the web app.

pub const KEYBINDINGS: &str = "Keybindings";
pub const SEARCH_KEYBINDINGS: &str = "Search keybindings";
pub const COMMAND: &str = "Command";
pub const SEARCH: &str = "Search";
pub const NO_RESULTS: &str = "No results found.";
pub const WHEN: &str = "When";
pub const UNASSIGNED: &str = "Unassigned";
pub const PRESS_SHORTCUT: &str = "Press shortcut";
pub const ALWAYS: &str = "Always";
pub const SAVE: &str = "Save";
pub const SAVING: &str = "Saving";
pub const CANCEL: &str = "Cancel";
pub const REMOVE: &str = "Remove";
pub const RESET_TO_DEFAULT: &str = "Reset to default";
pub const ADD_KEYBINDING: &str = "Add keybinding";
pub const NEW_KEYBINDING: &str = "New keybinding";
pub const UNASSIGN: &str = "Unassign";
pub const CUSTOM: &str = "Custom";
pub const PROJECT: &str = "Project";
pub const NO_MATCHING: &str = "No keybindings match your search.";
pub const NO_SHORTCUT: &str = "No keyboard shortcut assigned. Click Unassigned to set one.";
pub const MATCHING_WINS: &str =
    "The most recent matching binding wins when both conditions can apply.";
pub const READ_ONLY: &str = "This connection can view keybindings but cannot change them.";
pub const UNABLE_TO_SAVE: &str = "Unable to save keybinding";
pub const UNABLE_TO_REMOVE: &str = "Unable to remove keybinding";
pub const OPEN_FILE: &str = "Open keybindings.json";
pub const UNABLE_TO_OPEN: &str = "Unable to open keybindings file";
pub const NOT_OPENED: &str = "The keybindings file was not opened.";
pub const INVALID_WHEN: &str = "Use variables with !, &&, ||, and parentheses.";
pub const WHEN_EXPRESSION: &str = "When expression";
pub const UNKNOWN_CONDITION: &str = "Unknown condition: {condition}";
pub const UNKNOWN_CONDITIONS: &str = "Unknown conditions: {conditions}";
pub const UNKNOWN_DETAIL: &str = "Ortres does not recognize this condition yet. It can still be saved, but it may not match unless the runtime provides it.";
pub const CONFLICTS_WITH: &str = "Conflicts with {commands}.";
pub const CONFLICTS_MORE: &str = "Conflicts with {commands}, and more.";
pub const NAVIGATION: &str = "Navigation";
pub const THREADS: &str = "Threads";
pub const COMPOSER: &str = "Composer";
pub const TERMINAL: &str = "Terminal";
pub const PREVIEW_DIFF: &str = "Preview & diff";
pub const APPEARANCE: &str = "Appearance";
pub const PROJECT_SCRIPTS: &str = "Project scripts";
pub const OTHER: &str = "Other";
pub const CONFLICTS_ONE: &str = "Conflicts with {command}.";
pub const ACTIONS_FOR: &str = "Actions for {command}";
pub const EDIT_SHORTCUT_FOR: &str = "Edit shortcut for {command}: {shortcut}";
pub const EDIT_WHEN_FOR: &str = "Edit when clause for {command}";
pub const RUN_SCRIPT: &str = "Run Script: {name}";

/// Commands whose name is not their id in words (`COMMAND_LABELS`).
pub const COMMAND_LABELS: &[(&str, &str)] = &[
    ("workspace.focusNext", "Focus Next Workspace Area"),
    ("workspace.focusPrevious", "Focus Previous Workspace Area"),
    (
        "composer.sendAlternate",
        "Composer: Opposite Queue or Steer Action",
    ),
    ("composer.sendBackground", "Composer: Start in Background"),
    (
        "composer.sendAndNewThread",
        "Composer: Send and Start New Thread",
    ),
    ("composer.dictation", "Composer: Start or Finish Dictation"),
    (
        "thread.steerQueuedMessage",
        "Queue: Send First Queued Message",
    ),
    (
        "thread.editQueuedMessage",
        "Queue: Edit Last Queued Message",
    ),
    ("thread.copyReference", "Pull Request: Copy Link or Thread"),
    ("usage.period.day", "Usage: Period: Past 24h"),
    ("usage.period.week", "Usage: Period: 7 days"),
    ("usage.period.month", "Usage: Period: 30 days"),
    ("usage.period.quarter", "Usage: Period: 90 days"),
    ("view.reopenClosed", "Reopen Closed Tab"),
    ("preview.focusUrl", "Preview: Focus URL"),
    ("preview.find", "Preview: Find on Page"),
];
