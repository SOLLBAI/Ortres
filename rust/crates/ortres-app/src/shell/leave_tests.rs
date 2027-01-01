#![allow(clippy::unwrap_used)]

use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;

use super::*;
use crate::screens::agents::recorded_workspace;
use crate::screens::agents::workspace::{self, Workspace};
use crate::screens::workflows::list::WorkflowsPage;

const TEAM: &str = "/agents/teams/team-shop/settings";

struct Open<'a> {
    shell: Entity<Shell>,
    workspace: Entity<Workspace>,
    cx: &'a mut VisualTestContext,
}

impl Open<'_> {
    fn draw(&mut self) {
        for _ in 0..3 {
            self.cx.run_until_parked();
            self.cx.update(|window, cx| window.render_frame(cx));
        }
        self.cx.run_until_parked();
    }

    fn go(&mut self, path: &str) {
        self.shell
            .update(self.cx, |shell, cx| shell.navigate_to_path(path, cx));
        self.draw();
    }

    fn click(&mut self, id: &'static str) {
        self.cx.update(|window, cx| window.click(id, cx));
        self.draw();
    }

    fn run(&mut self, action: CommandAction) {
        let shell = self.shell.clone();
        self.cx.update(|window, cx| {
            shell.update(cx, |shell, cx| shell.perform_action(action, window, cx));
        });
        self.draw();
    }

    fn at(&self) -> String {
        self.shell
            .read_with(self.cx, |shell, _| shell.navigator.route().href())
    }

    fn page<V: 'static>(&self) -> Entity<V> {
        self.shell.read_with(self.cx, |shell, _| {
            shell.pages.shown("main").unwrap().downcast::<V>().unwrap()
        })
    }

    /// Changes a setting of the team, after coming from the pull requests.
    fn change_a_setting(&mut self) {
        self.go("/pull-requests");
        self.go(TEAM);
        self.click("ask");
    }

    fn asks(&mut self) -> bool {
        self.cx
            .update(|window, _| window.try_find("agents-confirm-action").is_some())
    }
}

fn open(cx: &mut TestAppContext) -> Open<'_> {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| recorded_workspace());
    cx.update(|cx| workspace::share(&workspace, cx));
    let (shell, cx) = cx.add_window_view(Shell::new);
    cx.simulate_resize(size(px(1400.), px(1400.)));
    let mut open = Open {
        shell,
        workspace,
        cx,
    };
    open.draw();
    open
}

#[gpui_kit::test]
fn every_way_out_of_changed_settings_asks_first(cx: &mut TestAppContext) {
    let mut app = open(cx);
    app.change_a_setting();

    app.click("rail-marketplace");
    assert!(app.asks(), "rail");
    assert_eq!(app.at(), TEAM);
    app.click("agents-confirm-cancel");
    assert!(!app.asks());

    app.run(CommandAction::Back);
    assert!(app.asks(), "back");
    assert_eq!(app.at(), TEAM);
    app.click("agents-confirm-cancel");

    // A thread row, the palette and links all open a path.
    app.go("/e1/t1");
    assert!(app.asks(), "thread");
    assert_eq!(app.at(), TEAM);
    app.click("agents-confirm-cancel");

    app.cx.simulate_keystrokes("escape");
    app.draw();
    assert!(app.asks(), "escape");
    assert_eq!(app.at(), TEAM);
    app.click("agents-confirm-cancel");

    app.click("team-settings-close");
    assert!(app.asks(), "close");
    assert_eq!(app.at(), TEAM);
}

#[gpui_kit::test]
fn discarding_goes_where_the_person_wanted(cx: &mut TestAppContext) {
    let mut app = open(cx);
    app.change_a_setting();
    app.go("/e1/t1");
    app.click("agents-confirm-action");
    assert_eq!(app.at(), "/e1/t1");

    app.change_a_setting();
    app.run(CommandAction::Back);
    app.click("agents-confirm-action");
    assert_eq!(app.at(), "/pull-requests");
}

#[gpui_kit::test]
fn a_clean_or_saved_page_leaves_at_once(cx: &mut TestAppContext) {
    let mut app = open(cx);
    app.go(TEAM);
    app.go("/marketplace");
    assert_eq!(app.at(), "/marketplace");

    app.change_a_setting();
    app.click("team-settings-save");
    assert!(!app.asks());
    assert_eq!(app.at(), "/pull-requests");
}

#[gpui_kit::test]
fn a_deleted_team_does_not_hold_the_person(cx: &mut TestAppContext) {
    let mut app = open(cx);
    app.change_a_setting();
    let workspace = app.workspace.clone();
    workspace.update(app.cx, |workspace, cx| {
        workspace.edit(
            |doc| {
                if let Some(groups) = doc["groups"].as_array_mut() {
                    groups.retain(|group| group["id"] != "team-shop");
                }
            },
            cx,
        );
    });
    app.draw();
    assert!(!app.asks());
    assert_eq!(app.at(), "/agents");
}

#[gpui_kit::test]
fn a_lost_server_still_lets_the_person_answer(cx: &mut TestAppContext) {
    let mut app = open(cx);
    app.change_a_setting();
    let workspace = app.workspace.clone();
    workspace.update(app.cx, |workspace, cx| workspace.disconnect(cx));
    app.draw();
    app.go("/marketplace");
    app.click("agents-confirm-action");
    assert_eq!(app.at(), "/marketplace");
}

