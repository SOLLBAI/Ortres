//! The counted sentences of `summarizeT3ToolCalls` in `packages/client-runtime/src/t3ToolSummary.ts`
//! of the web app. Those that need more than one count are in `tool_summary`.

use crate::screens::thread::timeline::words::msg;

/// What a sentence counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Call,
    Thread,
    Project,
    /// What this field of the result or the input names.
    Key(&'static str),
}

pub struct Sentence {
    pub action: &'static str,
    pub by: By,
    pub done: &'static str,
    pub tried: &'static str,
}

pub const SENTENCES: &[Sentence] = &[
    Sentence {
        action: "delegate",
        by: By::Key("taskId"),
        done: msg("{count, plural, one {Delegated {count} task} other {Delegated {count} tasks}}"),
        tried: msg(
            "{count, plural, one {Tried to delegate {count} task} other {Tried to delegate {count} tasks}}",
        ),
    },
    Sentence {
        action: "thread-interrupt",
        by: By::Thread,
        done: msg(
            "{count, plural, one {Requested interrupts for {count} thread} other {Requested interrupts for {count} threads}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to interrupt {count} thread} other {Tried to interrupt {count} threads}}",
        ),
    },
    Sentence {
        action: "workflow-stop",
        by: By::Key("subagentId"),
        done: msg(
            "{count, plural, one {Requested stops for {count} workflow} other {Requested stops for {count} workflows}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to stop {count} workflow} other {Tried to stop {count} workflows}}",
        ),
    },
    Sentence {
        action: "task-cancel",
        by: By::Key("taskId"),
        done: msg(
            "{count, plural, one {Requested cancellation of {count} task} other {Requested cancellation of {count} tasks}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to cancel {count} task} other {Tried to cancel {count} tasks}}",
        ),
    },
    Sentence {
        action: "schedule-create",
        by: By::Key("scheduledTaskId"),
        done: msg("{count, plural, one {Scheduled {count} task} other {Scheduled {count} tasks}}"),
        tried: msg(
            "{count, plural, one {Tried to schedule {count} task} other {Tried to schedule {count} tasks}}",
        ),
    },
    Sentence {
        action: "schedule-update",
        by: By::Key("scheduledTaskId"),
        done: msg(
            "{count, plural, one {Updated {count} scheduled task} other {Updated {count} scheduled tasks}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to update {count} scheduled task} other {Tried to update {count} scheduled tasks}}",
        ),
    },
    Sentence {
        action: "schedule-delete",
        by: By::Key("scheduledTaskId"),
        done: msg(
            "{count, plural, one {Requested deletion of {count} scheduled task} other {Requested deletion of {count} scheduled tasks}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to delete {count} scheduled task} other {Tried to delete {count} scheduled tasks}}",
        ),
    },
    Sentence {
        action: "schedule-run",
        by: By::Call,
        done: msg(
            "{count, plural, one {Requested {count} scheduled task run} other {Requested {count} scheduled task runs}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to request {count} scheduled task run} other {Tried to request {count} scheduled task runs}}",
        ),
    },
    Sentence {
        action: "thread-fork",
        by: By::Call,
        done: msg(
            "{count, plural, one {Requested {count} thread fork} other {Requested {count} thread forks}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to request {count} thread fork} other {Tried to request {count} thread forks}}",
        ),
    },
    Sentence {
        action: "thread-merge",
        by: By::Call,
        done: msg(
            "{count, plural, one {Requested {count} context merge} other {Requested {count} context merges}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to request {count} context merge} other {Tried to request {count} context merges}}",
        ),
    },
    Sentence {
        action: "thread-update",
        by: By::Thread,
        done: msg("{count, plural, one {Updated {count} thread} other {Updated {count} threads}}"),
        tried: msg(
            "{count, plural, one {Tried to update {count} thread} other {Tried to update {count} threads}}",
        ),
    },
    Sentence {
        action: "queue-read",
        by: By::Key("queuedRunId"),
        done: msg(
            "{count, plural, one {Read {count} queued message} other {Read {count} queued messages}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to read {count} queued message} other {Tried to read {count} queued messages}}",
        ),
    },
    Sentence {
        action: "queue-edit",
        by: By::Key("queuedRunId"),
        done: msg(
            "{count, plural, one {Edited {count} queued message} other {Edited {count} queued messages}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to edit {count} queued message} other {Tried to edit {count} queued messages}}",
        ),
    },
    Sentence {
        action: "queue-cancel",
        by: By::Key("queuedRunId"),
        done: msg(
            "{count, plural, one {Requested cancellation of {count} queued run} other {Requested cancellation of {count} queued runs}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to cancel {count} queued run} other {Tried to cancel {count} queued runs}}",
        ),
    },
    Sentence {
        action: "queue-reorder",
        by: By::Key("queuedRunId"),
        done: msg(
            "{count, plural, one {Reordered {count} queued run} other {Reordered {count} queued runs}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to reorder {count} queued run} other {Tried to reorder {count} queued runs}}",
        ),
    },
    Sentence {
        action: "queue-steer",
        by: By::Key("queuedRunId"),
        done: msg(
            "{count, plural, one {Requested steering with {count} queued message} other {Requested steering with {count} queued messages}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to steer with {count} queued message} other {Tried to steer with {count} queued messages}}",
        ),
    },
    Sentence {
        action: "question-read",
        by: By::Key("requestId"),
        done: msg(
            "{count, plural, one {Read {count} pending question request} other {Read {count} pending question requests}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to read {count} pending question request} other {Tried to read {count} pending question requests}}",
        ),
    },
    Sentence {
        action: "question-respond",
        by: By::Key("requestId"),
        done: msg(
            "{count, plural, one {Answered {count} pending question request} other {Answered {count} pending question requests}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to answer {count} pending question request} other {Tried to answer {count} pending question requests}}",
        ),
    },
    Sentence {
        action: "secret-request",
        by: By::Call,
        done: msg(
            "{count, plural, one {Asked for {count} secret} other {Asked for {count} secrets}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to ask for {count} secret} other {Tried to ask for {count} secrets}}",
        ),
    },
    Sentence {
        action: "worktree-handoff",
        by: By::Key("worktreePath"),
        done: msg(
            "{count, plural, one {Handed off to {count} worktree} other {Handed off to {count} worktrees}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to hand off to {count} worktree} other {Tried to hand off to {count} worktrees}}",
        ),
    },
    Sentence {
        action: "project-read",
        by: By::Project,
        done: msg("{count, plural, one {Read {count} project} other {Read {count} projects}}"),
        tried: msg(
            "{count, plural, one {Tried to read {count} project} other {Tried to read {count} projects}}",
        ),
    },
    Sentence {
        action: "project-create",
        by: By::Project,
        done: msg(
            "{count, plural, one {Registered {count} project} other {Registered {count} projects}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to register {count} project} other {Tried to register {count} projects}}",
        ),
    },
    Sentence {
        action: "project-update",
        by: By::Project,
        done: msg(
            "{count, plural, one {Updated {count} project} other {Updated {count} projects}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to update {count} project} other {Tried to update {count} projects}}",
        ),
    },
    Sentence {
        action: "project-delete",
        by: By::Project,
        done: msg(
            "{count, plural, one {Deleted {count} project} other {Deleted {count} projects}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to delete {count} project} other {Tried to delete {count} projects}}",
        ),
    },
    Sentence {
        action: "project-clone",
        by: By::Key("cwd"),
        done: msg(
            "{count, plural, one {Cloned {count} repository} other {Cloned {count} repositories}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to clone {count} repository} other {Tried to clone {count} repositories}}",
        ),
    },
    Sentence {
        action: "environment-link",
        by: By::Call,
        done: msg(
            "{count, plural, one {Asked to link {count} environment} other {Asked to link {count} environments}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to ask to link {count} environment} other {Tried to ask to link {count} environments}}",
        ),
    },
    Sentence {
        action: "environment-unlink",
        by: By::Key("environmentId"),
        done: msg(
            "{count, plural, one {Forgot {count} linked environment} other {Forgot {count} linked environments}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to forget {count} linked environment} other {Tried to forget {count} linked environments}}",
        ),
    },
    Sentence {
        action: "attachment-prepare",
        by: By::Key("attachmentId"),
        done: msg(
            "{count, plural, one {Prepared {count} attachment upload} other {Prepared {count} attachment uploads}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to prepare {count} attachment upload} other {Tried to prepare {count} attachment uploads}}",
        ),
    },
    Sentence {
        action: "attachment-discard",
        by: By::Key("attachmentId"),
        done: msg(
            "{count, plural, one {Discarded {count} pending attachment} other {Discarded {count} pending attachments}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to discard {count} pending attachment} other {Tried to discard {count} pending attachments}}",
        ),
    },
    Sentence {
        action: "watch-pr",
        by: By::Call,
        done: msg(
            "{count, plural, one {Watching {count} pull request} other {Watching {count} pull requests}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to watch {count} pull request} other {Tried to watch {count} pull requests}}",
        ),
    },
    Sentence {
        action: "unwatch-pr",
        by: By::Call,
        done: msg(
            "{count, plural, one {Stopped watching {count} pull request} other {Stopped watching {count} pull requests}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to stop watching {count} pull request} other {Tried to stop watching {count} pull requests}}",
        ),
    },
    Sentence {
        action: "read-pr-guide",
        by: By::Call,
        done: msg(
            "{count, plural, one {Read {count} review guide} other {Read {count} review guides}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to read {count} review guide} other {Tried to read {count} review guides}}",
        ),
    },
    Sentence {
        action: "list-issues",
        by: By::Call,
        done: msg(
            "{count, plural, one {Listed issues {count} time} other {Listed issues {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to list issues {count} time} other {Tried to list issues {count} times}}",
        ),
    },
    Sentence {
        action: "read-issue",
        by: By::Call,
        done: msg("{count, plural, one {Read {count} issue} other {Read {count} issues}}"),
        tried: msg(
            "{count, plural, one {Tried to read {count} issue} other {Tried to read {count} issues}}",
        ),
    },
    Sentence {
        action: "create-issue",
        by: By::Call,
        done: msg("{count, plural, one {Filed {count} issue} other {Filed {count} issues}}"),
        tried: msg(
            "{count, plural, one {Tried to file {count} issue} other {Tried to file {count} issues}}",
        ),
    },
    Sentence {
        action: "comment-issue",
        by: By::Call,
        done: msg(
            "{count, plural, one {Commented on {count} issue} other {Commented on {count} issues}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to comment on {count} issue} other {Tried to comment on {count} issues}}",
        ),
    },
    Sentence {
        action: "set-issue-state",
        by: By::Call,
        done: msg(
            "{count, plural, one {Changed the state of {count} issue} other {Changed the state of {count} issues}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to change the state of {count} issue} other {Tried to change the state of {count} issues}}",
        ),
    },
    Sentence {
        action: "link-issue",
        by: By::Call,
        done: msg("{count, plural, one {Linked {count} issue} other {Linked {count} issues}}"),
        tried: msg(
            "{count, plural, one {Tried to link {count} issue} other {Tried to link {count} issues}}",
        ),
    },
    Sentence {
        action: "unlink-issue",
        by: By::Call,
        done: msg("{count, plural, one {Unlinked {count} issue} other {Unlinked {count} issues}}"),
        tried: msg(
            "{count, plural, one {Tried to unlink {count} issue} other {Tried to unlink {count} issues}}",
        ),
    },
    Sentence {
        action: "html-preview",
        by: By::Call,
        done: msg(
            "{count, plural, one {Previewed {count} HTML page} other {Previewed {count} HTML pages}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to preview {count} HTML page} other {Tried to preview {count} HTML pages}}",
        ),
    },
    Sentence {
        action: "html-render",
        by: By::Call,
        done: msg(
            "{count, plural, one {Rendered {count} HTML page} other {Rendered {count} HTML pages}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to render {count} HTML page} other {Tried to render {count} HTML pages}}",
        ),
    },
    Sentence {
        action: "send-to-user",
        by: By::Call,
        done: msg("{count, plural, one {Sent {count} message} other {Sent {count} messages}}"),
        tried: msg(
            "{count, plural, one {Tried to send {count} message} other {Tried to send {count} messages}}",
        ),
    },
    Sentence {
        action: "thread-list",
        by: By::Call,
        done: msg(
            "{count, plural, one {Listed threads {count} time} other {Listed threads {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to list threads {count} time} other {Tried to list threads {count} times}}",
        ),
    },
    Sentence {
        action: "task-status",
        by: By::Call,
        done: msg(
            "{count, plural, one {Checked task status {count} time} other {Checked task status {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to check task status {count} time} other {Tried to check task status {count} times}}",
        ),
    },
    Sentence {
        action: "background-wait",
        by: By::Call,
        done: msg(
            "{count, plural, one {Updated background waits {count} time} other {Updated background waits {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to update background waits {count} time} other {Tried to update background waits {count} times}}",
        ),
    },
    Sentence {
        action: "schedule-list",
        by: By::Call,
        done: msg(
            "{count, plural, one {Listed scheduled tasks {count} time} other {Listed scheduled tasks {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to list scheduled tasks {count} time} other {Tried to list scheduled tasks {count} times}}",
        ),
    },
    Sentence {
        action: "thread-configuration",
        by: By::Call,
        done: msg(
            "{count, plural, one {Checked thread configuration {count} time} other {Checked thread configuration {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to check thread configuration {count} time} other {Tried to check thread configuration {count} times}}",
        ),
    },
    Sentence {
        action: "thread-configure",
        by: By::Call,
        done: msg(
            "{count, plural, one {Set thread model {count} time} other {Set thread model {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to set thread model {count} time} other {Tried to set thread model {count} times}}",
        ),
    },
    Sentence {
        action: "thread-search",
        by: By::Call,
        done: msg(
            "{count, plural, one {Searched threads {count} time} other {Searched threads {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to search threads {count} time} other {Tried to search threads {count} times}}",
        ),
    },
    Sentence {
        action: "thread-transfers",
        by: By::Call,
        done: msg(
            "{count, plural, one {Checked thread transfers {count} time} other {Checked thread transfers {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to check thread transfers {count} time} other {Tried to check thread transfers {count} times}}",
        ),
    },
    Sentence {
        action: "thread-organize",
        by: By::Call,
        done: msg(
            "{count, plural, one {Organized threads {count} time} other {Organized threads {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to organize threads {count} time} other {Tried to organize threads {count} times}}",
        ),
    },
    Sentence {
        action: "queue-list",
        by: By::Call,
        done: msg(
            "{count, plural, one {Listed queued messages {count} time} other {Listed queued messages {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to list queued messages {count} time} other {Tried to list queued messages {count} times}}",
        ),
    },
    Sentence {
        action: "question-list",
        by: By::Call,
        done: msg(
            "{count, plural, one {Listed pending questions {count} time} other {Listed pending questions {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to list pending questions {count} time} other {Tried to list pending questions {count} times}}",
        ),
    },
    Sentence {
        action: "worktree-list",
        by: By::Call,
        done: msg(
            "{count, plural, one {Listed workspace branches {count} time} other {Listed workspace branches {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to list workspace branches {count} time} other {Tried to list workspace branches {count} times}}",
        ),
    },
    Sentence {
        action: "worktree-status",
        by: By::Call,
        done: msg(
            "{count, plural, one {Checked worktree status {count} time} other {Checked worktree status {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to check worktree status {count} time} other {Tried to check worktree status {count} times}}",
        ),
    },
    Sentence {
        action: "project-list",
        by: By::Call,
        done: msg(
            "{count, plural, one {Listed projects {count} time} other {Listed projects {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to list projects {count} time} other {Tried to list projects {count} times}}",
        ),
    },
    Sentence {
        action: "environment-read",
        by: By::Call,
        done: msg(
            "{count, plural, one {Checked environment preferences {count} time} other {Checked environment preferences {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to check environment preferences {count} time} other {Tried to check environment preferences {count} times}}",
        ),
    },
    Sentence {
        action: "environment-update",
        by: By::Call,
        done: msg(
            "{count, plural, one {Updated environment preferences {count} time} other {Updated environment preferences {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to update environment preferences {count} time} other {Tried to update environment preferences {count} times}}",
        ),
    },
    Sentence {
        action: "theme-read",
        by: By::Call,
        done: msg(
            "{count, plural, one {Checked themes {count} time} other {Checked themes {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to check themes {count} time} other {Tried to check themes {count} times}}",
        ),
    },
    Sentence {
        action: "theme-set",
        by: By::Call,
        done: msg(
            "{count, plural, one {Set the theme {count} time} other {Set the theme {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to set the theme {count} time} other {Tried to set the theme {count} times}}",
        ),
    },
    Sentence {
        action: "environment-links",
        by: By::Call,
        done: msg(
            "{count, plural, one {Listed linked environments {count} time} other {Listed linked environments {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to list linked environments {count} time} other {Tried to list linked environments {count} times}}",
        ),
    },
    Sentence {
        action: "browser",
        by: By::Call,
        done: msg(
            "{count, plural, one {Used browser {count} time} other {Used browser {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to use browser {count} time} other {Tried to use browser {count} times}}",
        ),
    },
    Sentence {
        action: "device",
        by: By::Call,
        done: msg(
            "{count, plural, one {Used device controls {count} time} other {Used device controls {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to use device controls {count} time} other {Tried to use device controls {count} times}}",
        ),
    },
    Sentence {
        action: "capabilities",
        by: By::Call,
        done: msg(
            "{count, plural, one {Checked orchestration capabilities {count} time} other {Checked orchestration capabilities {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to check orchestration capabilities {count} time} other {Tried to check orchestration capabilities {count} times}}",
        ),
    },
    Sentence {
        action: "read-pr",
        by: By::Call,
        done: msg(
            "{count, plural, one {Read {count} pull request} other {Read {count} pull requests}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to read {count} pull request} other {Tried to read {count} pull requests}}",
        ),
    },
    Sentence {
        action: "list-repo-prs",
        by: By::Call,
        done: msg(
            "{count, plural, one {Listed pull requests {count} time} other {Listed pull requests {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to list pull requests {count} time} other {Tried to list pull requests {count} times}}",
        ),
    },
    Sentence {
        action: "update-pr",
        by: By::Call,
        done: msg(
            "{count, plural, one {Updated {count} pull request} other {Updated {count} pull requests}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to update {count} pull request} other {Tried to update {count} pull requests}}",
        ),
    },
    Sentence {
        action: "respond-pr",
        by: By::Call,
        done: msg(
            "{count, plural, one {Responded on pull requests {count} time} other {Responded on pull requests {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to respond on pull requests {count} time} other {Tried to respond on pull requests {count} times}}",
        ),
    },
    Sentence {
        action: "ci-logs",
        by: By::Call,
        done: msg(
            "{count, plural, one {Read CI logs {count} time} other {Read CI logs {count} times}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to read CI logs {count} time} other {Tried to read CI logs {count} times}}",
        ),
    },
    Sentence {
        action: "review-pr",
        by: By::Call,
        done: msg(
            "{count, plural, one {Reviewed {count} pull request} other {Reviewed {count} pull requests}}",
        ),
        tried: msg(
            "{count, plural, one {Tried to review {count} pull request} other {Tried to review {count} pull requests}}",
        ),
    },
];
