//! The words of the message box, as `ChatComposer.tsx`, `ComposerPrimaryActions.tsx` and
//! `useComposerSend.ts` have them.

pub const PLACEHOLDER: &str = "Ask anything. @ files, $ skills, / commands";
pub const PLACEHOLDER_NO_PROJECT: &str = "Choose a project above to start a thread";
pub const PLACEHOLDER_NO_PROVIDER: &str = "Enable a provider in Settings to send a message";
pub const MESSAGE: &str = "Message";
pub const OPEN_PROVIDER_SETTINGS: &str = "Open provider settings";
pub const NO_PROVIDER: &str = "No provider available";
pub const PROVIDER_SETTINGS_PATH: &str = "/settings/providers";

pub const SUBMIT: &str = "Submit message";
pub const STEER: &str = "Steer message";
pub const QUEUE: &str = "Queue message";
pub const UPDATE_QUEUED: &str = "Update queued message";
pub const STOP: &str = "Stop generation";
pub const STOPPING: &str = "Stopping";
pub const INTERRUPT: &str = "Interrupt";

pub const DISCONNECTED: &str = "Environment disconnected";
pub const SENDING_WHEN_READY: &str = "Sending when ready";
pub const SUBMITTING: &str = "Submitting message";
pub const UPDATING_QUEUED: &str = "Updating queued message";

pub const NOT_SENT: &str = "Not connected: message not sent";
pub const RECONNECTING: &str = "Reconnecting to the environment. Try again once it is connected.";
pub const CANNOT_CHANGE_THREADS: &str = "This connection cannot change threads.";
pub const UPLOAD_TIMED_OUT: &str = "Upload timed out";
pub const UPLOAD_FAILED: &str = "Upload failed";
pub const NO_BASE_BRANCH: &str = "Select a base branch before sending in New worktree mode.";
pub const STILL_SENDING: &str = "Still sending your previous message.";
pub const SEND_AGAIN: &str = "Send again once it goes through or fails.";
pub const SIDE_CHAT_NOT_STARTED: &str = "Side chat not started";
pub const SIDE_FROM_SIDE: &str = "Side chats cannot start side chats.";
pub const SIDE_FROM_SUBAGENT: &str = "Subagent threads cannot start side chats.";
pub const SIDE_NOT_READY: &str = "Side chats are not ready yet. Try again in a moment.";
pub const SIDE_UNSUPPORTED: &str = "Update this environment's Ortres server to use side chats.";
pub const SIDE_WORKTREE_PENDING: &str = "Available once the thread's worktree is set up.";
pub const SIDE_BEFORE_FIRST: &str = "Side chats start after the first message.";
pub const UNAVAILABLE: &str = "This action is currently unavailable.";
pub const NO_PROJECT: &str = "Choose a project first";
pub const NO_PROJECT_DETAIL: &str = "This draft no longer points to an available project.";
pub const STOP_FAILED: &str = "Failed to interrupt the current turn.";
pub const COMPACT_FAILED: &str = "Failed to compact context.";
pub const CLEAR_GOAL_FAILED: &str = "Failed to clear goal.";
pub const RESUME_GOAL_FAILED: &str = "Failed to resume goal.";
pub const DISMISS: &str = "Dismiss";
pub const DRAFT_NOT_SAVED: &str = "Draft not saved";
pub const DRAFT_NOT_SAVED_DETAIL: &str =
    "Storage may be full. Copy your text before you close Ortres.";
pub const FRESH_SESSION: &str = "Your next message starts a fresh session";
pub const FRESH_SESSION_DETAIL: &str = "The agent won't see earlier messages in this thread.";
pub const FRESH_SESSION_OFF: &str = "Keep the current session";
pub const STOPPING_TIP: &str = "Stopping…";

pub const PREVIOUS: &str = "Previous";
pub const NEXT_QUESTION: &str = "Next question";
pub const SUBMIT_ANSWER: &str = "Submit answer";
pub const SUBMIT_ANSWERS: &str = "Submit answers";
pub const SUBMITTING_ANSWERS: &str = "Submitting...";

pub const HERO: &str = "What should we build in";
pub const TO_START: &str = "to start";
pub const HERO_PLAIN: &str = "What should we work on?";
pub const ADD_TO_START: &str = "Add a project to start";
/// The key cap the web app draws after a suggested prompt.
pub const SUGGESTION_KEY: &str = "⇥ Tab";
pub const SUBAGENT_WORK: &str = "Subagent work";
pub const RUNS_ON_ITS_OWN: &str = "Runs on its own";
pub const OPEN_PARENT: &str = "Open parent";
pub const CHOOSE_PROJECT: &str = "Choose a project";
pub const SEARCH_PROJECTS: &str = "Search projects...";
pub const NO_MATCHING_PROJECTS: &str = "No matching projects.";
pub const ADD_PROJECT: &str = "Add project";
pub const REPLYING_TO: &str = "Replying to";
pub const CANCEL_REPLY: &str = "Cancel reply";
pub const WITHOUT_PROJECT: &str = "or start without a project";
pub const SCRATCH_FAILED: &str = "Could not start without a project";
pub const AGENT_PROFILE: &str = "Agent profile";
pub const NO_PROFILE: &str = "No profile";
pub const SEVERAL_NEED_GIT: &str =
    "Multiple models need a new thread in a Git project. Each gets its own worktree.";
