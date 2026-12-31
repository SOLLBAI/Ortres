use core::prelude::v1::test;

use super::*;

#[derive(Default)]
struct Calls {
    log: Vec<String>,
}

impl Callbacks for Calls {
    fn change_state(&mut self, state: String) {
        self.log.push(format!("state:{state}"));
    }
    fn save_title(&mut self, title: String) {
        self.log.push(format!("title:{title}"));
    }
    fn save_description(&mut self, body: String) {
        self.log.push(format!("body:{body}"));
    }
    fn set_labels(&mut self, labels: Vec<String>) {
        self.log.push(format!("labels:{}", labels.join(",")));
    }
    fn set_assignees(&mut self, logins: Vec<String>) {
        self.log.push(format!("assignees:{}", logins.join(",")));
    }
    fn post_comment(&mut self, body: String) {
        self.log.push(format!("comment:{body}"));
    }
    fn load_older_comments(&mut self, cursor: String) {
        self.log.push(format!("older:{cursor}"));
    }
    fn refresh(&mut self) {
        self.log.push("refresh".into());
    }
    fn open_on_provider(&mut self, url: String) {
        self.log.push(format!("open:{url}"));
    }
    fn open_linked_thread(&mut self, thread: String) {
        self.log.push(format!("thread:{thread}"));
    }
    fn link_thread(&mut self, thread: String) {
        self.log.push(format!("link:{thread}"));
    }
    fn unlink_thread(&mut self, thread: String) {
        self.log.push(format!("unlink:{thread}"));
    }
    fn open_pull_request(&mut self, url: String) {
        self.log.push(format!("pr:{url}"));
    }
    fn open_palette(&mut self, query: String) {
        self.log.push(format!("palette:{query}"));
    }
    fn start_thread(&mut self) {
        self.log.push("start-thread".into());
    }
}

#[test]
fn fixture_shows_content_in_web_order() {
    let mut screen = Screen::new(load_fixture());
    assert_eq!(screen.view_state(), ViewState::Ready);
    assert_eq!(screen.state_label(), "Open");
    assert_eq!(screen.state_aria(), "Issue state, Open");
    assert_eq!(screen.open_on_provider_aria(), "Open #12 on GitHub");
    assert!(
        screen
            .description_text()
            .contains("the filters people use most")
    );
    assert_eq!(screen.activity_title(), "Activity (3)");
    let visible = screen.visible_comments();
    let comments: Vec<&str> = visible.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(comments, vec!["c3", "c2", "c1"]);
    assert_eq!(screen.linked_pull_requests()[0].number, 15);
    assert_eq!(screen.linked_threads_label(), "Linked from 1 thread");
    assert_eq!(
        screen.linked_threads_hint(),
        "Linked from 1 thread. Search in the command palette."
    );
    screen.start_edit_title();
    assert_eq!(
        screen.editing_title.as_deref(),
        Some("Add saved views to the issue list")
    );
}

#[test]
fn states_cover_loading_empty_failed_no_permission_disconnected_not_found() {
    for (mutate, expected) in [
        (
            Box::new(|f: &mut Fixture| f.loading = true) as Box<dyn Fn(&mut Fixture)>,
            ViewState::Loading,
        ),
        (Box::new(|f| f.can_read = false), ViewState::NoPermission),
        (
            Box::new(|f| f.connection = "disconnected".into()),
            ViewState::Disconnected,
        ),
        (
            Box::new(|f| f.connection = "not-found".into()),
            ViewState::NotFound,
        ),
        (Box::new(|f| f.issue = None), ViewState::Empty),
    ] {
        let mut fixture = load_fixture();
        mutate(&mut fixture);
        assert_eq!(Screen::new(fixture).view_state(), expected);
    }
    let mut fixture = load_fixture();
    fixture.failed = true;
    fixture.error = Some("timeout".into());
    assert_eq!(
        Screen::new(fixture).view_state(),
        ViewState::Failed("timeout".into())
    );
    let mut fixture = load_fixture();
    fixture.connection = "offline".into();
    assert_eq!(Screen::new(fixture.clone()).view_state(), ViewState::Ready);
    fixture.issue = None;
    assert_eq!(Screen::new(fixture).view_state(), ViewState::Disconnected);
}

#[test]
fn body_and_label_colors_follow_rules() {
    assert_eq!(visible_body("  hi  "), Some("hi"));
    assert_eq!(visible_body(" \n "), None);
    assert_eq!(
        pull_request_label_color(Some(" #ABCdef ")).as_deref(),
        Some("#abcdef")
    );
    assert_eq!(pull_request_label_color(Some("#fff")), None);
    let mut screen = Screen::new(load_fixture());
    screen.fixture.issue.as_mut().unwrap().body = "   ".into();
    assert_eq!(screen.description_text(), "_No description provided._");
    assert_eq!(screen.label_choices()[2].color, None);
}

