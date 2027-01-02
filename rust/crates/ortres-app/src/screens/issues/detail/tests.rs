use std::pin::Pin;
use std::sync::{Arc, Mutex};

use core::prelude::v1::test;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
use ortres_client::pull_request_selection::{SelectionDraft, toggle_selection};

use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

/// Answers with the recorded issue and refuses the methods in `refuse`.
#[derive(Default)]
struct Recorded {
    calls: Mutex<Vec<(String, Value)>>,
    refuse: Vec<&'static str>,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        None
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let answer = match method.as_str() {
            _ if self.refuse.contains(&method.as_str()) => Err(RpcError::Disconnected),
            "issues.comments" => Ok(json!({
                "comments": [{
                    "id": "c0", "author": null, "body": "First", "url": null,
                    "createdAt": "2026-02-22T00:00:00Z",
                }],
                "nextCursor": null,
            })),
            _ => Ok(recorded_fixture()),
        };
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async move { answer })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

fn reference() -> IssueRef {
    IssueRef {
        project_id: "project-garden".to_owned(),
        tracker: "github".to_owned(),
        host: Some("github.com".to_owned()),
        scope: "example/garden".to_owned(),
        key: "97".to_owned(),
    }
}

fn open(
    cx: &mut TestAppContext,
    refuse: Vec<&'static str>,
) -> (
    tokio::runtime::Runtime,
    Arc<Recorded>,
    WindowHandle<IssueScreen>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        refuse,
        ..Recorded::default()
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::with_data(Arc::new(data)));
    });
    let window = cx
        .add_window(|window, cx| IssueScreen::live(Theme::light(), Some(reference()), window, cx));
    cx.run_until_parked();
    (runtime, server, window)
}

fn detail() -> Detail {
    serde_json::from_value(recorded_fixture()).unwrap()
}

fn sent(server: &Recorded, method: &str) -> Value {
    let calls = server.calls.lock().unwrap();
    let found = calls.iter().rev().find(|(it, _)| it == method);
    found.map(|(_, payload)| payload.clone()).unwrap()
}

#[gpui_kit::test]
fn an_unsent_comment_survives_rebuilding_the_issue_page(cx: &mut TestAppContext) {
    let folder = std::env::temp_dir().join(format!("ortres-issue-comment-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded::default());
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server, None);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::with_data(Arc::new(data)));
        cx.update_global::<Live, _>(|live, _| live.keep_preferences_in(&folder));
    });
    let window = cx
        .add_window(|window, cx| IssueScreen::live(Theme::light(), Some(reference()), window, cx));
    cx.run_until_parked();
    window
        .update(cx, |screen, _, cx| screen.keep_comment("Held comment", cx))
        .unwrap();

    let reopened = cx
        .add_window(|window, cx| IssueScreen::live(Theme::light(), Some(reference()), window, cx));
    cx.run_until_parked();
    reopened
        .update(cx, |screen, _, cx| {
            assert_eq!(screen.composer.read(cx).value(cx), "Held comment");
        })
        .unwrap();
}

#[gpui_kit::test]
fn older_comments_stay_through_the_next_read(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, Vec::new());
    window
        .update(cx, |screen, _, cx| screen.load_older(cx))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(sent(&server, "issues.comments")["cursor"], "older-1");
    window.update(cx, |screen, _, cx| screen.load(cx)).unwrap();
    cx.run_until_parked();
    window
        .update(cx, |screen, _, _| {
            assert_eq!(screen.comments.len(), 3);
            assert!(!screen.rows.rows.contains(&Row::Older));
            let first = screen.rows.rows.iter().find_map(|row| match row {
                Row::Item(Item::Comment(id)) => Some(id.as_str()),
                _ => None,
            });
            assert_eq!(first, Some("c0"));
        })
        .unwrap();
}

