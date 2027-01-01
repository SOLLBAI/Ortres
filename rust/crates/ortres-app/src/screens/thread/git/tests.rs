use core::prelude::v1::test;

use serde_json::{Value, json};

use super::bar::{Ref, RefPage, badge, local_name, new_ref_name, read_page};
use super::checkout::Checkout;
use super::checkout::{Progress, step};
use super::header::{Renamed, parent_id, renamed};
use super::place::{previous_worktree, target};
use super::publish::PublishDialog;
use super::publish::{Ready, is_repository, offered, readiness};
use super::rules::{Action, Quick, Status, default_branch_copy, elapsed, menu_items};
use super::rules::{no_feature_branch, quick_action};
use super::*;
use crate::ui::test_server::Desk;

fn status(change: impl FnOnce(&mut Status)) -> Status {
    let mut status: Status = serde_json::from_value(recorded()["status"].clone()).unwrap();
    change(&mut status);
    status
}

fn quick(change: impl FnOnce(&mut Status)) -> (String, Quick) {
    let quick = quick_action(Some(&status(change)), false);
    (quick.label, quick.quick)
}

#[test]
fn the_quick_action_is_the_next_step_of_the_checkout() {
    let clean = |status: &mut Status| status.local.has_working_tree_changes = false;
    assert_eq!(
        quick(|_| {}),
        (
            "Commit, push & PR".into(),
            Quick::Run(Action::CommitPushRequest)
        )
    );
    assert_eq!(
        quick(|status| status.local.is_default_ref = true),
        ("Commit & push".into(), Quick::Run(Action::CommitPush))
    );
    assert_eq!(
        quick(|status| status.remote.behind_count = 1),
        ("Commit".into(), Quick::Run(Action::Commit))
    );
    assert_eq!(
        quick(clean),
        ("Create PR".into(), Quick::Run(Action::CreateRequest))
    );
    assert_eq!(
        quick(|status| {
            clean(status);
            status.remote.behind_count = 2;
        }),
        ("Pull".into(), Quick::Pull)
    );
    assert_eq!(
        quick(|status| {
            clean(status);
            status.remote.has_upstream = false;
            status.local.has_primary_remote = false;
        }),
        ("Publish repository".into(), Quick::Publish)
    );
    assert!(matches!(
        quick(|status| {
            clean(status);
            status.remote.ahead_count = 1;
            status.remote.behind_count = 1;
        }),
        (label, Quick::Hint(_)) if label == "Sync ref"
    ));
    assert!(matches!(
        quick(|status| status.local.ref_name = None).1,
        Quick::Hint(_)
    ));
    assert!(matches!(quick_action(None, false).quick, Quick::Hint(_)));
}

#[test]
fn the_menu_says_why_an_action_cannot_run() {
    let items = menu_items(Some(&status(|_| {})), false);
    let reasons: Vec<_> = items
        .iter()
        .map(|item| (item.label.as_str(), item.disabled.as_deref()))
        .collect();
    assert_eq!(
        reasons,
        [
            ("Commit", None),
            ("Push", Some("No local commits to push.")),
            ("Create PR", None),
        ]
    );
    let gitlab = status(|status| {
        status.local.source_control_provider = Some(rules::Provider {
            kind: "gitlab".into(),
        });
    });
    assert_eq!(menu_items(Some(&gitlab), false)[2].label, "Create MR");
    let busy = menu_items(Some(&gitlab), true);
    assert!(busy.iter().all(|item| item.disabled.is_some()));
    let local = status(|status| status.local.has_primary_remote = false);
    assert_eq!(menu_items(Some(&local), false).len(), 1);
}

#[test]
fn the_default_branch_question_names_the_branch_and_the_action() {
    let copy = default_branch_copy(Action::Push, "main", false, status(|_| {}).term());
    assert_eq!(copy.title, "Push to default ref?");
    assert_eq!(copy.go_on, "Push to main");
    assert!(copy.description.contains("\"main\""));
    assert!(no_feature_branch(Action::CommitPush, "main", true).is_none());
    assert!(no_feature_branch(Action::Push, "main", true).is_some());
    assert!(no_feature_branch(Action::CommitPush, "main", false).is_some());
}

