//! What the side chats and subagents below the open thread ask to do, answered from it. From
//! `ChildThreadApprovals.tsx` and `createChildThreadApprovalsAtom`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::*;
use ortres_client::store::{OpenThread, Row, ThreadState};
use ortres_client::thread_requests::{PendingApproval, pending_thread_requests};
use serde_json::Value;

use crate::live::Live;
use crate::screens::thread::composer::draft::Notice;
use crate::screens::thread::composer::state::Composer;

/// A child that asks. The shell says only that it does; what it asks is in its own thread.
pub struct Child {
    pub id: String,
    pub title: String,
    /// Dropping it ends its subscription.
    feed: OpenThread,
    seen: Option<Arc<ThreadState>>,
    pub approvals: Vec<PendingApproval>,
    /// The request whose decision the server refused, and why.
    pub error: Option<(String, Notice)>,
}

fn lineage<'a>(thread: &'a Row, key: &str) -> Option<&'a Value> {
    thread.get("lineage")?.get(key)
}

fn is_side_chat(thread: &Row) -> bool {
    lineage(thread, "sideChat") == Some(&Value::Bool(true))
}

fn is_subagent(thread: &Row) -> bool {
    lineage(thread, "relationshipToParent").and_then(Value::as_str) == Some("subagent")
}

/// `isChildRunLive`
fn is_run_live(thread: &Row) -> bool {
    match thread.get("activityRunStatus") {
        Some(status) => !status.is_null(),
        None => matches!(
            thread.str("status"),
            Some("preparing" | "starting" | "running" | "waiting")
        ),
    }
}

/// The descendants of `parent` whose approval the user answers from it, as (id, title).
pub fn asking<'a>(
    threads: &'a [Row],
    environment_id: &str,
    parent: &str,
) -> Vec<(&'a str, &'a str)> {
    let waiting = waiting(threads, environment_id, parent).into_iter();
    waiting
        .filter(|child| child.approval)
        .map(|child| (child.id, child.title))
        .collect()
}

/// A child that waits on the user.
pub struct Waiting<'a> {
    pub id: &'a str,
    pub title: &'a str,
    /// Otherwise it asks a question.
    pub approval: bool,
    pub side_chat: bool,
}

/// `childThreadInputsAtom`
pub fn waiting<'a>(threads: &'a [Row], environment_id: &str, parent: &str) -> Vec<Waiting<'a>> {
    let mut children: HashMap<&str, Vec<&'a Row>> = HashMap::new();
    for thread in threads {
        let by_lineage = lineage(thread, "parentThreadId")
            .and_then(Value::as_str)
            .filter(|_| is_subagent(thread) || is_side_chat(thread));
        // A task delegated to a linked environment is a child too.
        let delegated = || {
            let from = thread.get("delegatedFrom")?;
            (from.get("environmentId")?.as_str()? == environment_id)
                .then(|| from.get("threadId")?.as_str())?
        };
        if let Some(parent) = by_lineage.or_else(delegated) {
            children.entry(parent).or_default().push(thread);
        }
    }
    let mut seen = HashSet::from([parent]);
    let mut pending = vec![parent];
    let mut asking = Vec::new();
    let mut next = 0;
    while let Some(&parent) = pending.get(next) {
        next += 1;
        for &child in children.get(parent).into_iter().flatten() {
            if !seen.insert(child.id()) {
                continue;
            }
            pending.push(child.id());
            let kind = child
                .get("pendingRuntimeRequest")
                .and_then(|request| request.get("kind")?.as_str())
                .filter(|kind| *kind != "auth_refresh");
            let is_delegated = child
                .get("delegatedFrom")
                .is_some_and(|from| !from.is_null());
            let from_subagent = (is_subagent(child) || is_delegated)
                && child.str("creationSource") != Some("provider")
                && is_run_live(child);
            if let Some(kind) = kind
                && (is_side_chat(child) || from_subagent)
            {
                asking.push(Waiting {
                    id: child.id(),
                    title: child.str("title").unwrap_or_default(),
                    approval: kind != "user_input",
                    side_chat: is_side_chat(child),
                });
            }
        }
    }
    asking
}

impl Composer {
    /// Follows exactly the children that ask now.
    pub fn follow_children(&mut self, cx: &App) {
        let mut held = std::mem::take(&mut self.requests.children);
        let shell = self.shell.clone();
        let threads = shell
            .as_ref()
            .and_then(|shell| shell.snapshot.as_ref())
            .map_or(&[][..], |snapshot| &snapshot.threads);
        let Some(parent) = self.thread_id() else {
            return;
        };
        let asking = asking(threads, self.environment_id(), parent);
        let children = asking.into_iter().filter_map(|(id, title)| {
            let mut child = match held.iter().position(|child| child.id == id) {
                Some(index) => held.swap_remove(index),
                None => Child {
                    id: id.to_owned(),
                    title: String::new(),
                    feed: Live::get(cx)?.open_thread(id)?,
                    seen: None,
                    approvals: Vec::new(),
                    error: None,
                },
            };
            title.clone_into(&mut child.title);
            Some(child)
        });
        self.requests.children = children.collect();
    }

    /// Reads again the children whose threads changed.
    pub fn read_children(&mut self) {
        for child in &mut self.requests.children {
            let state = child.feed.state();
            if (child.seen.as_ref()).is_some_and(|seen| Arc::ptr_eq(seen, &state)) {
                continue;
            }
            if let Some(projection) = &state.projection {
                child.approvals = pending_thread_requests(projection).approvals;
            }
            child.seen = Some(state);
        }
    }
}
