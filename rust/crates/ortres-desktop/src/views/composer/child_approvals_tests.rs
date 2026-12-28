//! The approvals of child threads: which are followed, how they are answered, and that nothing
//! stays subscribed.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use ortres_client::store::{Row, ThreadState};
use ortres_client::thread_commands::CommandError;
use serde_json::{Value, json};

use super::backend::{Reply, Response};
use super::child_approvals::ThreadFeed;
use super::tests::{Window, shows, thread};
use crate::views::sidebar::children_asking_approval;
use crate::views::timeline::tests::state_of;

/// How many child threads are followed, and what each holds.
#[derive(Clone, Default)]
struct Feeds {
    live: Rc<Cell<usize>>,
    opened: Rc<RefCell<Vec<String>>>,
}

struct Feed {
    state: Arc<ThreadState>,
    live: Rc<Cell<usize>>,
}

impl ThreadFeed for Feed {
    fn state(&self) -> Arc<ThreadState> {
        Arc::clone(&self.state)
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.live.set(self.live.get() - 1);
    }
}

fn rows(values: &[Value]) -> Vec<Row> {
    values.iter().cloned().map(Row::from).collect()
}

fn child(id: &str, parent: &str, extra: Value) -> Value {
    let mut row = json!({
        "id": id, "title": format!("Child {id}"), "activityRunStatus": "waiting",
        "lineage": {"parentThreadId": parent, "relationshipToParent": "subagent"},
        "pendingRuntimeRequest": {"kind": "command"},
    });
    if let (Some(row), Value::Object(extra)) = (row.as_object_mut(), extra) {
        row.extend(extra);
    }
    row
}

fn waiting_thread(request: &str) -> ThreadState {
    let mut state = state_of(Vec::new());
    if let Some(projection) = &mut state.projection {
        projection.runtime_requests = Arc::new(rows(&[json!({"id": request, "kind": "command",
            "status": "pending", "responseCapability": {"type": "live"}})]));
        projection.turn_items = Arc::new(rows(&[json!({"id": "i", "type": "approval_request",
            "requestId": request, "prompt": format!("rm {request}")})]));
    }
    state
}

/// Follows what the shell lists under the thread on screen, as `follow_children` does.
fn follow(window: &mut Window, feeds: &Feeds, shell: &[Value]) {
    let shell = rows(shell);
    let opened = window.composer.opened.as_mut().unwrap();
    let asking = children_asking_approval(&shell, &opened.key.0, &opened.key.1);
    opened.children.watch(&asking, |id| {
        feeds.live.set(feeds.live.get() + 1);
        feeds.opened.borrow_mut().push(id.to_owned());
        Box::new(Feed {
            state: Arc::new(waiting_thread(&format!("request-{id}"))),
            live: Rc::clone(&feeds.live),
        })
    });
    opened.children.read();
}

fn button(part: &str, request: &str) -> (&'static str, String, String) {
    ("approval", part.to_owned(), request.to_owned())
}

#[test]
fn asks_for_the_descendants_whose_approval_the_user_answers() {
    let threads = rows(&[
        child("sub", "a", json!({})),
        child("nested", "sub", json!({})),
        child("done", "a", json!({"activityRunStatus": null})),
        child(
            "asks",
            "a",
            json!({"pendingRuntimeRequest": {"kind": "user_input"}}),
        ),
        child(
            "sign-in",
            "a",
            json!({"pendingRuntimeRequest": {"kind": "auth_refresh"}}),
        ),
        child("native", "a", json!({"creationSource": "provider"})),
        child("quiet", "a", json!({"pendingRuntimeRequest": null})),
        child("other", "b", json!({})),
        child(
            "side",
            "a",
            json!({"activityRunStatus": null,
            "lineage": {"parentThreadId": "a", "sideChat": true}}),
        ),
        child(
            "fork",
            "a",
            json!({"lineage": {"parentThreadId": "a", "relationshipToParent": "fork"}}),
        ),
        child(
            "handed",
            "a",
            json!({"lineage": {},
            "delegatedFrom": {"environmentId": "env", "threadId": "a"}}),
        ),
    ]);
    let asking = children_asking_approval(&threads, "env", "a");
    let ids: Vec<&str> = asking.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, ["sub", "side", "handed", "nested"]);
    assert_eq!(asking[0].1, "Child sub");
}

#[test]
fn follows_a_child_only_while_it_asks_and_the_parent_is_on_screen() {
    let mut window = Window::new();
    let feeds = Feeds::default();
    let both = [child("one", "a", json!({})), child("two", "a", json!({}))];
    follow(&mut window, &feeds, &both);
    follow(&mut window, &feeds, &both);
    assert_eq!(*feeds.opened.borrow(), ["one", "two"], "kept, not reopened");
    assert_eq!(feeds.live.get(), 2);

    let answered = child("one", "a", json!({"pendingRuntimeRequest": null}));
    follow(&mut window, &feeds, &[answered, both[1].clone()]);
    assert_eq!(feeds.live.get(), 1);

    window.composer.leave_thread();
    assert_eq!(feeds.live.get(), 0, "left for settings or home");

    follow(&mut window, &feeds, &both);
    assert_eq!(feeds.live.get(), 2);
    window.screen = thread("b");
    window.settle();
    assert_eq!(feeds.live.get(), 0, "another thread is open");

    window.screen = thread("a");
    window.settle();
    follow(&mut window, &feeds, &both);
    window.composer.detach();
    assert_eq!(feeds.live.get(), 0, "the window closed");
}

#[test]
fn a_childs_approval_is_answered_in_the_childs_thread() {
    let mut window = Window::new();
    let feeds = Feeds::default();
    follow(&mut window, &feeds, &[child("one", "a", json!({}))]);
    let output = window.settle();
    assert!(shows(&output, "Approval needed from Child one"));
    assert!(shows(&output, "rm request-one"));
    window.click(button("accept", "request-one"));
    window.click(button("decline", "request-one"));
    let (request, response, mailbox) = window.backend.responses.borrow_mut().remove(0);
    assert!(window.backend.responses.borrow().is_empty(), "one decision");
    assert_eq!(request, "request-one");
    assert!(
        matches!(&response, Response::Approval { decision, feedback: None }
        if decision == "accept")
    );
    let childs = ("env".to_owned(), "one".to_owned());
    assert_eq!(
        *window.backend.answered.borrow(),
        std::slice::from_ref(&childs)
    );

    mailbox.post(Reply::Responded {
        key: childs,
        request_id: request,
        kind: response.kind(),
        result: Err(CommandError::NotConnected),
    });
    let output = window.settle();
    assert!(shows(&output, "Failed to submit approval decision."));
    // The card can be answered again.
    window.click(button("decline", "request-one"));
    assert_eq!(window.backend.responses.borrow().len(), 1);
}

#[test]
fn a_childs_approval_leaves_the_parents_message_alone() {
    let mut window = Window::new();
    let feeds = Feeds::default();
    follow(&mut window, &feeds, &[child("one", "a", json!({}))]);
    window.settle();
    assert!(!window.composer.redirects_turn());
}