#[test]
fn status_events_keep_the_part_they_do_not_carry() {
    let mut checkout = Checkout::recorded("/work/weather", Status::default());
    let recorded = recorded();
    let snapshot = json!({
        "_tag": "snapshot",
        "local": recorded["status"]["local"],
        "remote": recorded["status"]["remote"],
    });
    assert!(checkout.take_in(snapshot.clone()));
    assert!(!checkout.take_in(snapshot), "the same status is no change");
    let mut remote = recorded["status"]["remote"].clone();
    remote["aheadCount"] = json!(3);
    assert!(checkout.take_in(json!({ "_tag": "remoteUpdated", "remote": remote })));
    let status = checkout.status().unwrap();
    assert_eq!(status.remote.ahead_count, 3);
    assert_eq!(status.local.ref_name.as_deref(), Some("feature/wind-speed"));
}

#[test]
fn progress_shows_the_step_and_its_last_line() {
    let mut progress = Progress {
        label: "Starting".into(),
        output: None,
        since_ms: 0,
    };
    let event = json!({ "kind": "phase_started", "label": "Committing..." });
    step(&mut progress, &event, 1000);
    let event = json!({ "kind": "hook_output", "text": "one\ntwo\n\n" });
    step(&mut progress, &event, 2000);
    assert_eq!(progress.label, "Committing...");
    assert_eq!(progress.output.as_deref(), Some("two"));
    assert_eq!(progress.since_ms, 1000);
    assert_eq!(elapsed(1000, 66_000), "1m 5s");
}

#[test]
fn a_ref_in_a_worktree_takes_the_thread_there() {
    let there = target("/p", None, None, Some("/trees/a"), false);
    assert_eq!(there.worktree_path.as_deref(), Some("/trees/a"));
    assert!(there.reuses);
    let project = target("/p", None, Some("/trees/a"), Some("/p"), false);
    assert_eq!(project.worktree_path, None);
    let default = target("/p", None, Some("/trees/a"), None, true);
    assert_eq!((default.checkout.as_str(), default.reuses), ("/p", false));
    let stays = target("/p", None, Some("/trees/a"), None, false);
    assert_eq!(stays.checkout, "/trees/a");
}

#[test]
fn the_previous_worktree_is_the_latest_other_one_of_the_project() {
    let threads: Vec<Row> = recorded()["threads"]
        .as_array()
        .unwrap()
        .iter()
        .cloned()
        .map(Row::from)
        .collect();
    let latest = previous_worktree(&threads, "project-1", None).unwrap();
    assert_eq!(latest.0, "/work/trees/wind-speed");
    let other = previous_worktree(&threads, "project-1", Some("/work/trees/wind-speed"));
    assert_eq!(
        other,
        Some(("/work/trees/rain".into(), Some("feature/rain".into())))
    );
    assert_eq!(previous_worktree(&threads, "project-2", None), None);
    assert_eq!(parent_id(&threads[0]), None);
    assert_eq!(parent_id(&threads[1]), Some("thread-1"));
    assert_eq!(parent_id(&threads[2]), None, "a fork stands on its own");
}

#[test]
fn a_thread_works_in_its_worktree_and_a_new_one_in_its_project() {
    let place = recorded_place(&recorded());
    assert_eq!(place.cwd(), Some("/work/trees/wind-speed"));
    assert_eq!(place.project_root(), Some("/work/weather"));
    assert!(!place.is_running() && !place.is_scratch());
}

#[test]
fn refs_are_named_and_marked() {
    let page: RefPage = read_page(json!({
        "refs": [
            { "name": "main", "current": true, "isDefault": true, "worktreePath": "/p" },
            { "name": "origin/fix", "isRemote": true, "remoteName": "origin", "current": false,
              "isDefault": false, "worktreePath": null },
            { "name": "wip", "current": false, "isDefault": false, "worktreePath": "/trees/wip" },
        ],
        "isRepo": true,
        "hasPrimaryRemote": true,
        "nextCursor": 3,
        "totalCount": 9,
    }))
    .unwrap();
    let badges: Vec<_> = page.refs.iter().map(|it| badge(it, Some("/p"))).collect();
    assert_eq!(badges, [Some("current"), Some("remote"), Some("worktree")]);
    assert_eq!(local_name(&page.refs[1]), "fix");
    assert_eq!(
        local_name(&Ref {
            name: "a/b".into(),
            ..Ref::default()
        }),
        "a/b"
    );
    assert_eq!(new_ref_name("  my new branch "), "my-new-branch");
}

