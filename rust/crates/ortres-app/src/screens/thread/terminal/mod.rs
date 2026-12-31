//! The terminals of a thread (`ThreadTerminalDrawer.tsx`), as a tab of the right panel.

mod grid;
mod keys;
mod screen;
mod strings;
mod tabs;
mod view;

use gpui_kit::*;

pub use self::tabs::TerminalTabs;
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

/// This part of the thread page (`thread/page.rs`), as a tab of its own.
pub fn part(context: &Entity<ThreadContext>, _: &mut Window, cx: &mut App) -> Option<AnyView> {
    let context = context.clone();
    Some(cx.new(|cx| TerminalTabs::new(context, cx)).into())
}

/// The tabs with a recorded screen, for pictures.
pub fn recorded(context: &Entity<ThreadContext>, cx: &mut App) -> AnyView {
    let context = context.clone();
    cx.new(|cx| {
        let mut tabs = TerminalTabs::new(context, cx);
        tabs.show_recorded(&["term-1", "term-2"], RECORDED, cx);
        tabs
    })
    .into()
}
