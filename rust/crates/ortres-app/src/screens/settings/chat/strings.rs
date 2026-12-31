//! The words of `SettingsPanels.tsx`, `ProjectDefaultsSettings.tsx`,
//! `SnoozePresetsSettings.tsx` and `threadSettled.ts`.

pub const RESET_RICH_TEXT: &str = "Reset rich text composer to default";
pub const RICH_TEXT: &str = "Rich text composer";
pub const RICH_TEXT_DESC: &str = "Show formatted Markdown as you type.";
pub const RESET_SEND_SHORTCUT: &str = "Reset send shortcut to default";
pub const SEND_SHORTCUT_DESC: &str = "Choose when Enter sends a prompt or inserts a new line";
pub const SEND_SHORTCUT: &str = "Send shortcut";
pub const RESET_SKILLS_SLASH: &str = "Reset skills in slash menu to default";
pub const SKILLS_SLASH_DESC: &str =
    "Also include skills in the / command menu. Skills always appear when you type $.";
pub const SKILLS_SLASH: &str = "Show skills in slash menu";
pub const RESET_FOLLOW_UP: &str = "Reset follow-up behavior to default";
pub const FOLLOW_UP: &str = "Follow-up behavior";
pub const RESET_SIDE_THREADS: &str = "Reset where subagents and side chats open to default";
pub const SIDE_THREADS_OPEN: &str = "Open subagents and side chats in";
pub const RESET_TOOL_CALLS: &str = "Reset tool calls in chat to default";
pub const TOOL_CALLS: &str = "Tool calls in chat";
pub const TOOL_CALLS_DESC: &str = "Hide the commands, edits, and searches agents run. Hide successful keeps failures. Zen shows only final answers. Approvals, questions, and errors always show.";
pub const RESET_SR_ANNOUNCEMENTS: &str = "Reset screen reader announcements to default";
pub const SR_ANNOUNCEMENTS: &str = "Screen reader announcements";
pub const SR_ANNOUNCEMENTS_DESC: &str = "What a screen reader hears from the open thread: a turn starting, needing you, and ending. Status and messages adds what the agent writes before its last message. Everything adds each step.";
pub const RESET_SR_TITLE: &str = "Reset screen reader window title to default";
pub const SR_TITLE: &str = "Screen reader window title";
pub const SR_TITLE_DESC: &str = "Start the window title with the thread's status, like Needs approval, and its name, so screen readers read them first when you switch apps. Taskbars, shared screens, and time trackers see it too.";
pub const SECTION_COMPOSER: &str = "Composer";
pub const SECTION_FOLLOW_UPS: &str = "Follow-ups";
pub const SECTION_SIDE_THREADS: &str = "Subagents and side chats";
pub const SECTION_ACTIVITY: &str = "Activity";
pub const SECTION_SCREEN_READER: &str = "Screen reader";
pub const SECTION_NEW_PROJECTS: &str = "New projects";
pub const SECTION_SNOOZE: &str = "Snooze";
pub const SECTION_USAGE_LIMITS: &str = "Usage limits";
pub const SECTION_AUTO_SETTLE: &str = "Auto-settle";
pub const SECTION_TEXT_GENERATION: &str = "Text generation";
pub const QUEUE: &str = "Queue";
pub const STEER: &str = "Steer";
pub const SIDE_PANEL: &str = "Side panel";
pub const MAIN_VIEW: &str = "Main view";
pub const SHOW_ALL: &str = "Show all";
pub const HIDE_SUCCESSFUL: &str = "Hide successful";
pub const HIDE_ALL: &str = "Hide all";
pub const ZEN: &str = "Zen";
pub const STATUS_ONLY: &str = "Status only";
pub const STATUS_AND_MESSAGES: &str = "Status and messages";
pub const EVERYTHING: &str = "Everything";
pub const FALLBACK_LOCAL: &str = "Local models only";
pub const FALLBACK_ANY: &str = "Any provider";
pub const FALLBACK_NONE: &str = "Don't fall back";
pub const STREAM_TURN: &str = "Wait for the full response";
pub const STREAM_PARAGRAPH: &str = "Show finished paragraphs";
pub const ADD_PROJECT_DIR_DESC: &str =
    "Leave empty to use \"~/\" when the Add Project browser opens.";