#[test]
fn title_and_description_edit_save_cancel_and_failure() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.start_edit_title();
    screen.edit_title_draft("  New title  ".into());
    screen.save_title(&mut calls);
    assert_eq!(calls.log, vec!["title:New title"]);
    screen.finish_title(false, None);
    assert_eq!(
        screen.issue().unwrap().title,
        "Add saved views to the issue list"
    );
    assert!(matches!(screen.notice, Some(Notice::Error { .. })));
    screen.notice = None;
    screen.save_title(&mut calls);
    screen.finish_title(true, None);
    assert_eq!(screen.issue().unwrap().title, "New title");
    assert!(screen.editing_title.is_none());
    screen.start_edit_body();
    screen.edit_body_draft("Changed".into());
    screen.save_body(&mut calls);
    screen.finish_body(true, None);
    assert_eq!(screen.issue().unwrap().body, "Changed");
    screen.start_edit_body();
    screen.edit_body_draft("Other".into());
    screen.cancel_body();
    assert!(screen.editing_body.is_none());
    screen.fixture.can_edit = false;
    screen.start_edit_title();
    assert!(screen.editing_title.is_none());
}

#[test]
fn read_only_and_blocked_reasons() {
    let mut screen = Screen::new(load_fixture());
    assert!(screen.can_comment());
    assert!(screen.can_edit());
    assert!(screen.labels_blocked_reason().is_none());
    screen.fixture.permissions.labels_blocked = Some("Need triage".into());
    assert_eq!(
        screen.labels_blocked_reason().as_deref(),
        Some("Need triage")
    );
    screen.fixture.can_operate = false;
    assert_eq!(
        screen.labels_blocked_reason().as_deref(),
        Some("Changing labels needs triage access on this tracker.")
    );
    assert_eq!(
        screen.assignees_blocked_reason().as_deref(),
        Some("Changing assignees needs triage access on this tracker.")
    );
    assert_eq!(
        screen.comment_blocked_reason().as_deref(),
        Some("You cannot comment here.")
    );
    let mut calls = Calls::default();
    screen.toggle_state(&mut calls);
    screen.toggle_label("feature", &mut calls);
    screen.toggle_assignee("alice", &mut calls);
    screen.post_comment(&mut calls);
    assert!(calls.log.is_empty());
}

#[test]
fn state_is_toggled_and_failures_are_not_silent() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.toggle_state(&mut calls);
    assert_eq!(calls.log, vec!["state:closed"]);
    screen.finish_state(false, None);
    assert_eq!(screen.state_label(), "Open");
    assert!(screen.notice.is_some());
    screen.toggle_state(&mut calls);
    screen.set_state("closed");
    screen.finish_state(true, None);
    assert_eq!(screen.state_label(), "Closed");
    assert_eq!(
        screen
            .issue()
            .and_then(|issue| issue.state_reason.as_deref()),
        Some("completed")
    );
}

#[test]
fn label_and_assignee_choices_search_and_toggle() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.toggle_label("bug", &mut calls);
    assert_eq!(calls.log, vec!["labels:feature,needs triage,bug"]);
    screen.finish_labels(Some(vec!["feature".into(), "bug".into()]), true, None);
    assert_eq!(screen.issue().unwrap().labels.len(), 2);
    assert_eq!(
        screen.issue().unwrap().labels[1].color.as_deref(),
        Some("#d73a4a")
    );
    screen.finish_labels(None, false, None);
    assert!(screen.notice.is_some());
    screen.label_query = "bug".into();
    assert_eq!(screen.label_choices().len(), 1);
    screen.people_query = "carol".into();
    assert_eq!(screen.people_choices()[0].login, "carol");
    screen.people_query = "alice".into();
    screen.toggle_assignee("alice", &mut calls);
    assert_eq!(calls.log.last().unwrap(), "assignees:bob");
    screen.finish_assignees(None, false, None);
    assert!(screen.notice.is_some());
}

#[test]
fn comments_merge_dedupe_page_and_post() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.request_older(&mut calls);
    assert_eq!(calls.log, vec!["older:older-1"]);
    assert!(screen.loading_older);
    let older = Comment {
        id: "c0".into(),
        body: "old".into(),
        created_at: "2026-01-01T09:00:00Z".into(),
        ..Comment::default()
    };
    let dup = screen.fixture.comments[0].clone();
    screen.finish_older_load(Some(vec![older, dup]), None, true);
    assert_eq!(screen.fixture.comments.len(), 4);
    assert_eq!(screen.visible_comments()[3].id, "c0");
    assert!(!screen.loading_older);
    assert!(!screen.has_older_comments());
    screen.finish_older_load(None, None, false);
    assert!(matches!(screen.notice, Some(Notice::Error { .. })));
    screen.notice = None;
    screen.comment_draft = "  New comment  ".into();
    screen.post_comment(&mut calls);
    assert_eq!(calls.log.last().unwrap(), "comment:New comment");
    assert!(screen.posting_comment);
    screen.finish_comment(
        Some(Comment {
            id: "c4".into(),
            body: "New comment".into(),
            created_at: "2026-01-01T13:00:00Z".into(),
            ..Comment::default()
        }),
        true,
        None,
    );
    assert_eq!(screen.visible_comments()[0].id, "c4");
    assert_eq!(screen.activity_title(), "Activity (4)");
    assert!(screen.comment_draft.is_empty());
    assert!(!screen.posting_comment);
}

