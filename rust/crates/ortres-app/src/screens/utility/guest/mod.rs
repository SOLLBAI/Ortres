//! Screen UT4 (`GuestPage.tsx`). A guest joins with the secret in a link's `#` part, which only
//! a browser opens: the app has no such link, so it has what the web page shows without one.

use gpui_kit::*;

use crate::theme::Theme;

pub const SCREEN_ID: &str = "UT4";
pub const IMPLEMENTED: bool = true;

const LINK_ENDED_OR_INVALID: &str = "This link has ended or is not valid";
const ASK_FOR_A_NEW_LINK: &str = "Ask the owner for a new link. Each link works in one browser.";

pub fn render(
    _: &mut crate::shell::Shell,
    _: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    let theme = Theme::installed(cx);
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .max_w(px(384.))
                .p_6()
                .text_center()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(LINK_ENDED_OR_INVALID),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(ASK_FOR_A_NEW_LINK),
                ),
        )
        .into_any_element()
}