pub const RESET_ADD_PROJECT_DIR: &str = "Reset add project base directory to default";
pub const GHQ_DESC: &str = "Clones go to github.com/owner/repo under the folder above, like ghq.";
pub const RESET_GHQ: &str = "Reset clone into host folders to default";
pub const GHQ: &str = "Clone into host folders";
pub const USAGE_AUTO_RESUME_DESC: &str = "Automatically resume threads when their usage limits reset. You can cancel auto-resume in each thread.";
pub const RESUME_AFTER_LIMITS: &str = "Resume after usage limits";
pub const USAGE_SNOOZE_DESC: &str = "Snooze threads until their usage limits reset. Enable auto-resume to continue the agent after the reset.";
pub const SNOOZE_UNTIL_LIMITS: &str = "Snooze until limits reset";
pub const AUTO_SETTLE_MERGE_DESC: &str = "Settle a thread when its pull request merges. Closed pull requests still settle automatically.";
pub const RESET_AUTO_SETTLE_MERGE: &str = "Reset auto-settle on merge to default";
pub const AUTO_SETTLE_MERGED: &str = "Auto-settle merged threads";
pub const AUTO_SETTLE_INACTIVE_DESC: &str =
    "Sidebar threads with no activity for this long settle automatically.";
pub const RESET_AUTO_SETTLE: &str = "Reset auto-settle to default";
pub const AUTO_SETTLE_INACTIVE: &str = "Auto-settle inactive threads";
pub const AUTO_SETTLE_DAYS_DESC: &str = "Any new activity un-settles a thread automatically.";
pub const KEEP_PR: &str = "Keep threads with a PR";
pub const KEEP_PR_DESC: &str =
    "Inactivity does not settle threads with a pull request. Merge and close still do.";
pub const RESET_TEXT_MODEL: &str = "Reset text generation model to default";
pub const TEXT_MODEL_AUTO_DESC: &str = "Automatic: a ready local model writes thread titles and other generated text until you pick a model here. Source control can override it.";
pub const TEXT_MODEL_DESC: &str = "For thread titles and other generated text. Source control has its own setting. Text generators from Providers also appear here.";
pub const RESET_FALLBACK: &str = "Reset text generation fallback";
pub const FALLBACK_DESC: &str = "Where background writing goes when its model cannot run. Local models only never sends it to a cloud provider you did not choose.";
pub const RESET_STREAMING: &str = "Reset response streaming to default";
pub const RESPONSE_STREAMING: &str = "Response streaming";
pub const SNOOZE_DESC: &str =
    "Choices in every snooze menu, listed soonest first. Weekdays mean the next one after today.";
pub const RESET_SNOOZE: &str = "Reset snooze options to default";
pub const PASSED_TODAY: &str = "Passed for today";
pub const SAME_TIME: &str = "Same time as an option above";
pub const ADD_OPTION: &str = "Add option";
pub const UP_TO_OPTIONS: &str = "Up to 8 options";
pub const WHEN: &str = "When";
pub const AT: &str = "at";
pub const TIME: &str = "Time";
pub const DECREASE: &str = "Decrease";
pub const AMOUNT: &str = "Amount";
pub const INCREASE: &str = "Increase";
pub const UNIT: &str = "Unit";
pub const IN: &str = "In";
pub const THIS_MORNING: &str = "This morning";
pub const THIS_AFTERNOON: &str = "This afternoon";
pub const THIS_EVENING: &str = "This evening";
pub const NEXT_WEEK: &str = "Next week";
pub const STARTS_IN: &str = "Add project starts in";
pub const SECTION_NEW_THREADS: &str = "New threads";
pub const ENVIRONMENT: &str = "Environment";
pub const ENVIRONMENT_DESC: &str =
    "Default environment for new threads. Automatic uses your last used or primary environment.";
pub const DEFAULT_ENVIRONMENT: &str = "Default thread environment";
pub const RESET_ENVIRONMENT: &str = "Reset default environment to automatic";
pub const AUTOMATIC: &str = "Automatic";
pub const UNAVAILABLE: &str = "Unavailable";
pub const MODEL: &str = "Model";
pub const MODEL_AUTOMATIC_DESC: &str =
    "Default model for new threads, selected automatically. Projects can override it.";
