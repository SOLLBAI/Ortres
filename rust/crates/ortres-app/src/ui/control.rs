//! What a plain element needs to be a control: a role, a name, a place in the Tab order and a
//! visible focus. GPUI itself sends Enter and Space to the focused element's click handler.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;

pub trait Control: StatefulInteractiveElement + Styled + Sized {
    fn control(self, role: Role, name: impl Into<SharedString>, cx: &App) -> Self {
        let ring = BoxShadow {
            color: cx.theme().ring,
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.),
            inset: true,
        };
        self.role(role)
            .aria_label(name)
            .tab_index(0)
            .cursor_pointer()
            .focus_visible(move |style| style.shadow(vec![ring.clone()]))
    }
}

impl<T: StatefulInteractiveElement + Styled> Control for T {}