#[test]
fn only_a_host_that_is_signed_in_can_be_published_to() {
    let provider = |kind: &str, label: &str, auth: &str| {
        json!({
            "kind": kind, "label": label, "status": "available", "installHint": "Install it.",
            "auth": { "status": auth, "account": { "_tag": "None" }, "detail": { "_tag": "None" } },
        })
    };
    let found = json!({ "sourceControlProviders": [
        provider("github", "GitHub", "unauthenticated"),
        provider("gitlab", "GitLab", "authenticated"),
    ]});
    assert_eq!(readiness(&found, "gitlab"), Ready::Yes);
    let Ready::No(why) = readiness(&found, "github") else {
        panic!("a signed-out host is not ready");
    };
    assert!(why.starts_with("GitHub is not authenticated."));
    let kinds = |settings: Value| -> Vec<&str> {
        let hosts = offered(Some(&settings), &found);
        hosts.iter().map(|host| host.kind).collect()
    };
    assert_eq!(kinds(json!({})), ["github"]);
    let both = json!({ "offeredSourceControlProviders": { "gitlab": true } });
    assert_eq!(kinds(both), ["gitlab", "github"]);
    assert!(is_repository("owner/name") && !is_repository("owner/"));
}

#[test]
fn a_title_is_renamed_only_to_another_text() {
    assert_eq!(renamed("  ", "Old"), Renamed::Empty);
    assert_eq!(renamed(" Old ", "Old"), Renamed::Same);
    assert_eq!(renamed("New", "Old"), Renamed::To("New".into()));
}

#[gpui_kit::test]
fn the_recorded_bar_draws(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::dark(), cx);
    });
    let (_, cx) = cx.add_window_view(GitBar::recorded);
    cx.run_until_parked();
}

