//! The terminals of a thread (`ThreadTerminalDrawer.tsx`), as a tab of the right panel.

mod grid;
mod groups;
mod home;
mod keys;
mod menu;
mod path_link;
mod screen;
mod strings;
mod tabs;
mod view;

use gpui_kit::*;

use self::home::{Drawer, InPanel};
pub use self::tabs::TerminalTabs;
pub use self::view::{TerminalView, Typed};
use crate::screens::thread::page::ThreadContext;

pub const SCREEN_ID: &str = "T1";
pub const IMPLEMENTED: bool = true;

/// Output as a shell writes it, for pictures.
const RECORDED: &str = "\x1b[32m~/shop\x1b[0m $ cargo test\r\n\
    \x1b[1;32m   Compiling\x1b[0m cart v0.1.0\r\n\
    running 3 tests\r\n\
    test total::adds_prices ... \x1b[32mok\x1b[0m\r\n\
    test total::rounds_tax ... \x1b[31mFAILED\x1b[0m\r\n\
    \x1b[7m 1 failed \x1b[0m  \x1b[4mhttp://localhost:5173/\x1b[0m\r\n\
    \x1b[38;5;208m256\x1b[0m \x1b[38;2;120;90;220mtrue colour\x1b[0m \x1b[3mitalic\x1b[0m 漢字\r\n\
    \x1b[32m~/shop\x1b[0m $ ";

/// The terminals are a part of the thread page, so their address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// The terminals of one thread page, which its drawer and its panel both show.
#[derive(Default)]
struct Shared(Vec<(WeakEntity<ThreadContext>, WeakEntity<TerminalTabs>)>);

impl Global for Shared {}

pub(super) fn shared(context: &Entity<ThreadContext>, cx: &mut App) -> Entity<TerminalTabs> {
    let held = &mut cx.default_global::<Shared>().0;
    held.retain(|(context, tabs)| context.upgrade().is_some() && tabs.upgrade().is_some());
    let found = held
        .iter()
        .find(|(held, _)| held.entity_id() == context.entity_id())
        .and_then(|(_, tabs)| tabs.upgrade());
    if let Some(tabs) = found {
        return tabs;
    }
    let owner = context.downgrade();
    let context = context.clone();
    let tabs = cx.new(|cx| TerminalTabs::new(context, cx));
    cx.default_global::<Shared>()
        .0
        .push((owner, tabs.downgrade()));
    tabs
}

/// The terminals as a tab of the right panel.
pub fn part(context: &Entity<ThreadContext>, _: &mut Window, cx: &mut App) -> Option<AnyView> {
    let tabs = shared(context, cx);
    Some(cx.new(|cx| InPanel::new(tabs, cx)).into())
}

/// The terminals as the drawer under the chat (`thread/page.rs`).
pub fn drawer(context: &Entity<ThreadContext>, cx: &mut App) -> Option<AnyView> {
    context.read(cx).work_id()?;
    let tabs = shared(context, cx);
    Some(cx.new(|cx| Drawer::new(tabs, cx)).into())
}

/// The panel's tab with a recorded screen, for pictures.
pub fn recorded(context: &Entity<ThreadContext>, cx: &mut App) -> AnyView {
    let tabs = shared(context, cx);
    tabs.update(cx, |tabs, cx| {
        tabs.show_recorded(&["term-1", "term-2"], RECORDED, cx);
    });
    cx.new(|cx| InPanel::new(tabs, cx)).into()
}
