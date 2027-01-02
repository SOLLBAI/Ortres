//! The words of the Tasks tab, as the web app has them.

use crate::screens::agents::workspace::cards::Stage;

pub const DONE_OF: &str = "{done} of {count} tasks done";
pub const ADD_CARD: &str = "Add card";
pub const NO_CARDS: &str =
    "No cards yet. The team's lead puts work in To do, then hands it to a member.";
pub const NO_CARDS_FROM: &str =
    "No cards yet. @{name} puts work in To do, then hands it to a member.";
pub const NOTHING_HERE: &str = "Nothing here";
pub const NOTHING_TO_CHECK: &str = "Nothing to check yet";
pub const SHOW_ALL: &str = "Show all {count}";

pub fn column(stage: Stage) -> &'static str {
    match stage {
        Stage::Todo => "To do",
        Stage::Working => "Working",
        Stage::Checking => "Checking",
        Stage::NeedsYou => "Needs you",
        Stage::Done => "Done",
    }
}

pub const PLACE: &str = "Number {place} in To do";
pub const SUB_CARDS: &str = "{count} sub-cards";
pub const WAITING_AFTER: &str = "Waiting: {tasks} must finish first";
pub const WAITING_BUSY: &str = "Waiting: {names} busy";
pub const WAITING_PAUSED: &str = "Waiting: {names} paused";
pub const GOES_TO_TODO: &str = "Goes to To do once the run has stopped";
pub const DONE_BY: &str = "Done by @{name}";
pub const AFTER: &str = "After {titles}";
pub const EXPECTED: &str = "Expected: {output}";
pub const PROJECT_TODO: &str = "Project to-do: {id}";
pub const FOR: &str = "For {names}";
pub const ANYONE_EXCEPT: &str = "Anyone except {names}";
pub const MANAGER_ASSIGNS: &str = "Manager assigns";
pub const NOBODY_YET: &str = "Nobody yet";
pub const URGENT: &str = "Urgent";

pub const IN_PROGRESS: &str = "In progress";
pub const WAITING: &str = "Waiting";
pub const STOPPED: &str = "Stopped";
pub const FAILED: &str = "Failed";
pub const DONE: &str = "Done";

pub const WORD_BLOCKED: &str = "blocked";
pub const WORD_NOT_FINISHED: &str = "not finished";
pub const WORD_NO_ANSWER: &str = "no answer";
pub const WORD_STOPPING: &str = "stopping";
pub const WORD_STOPPED: &str = "stopped";
pub const WORD_REVIEWING: &str = "reviewing";
pub const WORD_WORKING: &str = "working";
pub const WORD_FAILED: &str = "failed";
pub const WORD_DONE: &str = "done";

pub const ACTIONS_FOR: &str = "Actions for {title}";
pub const SEND: &str = "Send";
pub const SEND_TASK_TO: &str = "Send this task to {name}";
pub const SEND_NOW_TO: &str = "Send now to";
pub const NO_MEMBERS: &str = "No members yet";
pub const WHO_MAY_TAKE: &str = "Who may take it";
pub const MOVE_UP: &str = "Move up";
pub const MOVE_DOWN: &str = "Move down";
pub const MARK_URGENT: &str = "Mark urgent";
pub const NOT_URGENT: &str = "Not urgent";
pub const MARK_DONE: &str = "Mark done";
pub const MARK_AS_DONE: &str = "Mark task as done";
pub const RETURN: &str = "Return";
pub const RETURN_TO_TODO: &str = "Return to To do";
pub const TAKE_BACK: &str = "Take this card back to To do";
pub const REMOVE: &str = "Remove";

pub const SHOW_ANSWER: &str = "Show answer";
pub const WORK_SO_FAR: &str = "Work so far";
pub const SHOW_WORK_SO_FAR: &str = "Show work so far";

pub const QUEUE_TASK: &str = "Queue task";
pub const WHAT_TO_DO: &str = "What should a member do?";
pub const MEMBER_POOL: &str = "Queue member pool";
pub const ADD: &str = "Add";

pub const APPROVAL: &str = "Waiting for your approval";
pub const TASK_PLAN: &str = "Task plan";
pub const FROM: &str = "from @{name}";
pub const PROMPT_CHANGES: &str = "System prompt changes";
pub const LINK_CHANGES: &str = "Link changes";
pub const APPROVE: &str = "Approve";
pub const REJECT: &str = "Reject";

pub const QUEUED: &str = "Queued";
pub const COMPLETED: &str = "Completed";
pub const NO_TASKS: &str = "No tasks yet";
pub const NO_TASKS_DETAIL: &str = "Start the conversation to create work for its agents.";

pub const OPEN_DETAILS: &str = "Open task details for {title}";
pub const CLOSE_DETAILS: &str = "Close task details";
pub const OPEN_ISSUE: &str = "Open issue #{number}";
pub const OPEN_SESSION: &str = "Open agent session";
pub const TASK_DETAILS: &str = "Task details";
pub const NUMBERED_CARD: &str = "Card #{number}";
pub const TASK_DESCRIPTION: &str = "Task description";
pub const NO_DESCRIPTION: &str = "No task description";
pub const BRANCH: &str = "Branch";
