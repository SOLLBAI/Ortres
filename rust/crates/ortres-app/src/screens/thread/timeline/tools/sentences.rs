//! What a call to one of Ortres' own tools is called, from `t3McpToolPresentation.ts` in
//! `packages/shared` and `t3ToolSentences.ts` in `packages/client-runtime`.

use super::icon::Icon;
use crate::screens::thread::timeline::words::msg;
use ortres_shared::js_text::js_trim;
use ortres_shared::tool_output::own_mcp_tool_name;

pub struct OwnTool {
    pub name: &'static str,
    pub icon: Icon,
    /// Which calls count together (`T3McpToolSummaryAction`).
    pub summary: &'static str,
    /// By `status`. In English only where the web app has no translated sentence either.
    pub sentence: &'static str,
    /// The same with `changeRequest` and `number`.
    pub pull_request: Option<&'static str>,
}

fn by_name(name: &str) -> Option<&'static OwnTool> {
    OWN_TOOLS.iter().find(|tool| tool.name == name)
}

/// `parseT3McpToolName`: providers put the server before a tool's name in many ways.
fn parse(name: &str) -> Option<&'static OwnTool> {
    let label = without_completed(name);
    if let Some(tool) = own_mcp_tool_name(label) {
        return by_name(tool);
    }
    let lower = label.to_ascii_lowercase();
    if lower
        .strip_prefix("mcp__")
        .is_some_and(|rest| rest.contains("__"))
    {
        return None;
    }
    // Splitting on ASCII letters keeps to the characters of `label`.
    let rest = match lower.strip_prefix("mcp") {
        Some(rest) => rest
            .strip_prefix(['-', '_'])
            .map(|rest| rest.strip_prefix(['-', '_']).unwrap_or(rest)),
        None => Some(&*lower),
    };
    let rest = rest.and_then(|rest| rest.strip_prefix("t3"));
    let rest = rest.map(|rest| rest.strip_prefix(['-', '_', ' ']).unwrap_or(rest));
    let rest = rest
        .and_then(|rest| rest.strip_prefix("code"))
        .and_then(|rest| {
            let separators = ['-', '_', '.', ':', '/', ' '];
            rest.strip_prefix("__")
                .or_else(|| rest.strip_prefix(separators))
        });
    let tool = rest.map_or(label, |rest| &label[label.len() - rest.len()..]);
    by_name(tool).or_else(|| {
        // OpenCode puts a thread's own prefix in between, which can hold underscores.
        let ends = |tool: &&OwnTool| {
            let start = label.strip_suffix(tool.name);
            start.is_some_and(|start| start.ends_with('_'))
        };
        let tools = OWN_TOOLS.iter().filter(|_| lower.starts_with("t3-code-"));
        tools.filter(ends).max_by_key(|tool| tool.name.len())
    })
}

/// Action tools show each call as the tool its action replaced (`ACTION_TOOLS`).
pub fn find(name: &str, action: Option<&str>) -> Option<&'static OwnTool> {
    let tool = parse(name)?;
    let name = tool.name;
    let single = action.and_then(|action| match (name, action) {
        ("preview_act", _) => by_name(&format!("preview_{action}")),
        ("t3_queue" | "t3_pending_request", _) => by_name(&format!("{name}_{action}")),
        ("t3_thread_transfer", "fork") => by_name("t3_thread_fork"),
        ("t3_thread_transfer", "merge_back") => by_name("t3_thread_merge_back"),
        ("t3_thread_transfer", "status") => by_name("t3_thread_transfers"),
        _ => None,
    });
    single.or(Some(tool))
}

/// `normalizeCompactToolLabel`
pub fn without_completed(label: &str) -> &str {
    let label = js_trim(label);
    let lower = label.to_ascii_lowercase();
    let ends = ["complete", "completed"].iter().find_map(|word| {
        let before = &label[..lower.strip_suffix(word)?.len()];
        before.ends_with(char::is_whitespace).then_some(before)
    });
    js_trim(ends.unwrap_or(label))
}

/// Where the brace closes that opened right before `text`.
pub fn closing_brace(text: &str) -> Option<usize> {
    let mut depth = 1;
    text.char_indices().find_map(|(at, c)| {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(at)
    })
}

/// The branch of a message that is one `{status, select, ...}`.
pub fn select<'a>(message: &'a str, status: &str) -> Option<&'a str> {
    let mut rest = message
        .trim()
        .strip_prefix("{status, select,")?
        .trim_start();
    let mut other = None;
    while !rest.starts_with('}') {
        let (name, after) = rest.split_once('{')?;
        let end = closing_brace(after)?;
        let text = &after[..end];
        match name.trim() {
            name if name == status => return Some(text),
            "other" => other = Some(text),
            _ => {}
        }
        rest = after[end + 1..].trim_start();
    }
    other
}

