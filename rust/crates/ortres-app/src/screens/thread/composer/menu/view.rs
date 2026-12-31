//! What the list looks like.

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::composer_trigger::ComposerTriggerKind;

use super::{Item, Menu};
use crate::screens::thread::composer::banner::drawer;
use crate::screens::thread::composer::state::Composer;
use crate::theme::Theme;
use crate::ui::{Badge, BadgeSize, BadgeVariant};

const ROW_HEIGHT: Pixels = px(28.);
/// `max-h-72`, without its padding.
const MAX_HEIGHT: Pixels = px(272.);

impl Menu {
    /// Commands and skills have none.
    fn icon(&self, item: &Item) -> Option<IconName> {
        match self.trigger.as_ref()?.kind {
            ComposerTriggerKind::Path if !item.is_path => Some(IconName::MessagesSquare),
            ComposerTriggerKind::Path if item.label.ends_with('/') => Some(IconName::Folder),
            ComposerTriggerKind::Path => Some(IconName::FileText),
            ComposerTriggerKind::PullRequest => Some(IconName::GitPullRequest),
            _ => None,
        }
    }
}

impl Composer {
    /// The list, which grows out of the top of the message box.
    pub fn draw_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.menu.is_open() {
            return None;
        }
        let muted = Theme::installed(cx).colors.secondary_label;
        let frame = drawer("composer-command-menu", cx).occlude();
        let count = self.menu.items.len();
        if count == 0 {
            let words = div()
                .px_5()
                .pt(px(9.))
                .pb_2()
                .text_color(muted)
                .child(self.menu.empty_text.clone());
            return Some(frame.child(words).into_any_element());
        }
        let this = cx.entity().downgrade();
        let rows = uniform_list("composer-command-rows", count, move |visible, _, cx| {
            let drawn = this.update(cx, |this, cx| {
                visible
                    .filter_map(|index| this.menu_row(index, cx))
                    .collect::<Vec<_>>()
            });
            drawn.unwrap_or_default()
        })
        .track_scroll(&self.menu.scroll)
        .h((ROW_HEIGHT * count as f32).min(MAX_HEIGHT));
        let list = frame
            .role(Role::ListBox)
            .child(div().px_1().py(px(3.)).child(rows));
        Some(list.into_any_element())
    }

    fn menu_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.menu.items.get(index)?;
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let is_highlighted = index == self.menu.highlighted;
        let row = div()
            .id(("composer-command", index))
            .role(Role::ListBoxOption)
            .aria_label(item.label.clone())
            .aria_selected(is_highlighted)
            .h(ROW_HEIGHT)
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .rounded(sizes.radius_lg)
            .cursor_pointer()
            .when(is_highlighted, |row| row.bg(colors.accent))
            .hover(|row| row.bg(colors.accent))
            // Keeps the keyboard in the message box.
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.menu.highlighted = index;
                this.accept_menu(window, cx);
            }))
            .children(self.menu.icon(item).map(|icon| {
                Icon::new(icon)
                    .size(px(16.))
                    .text_color(colors.muted_foreground)
            }))
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.45))
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(item.label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(colors.secondary_label)
                    .child(item.description.clone()),
            )
            .children(item.badge.clone().map(|badge| {
                Badge::new(format!("composer-command-badge-{index}"), badge)
                    .variant(BadgeVariant::Secondary)
                    .size(BadgeSize::Sm)
            }));
        Some(row.into_any_element())
    }
}
