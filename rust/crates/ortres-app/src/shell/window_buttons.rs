//! Minimise, maximise and close on Windows, as large as the desktop app has them. The kit's own
//! are 34 px wide and cannot be set.

use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon};
use gpui_kit::*;

/// The width Windows gives these buttons.
const WIDTH: f32 = 46.;
/// The glyphs fill two thirds of their box, so this draws them 10 to 11 px wide.
const ICON: f32 = 16.;

/// Whether the app draws the buttons itself; elsewhere the kit or the system does.
pub const OWN: bool = cfg!(target_os = "windows");

#[derive(IntoElement)]
pub struct WindowButtons;

impl RenderOnce for WindowButtons {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let plain = (
            theme.secondary_hover,
            theme.secondary_active,
            theme.secondary_foreground,
        );
        let close = (theme.danger, theme.danger_active, theme.danger_foreground);
        let (size_name, size_icon) = if window.is_maximized() {
            ("Restore", IconName::WindowRestore)
        } else {
            ("Maximize", IconName::WindowMaximize)
        };
        let buttons = [
            (
                "Minimize",
                IconName::WindowMinimize,
                WindowControlArea::Min,
                plain,
            ),
            (size_name, size_icon, WindowControlArea::Max, plain),
            (
                "Close",
                IconName::WindowClose,
                WindowControlArea::Close,
                close,
            ),
        ];
        div()
            .flex()
            .flex_none()
            .h_full()
            .children(buttons.map(|(name, icon, area, colors)| {
                let (hover, active, ink) = colors;
                div()
                    .id(name)
                    .role(Role::Button)
                    .aria_label(name)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(WIDTH))
                    .h_full()
                    // Else the bar below, which moves the window, takes the press.
                    .occlude()
                    .hover(move |style| style.bg(hover).text_color(ink))
                    .active(move |style| style.bg(active).text_color(ink))
                    // Windows acts on the press itself.
                    .window_control_area(area)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .child(Icon::new(icon).size(px(ICON)))
            }))
    }
}
