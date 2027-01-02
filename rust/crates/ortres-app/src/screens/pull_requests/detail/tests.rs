use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use gpui_kit::test::TestWindowExt as _;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

use super::model::{Primary, readable_message};
use super::summary::{page, reviewers};
use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::screens::pull_requests::comment::editor::EditorEvent;
use crate::screens::pull_requests::timeline::model::{CommentFilter, Outcome};
use crate::shell::route::Route;

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

pub(in crate::screens::pull_requests) fn recorded_detail() -> Detail {
    serde_json::from_value(recorded_fixture()["detail"].clone()).unwrap()
}

pub(in crate::screens::pull_requests) fn recorded_activity() -> Activity {
    serde_json::from_value(recorded_fixture()["activity"].clone()).unwrap()
}

/// A server that answers with the fixture and keeps what it was asked.
pub(in crate::screens::pull_requests) struct Recorded {
    calls: Mutex<Vec<(String, Value)>>,
    refuse: Option<&'static str>,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::new(
            json!({ "settings": { "pullRequestMergeMethod": "squash" } }),
        ))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let recorded = recorded_fixture();
        let answer = match method.as_str() {
            "pullRequests.detail" => recorded["detail"].clone(),
            "pullRequests.activity" => recorded["activity"].clone(),
            "vcs.listRefs" => json!({ "refs": recorded["refs"] }),
            _ => json!({}),
        };
        let refused = self.refuse == Some(method.as_str());
        // A review is never answered: it stays on its way.
        let unanswered = method == "pullRequests.submitReview";
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async move {
            if unanswered {
                std::future::pending::<()>().await;
            }
            if refused {
                Err(RpcError::Fail(json!({ "message": "Not allowed here" })))
            } else {
                Ok(answer)
            }
        })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

pub(in crate::screens::pull_requests) const ADDRESS: &str = "/pull-requests?repository=example/garden&number=128&selectedProjectId=project-garden&selectedHost=github.com";

pub(in crate::screens::pull_requests) fn connect(
    cx: &mut TestAppContext,
    refuse: Option<&'static str>,
) -> (
    tokio::runtime::Runtime,
    Arc<Recorded>,
    Entity<PullRequestScreen>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        calls: Mutex::new(Vec::new()),
        refuse,
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| cx.set_global(Live::with_data(Arc::new(data))));
    let target = Target::from_route(&Route::parse(ADDRESS));
    let screen = cx.update(|cx| cx.new(|cx| PullRequestScreen::live(Theme::light(), target, cx)));
    cx.run_until_parked();
    (runtime, server, screen)
}

pub(in crate::screens::pull_requests) fn asked(server: &Recorded, method: &str) -> Vec<Value> {
    let calls = server.calls.lock().unwrap();
    calls
        .iter()
        .filter(|(name, _)| name == method)
        .map(|(_, payload)| payload.clone())
        .collect()
}

#[gpui_kit::test]
fn reads_the_pull_request_and_merges_the_head_on_screen(cx: &mut TestAppContext) {
    let (_runtime, server, screen) = connect(cx, None);
    screen.read_with(cx, |screen, _| {
        assert_eq!(screen.detail.value.as_ref().unwrap().number, 128);
        assert_eq!(screen.conversations.len(), 6);
    });
    let detail = &asked(&server, "pullRequests.detail")[0];
    assert_eq!(detail["repository"], "example/garden");
    assert_eq!(detail["host"], "github.com");
    screen.update(cx, |screen, cx| {
        let method = screen.merge_method(&recorded_detail());
        screen.perform("merge", json!({ "mergeMethod": method }), cx);
    });
    cx.run_until_parked();
    let merge = &asked(&server, "pullRequests.runAction")[0];
    assert_eq!(merge["action"], "merge");
    assert_eq!(merge["mergeMethod"], "squash");
    assert_eq!(merge["expectedHeadSha"], json!(recorded_detail().head_sha));
    assert_eq!(asked(&server, "pullRequests.detail").len(), 2);
}

#[gpui_kit::test]
fn a_refused_action_says_why_and_can_be_tried_again(cx: &mut TestAppContext) {
    let (_runtime, _, screen) = connect(cx, Some("pullRequests.runAction"));
    screen.update(cx, |screen, cx| screen.perform("close", json!({}), cx));
    cx.run_until_parked();
    screen.read_with(cx, |screen, _| {
        assert_eq!(screen.actions.pending, None);
        assert_eq!(screen.toasts.toasts().len(), 1);
    });
}

#[gpui_kit::test]
fn a_failed_read_offers_to_try_again(cx: &mut TestAppContext) {
    let (_runtime, _, screen) = connect(cx, Some("pullRequests.detail"));
    screen.read_with(cx, |screen, _| {
        assert!(screen.detail.value.is_none());
        assert!(screen.detail.error.is_some());
        assert!(!screen.detail.pending);
    });
}

