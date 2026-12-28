//! What the side chats and subagents below the open thread ask to do, answered from it. From
//! `ChildThreadApprovals.tsx` and `createChildThreadApprovalsAtom` in the web app.

use std::sync::Arc;

use ortres_client::store::{OpenThread, ThreadState};
use ortres_client::thread_requests::{PendingApproval, pending_thread_requests};

use super::draft::Notice;

/// A followed child thread; dropping it ends its subscription.
pub trait ThreadFeed {
    fn state(&self) -> Arc<ThreadState>;
}

impl ThreadFeed for OpenThread {
    fn state(&self) -> Arc<ThreadState> {
        OpenThread::state(self)
    }
}

/// A child that asks. The shell says only that it does; what it asks is in its own thread.
pub struct Child {
    pub id: String,
    pub title: String,
    feed: Box<dyn ThreadFeed>,
    seen: Option<Arc<ThreadState>>,
    pub approvals: Vec<PendingApproval>,
    /// The request whose decision the server refused, and why.
    pub error: Option<(String, Notice)>,
}

#[derive(Default)]
pub struct Children {
    pub list: Vec<Child>,
}

impl Children {
    /// Follows exactly the children in `asking`, given as (id, title).
    pub fn watch(
        &mut self,
        asking: &[(&str, &str)],
        mut open: impl FnMut(&str) -> Box<dyn ThreadFeed>,
    ) {
        let mut held = std::mem::take(&mut self.list);
        self.list = asking
            .iter()
            .map(|&(id, title)| {
                let kept = held.iter().position(|child| child.id == id);
                let mut child = match kept {
                    Some(index) => held.swap_remove(index),
                    None => Child {
                        id: id.to_owned(),
                        title: String::new(),
                        feed: open(id),
                        seen: None,
                        approvals: Vec::new(),
                        error: None,
                    },
                };
                title.clone_into(&mut child.title);
                child
            })
            .collect();
    }

    /// Reads again the threads that changed.
    pub fn read(&mut self) {
        for child in &mut self.list {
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

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Child> {
        self.list.iter_mut().find(|child| child.id == id)
    }
}
