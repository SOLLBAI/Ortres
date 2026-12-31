//! The words of the approvals and questions above the message box, as
//! `TimelinePendingApprovalRow.tsx`, `ComposerPendingApprovalActions.tsx`,
//! `ChildThreadApprovals.tsx` and `ComposerPendingUserInputPanel.tsx` have them.

pub const WAITING: &str = "Waiting for approval";
pub const MORE: &str = "More";
pub const MORE_OPTIONS: &str = "More approval options";
pub const GONE: &str = "Provider process is gone. Interrupt or restart the run to respond.";
pub const CHILD_GONE: &str =
    "Provider process is gone. Interrupt or restart the child thread to respond.";

pub const DISMISS: &str = "Dismiss";
pub const DISMISS_TIP: &str = "Dismiss question without answering";
pub const FOLD: &str = "Hide the question and its options";
pub const UNFOLD: &str = "Show the question and its options";

pub const CHOOSE_ABOVE: &str = "Choose an option above";
pub const TYPE_ANSWER: &str = "Type your answer";
pub const TYPE_OWN_ANSWER: &str =
    "Type your own answer, or leave this blank to use the selected option";
pub const SEND_FEEDBACK: &str = "Send feedback to decline this request";
pub const SEND_TO_DECLINE: &str = "Send a message to decline and redirect the agent";

pub const SET_ASIDE: &str = "Your typed text was set aside";
pub const SET_ASIDE_DETAIL: &str = "It will be back in the composer once the question is answered.";
pub const DECISION_FAILED: &str = "Failed to submit approval decision.";
pub const ANSWER_FAILED: &str = "Failed to submit user input.";
pub const DISMISS_FAILED: &str = "Failed to dismiss the question.";
pub const ALREADY_ANSWERING: &str =
    "An approval is already being answered, so your message wasn't sent.";
pub const SEND_AGAIN: &str = "Send again when it's ready.";
pub const PLAIN_FEEDBACK: &str = "Send approval feedback without attachments or added context.";
pub const MESSAGE_CHANGED: &str = "Approval declined. Your message changed, so it wasn't sent.";
pub const ANOTHER_APPROVAL: &str = "Another approval arrived, so your message wasn't sent.";