#[test]
fn linked_threads_link_pick_and_unlink() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    assert_eq!(screen.link_action_label(), "Link to this thread");
    screen.link_action(&mut calls);
    assert_eq!(calls.log, vec!["link:thread-2"]);
    screen.finish_link(false, true, None);
    assert!(screen.linked_here());
    assert_eq!(screen.link_action_label(), "Unlink from this thread");
    assert_eq!(screen.link_action_aria(), "Unlink from thread");
    screen.link_action(&mut calls);
    assert_eq!(calls.log.last().unwrap(), "unlink:thread-2");
    screen.finish_link(true, false, None);
    assert!(screen.linked_here());
    assert!(matches!(screen.notice, Some(Notice::Error { .. })));
    screen.notice = None;
    screen.fixture.current_thread = None;
    screen.link_action(&mut calls);
    assert!(screen.link_picker.open);
    screen.pick_thread("thread-9".into(), &mut calls);
    assert_eq!(calls.log.last().unwrap(), "link:thread-9");
    screen.finish_link(false, true, None);
    assert!(!screen.link_picker.open);
    screen.open_linked_threads_in_palette(&mut calls);
    assert!(calls.log.last().unwrap().starts_with("palette:"));
}

#[test]
fn linked_threads_hide_hidden_and_handle_unknown_relation() {
    let mut screen = Screen::new(load_fixture());
    screen.fixture.linked_threads[0].hidden = true;
    assert_eq!(screen.linked_threads().len(), 0);
    assert_eq!(screen.linked_threads_label(), "Linked threads");
    screen.linked_threads_known = false;
    assert_eq!(screen.linked_threads().len(), 1);
    assert_eq!(screen.linked_threads_label(), "Linked from 1 thread");
    let mut fixture = load_fixture();
    fixture.linked_threads = vec![
        LinkedThread {
            id: "a".into(),
            title: "A".into(),
            archived: false,
            hidden: false,
        },
        LinkedThread {
            id: "b".into(),
            title: "B".into(),
            archived: false,
            hidden: false,
        },
    ];
    let screen = Screen::new(fixture);
    assert_eq!(screen.linked_threads_label(), "Linked from 2 threads");
}

#[test]
fn long_comments_only_draw_visible_window() {
    let mut fixture = load_fixture();
    for n in 0..2000 {
        fixture.comments.push(Comment {
            id: format!("bulk-{n}"),
            body: "text".into(),
            created_at: format!("2025-01-01T00:00:{:02}Z", n % 60),
            ..Comment::default()
        });
    }
    let mut screen = Screen::new(fixture);
    assert_eq!(screen.visible_comments().len(), VISIBLE_COMMENTS);
    let mut calls = Calls::default();
    screen.fixture.comments_next_cursor = None;
    screen.request_older(&mut calls);
    assert_eq!(screen.visible_comments, VISIBLE_COMMENTS * 2);
}

#[test]
fn refresh_and_readable_failure() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.refresh(&mut calls);
    assert_eq!(calls.log, vec!["refresh"]);
    screen.finish_refresh(false, None);
    assert_eq!(
        screen.notice,
        Some(Notice::Error {
            title: "Could not refresh this issue".into(),
            description: "The tracker refused it.".into()
        })
    );
    assert_eq!(readable_failure(Some(" "), "fallback"), "fallback");
    assert_eq!(readable_failure(Some("bad"), "fallback"), "bad");
}

#[test]
fn strings_match_web_sources() {
    let checks = [
        ("IssueDetailPanel.tsx", "This tracker has no labels."),
        ("IssueDetailPanel.tsx", "The tracker refused it."),
        ("IssueDetailPanel.tsx", "Activity ({count})"),
        ("IssueDetailPanel.tsx", "Could not load this issue"),
        ("IssueThreadLinks.tsx", "Could not unlink the issue"),
        ("IssueThreadLinks.tsx", "Link issue to a thread"),
        ("IssueThreadLinks.tsx", "Unlink from this thread"),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../apps/web/src/components/issue");
    if !root.join("IssueDetailPanel.tsx").exists() {
        return;
    }
    for (file, text) in checks {
        let source = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(source.contains(text), "string no longer matches {file}");
    }
}
