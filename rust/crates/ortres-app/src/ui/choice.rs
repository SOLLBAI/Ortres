use std::rc::Rc;

use gpui_kit::base::h_flex;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::button::outlined;

type PickHandler = Rc<dyn Fn(&SharedString, &mut Window, &mut App)>;

/// A select for a value the screen already holds, so it needs no state entity of its own.
#[derive(IntoElement)]
pub struct Choice {
    id: SharedString,
    value: SharedString,
    options: Vec<(SharedString, SharedString)>,
    several: Option<(SharedString, Vec<SharedString>)>,
    disabled: bool,
    tall: bool,
    xs: bool,
    fill: bool,
    width: f32,
    aria_label: Option<SharedString>,
    on_pick: Option<PickHandler>,
}

impl Choice {
    pub fn new(id: impl Into<SharedString>, value: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            value: value.into(),
            options: Vec::new(),
            several: None,
            disabled: false,
            tall: false,
            xs: false,
            fill: false,
            width: 160.,
            aria_label: None,
            on_pick: None,
        }
    }

    /// As high as a field and an icon button, to stand in one row with them.
    /// The trigger's width in pixels, where the web's is wider than 160.
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    /// The web's `xs` trigger, inside a line of small text.
    pub fn xs(mut self) -> Self {
        self.xs = true;
        self
    }

    /// As wide as its place, like a select of a dialog's form.
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }

    pub fn tall(mut self) -> Self {
        self.tall = true;
        self
    }

    pub fn option(
        mut self,
        value: impl Into<SharedString>,
        label: impl Into<SharedString>,
    ) -> Self {
        self.options.push((value.into(), label.into()));
        self
    }

    pub fn options<V: Into<SharedString>, L: Into<SharedString>>(
        mut self,
        options: impl IntoIterator<Item = (V, L)>,
    ) -> Self {
        self.options.extend(
            options
                .into_iter()
                .map(|(value, label)| (value.into(), label.into())),
        );
        self
    }

    /// Several values at once: the text of the button and the checked values. A pick hands over
    /// the option to add or to take away.
    pub fn several(
        mut self,
        label: impl Into<SharedString>,
        checked: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        self.several = Some((label.into(), checked.into_iter().map(Into::into).collect()));
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub fn on_pick(
        mut self,
        handler: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_pick = Some(Rc::new(handler));
        self
    }

    /// The label of the current value, or the value itself when no option has it.
    pub fn selected_label(&self) -> SharedString {
        self.options
            .iter()
            .find(|(value, _)| *value == self.value)
            .map_or_else(|| self.value.clone(), |(_, label)| label.clone())
    }
}

impl RenderOnce for Choice {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (label, checked) = match self.several.clone() {
            Some(several) => several,
            None => (self.selected_label(), vec![self.value.clone()]),
        };
        // The value at the left and the arrow at the right, as the web's select has them.
        let content = h_flex()
            .w_full()
            .justify_between()
            .gap(px(6.))
            .map(|it| if self.xs { it.text_xs() } else { it.text_sm() })
            .child(div().min_w_0().truncate().child(label.clone()))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(14.))
                    .flex_none()
                    .text_color(cx.theme().muted_foreground),
            );
        let trigger = KitButton::new(ElementId::Name(self.id))
            .ghost()
            .accessibility_label(self.aria_label.unwrap_or(label))
            .disabled(self.disabled)
            .h(px(if self.xs {
                24.
            } else if self.tall {
                32.
            } else {
                28.
            }))
            .map(|it| {
                if self.fill {
                    it.w_full()
                } else {
                    it.w(px(self.width))
                }
            })
            .px(px(9.))
            .rounded(px(8.))
            .child(content);
        let trigger = outlined(trigger, cx).when(self.disabled, |it| it.opacity(0.64));
        let (options, on_pick) = (self.options, self.on_pick);
        trigger.dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            options
                .iter()
                .fold(menu.min_w(px(160.)), |menu, (option, label)| {
                    let mut item =
                        PopupMenuItem::new(label.clone()).checked(checked.contains(option));
                    if let Some(on_pick) = on_pick.clone() {
                        let option = option.clone();
                        item = item.on_click(move |_, window, cx| on_pick(&option, window, cx));
                    }
                    menu.item(item)
                })
        })
    }
}

type RunHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// A row's "more actions" button and its menu.
#[derive(IntoElement)]
pub struct ActionMenu {
    id: SharedString,
    aria_label: SharedString,
    disabled: bool,
    /// An entry without a handler is shown and cannot be picked.
    items: Vec<(SharedString, Option<RunHandler>)>,
}

impl ActionMenu {
    pub fn new(id: impl Into<SharedString>, aria_label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            aria_label: aria_label.into(),
            disabled: false,
            items: Vec::new(),
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn item(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.items.push((label.into(), Some(Rc::new(on_click))));
        self
    }

    pub fn disabled_item(mut self, label: impl Into<SharedString>) -> Self {
        self.items.push((label.into(), None));
        self
    }
}

impl RenderOnce for ActionMenu {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let items = self.items;
        KitButton::new(ElementId::Name(self.id))
            .ghost()
            .small()
            .icon(IconName::Ellipsis)
            .accessibility_label(self.aria_label)
            .disabled(self.disabled)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                items
                    .iter()
                    .fold(menu.min_w(px(160.)), |menu, (label, on_click)| {
                        let item = PopupMenuItem::new(label.clone());
                        menu.item(match on_click.clone() {
                            Some(on_click) => {
                                item.on_click(move |_, window, cx| on_click(window, cx))
                            }
                            None => item.disabled(true),
                        })
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn shows_the_label_of_the_value_and_keeps_an_unknown_value() {
        let options = [("hold", "Hold"), ("direct", "Direct")];
        let known = Choice::new("quit", "direct").options(options);
        assert_eq!(known.selected_label(), "Direct");
        let unknown = Choice::new("quit", "later").options(options);
        assert_eq!(unknown.selected_label(), "later");
    }
}
