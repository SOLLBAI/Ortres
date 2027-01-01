//! The words of the Agents page, as the web app has them.

pub const MY_AGENTS: &str = "My Agents";
pub const MY_AGENTS_DETAIL: &str = "Teams and specialists in this workspace";
pub const SEARCH_AGENTS: &str = "Search agents";
pub const NEW_AGENT: &str = "New agent";
pub const NEW_TEAM: &str = "New agent team";
pub const ALL: &str = "All";
pub const UNREAD: &str = "Unread";
pub const NEEDS_YOU: &str = "Needs you";
pub const NEEDS_YOU_COUNT: &str = "Needs you ({count})";
pub const START_WITH_TEAM: &str = "Start with a team";
pub const START_WITH_TEAM_DETAIL: &str = "A team is a few AI agents with one manager. You message the team; the manager splits the work and asks you when it needs a decision.";
pub const CREATE_TEAM: &str = "Create a team";
pub const CREATE_ONE_AGENT: &str = "Create one agent";
pub const NO_MATCH: &str = "No agents match";
pub const PINNED: &str = "Pinned";
pub const WAITING_FOR_YOU: &str = "Waiting for you";
pub const STUCK: &str = "Stuck";
pub const RESIZE_LIST: &str = "Resize the list of agents";
pub const RESIZE_PANEL: &str = "Resize right panel";
pub const RECENTLY_DELETED: &str = "Recently deleted";
pub const AWAITING_DELETION: &str = "Awaiting permanent deletion";
pub const DELETES_IN: &str = "Deletes in {time}";
pub const UNDO: &str = "Undo";
pub const RESTORED_AS: &str = "Restored as \"{name}\" because the name is in use.";
pub const RENAME: &str = "Rename";
pub const SHOW_SESSIONS_OF: &str = "Show {name}'s sessions";
pub const HIDE_SESSIONS_OF: &str = "Hide {name}'s sessions";

pub const OPEN_TEAM_CHAT: &str = "Open team chat";
pub const OPEN_CHAT: &str = "Open chat";
pub const TEAM_OVERVIEW: &str = "Team overview";
pub const EDIT_TEAM: &str = "Edit team";
pub const EDIT_AGENT: &str = "Edit agent";
pub const PIN: &str = "Pin to top";
pub const UNPIN: &str = "Unpin";
pub const SHOW_SESSIONS: &str = "Show sessions";
pub const HIDE_SESSIONS: &str = "Hide sessions";
pub const DELETE_AGENT: &str = "Delete agent";
pub const DELETE_TEAM: &str = "Delete team";

pub const VIEW_SESSION: &str = "View session";
pub const REMOVE_FROM_TEAM: &str = "Kick from team";
pub const NO_SESSION_YET: &str = "No session yet";
pub const VIEW_SESSION_OF: &str = "View {name}'s session";
pub const HAS_NO_SESSION: &str = "{name} has no session yet";
pub const SESSION_ACTIONS: &str = "Actions for {name}'s session";
pub const WORKING: &str = "Working";
pub const PAUSED: &str = "Paused";
pub const IDLE: &str = "Idle";
pub const NEW_SESSION: &str = "New session";
pub const SHOW_MORE: &str = "Show {count} more";
pub const SHOW_LESS: &str = "Show less";
pub const TEAM_LEADER: &str = "Team Leader";
pub const MANAGER: &str = "Manager";

pub const STATUS_PLANNING: &str = "Planning";
pub const STATUS_WAITING: &str = "Waiting";
pub const STATUS_DONE: &str = "Done";

pub const CREATE_YOUR_AGENT: &str = "Create your agent";
pub const LANDING_HAS_ITEMS: &str =
    "No conversation is selected. Create a new agent, or pick one from My Agents.";
pub const LANDING_EMPTY: &str =
    "Start with one agent. You can add teammates or a whole team later.";
pub const BROWSE_TEMPLATES: &str = "Browse templates";

pub const AGENT_WORKSPACE: &str = "Agent workspace";
pub const ADD_A_PROJECT: &str = "Add a project to start designing your AI team.";
pub const NOT_CONNECTED: &str = "Not connected";
pub const NOT_CONNECTED_DETAIL: &str = "This environment is not connected.";
pub const LOADING: &str = "Loading agents";
pub const LOAD_FAILED: &str = "The team workspace could not be loaded.";
pub const TRY_AGAIN: &str = "Try again";
pub const UNREADABLE: &str = "This app cannot read the saved team workspace.";
pub const NO_PERMISSION: &str = "No permission";
pub const NO_PERMISSION_DETAIL: &str = "This session cannot read the team workspace.";

