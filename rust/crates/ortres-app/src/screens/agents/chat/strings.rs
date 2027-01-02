//! The words of the chat with a team, as the web app has them.

pub const NO_MESSAGES: &str = "No messages yet";
pub const ASSIGN_WORK: &str =
    "Message the team to assign work. The manager hands it to its members.";
pub const ASSIGN_WITH_MENTION: &str =
    "Message the team to assign work. Mention an agent with @ to route it directly.";
pub const LOAD_EARLIER: &str = "Load earlier messages";
pub const TO_FIRST: &str = "Scroll to the first message";
pub const TO_LATEST: &str = "Scroll to the latest message";
pub const NEW_MESSAGE: &str = "1 new message";
pub const NEW_MESSAGES: &str = "{count} new messages";
pub const UNSEND: &str = "Unsend";
pub const WAITING_TO_SEND: &str = "Waiting to send · {time}";
pub const SENT_TO: &str = "to @{name} · {time}";
pub const TASK_ASSIGNED: &str = "Task assigned";
pub const ASSIGNMENTS: &str = "Assignments";
pub const NO_ASSIGNMENT_DESCRIPTION: &str = "No task description";
pub const OPEN_MEMBER: &str = "Open {name}";
pub const AGENT: &str = "Agent";
pub const SPEAKS_TO: &str = "→ @{name}";
pub const SPEAKS_TO_YOU: &str = "→ you";
pub const ASKS_YOU: &str = "Question for you";
pub const WRITE_AN_ANSWER: &str = "Write your own answer";
pub const ANSWER: &str = "Answer";
pub const DISMISS: &str = "Dismiss";
pub const YOU_ANSWERED: &str = "You answered: {answer}";
pub const YOU_DISMISSED: &str = "You dismissed this question.";
pub const WORKFLOW_APPLIED: &str = "Applied to the team workflow";
pub const APPLY_WORKFLOW: &str = "Apply workflow";
pub const REMOVED: &str = "Removed";
pub const UNDONE: &str = "Undone";
pub const EDIT: &str = "Edit";
pub const UNDO: &str = "Undo";

pub const IN_QUEUE: &str = "{count} waiting in the queue";
pub const OPEN: &str = "Open";
pub const INTERRUPTED_ONE: &str = "A member was interrupted before finishing";
pub const INTERRUPTED_MANY: &str = "{count} members were interrupted before finishing";
pub const INTERRUPTED: &str = "Interrupted";
pub const CONTINUE: &str = "Continue";
pub const CONTINUE_ALL: &str = "Continue all";
pub const CONTINUE_MEMBER: &str = "Continue {name}";
pub const DISMISS_MEMBER: &str = "Dismiss {name}";
pub const WORKING_NOW: &str = "Working now";
pub const MEMBERS_WORKING: &str = "{count} members working";
pub const MEMBER_WORKING: &str = "@{name} is working";
pub const MEMBER_WORKING_ON: &str = "@{name} is working: {step}";
pub const LATEST: &str = " · latest: @{name} · {step}";
pub const STEP: &str = "Step {count}: {step}";
pub const WATCH_SESSION: &str = "Watch {name}'s session";
pub const WATCH: &str = "Watch";
pub const IS_PAUSED: &str = "is paused…";
pub const IS_STOPPING: &str = "is stopping…";
pub const MANAGER_WORKS: &str = "(manager) is working…";
pub const IS_WORKING: &str = "is working…";
pub const PAUSE: &str = "Pause";
pub const RESUME: &str = "Resume";
pub const PAUSE_MEMBER: &str = "Pause {name}";
pub const RESUME_MEMBER: &str = "Resume {name}";
pub const STOP: &str = "Stop";
pub const FORCE_STOP: &str = "Force stop";
pub const STOP_MEMBER: &str = "Stop {name}";
pub const SHOW_LESS: &str = "Show less";
pub const GATHERING: &str = "Gathering your messages · sending in {left}";
pub const SEND_NOW: &str = "Send now";

pub const STOP_ONE: &str = "Stop the running session";
pub const STOP_MANY: &str = "Stop all {count} running sessions";
pub const STOP_DETAIL: &str = "Every member that is working now stops, the manager too. What they already wrote stays in the chat.";
pub const STOP_ONLY_DETAIL: &str =
    " To stop only @{name}, pick it below: the members it already handed work to keep working.";
pub const STOP_ONLY: &str = "Stop only @{name}";
pub const STOP_ALL: &str = "Stop all";
pub const KEEP_WORKING: &str = "Keep working";

pub const MENTION_AN_AGENT: &str = "Mention an agent";
pub const ALREADY_TAGGED: &str = "@{name} is already tagged.";
pub const ONE_AGENT: &str = "One agent per message. Remove @{name} first.";
pub const PICK_FOR_COMMANDS: &str =
    "Type @ and pick one agent to browse their commands and skills.";
pub const NO_COMMANDS: &str = "Commands are unavailable for this agent.";
pub const NO_MATCHING_COMMAND: &str = "No matching command.";
pub const MESSAGE_OR_MENTION: &str = "Message team or @ one agent";
pub const MESSAGE_TEAM: &str = "Message the team";
pub const READ_ONLY: &str = "Read-only";
pub const EMOJI: &str = "Insert emoji";
pub const SEND: &str = "Send message";
pub const SEND_IS: &str = "Send:";
pub const REPLY_AFTER_IS: &str = "Reply after: {delay}";
pub const REPLY_AFTER: &str = "Reply after";
pub const REPLY_AFTER_NOTE: &str =
    "Waits this long after your last message, then sends your messages together as one.";
pub const CHANGE_PROJECT: &str = "Change project";
pub const ADD_PROJECT: &str = "Add Project…";
pub const MODEL_LOCKED: &str = "Provider and model are locked while this agent works.";
pub const APPLIES_NEXT: &str = "Applies from the next message.";
pub const FILE_NOT_OPENED: &str = "Unable to open file";
pub const ROUTING_TO: &str = "Routing to @{name}";
pub const PLAIN_MESSAGES: &str = "Plain messages go to {name}";
pub const MOVE: &str = "Move \"{team}\" to {project}? It keeps its members, chats and tasks; members start new sessions in {path} on their next turn.";
pub const CONFIRM: &str = "Confirm";
pub const NOT_MOVED: &str = "The team could not be moved.";
pub const NOT_STARTED: &str = "Could not start {name}'s session";

/// `useComposerMenuItems`
pub const BUILT_IN: [(&str, &str); 3] = [
    ("model", "Switch response model for this thread"),
    (
        "clear",
        "Start a fresh session; earlier messages stay visible",
    ),
    (
        "compact",
        "Summarize the conversation to reduce context usage",
    ),
];
pub const RUN_COMMAND: &str = "Run provider command";

pub const COPY_MESSAGE: &str = "Copy message";