/// A server with one Git project and no thread.
mod new_thread {
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, BorrowAppContext as _, Entity, TestAppContext, px, size,
    };
    use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
    use ortres_client::store::{Row, ShellSnapshot, ShellState};
    use serde_json::{Value, json};

    use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
    use crate::live::Live;
    use crate::screens::thread::composer;
    use crate::screens::thread::composer::state::Composer;
    use crate::screens::thread::git::bar::{BranchBar, Shows};
    use crate::screens::thread::git::checkout::Checkout;
    use crate::screens::thread::git::commit::CommitDialog;
    use crate::screens::thread::page::{ThreadContext, ThreadPage};
    use crate::shell::route::Route;
    use crate::theme::{Theme, apply_to_gpui_kit};

    type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

    /// What it was asked, and a project that was added to its list since.
    #[derive(Default)]
    struct Server(Mutex<Vec<(String, Value)>>, Mutex<Option<&'static str>>);

    impl EnvironmentTransport for Server {
        fn status(&self) -> ConnectionStatus {
            ConnectionStatus::Connected
        }
        fn server_config(&self) -> Option<Arc<Value>> {
            Some(Arc::new(json!({
                "environment": {"label": "Work laptop"},
                "availableEditors": ["vscode", "zed"],
                "settings": {},
            })))
        }
        fn shell(&self) -> Option<Arc<ShellState>> {
            let project =
                |id: &str| Row::from(json!({"id": id, "title": "Shop", "workspaceRoot": "/work"}));
            let added = *self.1.lock().unwrap();
            Some(Arc::new(ShellState {
                snapshot: Some(ShellSnapshot {
                    sequence: 1,
                    projects: Arc::new(["p"].into_iter().chain(added).map(project).collect()),
                    threads: Arc::new(Vec::new()),
                    older_settled: None,
                    removals: 0,
                }),
                ..ShellState::default()
            }))
        }
        fn call(&self, method: String, payload: Value) -> Reply<Value> {
            self.0.lock().unwrap().push((method.clone(), payload));
            Box::pin(async move { Err(RpcError::Fail(json!({ "message": method }))) })
        }
        fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
            Box::pin(std::future::pending())
        }
    }

    #[gpui_kit::test]
    fn a_new_thread_waits_for_a_project_that_was_just_added(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let server = Arc::new(Server::default());
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
        let context = cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Live::with_data(Arc::new(data)));
            cx.new(|cx| ThreadContext::new(&Route::parse("/new?project=added"), cx))
        });
        let _bar = cx.update(|cx| cx.new(|cx| BranchBar::new(context.clone(), Shows::Strip, cx)));
        // The list gets the project after the page is there, and loses it again later.
        for (added, shown) in [(None, "added"), (Some("added"), "added"), (None, "p")] {
            *server.1.lock().unwrap() = added;
            cx.update(|cx| cx.update_global::<Live, _>(|_, _| {}));
            cx.run_until_parked();
            let asked = context.read_with(cx, |it, _| it.new_thread().project_id.clone());
            assert_eq!(asked.as_deref(), Some(shown), "{added:?}");
        }
    }

    #[gpui_kit::test]
    fn the_row_under_a_kept_message_box_is_that_of_the_open_page(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, Arc::new(Server::default()), None);
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(Live::with_data(Arc::new(data)));
        });
        let route = Route::parse("/new?project=p");
        let pages = [(); 2].map(|()| cx.update(|cx| cx.new(|cx| ThreadContext::new(&route, cx))));
        let window = cx.add_window(|_, _| gpui_kit::Empty);
        let strips = [&pages[0], &pages[0], &pages[1]].map(|page| {
            cx.update_window(window.into(), |_, window, cx| {
                composer::part(page, window, cx);
                let held = composer::state::for_context(page, window, cx);
                held.read(cx).strip.as_ref().unwrap().entity_id()
            })
            .unwrap()
        });
        assert_eq!(strips[0], strips[1]);
        assert_ne!(strips[1], strips[2]);
    }

    /// A machine with the projects `p` and `q`, and the runtime its connection lives on.
    fn two_projects(cx: &mut TestAppContext) -> tokio::runtime::Runtime {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let server = Arc::new(Server::default());
        *server.1.lock().unwrap() = Some("q");
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, server, None);
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_to_gpui_kit(&Theme::dark(), cx);
            cx.set_global(Live::with_data(Arc::new(data)));
        });
        runtime
    }

    /// The box for a new thread at `address`, and the project it sends to.
    fn box_at(
        address: &str,
        window: AnyWindowHandle,
        cx: &mut TestAppContext,
    ) -> (Entity<Composer>, Option<String>) {
        let route = Route::parse(address);
        let page = cx
            .update_window(window, |_, window, cx| {
                cx.new(|cx| ThreadPage::new(&route, Theme::dark(), window, cx))
            })
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            let context = page.read(cx).context().clone();
            let held = composer::state::for_context(&context, window, cx);
            let sends_to = held.read(cx).project.as_ref().map(|it| it.id().to_owned());
            assert_eq!(context.read(cx).new_thread().project_id, sends_to);
            (held, sends_to)
        })
        .unwrap()
    }

    fn type_into(held: &Entity<Composer>, window: AnyWindowHandle, cx: &mut TestAppContext) {
        cx.update_window(window, |_, window, cx| {
            composer::recorded::write(held, "a thought", window, cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_unsent_message_keeps_its_project_while_another_page_is_open(cx: &mut TestAppContext) {
        let _runtime = two_projects(cx);
        let window = cx.add_window(|_, _| gpui_kit::Empty).into();
        assert_eq!(box_at("/new", window, cx).1.as_deref(), Some("p"));
        let (held, project) = box_at("/new?project=q", window, cx);
        type_into(&held, window, cx);
        assert_eq!(project.as_deref(), Some("q"));
        assert_eq!(box_at("/new", window, cx).1.as_deref(), Some("q"));
        // An address that names a project takes the message there.
        let project = box_at("/new?project=p", window, cx).1;
        assert_eq!(project.as_deref(), Some("p"));
        assert_eq!(box_at("/new", window, cx).1.as_deref(), Some("p"));
    }

    #[gpui_kit::test]
    fn an_unsent_message_keeps_its_access_when_its_window_closes(cx: &mut TestAppContext) {
        let _runtime = two_projects(cx);
        let first = cx.add_window(|_, _| gpui_kit::Empty).into();
        let (held, _) = box_at("/new?project=q", first, cx);
        type_into(&held, first, cx);
        held.update(cx, |composer, _| {
            composer.picks.runtime_mode = Some("approval-required".into());
        });
        drop(held);
        cx.update(composer::state::release);

        let second = cx.add_window(|_, _| gpui_kit::Empty).into();
        let (held, project) = box_at("/new", second, cx);
        assert_eq!(project.as_deref(), Some("q"));
        let mode = |held: &Entity<Composer>, cx: &mut TestAppContext| {
            held.read_with(cx, |composer, cx| composer.runtime_mode(cx))
        };
        assert_eq!(mode(&held, cx), "approval-required");
        // Another project starts with its own.
        let (held, _) = box_at("/new?project=p", second, cx);
        assert_eq!(mode(&held, cx), "full-access");
    }

    #[gpui_kit::test]
    fn the_details_of_a_new_thread_in_a_git_project_have_every_row(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, Arc::new(Server::default()), None);
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_to_gpui_kit(&Theme::dark(), cx);
            cx.set_global(Live::with_data(Arc::new(data)));
        });
        let window = cx.add_window(|window, cx| {
            let route = Route::parse("/new?project=p");
            ThreadPage::new(&route, Theme::dark(), window, cx)
        });
        cx.simulate_window_resize(window.into(), size(px(1512.), px(811.)));
        let checkout = cx.update(|cx| Checkout::of("/work", cx));
        checkout.update(cx, |checkout, cx| {
            checkout.take_in(json!({
                "_tag": "snapshot",
                "local": {
                    "isRepo": true,
                    "sourceControlProvider": {"kind": "github"},
                    "hasPrimaryRemote": true,
                    "isDefaultRef": false,
                    "refName": "feature/wind",
                    "hasWorkingTreeChanges": true,
                    "workingTree": {"files": [], "insertions": 3, "deletions": 1},
                },
                "remote": {"hasUpstream": true, "aheadCount": 0, "behindCount": 0},
            }));
            cx.notify();
        });
        // The first frame measures the width, the next ones draw the card.
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update_window(window.into(), |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
        cx.update_window(window.into(), |_, window, _| {
            let label = |id: &'static str| window.find(id).label().unwrap_or_default().to_owned();
            assert_eq!(label("thread-workspace-row"), "Work laptop");
            assert_eq!(label("open-in-editor"), "Open in VS Code");
            assert!(window.try_find("script-add").is_some());
            assert_eq!(label("thread-branch-row"), "feature/wind");
            assert_eq!(label("git-row"), "Commit, push & PR");
            assert_eq!(label("details-changes"), "Changes Uncommitted +3 -1");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_of_the_commit_opens_in_the_editor_used_last(cx: &mut TestAppContext) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let data = Data::new(runtime.handle(), || {});
        let server = Arc::new(Server::default());
        data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_to_gpui_kit(&Theme::dark(), cx);
            cx.set_global(Live::with_data(Arc::new(data)));
            crate::live::save_preferences(cx, &[("lastEditor", json!("zed"))]).unwrap();
        });
        let checkout = cx.update(|cx| Checkout::of("/work", cx));
        checkout.update(cx, |checkout, cx| {
            checkout.take_in(json!({
                "_tag": "snapshot",
                "local": {
                    "isRepo": true,
                    "hasPrimaryRemote": true,
                    "isDefaultRef": false,
                    "refName": "feature/wind",
                    "hasWorkingTreeChanges": true,
                    "workingTree": {"files": [], "insertions": 0, "deletions": 0,
                        "rootPath": "/work"},
                },
                "remote": {"hasUpstream": true, "aheadCount": 0, "behindCount": 0},
            }));
            cx.notify();
        });
        let mut held = None;
        let window = cx.add_window(|window, cx| {
            let none = gpui_kit::WeakEntity::new_invalid();
            let dialog = cx.new(|cx| CommitDialog::new(none, checkout.clone(), false, window, cx));
            held = Some(dialog.clone());
            gpui_kit::component::Root::new(dialog, window, cx)
        });
        let dialog = held.unwrap();
        cx.update_window(window.into(), |_, window, cx| {
            dialog.update(cx, |dialog, cx| dialog.open_file("a.rs", window, cx));
        })
        .unwrap();
        cx.run_until_parked();
        let calls = server.0.lock().unwrap();
        let opened = calls
            .iter()
            .find(|(method, _)| method == "shell.openInEditor");
        assert_eq!(
            opened.map(|(_, payload)| payload.clone()),
            Some(json!({"cwd": "/work/a.rs", "editor": "zed"}))
        );
    }
}

/// GitHub, signed in; publishing is refused.
fn signed_in(method: &str, _: &Value) -> Option<Value> {
    (method == "server.discoverSourceControl").then(|| {
        json!({"sourceControlProviders": [
            {"kind": "github", "status": "available", "auth": {"status": "authenticated"}},
        ]})
    })
}

#[gpui_kit::test]
fn enter_publishes_and_a_refusal_keeps_the_dialog(cx: &mut TestAppContext) {
    let desk = Desk::open(&[], signed_in, cx);
    desk.on(cx, |window, cx| {
        let checkout = Checkout::of("/work", cx);
        PublishDialog::open(checkout, window, cx);
    });
    desk.settle(cx);
    desk.click("publish-next", cx);
    desk.input("octo/shop", cx);
    desk.press("enter", cx);

    assert!(desk.has_dialog(cx), "Enter closed the dialog");
    let sent = desk.sent("sourceControl.publishRepository");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["repository"], "octo/shop");
}
