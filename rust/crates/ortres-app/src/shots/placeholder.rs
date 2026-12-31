//! The placeholder screen for F6. F8 replaces it (or adds beside it) with `settings.general`.
//!
//! It only uses the component theme (`cx.theme()`) so the light and dark runs differ where the
//! theme says they should, with no colours, sizes or fonts named here.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{AnyView, App, Context, IntoElement, Render, Window, div};

use super::registry::ScreenShot;

pub struct PlaceholderScreen;

impl Render for PlaceholderScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .flex()
            .items_center()
            .justify_center()
            .child("Ortres")
    }
}

pub fn build(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| PlaceholderScreen).into()
}

pub const SCREENSHOT: ScreenShot = ScreenShot {
    id: "placeholder",
    data_dir: "src/shots/placeholder",
    build,
};