pub const READ_ONLY: &str = "Read-only";
pub const READ_ONLY_DETAIL: &str = "This session can view the workspace but cannot change it. Saving needs the orchestrate permission.";
pub const NOT_SAVED: &str = "Changes are not being saved.";
pub const RETRY_SAVING: &str = "Retry saving";
pub const WORKFLOW_UNDONE: &str = "Your workflow change was undone";
pub const DISMISS: &str = "Dismiss";

pub const FOLLOWS_WORKFLOW: &str = "{members} • follows a workflow";
pub const SHOW_WAITING: &str = "Show who is waiting for you";
pub const SHOW_FAILED: &str = "Show failed members";
pub const TEAM_PANEL: &str = "Team panel";
pub const AGENT_DETAILS: &str = "Agent Details";
pub const CLOSE_OVERVIEW: &str = "Close overview";
pub const MORE_ACTIONS: &str = "More actions";
pub const PAUSE: &str = "Pause";
pub const RESUME: &str = "Resume";
pub const DUPLICATE: &str = "Duplicate";
pub const DELETE: &str = "Delete";
pub const TEAM_CHAT: &str = "Team Chat";
pub const CHAT: &str = "Chat";
pub const WORKFLOW: &str = "Workflow";
pub const NO_EFFORT: &str = "No effort levels";
pub const TASKS: &str = "Tasks";

pub const DELETE_TITLE: &str = "Delete {name}?";
pub const DELETE_AGENT_DETAIL: &str = "You can undo this for 1 hour. After that its chats and work sessions are deleted for good, with their history in its provider.";
pub const KICK_TITLE: &str = "Kick {name} out of the team?";
pub const KICK_DETAIL: &str = "This deletes the agent, it does not only leave the team. Its tasks and workflow links go with it, and members after it in the workflow may be left without a path. You can undo this for 1 hour. After that its chats and work sessions are deleted for good, with their history in its provider.";
pub const CANNOT_KICK: &str = "{name} can't be removed now";
pub const CANNOT_KICK_DETAIL: &str =
    "The manager stays in its team, and members stay while the team is working.";
pub const DELETE_NOW: &str = "Delete now";
pub const DELETE_NOW_TITLE: &str = "Delete {name} for good?";
pub const DELETE_NOW_DETAIL: &str = "Its chats and work sessions are deleted now, with their history in its provider. This can't be undone.";
pub const DELETE_TEAM_DETAIL: &str = "This deletes the team with its agents, tasks and todos, messages and workflow links. You can undo this for 1 hour. After that the team is deleted permanently.";
pub const DELETE_TEAM_SESSIONS: &str = "Also delete the members' sessions (their chats and tool calls). Their git branches are kept; clean worktrees are removed when the undo hour ends.";
pub const CANCEL: &str = "Cancel";
pub const CONFIRM: &str = "Confirm";

pub fn with(template: &str, name: &str, value: &str) -> String {
    template.replace(&format!("{{{name}}}"), value)
}

/// `1 member`, `2 members`.
pub fn count(count: usize, one: &str) -> String {
    let end = if count == 1 { "" } else { "s" };
    format!("{count} {one}{end}")
}

pub const MIXED_ACCESS: &str = "Mixed access";
pub const ACCESS_IS: &str = "Access:";
pub const TEAM_ACCESS: &str = "Team access: {mode}";
pub const ACCESS_FOR_ALL: &str = "Access for every member of this team";
pub const ACCESS_LATER: &str = "A member that is working switches after its current turn.";
pub const FULL_ACCESS_FOR_ALL: &str =
    "All {count} members of this team can run commands and edit files without asking.";
pub const MANAGER_IS: &str = "Manager:";
pub const MANAGER_MODE: &str = "Manager mode";
pub const MANAGER_MODE_IS: &str = "Manager mode: {mode}";

pub const IS_ASKING: &str = "@{name} is asking you";
pub const ANSWER_FOR: &str = "Answer for {name}";
pub const TYPE_AN_ANSWER: &str = "Type an answer";
pub const SEND_ANSWER: &str = "Send answer";
pub const NEEDS_APPROVAL: &str = "@{name} needs your approval";
pub const DENY: &str = "Deny";
pub const ALLOW_FOR_SESSION: &str = "Allow for this session";
pub const ALLOW: &str = "Allow";
pub const DECISION_FAILED: &str = "Failed to submit approval decision.";
pub const ANSWER_FAILED: &str = "Failed to submit user input.";

pub const STOP_BEFORE_MOVE: &str = "Stop the team's running members before moving it.";
pub const STOP_ALL: &str = "Stop all";
