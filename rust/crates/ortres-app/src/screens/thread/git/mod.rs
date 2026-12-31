//! The bar over a thread: which thread this is, the folder and branch it works in, and its Git
//! actions.

pub mod actions;
pub mod bar;
pub mod checkout;
mod commit;
mod header;
mod machine;
pub mod place;
mod publish;
pub mod rules;
pub mod strings;
#[cfg(test)]
mod tests;

use gpui_kit::base::h_flex;
use gpui_kit::*;
use ortres_client::store::{Row, ShellSnapshot};
use serde_json::Value;

use crate::screens::thread::page::{NewThread, ThreadContext};
use crate::shell::route::Route;
use crate::theme::Theme;
use actions::{GitActions, Look};
use bar::{BranchBar, Shows};
use checkout::Checkout;
use header::Header;
use place::Place;

pub const SCREEN_ID: &str = "C6";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

/// This part of the thread page (`thread/page.rs`).
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    let context = context.clone();
    let view = cx.new(|cx| GitBar {
        header: cx.new(|cx| Header::new(context.clone(), window, cx)),
        branches: cx.new(|cx| BranchBar::new(context.clone(), Shows::Bar, cx)),
        actions: cx.new(|cx| GitActions::new(context, Look::Header, cx)),
    });
    Some(view.into())
}

pub struct GitBar {
    header: Entity<Header>,
    branches: Entity<BranchBar>,
    actions: Entity<GitActions>,
}

impl GitBar {
    /// The bar of the recorded thread, for pictures.
    pub fn recorded(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recorded = recorded();
        let context = cx.new(|cx| ThreadContext::new(&Route::parse("/new"), cx));
        let place = recorded_place(&recorded);
        let status = serde_json::from_value(recorded["status"].clone()).unwrap_or_default();
        let cwd = place.cwd().unwrap_or_default().to_owned();
        let checkout = cx.new(|_| Checkout::recorded(&cwd, status));
        Self {
            header: cx.new(|cx| Header::recorded(context.clone(), place.clone(), window, cx)),
            branches: cx.new(|cx| {
                BranchBar::recorded(
                    context.clone(),
                    place.clone(),
                    checkout.clone(),
                    Shows::Bar,
                    cx,
                )
            }),
            actions: cx.new(|cx| GitActions::recorded(context, checkout, Look::Header, cx)),
        }
    }
}

pub fn recorded() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or_default()
}

pub fn recorded_place(recorded: &Value) -> Place {
    let rows = |name: &str| -> std::sync::Arc<Vec<Row>> {
        let rows = recorded[name].as_array().into_iter().flatten();
        std::sync::Arc::new(rows.cloned().map(Row::from).collect())
    };
    let snapshot = ShellSnapshot {
        projects: rows("projects"),
        threads: rows("threads"),
        ..ShellSnapshot::default()
    };
    Place::of(
        Some(&snapshot),
        None,
        Some("thread-1"),
        &NewThread::default(),
    )
}

impl Render for GitBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx);
        h_flex()
            .flex_shrink_0()
            .w_full()
            .h(theme.sizes.workspace_topbar_height)
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(theme.colors.border)
            .text_sm()
            .child(div().flex_1().min_w_0().child(self.header.clone()))
            .child(div().min_w_0().child(self.branches.clone()))
            .child(div().flex_shrink_0().child(self.actions.clone()))
    }
}