fn post(cx: &mut TestAppContext, refuse: Vec<&'static str>, left: &str) {
    let refused = !refuse.is_empty();
    let (_runtime, server, window) = open(cx, refuse);
    window
        .update(cx, |screen, window, cx| {
            screen
                .composer
                .update(cx, |text, cx| text.set_value("Thanks", window, cx));
            screen.post_comment(None, window, cx);
            // Locked while posting, because success empties it.
            assert!(screen.composer.read(cx).is_disabled());
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(sent(&server, "issues.comment")["body"], "Thanks");
    window
        .update(cx, |screen, _, cx| {
            assert_eq!(screen.composer.read(cx).value(cx), left);
            assert_eq!(screen.toasts.toasts().len(), usize::from(refused));
            assert!(!screen.posting);
            assert!(!screen.composer.read(cx).is_disabled());
        })
        .unwrap();
}

#[gpui_kit::test]
fn a_posted_comment_clears_the_field(cx: &mut TestAppContext) {
    post(cx, Vec::new(), "");
}

#[gpui_kit::test]
fn a_refused_comment_stays_in_the_field(cx: &mut TestAppContext) {
    post(cx, vec!["issues.comment"], "Thanks");
}

#[gpui_kit::test]
fn both_issue_editors_keep_their_drafts(cx: &mut TestAppContext) {
    let (_runtime, _server, window) = open(cx, Vec::new());
    window
        .update(cx, |screen, window, cx| {
            screen.edit_body(window, cx);
            screen
                .body
                .as_ref()
                .unwrap()
                .view
                .update(cx, |editor, cx| editor.set_value("Typed steps", window, cx));
            screen.edit_title(window, cx);
            assert_eq!(
                screen.body.as_ref().unwrap().view.read(cx).value(cx),
                "Typed steps"
            );

            let title = screen.title.as_ref().unwrap().0.clone();
            title.update(cx, |title, cx| title.set_value("Half title", window, cx));
            screen.body = None;
            screen.edit_body(window, cx);
            assert_eq!(
                screen.title.as_ref().unwrap().0.read(cx).value(),
                "Half title"
            );
        })
        .unwrap();
}

#[gpui_kit::test]
fn a_reaction_on_the_issue_names_no_subject(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, vec!["issues.react"]);
    window
        .update(cx, |screen, _, cx| {
            screen.react(String::new(), "heart", true, cx);
            assert_eq!(screen.reactions.len(), 1);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(sent(&server, "issues.react").get("subjectId"), None);
    window
        .update(cx, |screen, _, _| assert!(screen.reactions.is_empty()))
        .unwrap();
}

#[test]
fn a_write_carries_the_whole_set_of_labels() {
    let detail = detail();
    let answer = json!({ "labels": [
        { "name": "bug", "color": null, "description": null },
        { "name": "water", "color": "0366d6", "description": "Pumps" },
    ] });
    let rows = detail.label_candidates(&answer);
    assert!(rows[0].selected && !rows[1].selected);
    let mut draft = SelectionDraft::default();
    assert_eq!(detail.labels_update(&draft), None);
    for row in &rows {
        draft = toggle_selection(&draft, &row.key, row.clone(), row.selected);
    }
    assert_eq!(
        detail.labels_update(&draft).unwrap()["labels"],
        json!(["greenhouse", "water"])
    );
}

#[test]
fn a_reader_without_the_scope_can_change_nothing() {
    let access = detail().access(false);
    assert_eq!(access.blocked, Some(copy::NEEDS_WRITE_SCOPE));
    assert!(!access.comment && !access.edit && !access.labels && !access.react);
    assert!(access.states.is_empty());
    assert_eq!(detail().access(true).states.len(), 2);
}

#[test]
fn an_event_reads_as_a_sentence() {
    let event = |kind: &str, detail: Option<&str>| model::Event {
        kind: kind.to_owned(),
        detail: detail.map(str::to_owned),
        ..Default::default()
    };
    let said = |event: model::Event| {
        let (before, named, after) = event.sentence();
        before + &named.unwrap_or_default() + &after
    };
    assert_eq!(
        said(event("closed", Some("NOT_PLANNED"))),
        "closed this as not planned"
    );
    assert_eq!(said(event("labeled", Some("bug"))), "added bug");
    assert_eq!(said(event("unassigned", None)), "unassigned someone");
    assert_eq!(said(event("state-changed", None)), "changed the state");
}

#[test]
fn an_address_without_a_key_names_no_issue() {
    assert_eq!(
        reference_of(&Route::parse(&reference().route())),
        Some(reference())
    );
    assert_eq!(reference_of(&Route::parse("/issues?tracker=github")), None);
}

#[gpui_kit::test]
fn closing_with_a_comment_posts_it_first(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, Vec::new());
    window
        .update(cx, |screen, window, cx| {
            let detail = screen.detail.value.clone().unwrap();
            assert_eq!(screen.rows.rows.last(), Some(&Row::Write));
            let access = detail.access(true);
            let state = detail.other_end(&access).unwrap().name.clone();
            assert_eq!(state, "Closed");
            screen
                .composer
                .update(cx, |text, cx| text.set_value("Done", window, cx));
            screen.post_comment(Some(state), window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(sent(&server, "issues.comment")["body"], "Done");
    assert_eq!(sent(&server, "issues.setState")["state"], "Closed");
    let calls = server.calls.lock().unwrap();
    let at = |method: &str| calls.iter().position(|(it, _)| it == method);
    assert!(at("issues.comment") < at("issues.setState"));
}

#[test]
fn a_closed_issue_opens_again() {
    let mut closed = detail();
    closed.state.category = "closed".to_owned();
    closed.state.name = "Closed".to_owned();
    let access = closed.access(true);
    assert_eq!(closed.other_end(&access).unwrap().name, "Open");
}

#[gpui_kit::test]
fn an_issue_nobody_answered_has_only_the_box(cx: &mut TestAppContext) {
    let (_runtime, _server, window) = open(cx, Vec::new());
    window
        .update(cx, |screen, _, _| {
            screen.comments.clear();
            screen.cursor = None;
            Arc::make_mut(screen.detail.value.as_mut().unwrap())
                .events
                .clear();
            screen.rebuild();
            let items = screen.rows.rows.iter();
            assert_eq!(items.filter(|row| matches!(row, Row::Item(_))).count(), 0);
            assert_eq!(screen.rows.rows.last(), Some(&Row::Write));
        })
        .unwrap();
}
