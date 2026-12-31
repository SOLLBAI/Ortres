//! The words of the team panel and of the sessions, as the web app has them.

pub const TEAM: &str = "Team";
pub const RULES: &str = "Rules";
pub const AGENT_DETAILS: &str = "Agent Details";
pub const BACK_TO_TEAM: &str = "Back to team";
pub const CLOSE_OVERVIEW: &str = "Close overview";
pub const TEAM_DELETED: &str = "This team was deleted. Undo to restore it.";
pub const CHANGE_AVATAR: &str = "Change team avatar";
pub const RENAME_TEAM: &str = "Rename team";
pub const ADD_AGENT: &str = "Add agent";
pub const WORKFLOW: &str = "Workflow";
pub const SETTINGS: &str = "Settings";

pub const MEMBERS: &str = "Members ({count})";
pub const SHOW_ALL: &str = "Show all members";
pub const NO_FAILED: &str = "No failed members.";
pub const YOU: &str = "You";
pub const PAUSED: &str = "Paused";
pub const ACTIONS_FOR: &str = "Actions for {name}";
pub const EDIT_AGENT: &str = "Edit agent";
pub const MAKE_MANAGER: &str = "Make manager";
pub const REMOVE_FROM_TEAM: &str = "Remove from team";
pub const RETRY: &str = "Retry";
pub const CHANGE_MODEL: &str = "Change model";
pub const IS_MANAGER: &str = "Assign the team leader or manager role to another member first.";
pub const TEAM_IS_WORKING: &str = "The team is working. Stop it before removing members.";
pub const REMOVE_TITLE: &str = "Remove {name} from the team?";
pub const REMOVE_DETAIL: &str = "{name} leaves this team but is not deleted; it becomes a standalone agent.\nIts workflow links (incoming and outgoing) are removed, and every branch after it in the workflow is removed too.\nAgents downstream may be left without a path back into the team workflow (orphaned).";

pub const RULES_COUNT: &str = "Rules ({count})";
pub const NO_RULES: &str = "Tell every member how you want the work done.";
pub const PERMISSIONS: &str = "Permissions";
pub const COMMANDS: &str = "Commands and files";
pub const COMMANDS_HINT: &str = "What members can do without asking";
pub const PLANS: &str = "Plans";
pub const PLANS_HINT: &str = "When the manager checks with you";
pub const DELETE_TEAM: &str = "Delete team";

pub const BACK_TO_MEMBERS: &str = "Back to members";
pub const CREATE_NEW: &str = "Create new agent";
pub const CANCEL: &str = "Cancel";
pub const ADD_AGENTS: &str = "Add {count} agents";

pub const SPECIALIST: &str = "Specialist agent";
pub const DETAILS_AND_SETTINGS: &str = "Details and settings";
pub const CURRENT_TASK: &str = "Current task";
pub const NO_TASK: &str = "No active task";
pub const COMPLETE: &str = "{count}% complete";
pub const RECENT_ACTIVITY: &str = "Recent activity";
pub const NO_ACTIVITY: &str = "No activity yet.";
pub const ADVANCED: &str = "Advanced";
pub const HARNESS: &str = "Harness";
pub const DELEGATION: &str = "Delegation";

pub const BACK_TO_CHAT: &str = "Back to team chat";
pub const SESSION_OF: &str = "{name}'s session";
pub const SESSIONS_OF: &str = "Sessions of {name}";
pub const CURRENT_SESSION: &str = "Current session";
pub const EARLIER_SESSION: &str = "Earlier session";
pub const EARLIER_ENDED: &str = "Earlier session of {name}, ended {time}.";
pub const READ_ONLY: &str = "Read-only";
pub const ONLY_WATCHED: &str = "Read-only. To give this member work, message the team chat.";
pub const STOP: &str = "Stop";
pub const FORCE_STOP: &str = "Force stop";
pub const STOP_NAME: &str = "Stop {name}";
pub const TEAM_CHAT: &str = "Team chat";
pub const BACKUP: &str = "Backup";
pub const BACKUP_DETAIL: &str = "Switched to a backup model ({backup}) after a stop; returns to {original} when this request finishes.";
pub const MODEL_LOCKED: &str = "Model can only be changed while this agent is idle.";
pub const NO_EFFORT: &str = "No effort levels";

pub const MAIN_CHAT: &str = "Main chat";
pub const NEW_SESSION: &str = "New session";
pub const PROFILE_UPDATED: &str = "Instructions updated. {name}'s next reply here follows them.";
pub const WHAT_TO_DO: &str = "What should {name} work on?";
pub const MESSAGE: &str = "Message {name}";
pub const CHANGE_PROJECT: &str = "Change project";
pub const SEND: &str = "Send";
pub const NOT_STARTED: &str = "Could not start the session";