pub const OWN_TOOLS: &[OwnTool] = &[
    OwnTool {
        name: "link_pull_request",
        icon: Icon::PullRequest,
        summary: "link-pr",
        sentence: msg(
            "{status, select, inProgress {Linking a pull request} completed {Linked a pull request} failed {Failed to link a pull request} declined {Declined to link a pull request} stopped {Stopped linking a pull request} other {Linking a pull request}}",
        ),
        pull_request: Some(msg(
            "{status, select, inProgress {Linking {changeRequest} #{number}} completed {Linked {changeRequest} #{number}} failed {Failed to link {changeRequest} #{number}} declined {Declined to link {changeRequest} #{number}} stopped {Stopped linking {changeRequest} #{number}} other {Linking {changeRequest} #{number}}}",
        )),
    },
    OwnTool {
        name: "link_pull_requests",
        icon: Icon::PullRequest,
        summary: "link-pr",
        sentence: msg(
            "{status, select, inProgress {Linking pull requests} completed {Linked pull requests} failed {Failed to link pull requests} declined {Declined to link pull requests} stopped {Stopped linking pull requests} other {Linking pull requests}}",
        ),
        pull_request: Some(msg(
            "{status, select, inProgress {Linking {changeRequest} #{number}} completed {Linked {changeRequest} #{number}} failed {Failed to link {changeRequest} #{number}} declined {Declined to link {changeRequest} #{number}} stopped {Stopped linking {changeRequest} #{number}} other {Linking {changeRequest} #{number}}}",
        )),
    },
    OwnTool {
        name: "unlink_pull_request",
        icon: Icon::PullRequest,
        summary: "unlink-pr",
        sentence: msg(
            "{status, select, inProgress {Unlinking a pull request} completed {Unlinked a pull request} failed {Failed to unlink a pull request} declined {Declined to unlink a pull request} stopped {Stopped unlinking a pull request} other {Unlinking a pull request}}",
        ),
        pull_request: Some(msg(
            "{status, select, inProgress {Unlinking {changeRequest} #{number}} completed {Unlinked {changeRequest} #{number}} failed {Failed to unlink {changeRequest} #{number}} declined {Declined to unlink {changeRequest} #{number}} stopped {Stopped unlinking {changeRequest} #{number}} other {Unlinking {changeRequest} #{number}}}",
        )),
    },
    OwnTool {
        name: "unlink_pull_requests",
        icon: Icon::PullRequest,
        summary: "unlink-pr",
        sentence: msg(
            "{status, select, inProgress {Unlinking pull requests by state} completed {Unlinked pull requests by state} failed {Failed to unlink pull requests by state} declined {Declined to unlink pull requests by state} stopped {Stopped unlinking pull requests by state} other {Unlinking pull requests by state}}",
        ),
        pull_request: Some(msg(
            "{status, select, inProgress {Unlinking {changeRequest} #{number}} completed {Unlinked {changeRequest} #{number}} failed {Failed to unlink {changeRequest} #{number}} declined {Declined to unlink {changeRequest} #{number}} stopped {Stopped unlinking {changeRequest} #{number}} other {Unlinking {changeRequest} #{number}}}",
        )),
    },
    OwnTool {
        name: "list_thread_pull_requests",
        icon: Icon::PullRequest,
        summary: "list-prs",
        sentence: msg(
            "{status, select, inProgress {Checking linked pull requests} completed {Checked linked pull requests} failed {Failed to check linked pull requests} declined {Declined to check linked pull requests} stopped {Stopped checking linked pull requests} other {Checking linked pull requests}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "watch_pull_request",
        icon: Icon::PullRequest,
        summary: "watch-pr",
        sentence: msg(
            "{status, select, inProgress {Watching a pull request} completed {Watching a pull request} failed {Failed to watch a pull request} declined {Declined to watch a pull request} stopped {Stopped watching a pull request} other {Watching a pull request}}",
        ),
        pull_request: Some(msg(
            "{status, select, inProgress {Watching {changeRequest} #{number}} completed {Watching {changeRequest} #{number}} failed {Failed to watch {changeRequest} #{number}} declined {Declined to watch {changeRequest} #{number}} stopped {Stopped watching {changeRequest} #{number}} other {Watching {changeRequest} #{number}}}",
        )),
    },
    OwnTool {
        name: "unwatch_pull_request",
        icon: Icon::PullRequest,
        summary: "unwatch-pr",
        sentence: msg(
            "{status, select, inProgress {Unwatching a pull request} completed {Stopped watching a pull request} failed {Failed to stop watching a pull request} declined {Declined to stop watching a pull request} stopped {Stopped unwatching a pull request} other {Unwatching a pull request}}",
        ),
        pull_request: Some(msg(
            "{status, select, inProgress {Unwatching {changeRequest} #{number}} completed {Stopped watching {changeRequest} #{number}} failed {Failed to stop watching {changeRequest} #{number}} declined {Declined to stop watching {changeRequest} #{number}} stopped {Stopped unwatching {changeRequest} #{number}} other {Unwatching {changeRequest} #{number}}}",
        )),
    },
    OwnTool {
        name: "write_pull_request_guides",
        icon: Icon::PullRequest,
        summary: "write-pr-guides",
        sentence: msg(
            "{status, select, inProgress {Writing review guides} completed {Started writing review guides} failed {Failed to write review guides} declined {Declined to write review guides} stopped {Stopped writing review guides} other {Writing review guides}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "read_pull_request_guide",
        icon: Icon::PullRequest,
        summary: "read-pr-guide",
        sentence: msg(
            "{status, select, inProgress {Reading a review guide} completed {Read a review guide} failed {Failed to read a review guide} declined {Declined to read a review guide} stopped {Stopped reading a review guide} other {Reading a review guide}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "list_issues",
        icon: Icon::Ortres,
        summary: "list-issues",
        sentence: msg(
            "{status, select, inProgress {Listing issues} completed {Listed issues} failed {Failed to list issues} declined {Declined to list issues} stopped {Stopped listing issues} other {Listing issues}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "read_issue",
        icon: Icon::Ortres,
        summary: "read-issue",
        sentence: msg(
            "{status, select, inProgress {Reading an issue} completed {Read an issue} failed {Failed to read an issue} declined {Declined to read an issue} stopped {Stopped reading an issue} other {Reading an issue}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "create_issue",
        icon: Icon::Ortres,
        summary: "create-issue",
        sentence: msg(
            "{status, select, inProgress {Filing an issue} completed {Filed an issue} failed {Failed to file an issue} declined {Declined to file an issue} stopped {Stopped filing an issue} other {Filing an issue}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "comment_on_issue",
        icon: Icon::Ortres,
        summary: "comment-issue",
        sentence: msg(
            "{status, select, inProgress {Commenting on an issue} completed {Commented on an issue} failed {Failed to comment on an issue} declined {Declined to comment on an issue} stopped {Stopped commenting on an issue} other {Commenting on an issue}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "set_issue_state",
        icon: Icon::Ortres,
        summary: "set-issue-state",
        sentence: msg(
            "{status, select, inProgress {Changing an issue's state} completed {Changed an issue's state} failed {Failed to change an issue's state} declined {Declined to change an issue's state} stopped {Stopped changing an issue's state} other {Changing an issue's state}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "link_issue",
        icon: Icon::Ortres,
        summary: "link-issue",
        sentence: msg(
            "{status, select, inProgress {Linking an issue} completed {Linked an issue} failed {Failed to link an issue} declined {Declined to link an issue} stopped {Stopped linking an issue} other {Linking an issue}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "unlink_issue",
        icon: Icon::Ortres,
        summary: "unlink-issue",
        sentence: msg(
            "{status, select, inProgress {Unlinking an issue} completed {Unlinked an issue} failed {Failed to unlink an issue} declined {Declined to unlink an issue} stopped {Stopped unlinking an issue} other {Unlinking an issue}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "list_thread_issues",
        icon: Icon::Ortres,
        summary: "list-thread-issues",
        sentence: msg(
            "{status, select, inProgress {Checking linked issues} completed {Checked linked issues} failed {Failed to check linked issues} declined {Declined to check linked issues} stopped {Stopped checking linked issues} other {Checking linked issues}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "pull_request_read",
        icon: Icon::PullRequest,
        summary: "read-pr",
        sentence: "{status, select, inProgress {Reading a pull request} completed {Read a pull request} failed {Failed to read a pull request} declined {Declined to read a pull request} stopped {Stopped reading a pull request} other {Reading a pull request}}",
        pull_request: None,
    },
    OwnTool {
        name: "pull_request_list",
        icon: Icon::PullRequest,
        summary: "list-repo-prs",
        sentence: "{status, select, inProgress {Listing pull requests} completed {Listed pull requests} failed {Failed to list pull requests} declined {Declined to list pull requests} stopped {Stopped listing pull requests} other {Listing pull requests}}",
        pull_request: None,
    },
    OwnTool {
        name: "pull_request_create",
        icon: Icon::PullRequest,
        summary: "create-pr",
        sentence: "{status, select, inProgress {Opening a pull request} completed {Opened a pull request} failed {Failed to open a pull request} declined {Declined to open a pull request} stopped {Stopped opening a pull request} other {Opening a pull request}}",
        pull_request: None,
    },
    OwnTool {
        name: "pull_request_update",
        icon: Icon::PullRequest,
        summary: "update-pr",
        sentence: "{status, select, inProgress {Updating a pull request} completed {Updated a pull request} failed {Failed to update a pull request} declined {Declined to update a pull request} stopped {Stopped updating a pull request} other {Updating a pull request}}",
        pull_request: None,
    },
    OwnTool {
        name: "pull_request_respond",
        icon: Icon::PullRequest,
        summary: "respond-pr",
        sentence: "{status, select, inProgress {Responding on a pull request} completed {Responded on a pull request} failed {Failed to respond on a pull request} declined {Declined to respond on a pull request} stopped {Stopped responding on a pull request} other {Responding on a pull request}}",
        pull_request: None,
    },
    OwnTool {
        name: "pull_request_review",
        icon: Icon::PullRequest,
        summary: "review-pr",
        sentence: "{status, select, inProgress {Reviewing a pull request} completed {Reviewed a pull request} failed {Failed to review a pull request} declined {Declined to review a pull request} stopped {Stopped reviewing a pull request} other {Reviewing a pull request}}",
        pull_request: None,
    },
    OwnTool {
        name: "ci_logs",
        icon: Icon::PullRequest,
        summary: "ci-logs",
        sentence: "{status, select, inProgress {Reading CI logs} completed {Read CI logs} failed {Failed to read CI logs} declined {Declined to read CI logs} stopped {Stopped reading CI logs} other {Reading CI logs}}",
        pull_request: None,
    },
    OwnTool {
        name: "ci_rerun",
        icon: Icon::PullRequest,
        summary: "ci-rerun",
        sentence: "{status, select, inProgress {Re-running CI} completed {Re-ran CI} failed {Failed to re-run CI} declined {Declined to re-run CI} stopped {Stopped re-running CI} other {Re-running CI}}",
        pull_request: None,
    },
    OwnTool {
        name: "pull_request_merge",
        icon: Icon::PullRequest,
        summary: "merge-pr",
        sentence: "{status, select, inProgress {Merging a pull request} completed {Merged a pull request} failed {Failed to merge a pull request} declined {Declined to merge a pull request} stopped {Stopped merging a pull request} other {Merging a pull request}}",
        pull_request: None,
    },
    OwnTool {
        name: "orchestrator_capabilities",
        icon: Icon::Ortres,
        summary: "capabilities",
        sentence: msg(
            "{status, select, inProgress {Getting orchestration capabilities} completed {Got orchestration capabilities} failed {Failed to get orchestration capabilities} declined {Declined to get orchestration capabilities} stopped {Stopped getting orchestration capabilities} other {Getting orchestration capabilities}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "delegate_task",
        icon: Icon::Ortres,
        summary: "delegate",
        sentence: msg(
            "{status, select, inProgress {Delegating a child task} completed {Delegated a child task} failed {Failed to delegate a child task} declined {Declined to delegate a child task} stopped {Stopped delegating a child task} other {Delegating a child task}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "task_status",
        icon: Icon::Ortres,
        summary: "task-status",
        sentence: msg(
            "{status, select, inProgress {Getting delegated task status} completed {Got delegated task status} failed {Failed to get delegated task status} declined {Declined to get delegated task status} stopped {Stopped getting delegated task status} other {Getting delegated task status}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "task_cancel",
        icon: Icon::Ortres,
        summary: "task-cancel",
        sentence: msg(
            "{status, select, inProgress {Canceling a delegated task} completed {Requested cancellation of a delegated task} failed {Failed to cancel a delegated task} declined {Declined to cancel a delegated task} stopped {Stopped canceling a delegated task} other {Canceling a delegated task}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "schedule_task",
        icon: Icon::Ortres,
        summary: "schedule-create",
        sentence: msg(
            "{status, select, inProgress {Scheduling a task} completed {Scheduled a task} failed {Failed to schedule a task} declined {Declined to schedule a task} stopped {Stopped scheduling a task} other {Scheduling a task}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "list_scheduled_tasks",
        icon: Icon::Ortres,
        summary: "schedule-list",
        sentence: msg(
            "{status, select, inProgress {Listing scheduled tasks} completed {Listed scheduled tasks} failed {Failed to list scheduled tasks} declined {Declined to list scheduled tasks} stopped {Stopped listing scheduled tasks} other {Listing scheduled tasks}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "update_scheduled_task",
        icon: Icon::Ortres,
        summary: "schedule-update",
        sentence: msg(
            "{status, select, inProgress {Updating a scheduled task} completed {Updated a scheduled task} failed {Failed to update a scheduled task} declined {Declined to update a scheduled task} stopped {Stopped updating a scheduled task} other {Updating a scheduled task}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "delete_scheduled_task",
        icon: Icon::Ortres,
        summary: "schedule-delete",
        sentence: msg(
            "{status, select, inProgress {Deleting a scheduled task} completed {Requested deletion of a scheduled task} failed {Failed to delete a scheduled task} declined {Declined to delete a scheduled task} stopped {Stopped deleting a scheduled task} other {Deleting a scheduled task}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "request_secret",
        icon: Icon::Ortres,
        summary: "secret-request",
        sentence: msg(
            "{status, select, inProgress {Asking for a secret} completed {Asked for a secret} failed {Failed to ask for a secret} declined {Declined to ask for a secret} stopped {Stopped asking for a secret} other {Asking for a secret}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "create_threads",
        icon: Icon::Ortres,
        summary: "thread-create",
        sentence: msg(
            "{status, select, inProgress {Creating Ortres threads} completed {Created Ortres threads} failed {Failed to create Ortres threads} declined {Declined to create Ortres threads} stopped {Stopped creating Ortres threads} other {Creating Ortres threads}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_start",
        icon: Icon::Ortres,
        summary: "thread-create",
        sentence: "{status, select, inProgress {Starting an Ortres thread} completed {Started an Ortres thread} failed {Failed to start an Ortres thread} declined {Declined to start an Ortres thread} stopped {Stopped starting an Ortres thread} other {Starting an Ortres thread}}",
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_list",
        icon: Icon::Ortres,
        summary: "thread-list",
        sentence: msg(
            "{status, select, inProgress {Listing Ortres threads} completed {Listed Ortres threads} failed {Failed to list Ortres threads} declined {Declined to list Ortres threads} stopped {Stopped listing Ortres threads} other {Listing Ortres threads}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_read",
        icon: Icon::Ortres,
        summary: "thread-read",
        sentence: "{status, select, inProgress {Reading an Ortres thread} completed {Read an Ortres thread} failed {Failed to read an Ortres thread} declined {Declined to read an Ortres thread} stopped {Stopped reading an Ortres thread} other {Reading an Ortres thread}}",
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_send",
        icon: Icon::Ortres,
        summary: "thread-send",
        sentence: msg(
            "{status, select, inProgress {Sending to an Ortres thread} completed {Sent to an Ortres thread} failed {Failed to send to an Ortres thread} declined {Declined to send to an Ortres thread} stopped {Stopped sending to an Ortres thread} other {Sending to an Ortres thread}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_wait",
        icon: Icon::Ortres,
        summary: "thread-wait",
        sentence: msg(
            "{status, select, inProgress {Waiting for an Ortres thread} completed {Waited for an Ortres thread} failed {Failed to wait for an Ortres thread} declined {Declined to wait for an Ortres thread} stopped {Stopped waiting for an Ortres thread} other {Waiting for an Ortres thread}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_workflow_stop",
        icon: Icon::Ortres,
        summary: "workflow-stop",
        sentence: msg(
            "{status, select, inProgress {Stopping a workflow} completed {Requested a stop for a workflow} failed {Failed to stop a workflow} declined {Declined to stop a workflow} stopped {Stopped stopping a workflow} other {Stopping a workflow}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_background_wait",
        icon: Icon::Ortres,
        summary: "background-wait",
        sentence: msg(
            "{status, select, inProgress {Updating background waits} completed {Updated background waits} failed {Failed to update background waits} declined {Declined to update background waits} stopped {Stopped updating background waits} other {Updating background waits}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_interrupt",
        icon: Icon::Ortres,
        summary: "thread-interrupt",
        sentence: "{status, select, inProgress {Interrupting an Ortres thread} completed {Requested an interrupt of an Ortres thread} failed {Failed to interrupt an Ortres thread} declined {Declined to interrupt an Ortres thread} stopped {Stopped interrupting an Ortres thread} other {Interrupting an Ortres thread}}",
        pull_request: None,
    },
    OwnTool {
        name: "t3_worktree_handoff",
        icon: Icon::Ortres,
        summary: "worktree-handoff",
        sentence: msg(
            "{status, select, inProgress {Handing off thread to a git worktree} completed {Handed off thread to a git worktree} failed {Failed to hand off thread to a git worktree} declined {Declined to hand off thread to a git worktree} stopped {Stopped handing off thread to a git worktree} other {Handing off thread to a git worktree}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_worktree_status",
        icon: Icon::Ortres,
        summary: "worktree-status",
        sentence: msg(
            "{status, select, inProgress {Getting thread worktree status} completed {Got thread worktree status} failed {Failed to get thread worktree status} declined {Declined to get thread worktree status} stopped {Stopped getting thread worktree status} other {Getting thread worktree status}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_status",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Getting preview browser status} completed {Got preview browser status} failed {Failed to get preview browser status} declined {Declined to get preview browser status} stopped {Stopped getting preview browser status} other {Getting preview browser status}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_open",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Opening a page in the preview browser} completed {Opened a page in the preview browser} failed {Failed to open a page in the preview browser} declined {Declined to open a page in the preview browser} stopped {Stopped opening a page in the preview browser} other {Opening a page in the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_navigate",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Navigating the preview browser} completed {Navigated the preview browser} failed {Failed to navigate the preview browser} declined {Declined to navigate the preview browser} stopped {Stopped navigating the preview browser} other {Navigating the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_dialog",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Responding to a preview browser dialog} completed {Responded to a preview browser dialog} failed {Failed to respond to a preview browser dialog} declined {Declined to respond to a preview browser dialog} stopped {Stopped responding to a preview browser dialog} other {Responding to a preview browser dialog}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_snapshot",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Taking a snapshot of the preview page} completed {Took a snapshot of the preview page} failed {Failed to take a snapshot of the preview page} declined {Declined to take a snapshot of the preview page} stopped {Stopped taking a snapshot of the preview page} other {Taking a snapshot of the preview page}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_act",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Using the preview browser} completed {Used the preview browser} failed {Failed to use the preview browser} declined {Declined to use the preview browser} stopped {Stopped using the preview browser} other {Using the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_click",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Clicking in the preview browser} completed {Clicked in the preview browser} failed {Failed to click in the preview browser} declined {Declined to click in the preview browser} stopped {Stopped clicking in the preview browser} other {Clicking in the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_press",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Pressing a key in the preview browser} completed {Pressed a key in the preview browser} failed {Failed to press a key in the preview browser} declined {Declined to press a key in the preview browser} stopped {Stopped pressing a key in the preview browser} other {Pressing a key in the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_type",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Typing in the preview browser} completed {Typed in the preview browser} failed {Failed to type in the preview browser} declined {Declined to type in the preview browser} stopped {Stopped typing in the preview browser} other {Typing in the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_hover",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Hovering in the preview browser} completed {Hovered in the preview browser} failed {Failed to hover in the preview browser} declined {Declined to hover in the preview browser} stopped {Stopped hovering in the preview browser} other {Hovering in the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_select",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Choosing an option in the preview browser} completed {Chose an option in the preview browser} failed {Failed to choose an option in the preview browser} declined {Declined to choose an option in the preview browser} stopped {Stopped choosing an option in the preview browser} other {Choosing an option in the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_drag",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Dragging in the preview browser} completed {Dragged in the preview browser} failed {Failed to drag in the preview browser} declined {Declined to drag in the preview browser} stopped {Stopped dragging in the preview browser} other {Dragging in the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_upload",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Uploading files to the preview browser} completed {Uploaded files to the preview browser} failed {Failed to upload files to the preview browser} declined {Declined to upload files to the preview browser} stopped {Stopped uploading files to the preview browser} other {Uploading files to the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_scroll",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Scrolling the preview browser} completed {Scrolled the preview browser} failed {Failed to scroll the preview browser} declined {Declined to scroll the preview browser} stopped {Stopped scrolling the preview browser} other {Scrolling the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_resize",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Resizing the preview browser} completed {Resized the preview browser} failed {Failed to resize the preview browser} declined {Declined to resize the preview browser} stopped {Stopped resizing the preview browser} other {Resizing the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_evaluate",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Evaluating script in the preview browser} completed {Evaluated script in the preview browser} failed {Failed to evaluate script in the preview browser} declined {Declined to evaluate script in the preview browser} stopped {Stopped evaluating script in the preview browser} other {Evaluating script in the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_wait_for",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Waiting for the preview page} completed {Waited for the preview page} failed {Failed to wait for the preview page} declined {Declined to wait for the preview page} stopped {Stopped waiting for the preview page} other {Waiting for the preview page}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_set_appearance",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Setting preview browser appearance} completed {Set preview browser appearance} failed {Failed to set preview browser appearance} declined {Declined to set preview browser appearance} stopped {Stopped setting preview browser appearance} other {Setting preview browser appearance}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_recording_start",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Starting recording the preview browser} completed {Started recording the preview browser} failed {Failed to start recording the preview browser} declined {Declined to start recording the preview browser} stopped {Stopped starting recording the preview browser} other {Starting recording the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "preview_recording_stop",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Stopping recording the preview browser} completed {Stopped recording the preview browser} failed {Failed to stop recording the preview browser} declined {Declined to stop recording the preview browser} stopped {Stopped stopping recording the preview browser} other {Stopping recording the preview browser}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "device_list",
        icon: Icon::Device,
        summary: "device",
        sentence: msg(
            "{status, select, inProgress {Listing simulators and emulators} completed {Listed simulators and emulators} failed {Failed to list simulators and emulators} declined {Declined to list simulators and emulators} stopped {Stopped listing simulators and emulators} other {Listing simulators and emulators}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "device_open",
        icon: Icon::Device,
        summary: "device",
        sentence: msg(
            "{status, select, inProgress {Opening a device in the Device panel} completed {Opened a device in the Device panel} failed {Failed to open a device in the Device panel} declined {Declined to open a device in the Device panel} stopped {Stopped opening a device in the Device panel} other {Opening a device in the Device panel}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "device_screenshot",
        icon: Icon::Device,
        summary: "device",
        sentence: msg(
            "{status, select, inProgress {Taking a screenshot of the device} completed {Took a screenshot of the device} failed {Failed to take a screenshot of the device} declined {Declined to take a screenshot of the device} stopped {Stopped taking a screenshot of the device} other {Taking a screenshot of the device}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "device_close",
        icon: Icon::Device,
        summary: "device",
        sentence: msg(
            "{status, select, inProgress {Closing a device} completed {Closed a device} failed {Failed to close a device} declined {Declined to close a device} stopped {Stopped closing a device} other {Closing a device}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "run_scheduled_task_now",
        icon: Icon::Ortres,
        summary: "schedule-run",
        sentence: msg(
            "{status, select, inProgress {Running a scheduled task} completed {Requested a run of a scheduled task} failed {Failed to run a scheduled task} declined {Declined to run a scheduled task} stopped {Stopped running a scheduled task} other {Running a scheduled task}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_queue",
        icon: Icon::Ortres,
        summary: "queue-edit",
        sentence: msg(
            "{status, select, inProgress {Managing queued messages} completed {Managed queued messages} failed {Failed to manage queued messages} declined {Declined to manage queued messages} stopped {Stopped managing queued messages} other {Managing queued messages}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_pending_request",
        icon: Icon::Ortres,
        summary: "question-respond",
        sentence: msg(
            "{status, select, inProgress {Handling pending questions} completed {Handled pending questions} failed {Failed to handle pending questions} declined {Declined to handle pending questions} stopped {Stopped handling pending questions} other {Handling pending questions}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_workflow",
        icon: Icon::Ortres,
        summary: "thread-send",
        sentence: "{status, select, inProgress {Using workflow runs} completed {Used workflow runs} failed {Failed to use workflow runs} declined {Declined to use workflow runs} stopped {Stopped using workflow runs} other {Using workflow runs}}",
        pull_request: None,
    },
    OwnTool {
        name: "t3_submit_output",
        icon: Icon::Ortres,
        summary: "thread-send",
        sentence: "{status, select, inProgress {Submitting the result} completed {Submitted the result} failed {Failed to submit the result} declined {Declined to submit the result} stopped {Stopped submitting the result} other {Submitting the result}}",
        pull_request: None,
    },
    OwnTool {
        name: "t3_queue_list",
        icon: Icon::Ortres,
        summary: "queue-list",
        sentence: msg(
            "{status, select, inProgress {Listing queued messages} completed {Listed queued messages} failed {Failed to list queued messages} declined {Declined to list queued messages} stopped {Stopped listing queued messages} other {Listing queued messages}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_queue_read",
        icon: Icon::Ortres,
        summary: "queue-read",
        sentence: msg(
            "{status, select, inProgress {Reading a queued message} completed {Read a queued message} failed {Failed to read a queued message} declined {Declined to read a queued message} stopped {Stopped reading a queued message} other {Reading a queued message}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_queue_edit",
        icon: Icon::Ortres,
        summary: "queue-edit",
        sentence: msg(
            "{status, select, inProgress {Editing a queued message} completed {Edited a queued message} failed {Failed to edit a queued message} declined {Declined to edit a queued message} stopped {Stopped editing a queued message} other {Editing a queued message}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_queue_cancel",
        icon: Icon::Ortres,
        summary: "queue-cancel",
        sentence: msg(
            "{status, select, inProgress {Canceling a queued run} completed {Requested cancellation of a queued run} failed {Failed to cancel a queued run} declined {Declined to cancel a queued run} stopped {Stopped canceling a queued run} other {Canceling a queued run}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_queue_reorder",
        icon: Icon::Ortres,
        summary: "queue-reorder",
        sentence: msg(
            "{status, select, inProgress {Reordering a queued run} completed {Reordered a queued run} failed {Failed to reorder a queued run} declined {Declined to reorder a queued run} stopped {Stopped reordering a queued run} other {Reordering a queued run}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_queue_promote_to_steer",
        icon: Icon::Ortres,
        summary: "queue-steer",
        sentence: msg(
            "{status, select, inProgress {Steering with a queued message} completed {Requested steering with a queued message} failed {Failed to steer with a queued message} declined {Declined to steer with a queued message} stopped {Stopped steering with a queued message} other {Steering with a queued message}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_pending_request_list",
        icon: Icon::Ortres,
        summary: "question-list",
        sentence: msg(
            "{status, select, inProgress {Listing pending questions} completed {Listed pending questions} failed {Failed to list pending questions} declined {Declined to list pending questions} stopped {Stopped listing pending questions} other {Listing pending questions}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_pending_request_read",
        icon: Icon::Ortres,
        summary: "question-read",
        sentence: msg(
            "{status, select, inProgress {Reading pending questions} completed {Read pending questions} failed {Failed to read pending questions} declined {Declined to read pending questions} stopped {Stopped reading pending questions} other {Reading pending questions}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_pending_request_respond",
        icon: Icon::Ortres,
        summary: "question-respond",
        sentence: msg(
            "{status, select, inProgress {Answering pending questions} completed {Answered pending questions} failed {Failed to answer pending questions} declined {Declined to answer pending questions} stopped {Stopped answering pending questions} other {Answering pending questions}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_configuration",
        icon: Icon::Ortres,
        summary: "thread-configuration",
        sentence: msg(
            "{status, select, inProgress {Reading thread configuration} completed {Read thread configuration} failed {Failed to read thread configuration} declined {Declined to read thread configuration} stopped {Stopped reading thread configuration} other {Reading thread configuration}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_configure",
        icon: Icon::Ortres,
        summary: "thread-configure",
        sentence: msg(
            "{status, select, inProgress {Using thread model settings} completed {Used thread model settings} failed {Failed to use thread model settings} declined {Declined to use thread model settings} stopped {Stopped using thread model settings} other {Using thread model settings}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_transfer",
        icon: Icon::Ortres,
        summary: "thread-fork",
        sentence: msg(
            "{status, select, inProgress {Using thread transfers} completed {Used thread transfers} failed {Failed to use thread transfers} declined {Declined to use thread transfers} stopped {Stopped using thread transfers} other {Using thread transfers}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_fork",
        icon: Icon::Ortres,
        summary: "thread-fork",
        sentence: msg(
            "{status, select, inProgress {Forking this thread} completed {Requested a fork of this thread} failed {Failed to fork this thread} declined {Declined to fork this thread} stopped {Stopped forking this thread} other {Forking this thread}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_merge_back",
        icon: Icon::Ortres,
        summary: "thread-merge",
        sentence: msg(
            "{status, select, inProgress {Merging thread context} completed {Requested a merge of thread context} failed {Failed to merge thread context} declined {Declined to merge thread context} stopped {Stopped merging thread context} other {Merging thread context}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_search",
        icon: Icon::Ortres,
        summary: "thread-search",
        sentence: msg(
            "{status, select, inProgress {Searching thread content} completed {Searched thread content} failed {Failed to search thread content} declined {Declined to search thread content} stopped {Stopped searching thread content} other {Searching thread content}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_transfers",
        icon: Icon::Ortres,
        summary: "thread-transfers",
        sentence: msg(
            "{status, select, inProgress {Reading thread transfers} completed {Read thread transfers} failed {Failed to read thread transfers} declined {Declined to read thread transfers} stopped {Stopped reading thread transfers} other {Reading thread transfers}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_organize",
        icon: Icon::Ortres,
        summary: "thread-organize",
        sentence: msg(
            "{status, select, inProgress {Organizing a thread} completed {Organized a thread} failed {Failed to organize a thread} declined {Declined to organize a thread} stopped {Stopped organizing a thread} other {Organizing a thread}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_update",
        icon: Icon::Ortres,
        summary: "thread-update",
        sentence: msg(
            "{status, select, inProgress {Updating Ortres thread metadata} completed {Updated Ortres thread metadata} failed {Failed to update Ortres thread metadata} declined {Declined to update Ortres thread metadata} stopped {Stopped updating Ortres thread metadata} other {Updating Ortres thread metadata}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_worktree_list",
        icon: Icon::Ortres,
        summary: "worktree-list",
        sentence: msg(
            "{status, select, inProgress {Listing workspace branches} completed {Listed workspace branches} failed {Failed to list workspace branches} declined {Declined to list workspace branches} stopped {Stopped listing workspace branches} other {Listing workspace branches}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_preview_list",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Listing preview tabs} completed {Listed preview tabs} failed {Failed to list preview tabs} declined {Declined to list preview tabs} stopped {Stopped listing preview tabs} other {Listing preview tabs}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_preview_close",
        icon: Icon::Browser,
        summary: "browser",
        sentence: msg(
            "{status, select, inProgress {Closing a preview tab} completed {Closed a preview tab} failed {Failed to close a preview tab} declined {Declined to close a preview tab} stopped {Stopped closing a preview tab} other {Closing a preview tab}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_environment_read",
        icon: Icon::Ortres,
        summary: "environment-read",
        sentence: msg(
            "{status, select, inProgress {Reading environment preferences} completed {Read environment preferences} failed {Failed to read environment preferences} declined {Declined to read environment preferences} stopped {Stopped reading environment preferences} other {Reading environment preferences}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_environment_links",
        icon: Icon::Ortres,
        summary: "environment-links",
        sentence: msg(
            "{status, select, inProgress {Listing linked environments} completed {Listed linked environments} failed {Failed to list linked environments} declined {Declined to list linked environments} stopped {Stopped listing linked environments} other {Listing linked environments}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_environment_link",
        icon: Icon::Ortres,
        summary: "environment-link",
        sentence: msg(
            "{status, select, inProgress {Asking to link an environment} completed {Asked to link an environment} failed {Failed to ask to link an environment} declined {Declined to ask to link an environment} stopped {Stopped asking to link an environment} other {Asking to link an environment}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_environment_unlink",
        icon: Icon::Ortres,
        summary: "environment-unlink",
        sentence: msg(
            "{status, select, inProgress {Forgetting a linked environment} completed {Forgot a linked environment} failed {Failed to forget a linked environment} declined {Declined to forget a linked environment} stopped {Stopped forgetting a linked environment} other {Forgetting a linked environment}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_environment_preferences_update",
        icon: Icon::Ortres,
        summary: "environment-update",
        sentence: msg(
            "{status, select, inProgress {Updating environment preferences} completed {Updated environment preferences} failed {Failed to update environment preferences} declined {Declined to update environment preferences} stopped {Stopped updating environment preferences} other {Updating environment preferences}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_theme_read",
        icon: Icon::Ortres,
        summary: "theme-read",
        sentence: msg(
            "{status, select, inProgress {Reading themes} completed {Read themes} failed {Failed to read themes} declined {Declined to read themes} stopped {Stopped reading themes} other {Reading themes}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_theme_set",
        icon: Icon::Ortres,
        summary: "theme-set",
        sentence: msg(
            "{status, select, inProgress {Setting the theme} completed {Set the theme} failed {Failed to set the theme} declined {Declined to set the theme} stopped {Stopped setting the theme} other {Setting the theme}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_launch",
        icon: Icon::Ortres,
        summary: "thread-create",
        sentence: msg(
            "{status, select, inProgress {Launching a project thread} completed {Launched a project thread} failed {Failed to launch a project thread} declined {Declined to launch a project thread} stopped {Stopped launching a project thread} other {Launching a project thread}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_project_list",
        icon: Icon::Ortres,
        summary: "project-list",
        sentence: msg(
            "{status, select, inProgress {Listing projects} completed {Listed projects} failed {Failed to list projects} declined {Declined to list projects} stopped {Stopped listing projects} other {Listing projects}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_project_read",
        icon: Icon::Ortres,
        summary: "project-read",
        sentence: msg(
            "{status, select, inProgress {Reading a project} completed {Read a project} failed {Failed to read a project} declined {Declined to read a project} stopped {Stopped reading a project} other {Reading a project}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_project_create",
        icon: Icon::Ortres,
        summary: "project-create",
        sentence: msg(
            "{status, select, inProgress {Registering a project} completed {Registered a project} failed {Failed to register a project} declined {Declined to register a project} stopped {Stopped registering a project} other {Registering a project}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_project_update",
        icon: Icon::Ortres,
        summary: "project-update",
        sentence: msg(
            "{status, select, inProgress {Updating a project} completed {Updated a project} failed {Failed to update a project} declined {Declined to update a project} stopped {Stopped updating a project} other {Updating a project}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_project_delete",
        icon: Icon::Ortres,
        summary: "project-delete",
        sentence: msg(
            "{status, select, inProgress {Deleting a project} completed {Deleted a project} failed {Failed to delete a project} declined {Declined to delete a project} stopped {Stopped deleting a project} other {Deleting a project}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_project_clone",
        icon: Icon::Ortres,
        summary: "project-clone",
        sentence: msg(
            "{status, select, inProgress {Cloning a repository} completed {Cloned a repository} failed {Failed to clone a repository} declined {Declined to clone a repository} stopped {Stopped cloning a repository} other {Cloning a repository}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_attachment_prepare_upload",
        icon: Icon::Ortres,
        summary: "attachment-prepare",
        sentence: msg(
            "{status, select, inProgress {Preparing an attachment upload} completed {Prepared an attachment upload} failed {Failed to prepare an attachment upload} declined {Declined to prepare an attachment upload} stopped {Stopped preparing an attachment upload} other {Preparing an attachment upload}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_attachment_discard",
        icon: Icon::Ortres,
        summary: "attachment-discard",
        sentence: msg(
            "{status, select, inProgress {Discarding a pending attachment} completed {Discarded a pending attachment} failed {Failed to discard a pending attachment} declined {Declined to discard a pending attachment} stopped {Stopped discarding a pending attachment} other {Discarding a pending attachment}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "t3_thread_send_attachments",
        icon: Icon::Ortres,
        summary: "attachment-send",
        sentence: msg(
            "{status, select, inProgress {Sending attachments} completed {Sent attachments} failed {Failed to send attachments} declined {Declined to send attachments} stopped {Stopped sending attachments} other {Sending attachments}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "html_preview",
        icon: Icon::Ortres,
        summary: "html-preview",
        sentence: msg(
            "{status, select, inProgress {Previewing an HTML page} completed {Previewed an HTML page} failed {Failed to preview an HTML page} declined {Declined to preview an HTML page} stopped {Stopped previewing an HTML page} other {Previewing an HTML page}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "html_render",
        icon: Icon::Ortres,
        summary: "html-render",
        sentence: msg(
            "{status, select, inProgress {Rendering an HTML page} completed {Rendered an HTML page} failed {Failed to render an HTML page} declined {Declined to render an HTML page} stopped {Stopped rendering an HTML page} other {Rendering an HTML page}}",
        ),
        pull_request: None,
    },
    OwnTool {
        name: "send_to_user",
        icon: Icon::Ortres,
        summary: "send-to-user",
        sentence: msg(
            "{status, select, inProgress {Sending a message} completed {Sent a message} failed {Failed to send a message} declined {Declined to send a message} stopped {Stopped sending a message} other {Sending a message}}",
        ),
        pull_request: None,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sentence_has_a_branch_for_each_status() {
        for tool in OWN_TOOLS {
            for status in ["inProgress", "completed", "failed", "stopped"] {
                for message in [Some(tool.sentence), tool.pull_request]
                    .into_iter()
                    .flatten()
                {
                    assert!(message.contains(&format!("{status} {{")), "{}", tool.name);
                    assert!(select(message, status).is_some_and(|text| !text.is_empty()));
                }
            }
        }
    }

    #[test]
    fn knows_its_tools_under_every_prefix() {
        for (name, tool) in [
            ("mcp__t3_code__preview_snapshot", Some("preview_snapshot")),
            (
                "mcp__t3-code-direct__t3_thread_read",
                Some("t3_thread_read"),
            ),
            ("T3-code.preview_click", Some("preview_click")),
            ("t3-code · preview_click completed", Some("preview_click")),
            ("t3_code/preview_click", Some("preview_click")),
            ("t3-code_preview_click", Some("preview_click")),
            ("mcp_t3-code_delegate_task", Some("delegate_task")),
            ("t3-code-a_b_t3_thread_read", Some("t3_thread_read")),
            ("preview_click", Some("preview_click")),
            ("mcp__github__preview_click", None),
            ("mcp__t3-code__unknown", None),
            ("other_preview_click", None),
            ("Đọc complete", None),
        ] {
            assert_eq!(find(name, None).map(|tool| tool.name), tool, "{name}");
        }
    }

    #[test]
    fn picks_the_branch_of_a_status() {
        let message = "{status, select, completed {Linked {changeRequest}} other {Linking}}";
        assert_eq!(select(message, "completed"), Some("Linked {changeRequest}"));
        assert_eq!(select(message, "idle"), Some("Linking"));
        assert_eq!(select("Linked", "completed"), None);
    }

    #[test]
    fn an_action_tool_shows_as_the_tool_of_its_action() {
        let name = |tool, action| find(tool, action).map(|tool| tool.name);
        assert_eq!(name("preview_act", Some("click")), Some("preview_click"));
        assert_eq!(name("t3_queue", Some("no such")), Some("t3_queue"));
        assert_eq!(
            name("t3_thread_transfer", Some("fork")),
            Some("t3_thread_fork")
        );
        assert_eq!(name("not_ours", None), None);
    }
}