pub const MODEL_DESC: &str = "Default model for new threads. Projects can override it.";
pub const RESET_MODEL: &str = "Reset default model to default";
pub const NO_PROVIDERS: &str = "No providers available";
pub const NONE: &str = "None";
pub const FALLBACK_MODEL: &str = "Fallback model";
pub const FALLBACK_MODEL_DESC: &str =
    "Used for new threads when the default model's provider is out of usage.";
pub const RESET_FALLBACK_MODEL: &str = "Reset fallback model to default";
pub const PERMISSIONS: &str = "Permissions";
pub const PERMISSIONS_DESC: &str =
    "Default permissions for new threads. Projects can override them.";
pub const RESET_PERMISSIONS: &str = "Reset default permissions to default";
pub const WORKSPACE: &str = "Workspace";
pub const WORKSPACE_DESC: &str =
    "Where new threads start. Projects and their t3.json can override it.";
pub const RESET_WORKSPACE: &str = "Reset default workspace to default";
pub const DEFAULT_WORKSPACE: &str = "Default workspace";
pub const CURRENT_CHECKOUT: &str = "Current checkout";
pub const NEW_WORKTREE: &str = "New worktree";
pub const NOT_SAVED: &str = "Could not save the settings";
pub const SNOOZE_OPTIONS: &str = "Snooze options";
pub const AUTO_SETTLE_DAYS: &str = "Days of inactivity before auto-settle";
pub const TEXT_MODEL: &str = "Text generation model";
pub const TEXT_FALLBACK: &str = "Text generation fallback";
pub const TITLE_INSTRUCTIONS: &str = "Thread title instructions";
pub const TITLE_INSTRUCTIONS_DESC: &str =
    "Appended to the prompt for new and regenerated thread titles.";
pub const TITLE_EXAMPLE: &str = "Keep titles to a few words. Lead with the main subject.";
pub const RESET_TITLE_INSTRUCTIONS: &str = "Reset thread title instructions to default";
pub const STREAM_TURN_DESC: &str = "Text appears once the agent finishes its turn.";
pub const STREAM_PARAGRAPH_DESC: &str =
    "Each paragraph or code block appears as soon as it is complete.";
pub const DUPLICATE: &str = "Duplicate of an option above";
pub const ONLY_CUSTOM: &str = "Menus offer only Custom…";

/// `SnoozePresetDay` and the name of each.
pub const DAYS: [(&str, &str); 9] = [
    ("today", "Today"),
    ("tomorrow", "Tomorrow"),
    ("monday", "Monday"),
    ("tuesday", "Tuesday"),
    ("wednesday", "Wednesday"),
    ("thursday", "Thursday"),
    ("friday", "Friday"),
    ("saturday", "Saturday"),
    ("sunday", "Sunday"),
];

/// `runtimeModeConfig`
pub const PERMISSION_MODES: [(&str, &str); 4] = [
    ("approval-required", "Supervised"),
    ("auto-accept-edits", "Auto-accept edits"),
    ("auto", "Auto"),
    ("full-access", "Full access"),
];

pub fn modifier_enter_multiline(modifier: &str) -> String {
    format!("{modifier} + Enter for multiline prompts")
}

pub fn modifier_enter_always(modifier: &str) -> String {
    format!("{modifier} + Enter always")
}

pub fn remove_snooze_option(number: usize) -> String {
    format!("Remove snooze option {number}")
}

pub fn follow_up_desc(modifier: &str, send_shortcut: Option<&str>) -> String {
    let press = match send_shortcut {
        Some("mod-enter-multiline") => format!(
            "{modifier} + Enter for single-line prompts or {modifier} + Shift + Enter for multiline prompts"
        ),
        Some("mod-enter") => format!("{modifier} + Shift + Enter"),
        _ => format!("{modifier} + Enter"),
    };
    format!(
        "Queue follow-ups while the agent runs or steer the current run. Press {press} to do the opposite for one message."
    )
}

pub fn side_threads_desc(modifier: &str, opens_in_main: bool) -> String {
    let other = if opens_in_main {
        "side panel"
    } else {
        "main view"
    };
    format!(
        "Where a click opens a subagent, a side chat, or a thread on a linked environment. {modifier}-click or middle-click opens it in the {other} instead."
    )
}
