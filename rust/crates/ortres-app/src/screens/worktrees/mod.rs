//! Several worktrees at once, the branch they start from, and the repositories they take.

pub mod base_branch;
pub mod parallel;
pub mod repositories;
pub mod rules;
pub mod strings;
#[cfg(test)]
mod tests;

use gpui_kit::base::{h_flex, v_flex};
use gpui_kit::*;
use ortres_client::store::Row;
use serde_json::Value;

use self::base_branch::BaseBranchPicker;
use self::parallel::ParallelWorktrees;
use self::repositories::Repositories;
use self::rules::Origin;
use crate::screens::thread::page::ThreadContext;

pub const SCREEN_ID: &str = "U10";
pub const IMPLEMENTED: bool = true;

/// These are dialogs and controls over a thread, so their address shows the thread page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or_default()
}

/// The recorded dialog, checklist and picker, for pictures.
pub struct Recorded {
    parallel: Option<Entity<ParallelWorktrees>>,
    repositories: Entity<Repositories>,
    base_branch: Entity<BaseBranchPicker>,
}

impl Recorded {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recorded = fixture();
        let row = |name: &str| Row::from(recorded[name].clone());
        let origin = Origin::of(&row("project"), &row("thread"));
        let brief = recorded["brief"].as_str().unwrap_or_default().to_owned();
        let parallel = origin.map(|origin| {
            cx.new(|cx| {
                let view = ParallelWorktrees::new(String::new(), origin, window, cx);
                view.fill(brief, window, cx);
                view
            })
        });
        let route = crate::shell::route::Route::parse("/new");
        let context = cx.new(|cx| ThreadContext::new(&route, cx));
        let root = recorded["project"]["workspaceRoot"].as_str();
        let root = root.unwrap_or_default().to_owned();
        let repositories = cx.new(|cx| {
            let id = "project-1".to_owned();
            let mut view = Repositories::new(context, id, root.clone(), cx);
            view.take_folders(&recorded["folders"], &root, cx);
            view
        });
        let base_branch = cx.new(|cx| BaseBranchPicker::new(Some(root), "main".into(), true, cx));
        Self {
            parallel,
            repositories,
            base_branch,
        }
    }
}

impl Render for Recorded {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = self
            .repositories
            .update(cx, |repositories, cx| repositories.render_list(cx));
        v_flex()
            .gap_6()
            .children(self.parallel.clone())
            .child(h_flex().child(self.repositories.clone()))
            .child(list)
            .child(self.base_branch.clone())
    }
}