#[gpui_kit::test]
fn a_sheet_over_a_draft_asks_only_on_the_way_elsewhere(cx: &mut TestAppContext) {
    let mut app = open(cx);
    app.go("/workflows");
    let page = app.page::<WorkflowsPage>();
    page.update(app.cx, |page, cx| page.begin_draft(cx));
    app.draw();

    // Usage lies over the editor, so nothing is lost.
    app.go("/usage");
    assert_eq!(app.at(), "/usage");
    app.go("/marketplace");
    assert_eq!(app.at(), "/workflows");
    assert!(page.read_with(app.cx, |page, cx| page.unsaved(cx)));

    app.cx.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("workflow-leave-confirm").is_some());
    });
}

#[gpui_kit::test]
fn a_draft_of_a_workflow_file_is_asked_about(cx: &mut TestAppContext) {
    let mut app = open(cx);
    app.go("/workflows");
    app.page::<WorkflowsPage>()
        .update(app.cx, |page, cx| page.begin_draft(cx));
    app.draw();
    app.click("rail-marketplace");
    assert_eq!(app.at(), "/workflows");
    let asked = |app: &mut Open<'_>| {
        app.cx
            .update(|window, _| window.try_find("workflow-leave-confirm").is_some())
    };
    assert!(asked(&mut app));
    app.click("workflow-leave-cancel");
    assert!(!asked(&mut app));
    assert_eq!(app.at(), "/workflows");
    app.click("rail-marketplace");
    app.click("workflow-leave-confirm");
    assert_eq!(app.at(), "/marketplace");
}

#[gpui_kit::test]
fn a_draft_stays_when_the_theme_changes(cx: &mut TestAppContext) {
    let mut app = open(cx);
    app.go("/workflows");
    let page = app.page::<WorkflowsPage>();
    app.cx
        .update(|_, cx| page.update(cx, WorkflowsPage::begin_draft));
    app.draw();
    app.go("/settings/general");
    let settings = |app: &Open| {
        app.shell.read_with(app.cx, |shell, _| {
            shell.pages.shown(SHEET).unwrap().entity_id()
        })
    };
    let before = settings(&app);

    let dark = Theme::dark();
    app.shell
        .update(app.cx, |shell, cx| shell.set_theme(dark.clone(), cx));
    app.draw();

    assert_eq!(
        app.page::<WorkflowsPage>(),
        page,
        "the page under the sheet"
    );
    page.read_with(app.cx, |page, cx| {
        assert_eq!(page.theme(), &dark, "drawn with the new theme");
        assert!(page.unsaved(cx), "the draft");
    });
    assert_ne!(settings(&app), before, "settings are built again");
}

fn quits(app: &mut Open<'_>) -> usize {
    app.cx.update(|_, cx| {
        cx.try_global::<crate::app::quit::tests::Quits>()
            .map_or(0, |quits| quits.0)
    })
}

#[gpui_kit::test]
fn quitting_with_changed_settings_asks_once_and_waits_for_the_answer(cx: &mut TestAppContext) {
    let mut app = open(cx);
    app.change_a_setting();
    let quit = |app: &mut Open<'_>| {
        app.cx.update(|_, cx| crate::app::quit::request(cx));
        app.draw();
    };
    quit(&mut app);
    quit(&mut app);
    assert!(app.asks());
    assert_eq!(quits(&mut app), 0);
    app.click("agents-confirm-cancel");
    assert!(!app.asks(), "one question for two presses");
    assert_eq!(quits(&mut app), 0);

    quit(&mut app);
    app.click("agents-confirm-action");
    assert_eq!(quits(&mut app), 1);
}

#[gpui_kit::test]
fn closing_the_window_on_a_draft_of_a_workflow_file_asks(cx: &mut TestAppContext) {
    let mut app = open(cx);
    let shell = app.shell.clone();
    app.cx.update(|window, cx| {
        shell.update(cx, |_, cx| super::window::watch(window, cx));
    });
    app.go("/workflows");
    app.page::<WorkflowsPage>()
        .update(app.cx, |page, cx| page.begin_draft(cx));
    app.draw();

    assert!(!app.cx.simulate_close(), "the close button");
    app.draw();
    app.click("workflow-leave-cancel");
    app.run(CommandAction::CloseWindow);
    assert_eq!(app.cx.update(|_, cx| cx.windows().len()), 1);
    assert_eq!(quits(&mut app), 0);
    // Without the tray icon closing the window is quitting.
    app.click("workflow-leave-confirm");
    assert_eq!(quits(&mut app), 1);
}

#[gpui_kit::test]
fn a_clean_page_does_not_hold_up_a_quit_or_a_close(cx: &mut TestAppContext) {
    let mut app = open(cx);
    let shell = app.shell.clone();
    app.cx.update(|window, cx| {
        shell.update(cx, |_, cx| super::window::watch(window, cx));
    });
    app.go(TEAM);
    app.cx.update(|_, cx| crate::app::quit::request(cx));
    app.draw();
    assert_eq!(quits(&mut app), 1);
    assert!(app.cx.simulate_close());
}

#[gpui_kit::test]
fn the_agent_windows_lie_over_the_agents_page(cx: &mut TestAppContext) {
    let mut app = open(cx);
    for page in ["/agents/new?type=agent", "/agents/new?type=team", TEAM] {
        app.go("/agents");
        app.go(page);
        let on_sheet = app.shell.read_with(app.cx, |shell, _| {
            shell.in_sheet && shell.pages.shown(SHEET).is_some()
        });
        assert!(on_sheet, "{page}");
        app.cx.simulate_keystrokes("escape");
        app.draw();
        assert_eq!(app.at(), "/agents", "{page}");
    }
}
