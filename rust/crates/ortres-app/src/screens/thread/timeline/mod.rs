//! Screen C1 (Chat: the timeline). The rows and what they say come from `rows.rs`, which knows
//! nothing of the window; `view.rs` keeps the list in step with them and `draw.rs` draws them.

pub mod clock;
mod draw;
mod failure;
mod files;
mod holding;
pub(super) mod images;
mod lines;
mod marks;
mod plan;
pub mod recorded;
pub(in crate::screens::thread) mod rewind;
pub mod rows;
pub(super) mod split;
mod status;
pub(super) mod strings;
mod texts;
pub mod tools;
pub mod view;
pub mod visits;
mod words;

use gpui_kit::*;

use super::composer;
use super::page::ThreadContext;
use view::TimelineView;

pub const SCREEN_ID: &str = "C1";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::page::render(shell, window, cx)
}

/// The messages of the thread. It follows any [`ThreadContext`], so a page other than the
/// thread's own can hold it too.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    Some(view(context, window, cx).into())
}

/// The messages of a thread that the reader only watches: none of them can be forked, answered
/// or edited.
pub type OpenSubagent = std::rc::Rc<dyn Fn(&str, &mut Window, &mut App)>;

pub fn watched(
    context: &Entity<ThreadContext>,
    open_subagent: OpenSubagent,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let view = view(context, window, cx);
    view.update(cx, |view, _| {
        view.is_watched = true;
        view.on_subagent = Some(open_subagent);
    });
    view.into()
}

fn view(
    context: &Entity<ThreadContext>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<TimelineView> {
    let view = cx.new(|cx| TimelineView::for_thread(context, cx));
    let composer = composer::state::for_context(context, window, cx);
    view.update(cx, |view, cx| {
        view.answer_with(composer, cx);
        view.follow_window(window, cx);
    });
    view
}

#[cfg(test)]
mod tests;
