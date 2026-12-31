//! The words of the related threads and automations, as the web app has them.

pub const RELATED_THREADS: &str = "Related threads";
pub const LINEAGE: &str = "Lineage";
pub const LINEAGE_RUNNING: &str = "Lineage · {count} running";
pub const SIDE_CHATS: &str = "Side chats";
pub const SIDE_CHATS_RUNNING: &str = "Side chats · {count} running";
pub const PREVIOUS: &str = "Previous agents";
pub const FAILED_COUNT: &str = "{count} failed";
pub const SHOW_MORE: &str = "Show {count} more";
pub const SUBAGENT: &str = "Subagent";

pub const OPEN_SIDE_CHAT: &str = "Open side chat";
pub const OPEN_TRANSFER: &str = "Open context transfer in this chat";
pub const OPEN_SUBAGENT: &str = "Open subagent";
pub const OPEN_PARENT_AGENT: &str = "Open parent agent in this chat";
pub const OPEN_FORK: &str = "Open fork in this chat";
pub const OPEN_PARENT: &str = "Open parent thread in this chat";
pub const ON_ENVIRONMENT: &str = "on {label}";
pub const DELEGATED_FROM: &str = "Delegated from {label}. Connect to it to open the parent thread.";
pub const DELEGATED: &str =
    "Delegated from a linked environment. Connect to it to open the parent thread.";

pub const MERGE_BACK: &str = "Merge back to {title}";
pub const MERGE_BACK_SOURCE: &str = "Merge back to source conversation";
pub const MERGE_NEEDS_RUN: &str = "Complete a run in this fork before merging it back";
pub const MERGE_INTO: &str = "Merge this conversation back into {title}";
pub const MERGE_INTO_SOURCE: &str = "Merge this conversation back into its source";
pub const MERGE_FAILED: &str = "Could not merge back";
pub const STOP_SUBAGENT: &str = "Stop subagent";
pub const STOP_NAMED: &str = "Stop subagent {title}";
pub const STOP_FAILED: &str = "Could not stop subagent";
pub const MORE_ACTIONS: &str = "More thread actions";
pub const DISCONNECT: &str = "Disconnect agent session";

pub const SUBAGENT_WORK: &str = "Subagent work";
pub const READ_ONLY: &str = "Read only. These subagents cannot take messages.";
pub const LOADING: &str = "Loading…";
pub const NO_CHILDREN: &str = "The provider has no record of which subagents this call started.";
pub const EARLIER_STEPS: &str = "Earlier steps are not shown.";
pub const NO_TRANSCRIPT: &str = "No transcript yet.";
pub const REFRESH: &str = "Refresh";

pub const AUTOMATIONS: &str = "Automations";
pub const MANAGE: &str = "Manage scheduled tasks";
pub const EDIT: &str = "Edit {title}";
pub const EDIT_AUTOMATION: &str = "Edit automation";
pub const RUN: &str = "Run {title} now";
pub const RUN_NOW: &str = "Run now";
pub const PAUSE: &str = "Pause {title}";
pub const RESUME: &str = "Resume {title}";
pub const NEXT: &str = "next {time}";
pub const PAUSED: &str = "paused";
pub const UPDATE_FAILED: &str = "Could not update automation";
pub const RUN_FAILED: &str = "Could not run automation";
pub const LOAD_FAILED: &str = "Could not load automations: {error}";
pub const UNDER_A_MINUTE: &str = "in under a minute";
pub const IN_MINUTES: &str = "in {count}m";
pub const IN_HOURS: &str = "in {count}h";
pub const IN_DAYS: &str = "in {count}d";
