//! The home page of a workspace without a project, `NoProjectsHero.tsx`, and when it shows.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, Size, h_flex, v_flex};
use gpui_kit::*;

use super::route::Route;
use super::{Shell, layout};
use crate::live::EnvironmentView;
use crate::theme::Theme;

pub const TITLE: &str = "What should we work on?";
pub const ADD_OR_START: &str = "Add a project, or start without one.";
pub const ADD_TO_START: &str = "Add a project to start your first thread.";
pub const ADD_PROJECT: &str = "Add project";
pub const START_WITHOUT: &str = "Start without a project";

/// No computer has a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bare {
    /// The computer that has a folder for threads without a project.
    pub scratch: Option<Scratch>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scratch {
    /// `None` is the app's own computer.
    pub environment: Option<String>,
}

/// `None` while a project exists, or while a computer has not sent its list: that one cannot
/// prove the workspace is empty. The app's own computer comes first.
pub fn state(environments: &[EnvironmentView]) -> Option<Bare> {
    if environments.is_empty() {
        return None;
    }
    for environment in environments {
        let snapshot = environment.shell.as_ref()?.snapshot.as_ref()?;
        let open = |row: &ortres_client::store::Row| row.str("archivedAt").is_none();
        if snapshot.projects.iter().any(open) {
            return None;
        }
    }
    Some(Bare {
        scratch: scratch(environments),
    })
}

/// `scratchEnvironmentId`: the app's own computer, else the only one that offers it.
fn scratch(environments: &[EnvironmentView]) -> Option<Scratch> {
    let offers = |environment: &EnvironmentView| {
        let config = environment.config.as_deref();
        environment.connected && config.is_some_and(|it| it["scratchWorkspaceRoot"].is_string())
    };
    if environments.first().is_some_and(offers) {
        return Some(Scratch { environment: None });
    }
    let mut offering = environments.iter().filter(|it| offers(it));
    match (offering.next(), offering.next()) {
        (Some(only), None) => Some(Scratch {
            environment: Some(only.id.clone()),
        }),
        _ => None,
    }
}

/// Whether `route` is one the page stands in for: home, or a new thread that names no project.
pub fn is_home(route: &Route) -> bool {
    matches!(route.pathname(), "/" | "/new") && route.query("project").is_none()
}

/// The web's `sm` button with its 16 px icon, which the kit's own icon slot would shrink.
fn action(id: &'static str, icon: IconName, label: &'static str) -> KitButton {
    KitButton::new(id)
        .with_size(Size::Small)
        .h(px(28.))
        .px(px(9.))
        .accessibility_label(label)
        .child(
            h_flex()
                .gap_2()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(Icon::new(icon).size_4())
                .child(label),
        )
}

pub(super) fn draw(theme: &Theme, bare: &Bare, cx: &mut Context<Shell>) -> AnyElement {
    let colors = &theme.colors;
    let add = action("home-add-project", IconName::Plus, ADD_PROJECT)
        .primary()
        .on_click(|_, _, cx| {
            crate::screens::add_project::request(crate::screens::add_project::Start::Sources, cx);
        });
    let start = bare.scratch.clone().map(|scratch| {
        let fill = if cx.theme().is_dark() {
            colors.input.opacity(0.32)
        } else {
            colors.popover
        };
        action(
            "home-start-without",
            IconName::MessageSquareDashed,
            START_WITHOUT,
        )
        .ghost()
        .border_1()
        .border_color(colors.input)
        .bg(fill)
        .on_click(cx.listener(move |shell, _, window, cx| {
            shell.start_without_project(scratch.clone(), window.window_handle(), cx);
        }))
    });
    let words = if bare.scratch.is_some() {
        ADD_OR_START
    } else {
        ADD_TO_START
    };
    let body = v_flex()
        .w_full()
        .max_w(px(512.))
        .px_8()
        .py_12()
        .items_center()
        .text_center()
        .child(
            div()
                .text_size(px(30.))
                .line_height(px(36.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(TITLE),
        )
        .child(
            div()
                .mt_1()
                .text_sm()
                .text_color(colors.muted_foreground)
                .child(words),
        )
        .child(h_flex().mt_6().gap_2().child(add).children(start));
    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .bg(colors.background)
        .text_color(colors.foreground)
        // The strip a page keeps under the title bar.
        .child(div().flex_shrink_0().h(px(layout::TITLEBAR_HEIGHT)))
        .child(
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .p_12()
                .child(body),
        )
        .into_any_element()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use ortres_client::store::{Row, ShellSnapshot, ShellState, ShellStatus};
    use serde_json::{Value, json};

    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    fn computer(id: &str, projects: Option<Value>, scratch: bool) -> EnvironmentView {
        let snapshot = projects.map(|projects| ShellSnapshot {
            projects: Arc::new(
                projects
                    .as_array()
                    .unwrap()
                    .iter()
                    .cloned()
                    .map(Row::from)
                    .collect(),
            ),
            ..ShellSnapshot::default()
        });
        let config = if scratch {
            json!({ "scratchWorkspaceRoot": "/work/none" })
        } else {
            json!({})
        };
        EnvironmentView {
            id: id.to_owned(),
            label: None,
            shell: Some(Arc::new(ShellState {
                snapshot,
                status: ShellStatus::Live,
                error: None,
            })),
            config: Some(Arc::new(config)),
            connected: true,
        }
    }

    #[test]
    fn the_page_shows_only_once_every_list_is_known_to_be_empty() {
        assert_eq!(state(&[]), None);
        assert_eq!(state(&[computer("a", None, true)]), None);
        let empty = computer("a", Some(json!([])), true);
        assert_eq!(
            state(&[empty]).unwrap().scratch,
            Some(Scratch { environment: None })
        );
        let held = computer("b", Some(json!([{ "id": "p" }])), true);
        assert_eq!(state(&[computer("a", Some(json!([])), true), held]), None);
        let archived = json!([{ "id": "p", "archivedAt": "2026-01-01T00:00:00Z" }]);
        assert!(state(&[computer("a", Some(archived), false)]).is_some());
    }

    #[test]
    fn starting_without_a_project_needs_a_computer_that_offers_it() {
        let none = computer("a", Some(json!([])), false);
        assert_eq!(state(&[none]).unwrap().scratch, None);
        let other = [
            computer("a", Some(json!([])), false),
            computer("b", Some(json!([])), true),
        ];
        assert_eq!(
            state(&other).unwrap().scratch.unwrap().environment,
            Some("b".to_owned())
        );
        let mut offline = computer("a", Some(json!([])), true);
        offline.connected = false;
        assert_eq!(state(&[offline]).unwrap().scratch, None);
    }

    #[test]
    fn it_stands_in_for_home_and_a_new_thread_without_a_project() {
        assert!(is_home(&Route::parse("/")));
        assert!(is_home(&Route::parse("/new")));
        assert!(!is_home(&Route::parse("/new?project=p")));
        assert!(!is_home(&Route::parse("/settings/general")));
    }

    #[test]
    fn the_words_are_the_webs() {
        assert_eq!(TITLE, "What should we work on?");
        assert_eq!(ADD_OR_START, "Add a project, or start without one.");
        assert_eq!(ADD_TO_START, "Add a project to start your first thread.");
        assert_eq!(ADD_PROJECT, "Add project");
        assert_eq!(START_WITHOUT, "Start without a project");
    }
}
