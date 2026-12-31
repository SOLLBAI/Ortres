//! What the list looks like.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::composer_trigger::ComposerTriggerKind;

use super::{Choice, Item, Menu};
use crate::screens::thread::composer::state::Composer;
use crate::theme::Theme;
use crate::ui::{Badge, BadgeSize, BadgeVariant};

const ROW_HEIGHT: Pixels = px(30.);
const MAX_ROWS: usize = 9;

impl Menu {
    fn icon(&self, item: &Item) -> IconName {
        let kind = self.trigger.as_ref().map(|trigger| trigger.kind);
        match kind {
            Some(ComposerTriggerKind::Path) if !item.is_path => IconName::Bot,
            Some(ComposerTriggerKind::Path) if item.label.ends_with('/') => IconName::Folder,
            Some(ComposerTriggerKind::Path) => IconName::FileText,
            Some(ComposerTriggerKind::PullRequest) => IconName::GitPullRequest,
            Some(ComposerTriggerKind::Skill) => IconName::Sparkles,
            _ if item.badge.is_some() => IconName::Sparkles,
            _ if matches!(item.choice, Choice::Insert(_)) => IconName::Terminal,
            _ => IconName::Bot,
        }
    }
}

impl Composer {
    /// The list, which grows out of the top of the message box.
    pub fn draw_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.menu.is_open() {
            return None;
        }
        let theme = Theme::installed(cx);
        let (colors, text) = (theme.colors, theme.typography.text_2xs);
        let frame = div()
            .id("composer-command-menu")
            .occlude()
            .w_full()
            .p_1()
            .border_b_1()
            .border_color(colors.border);
        let count = self.menu.items.len();
        if count == 0 {
            let words = div()
                .px_3()
                .py_2()
                .text_size(text)
                .text_color(colors.secondary_label)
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
        .h(ROW_HEIGHT * count.min(MAX_ROWS) as f32);
        let list = frame.role(Role::ListBox).child(rows);
        Some(list.into_any_element())
    }

    fn menu_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.menu.items.get(index)?;
        let theme = Theme::installed(cx);
        let (colors, sizes, text) = (theme.colors, theme.sizes, theme.typography.text_2xs);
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
            .rounded(sizes.radius_md)
            .text_size(text)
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
            .child(
                Icon::new(self.menu.icon(item))
                    .small()
                    .text_color(colors.secondary_label),
            )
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
