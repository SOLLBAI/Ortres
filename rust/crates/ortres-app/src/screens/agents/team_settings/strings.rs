//! The words of a team's settings, as the web app has them.

pub const TEAM_SETTINGS: &str = "Team settings";
pub const SETTINGS: &str = "Settings";
pub const NO_DESCRIPTION: &str = "A coordinated team of agents.";
pub const EDIT_DESCRIPTION: &str = "Edit description";
pub const UNSAVED: &str = "Unsaved changes";
pub const CLOSE: &str = "Close";
pub const SAVE: &str = "Save";
pub const DISCARD: &str = "Discard your changes?";

pub const DECISIONS: &str = "Decisions";
pub const DECISIONS_HINT: &str = "How far the manager goes on its own.";
pub const DECIDES: &str = "How much the manager decides before asking you";
/// The value, the label and what it means.
pub const POLICIES: [(&str, &str, &str); 3] = [
    (
        "decide",
        "Decide and report",
        "The manager answers work questions and tells you what it chose.",
    ),
    (
        "balanced",
        "Ask when unsure",
        "The manager decides when it can and asks you otherwise.",
    ),
    (
        "ask",
        "Ask me first",
        "The manager asks before it changes the plan. Plans and workflows wait for your OK.",
    ),
];
pub const ALWAYS_DOES: &str = "What the manager always does";
pub const BUILT_INS: [&str; 6] = [
    "Receives your team messages and hands work to members with a tasks block.",
    "Talks to members like a group chat; members talk only along workflow links.",
    "Never claims to have handed out work it did not send.",
    "Does not do work itself that it handed to a member.",
    "No greetings, thanks or status pings; only results reach the chat.",
    "Batches the questions that need you into one message, with a recommendation.",
];

pub const ACCESS: &str = "Access";
pub const ACCESS_HINT: &str = "How much members may do on their own. Members with their own access keep it; new members start from the team default.";
pub const DEFAULT_ACCESS: &str = "Team default access";
pub const APPLY_FULL: &str = "Apply full access to {count} members";
pub const APPLY: &str = "Apply to {count} members following the team";
pub const GIVE_FULL: &str = "Give full access to {count} members?";
pub const GIVE_FULL_DETAIL: &str = "Full access lets commands and edits run without prompts. It applies to the {count} members following the team default; members with their own access keep it.";
pub const APPLY_TO_ALL: &str = "Apply to all";

pub const PACE: &str = "Pace";
pub const PACE_HINT: &str = "How fast the team answers and how much it does per message.";
pub const REPLY_AFTER: &str = "Reply after your last message";
pub const REPLY_AFTER_HINT: &str = "Waiting lets you send several messages in a row; the team gets them together as one. Right away answers each message as it arrives.";
pub const ROUNDS: &str = "Times work is passed on";
pub const ROUNDS_HINT: &str = "How many times members may pass work on to each other for one message of yours. After that the team stops and reports back.";
pub const UP_TO: &str = "Up to {count}";
pub const WAKE_REPLY: &str = "Tell the manager about replies";
pub const WAKE_REPLY_HINT: &str = "While other members still work, replies that come in within this wait reach the manager together. Right away tells it about each reply as it comes in. The last reply always reaches it right away.";
pub const WAKE_QUEUE: &str = "When the manager checks waiting tasks";
pub const WAKE_QUEUE_HINT: &str = "Checking more often finds results sooner and costs more.";
pub const INVOLVEMENT: [(&str, &str); 3] = [
    ("low", "Only for problems and the end"),
    ("balanced", "Also for reviews and a low queue"),
    ("high", "For every reply"),
];
pub const RIGHT_AWAY: &str = "Right away";

pub const STOPPED: &str = "When a member stops";
pub const STOPPED_HINT: &str =
    "In order: tell it to continue, move it to a backup model, then let the manager take over.";
pub const TELL_CONTINUE: &str = "Tell it to continue";
pub const OFF: &str = "Off";
pub const ONCE: &str = "Once";
pub const TIMES: &str = "{count} times";
pub const BACKUP_MODELS: &str = "Backup models";
pub const ADD_BACKUP: &str = "Add a backup model";
pub const REMOVE_BACKUP: &str = "Remove {model}";
pub const TAKE_OVER: &str = "Take over when a member stops";
pub const TAKE_OVER_HINT: &str = "The manager finishes the work with someone else.";

pub const CODE: &str = "Code";
pub const CODE_HINT: &str = "How members share the project's files.";
pub const OWN_WORKTREE: &str = "Each member works in its own copy of the project";
pub const OWN_WORKTREE_HINT: &str = "Off: the members who lead the team work directly in the project folder; other members still get their own copy, unless the manager says a review, question or research needs none. Git projects only.";
pub const NEW_SESSION: &str = "New session for each handed-out task";
pub const NEW_SESSION_HINT: &str = "A member's context does not pile up across tasks.";
