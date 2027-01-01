//! The bar over a thread: which thread this is, the folder and branch it works in, and its Git
//! actions.

pub mod actions;
mod balance;
pub mod bar;
pub mod checkout;
mod commit;
mod header;
pub mod machine;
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

/// This part of the thread page (`thread/page.rs`): the header.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    let context = context.clone();
    let view = cx.new(|cx| GitBar {
        header: cx.new(|cx| Header::new(context, window, cx)),
    });
    Some(view.into())
}

/// The row under the message box: where the thread works (`BranchToolbar`,
/// `ComposerWorkspaceStatus`). The composer draws it.
pub fn strip(context: &Entity<ThreadContext>, cx: &mut App) -> Entity<BranchBar> {
    let context = context.clone();
    cx.new(|cx| BranchBar::new(context, Shows::Strip, cx))
}

/// The strip of the recorded thread, or of a new one in its project, for pictures.
pub fn recorded_strip(new_thread: bool, cx: &mut App) -> Entity<BranchBar> {
    let recorded = recorded();
    let context = cx.new(|cx| ThreadContext::new(&Route::parse("/new"), cx));
    let mut place = recorded_place(&recorded);
    if new_thread {
        place.thread = None;
        place.worktree_path = None;
    }
    let status = serde_json::from_value(recorded["status"].clone()).unwrap_or_default();
    let cwd = place.cwd().unwrap_or_default().to_owned();
    let checkout = cx.new(|_| Checkout::recorded(&cwd, status));
    cx.new(|cx| BranchBar::recorded(context, place, checkout, Shows::Strip, cx))
}

pub struct GitBar {
    header: Entity<Header>,
}

impl GitBar {
    /// The bar of the recorded thread, for pictures.
    pub fn recorded(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let place = recorded_place(&recorded());
        let context = cx.new(|cx| ThreadContext::new(&Route::parse("/new"), cx));
        Self {
            header: cx.new(|cx| Header::recorded(context, place, window, cx)),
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
        let sizes = Theme::installed(cx).sizes;
        h_flex()
            .flex_shrink_0()
            .w_full()
            .h(sizes.workspace_topbar_height)
            .pl(sizes.workspace_gutter_sm)
            // The panel's buttons stand over this end of the bar.
            .pr(px(96.))
            .text_sm()
            .child(div().flex_1().min_w_0().child(self.header.clone()))
    }
}