#[gpui_kit::test]
fn every_tab_draws_and_merging_asks_first(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    for tab in [Tab::Guide, Tab::Timeline, Tab::Summary] {
        let window = cx.add_window(|_, _| PullRequestScreen::recorded(Theme::light(), tab));
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("pull-request-actions").is_some());
            window.click("pull-request-enable-auto-merge", cx);
        })
        .unwrap();
        window
            .update(cx, |screen, _, _| {
                assert!(screen.is_confirming("enable-auto-merge"));
                assert_eq!(screen.actions.pending, None);
            })
            .unwrap();
    }
}

#[test]
fn an_address_names_the_pull_request() {
    let target = Target::from_route(&Route::parse(
        "/pull-requests?selectedUrl=https%3A%2F%2Fgitlab.example.com%2Fteam%2Fsub%2Fgarden%2F-%2Fmerge_requests%2F9",
    ))
    .unwrap();
    assert_eq!(target.host.as_deref(), Some("gitlab.example.com"));
    assert_eq!(target.repository, "team/sub/garden");
    assert_eq!(target.number, 9);
    assert_eq!(Target::from_route(&Route::parse("/pull-requests")), None);
    let projects = [
        json!({ "id": "a", "repositoryIdentity": { "canonicalKey": "github.com/team/sub/garden" } }),
        json!({ "id": "b", "repositoryIdentity": { "canonicalKey": "gitlab.example.com/Team/Sub/Garden" } }),
    ];
    let reference = target.resolve(projects.iter()).unwrap();
    assert_eq!(reference.project_id, "b");
    let again = Target::from_route(&Route::parse(&reference.route())).unwrap();
    assert_eq!(again.repository, reference.repository);
    assert_eq!(again.host, reference.host);
}

#[test]
fn the_first_action_follows_the_state_of_the_pull_request() {
    let detail = recorded_detail();
    let failing = Some(ChecksState::Failing);
    assert_eq!(
        detail.primary(failing, true),
        Some(Primary::EnableAutoMerge)
    );
    assert_eq!(
        detail.primary(Some(ChecksState::Passing), true),
        Some(Primary::Merge)
    );
    // A stack merges its own layers.
    assert_eq!(detail.primary(failing, false), None);
    let conflicting = Detail {
        mergeability: "conflicting".to_owned(),
        ..recorded_detail()
    };
    assert_eq!(conflicting.primary(failing, true), Some(Primary::Resolve));
    let waiting = Detail {
        mergeability: "waiting-for-approval".to_owned(),
        ..recorded_detail()
    };
    assert_eq!(
        waiting.primary(Some(ChecksState::Passing), true),
        None
    );
    assert_eq!(detail.read_only().primary(failing, true), None);
}

#[test]
fn the_newest_page_comes_first_and_the_filter_hides_the_finished() {
    let items = conversations(&recorded_activity());
    let all = CommentFilter::default();
    let (shown, hidden) = page(&items, all, 2, false);
    assert_eq!(hidden, 4);
    assert_eq!(shown[0].id, "c7");
    let (oldest, _) = page(&items, all, 10, true);
    assert_eq!(oldest[0].id, "c1");
    let quiet = CommentFilter {
        bots: false,
        resolved: false,
    };
    let (shown, _) = page(&items, quiet, 10, true);
    assert!(shown.iter().all(|it| it.id != "c1" && it.id != "t2"));
}

#[test]
fn a_verdict_before_the_newest_commit_is_stale() {
    let people = reviewers(&recorded_detail(), Some(&recorded_activity()));
    assert_eq!(people.len(), 2);
    assert_eq!(people[0].1, Some((Outcome::Approved, false)));
    assert_eq!(people[1].1, Some((Outcome::ChangesRequested, true)));
}

#[test]
fn a_failure_shows_the_hosts_words_or_the_hint() {
    assert_eq!(
        readable_message("GitHub CLI command failed.", "hint"),
        "hint"
    );
    assert_eq!(
        readable_message(
            "Pull request operation merge failed: Branch is protected",
            "hint"
        ),
        "Branch is protected"
    );
}

#[gpui_kit::test]
fn a_review_conversation_can_be_answered(cx: &mut TestAppContext) {
    for refuse in [None, Some("pullRequests.replyToThread")] {
        let (_runtime, server, screen) = connect(cx, refuse);
        let window = cx.add_window(|_, _| gpui_kit::Empty);
        window
            .update(cx, |_, window, cx| {
                screen.update(cx, |screen, cx| screen.open_reply("thread-7", window, cx));
                let editor = screen.read(cx).editor("reply:thread-7").unwrap();
                editor.update(cx, |_, cx| cx.emit(EditorEvent::Save(" Done. ".to_owned())));
            })
            .unwrap();
        cx.run_until_parked();
        let sent = &asked(&server, "pullRequests.replyToThread")[0];
        assert_eq!(sent["threadId"], "thread-7");
        assert_eq!(sent["body"], "Done.");
        screen.read_with(cx, |screen, _| {
            // What was refused stays, to try again.
            assert_eq!(screen.editor("reply:thread-7").is_some(), refuse.is_some());
            assert_eq!(screen.toasts.toasts().len(), usize::from(refuse.is_some()));
        });
    }
}
