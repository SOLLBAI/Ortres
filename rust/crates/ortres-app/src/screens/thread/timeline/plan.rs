//! The plan an agent proposes (`ProposedPlanCard.tsx`).

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button as KitButton;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_shared::proposed_plan_text::{proposed_plan_title, strip_displayed_plan_markdown};

use super::draw::id;
use super::rows::TimelineRow;
use super::strings;
use super::view::{QuoteTarget, TimelineView};
use crate::screens::thread::panel::file::document;
use crate::ui::{Badge, BadgeVariant, Button, ButtonSize, ButtonVariant};

/// The height of a long plan before it is opened, 26 rem.
const FOLDED_HEIGHT: Pixels = px(416.);
const PREVIEW_LINES: usize = 10;

fn is_long(markdown: &str) -> bool {
    markdown.encode_utf16().count() > 900 || markdown.split('\n').count() > 20
}

/// `buildCollapsedProposedPlanPreviewMarkdown`
fn preview(markdown: &str) -> String {
    let shown = strip_displayed_plan_markdown(markdown);
    let mut lines = Vec::new();
    let (mut visible, mut has_more) = (0, false);
    for line in shown.trim_end().split('\n').map(str::trim_end) {
        let is_visible = !line.trim().is_empty();
        if is_visible && visible >= PREVIEW_LINES {
            has_more = true;
            break;
        }
        visible += usize::from(is_visible);
        lines.push(line);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        let unavailable = || strings::PLAN_PREVIEW_UNAVAILABLE.to_owned();
        return proposed_plan_title(markdown).unwrap_or_else(unavailable);
    }
    if has_more {
        lines.extend(["", "..."]);
    }
    lines.join("\n")
}

/// `buildProposedPlanMarkdownFilename`
fn file_name(markdown: &str) -> String {
    let title = proposed_plan_title(markdown).unwrap_or_default();
    let mut name = String::new();
    for character in title.to_lowercase().chars() {
        if "`'\".,!?()[]{}".contains(character) {
            continue;
        }
        if character.is_ascii_alphanumeric() {
            name.push(character);
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_end_matches('-');
    let name = if name.is_empty() { "plan" } else { name };
    format!("{name}.md")
}

impl TimelineView {
    pub(super) fn plan_card(&mut self, row: &TimelineRow, cx: &mut Context<Self>) -> AnyElement {
        let theme = std::rc::Rc::clone(&self.theme);
        let colors = theme.colors;
        let markdown = row.item.str("markdown").unwrap_or_default();
        let title = proposed_plan_title(markdown);
        let title = title.unwrap_or_else(|| strings::PROPOSED_PLAN.to_owned());
        let can_fold = is_long(markdown);
        let is_open = self.open_messages.contains(&row.key.item);
        let is_folded = can_fold && !is_open;
        let shown = if is_folded {
            preview(markdown)
        } else {
            strip_displayed_plan_markdown(markdown)
        };
        let contents: Arc<str> = format!("{}\n", markdown.trim_end()).into();
        let name = file_name(markdown);
        let menu = KitButton::new(id(&row.key, "plan-actions"))
            .icon(Icon::new(IconName::Ellipsis))
            .outline()
            .xsmall()
            .accessibility_label(strings::PLAN_ACTIONS)
            .dropdown_menu(move |menu, _, _| {
                let copied = Arc::clone(&contents);
                let saved = Arc::clone(&contents);
                let name = name.clone();
                menu.item(
                    PopupMenuItem::new(strings::COPY_PLAN).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()));
                    }),
                )
                .item(
                    PopupMenuItem::new(strings::DOWNLOAD_PLAN).on_click(move |_, _, cx| {
                        let bytes = Arc::new(saved.as_bytes().to_vec());
                        document::save_as(&name, bytes, cx);
                    }),
                )
            });
        let text = {
            let can_quote = !self.is_watched && self.composer.is_some();
            let quote = can_quote
                .then(|| QuoteTarget::of(row, Arc::from(shown.as_str()), 0))
                .flatten();
            match quote {
                Some(target) => self.quotable_markdown(&row.key, &shown, None, target, cx),
                None => self.markdown(&row.key, &shown, None, cx),
            }
        };
        let item = Arc::clone(&row.key.item);
        let fade = linear_gradient(
            180.,
            linear_color_stop(colors.card.opacity(0.), 0.),
            linear_color_stop(colors.card.opacity(0.95), 1.),
        );
        let card = div()
            .w_full()
            .p_5()
            .rounded(theme.sizes.radius_2xl)
            .border_1()
            .border_color(colors.border.opacity(0.8))
            .bg(colors.card.opacity(0.7))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                Badge::new(id(&row.key, "plan-badge"), strings::PLAN_BADGE)
                                    .variant(BadgeVariant::Secondary),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(title),
                            ),
                    )
                    .child(menu),
            )
            .child(
                div()
                    .relative()
                    .mt_4()
                    .text_sm()
                    .when(is_folded, |body| {
                        body.max_h(FOLDED_HEIGHT).overflow_hidden()
                    })
                    .child(text)
                    .when(is_folded, |body| {
                        body.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .h_24()
                                .bg(fade),
                        )
                    }),
            )
            .when(can_fold, |card| {
                let label = if is_open {
                    strings::COLLAPSE_PLAN
                } else {
                    strings::EXPAND_PLAN
                };
                card.child(
                    div().mt_4().flex().justify_center().child(
                        Button::new(id(&row.key, "plan-fold"))
                            .label(label)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_message(&item, cx);
                            })),
                    ),
                )
            });
        div().px_1().py_0p5().pb_2().child(card).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn a_long_plan_shows_its_first_lines() {
        let body: Vec<String> = (1..=30).map(|line| format!("- step {line}")).collect();
        let markdown = format!("# Ship it\n\n{}", body.join("\n"));
        assert!(is_long(&markdown));
        let shown = preview(&markdown);
        assert!(shown.starts_with("- step 1\n"));
        assert!(shown.ends_with("- step 10\n\n..."));
    }

    #[test]
    fn a_plan_is_named_after_its_heading() {
        assert_eq!(file_name("# Ship it (v2)!\n\nbody"), "ship-it-v2.md");
        assert_eq!(file_name("body only"), "plan.md");
    }
}
