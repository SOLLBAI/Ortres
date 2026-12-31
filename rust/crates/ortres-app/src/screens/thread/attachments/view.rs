//! The attachments above the text, and the large view of one image.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::prepare::format_attachment_size;
use super::strings as copy;
use crate::screens::thread::composer::draft::DraftAttachment;
use crate::screens::thread::composer::popup::PopupKind;
use crate::screens::thread::composer::state::Composer;
use crate::theme::Theme;
use crate::ui::{ButtonSize, ButtonVariant, IconButton, Spinner, SpinnerSize, Tooltip};

const TILE: Pixels = px(64.);

impl Composer {
    pub fn draw_attachments(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let draft = self.active_draft().filter(|draft| !draft.has_no_files())?;
        let colors = Theme::installed(cx).colors;
        let (images, files): (Vec<_>, Vec<_>) =
            (draft.attachments.iter()).partition(|held| held.preview.is_some());
        let images: Vec<AnyElement> = images
            .into_iter()
            .map(|held| self.image_tile(held, cx))
            .collect();
        let mut rows: Vec<AnyElement> = files
            .into_iter()
            .map(|held| self.file_row(held, cx))
            .collect();
        for (id, name) in &draft.preparing {
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .text_sm()
                    .child(Spinner::new(format!("preparing-{id}")).size(SpinnerSize::Sm))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.muted_foreground)
                            .child(format!("{} {name}", copy::PREPARING)),
                    )
                    .into_any_element(),
            );
        }
        let strip = div()
            .id("composer-attachments")
            .role(Role::List)
            .max_h(px(180.))
            .overflow_y_scroll()
            .when(!images.is_empty(), |strip| {
                strip.child(div().mb_3().flex().flex_wrap().gap_2().children(images))
            })
            .when(!rows.is_empty(), |strip| {
                strip.child(div().mb_3().flex().flex_col().gap_1().children(rows))
            });
        Some(strip.into_any_element())
    }

    fn remove_button(&self, held: &DraftAttachment, cx: &mut Context<Self>) -> IconButton {
        let id = held.id;
        IconButton::new(format!("remove-attachment-{id}"), IconName::X)
            .label(format!("Remove {}", held.name))
            .size(ButtonSize::IconXs)
            .variant(ButtonVariant::MediaClose)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.remove_attachment(id, window, cx);
            }))
    }

    fn image_tile(&self, held: &DraftAttachment, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let (id, name) = (held.id, held.name.clone());
        let remove = self.remove_button(held, cx);
        div()
            .relative()
            .flex_none()
            .size(TILE)
            .child(
                div()
                    .id(("attachment", id as usize))
                    .role(Role::Button)
                    .aria_label(format!("Preview {name}"))
                    .tab_index(0)
                    .size_full()
                    .overflow_hidden()
                    .rounded(sizes.radius_lg)
                    .border_1()
                    .border_color(colors.border.opacity(0.8))
                    .bg(colors.background)
                    .cursor_pointer()
                    .focus_visible(|tile| tile.border_color(colors.ring))
                    .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.viewed.clear();
                        this.toggle_popup(PopupKind::Image(id), None, window, cx);
                    }))
                    .children(held.preview.clone().map(|preview| {
                        img(preview)
                            .size_full()
                            .object_fit(ObjectFit::Cover)
                            .with_fallback(move || {
                                Icon::new(IconName::Image)
                                    .text_color(colors.secondary_label)
                                    .into_any_element()
                            })
                    })),
            )
            .child(div().absolute().top_1().right_1().child(remove))
            .into_any_element()
    }

    fn file_row(&self, held: &DraftAttachment, cx: &mut Context<Self>) -> AnyElement {
        let colors = Theme::installed(cx).colors;
        let icon = if held.is_image {
            IconName::Image
        } else {
            IconName::FileText
        };
        let remove = self.remove_button(held, cx).variant(ButtonVariant::Ghost);
        div()
            .id(("attachment", held.id as usize))
            .role(Role::ListItem)
            .aria_label(held.name.clone())
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .py_1()
            .text_sm()
            .child(
                Icon::new(icon)
                    .size(px(16.))
                    .text_color(colors.muted_foreground),
            )
            .child(div().min_w_0().truncate().child(held.name.clone()))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(colors.secondary_label)
                    .child(format_attachment_size(held.size())),
            )
            .child(div().ml_auto().child(remove))
            .into_any_element()
    }

    /// Shows the image `by` places further on.
    fn turn_image(&mut self, by: isize, cx: &mut Context<Self>) {
        let Some(PopupKind::Image(shown)) = self.popup.as_ref().map(|popup| popup.kind.clone())
        else {
            return;
        };
        let images: Vec<u64> = self.images().map(|held| held.id).collect();
        let Some(place) = images.iter().position(|id| *id == shown) else {
            return;
        };
        let next = place
            .checked_add_signed(by)
            .and_then(|next| images.get(next));
        if let (Some(next), Some(popup)) = (next, &mut self.popup) {
            popup.kind = PopupKind::Image(*next);
            popup.highlighted = 0;
            cx.notify();
        }
    }

    /// What the large view turns through: a sent message's pictures, else the box's.
    fn images(&self) -> impl Iterator<Item = &DraftAttachment> {
        let draft = self.active_draft().filter(|_| self.viewed.is_empty());
        draft
            .into_iter()
            .flat_map(|draft| &draft.attachments)
            .chain(&self.viewed)
            .filter(|held| held.preview.is_some())
    }

    /// Opens the large view on the picture at `at` of a sent message.
    pub fn view_pictures(
        &mut self,
        pictures: Vec<(String, Arc<Image>)>,
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewed = pictures.into_iter().zip(0..);
        self.viewed = viewed
            .map(|((name, image), id)| DraftAttachment {
                id,
                is_image: true,
                name,
                mime_type: String::new(),
                bytes: Arc::default(),
                pasted_text: false,
                preview: Some(image),
                stored: None,
            })
            .collect();
        self.popup = None;
        self.toggle_popup(PopupKind::Image(at as u64), None, window, cx);
    }

    /// `ExpandedImageDialog`: one image over the whole window. A click on it shows it at its own
    /// size, which can then be scrolled.
    pub fn draw_image(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let popup = self.popup.as_ref()?;
        let PopupKind::Image(shown) = popup.kind else {
            return None;
        };
        let (focus, is_zoomed) = (popup.focus.clone(), popup.highlighted == 1);
        let count = self.images().count();
        let place = self.images().position(|held| held.id == shown)?;
        let held = self.images().nth(place)?.clone();
        let theme = Theme::installed(cx);
        let (colors, sizes) = (theme.colors, theme.sizes);
        let picture = held.preview.map(|preview| {
            let picture = img(preview)
                .with_fallback(move || div().child(copy::NOT_LOADED).into_any_element());
            let picture = if is_zoomed {
                picture.flex_none()
            } else {
                picture
                    .max_w_full()
                    .max_h_full()
                    .object_fit(ObjectFit::Contain)
            };
            div()
                .id("expanded-image")
                .role(Role::Button)
                .aria_label(format!("{}, zoomable image", held.name))
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .when(is_zoomed, |frame| frame.overflow_scroll().items_start())
                .cursor_pointer()
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(popup) = &mut this.popup {
                        popup.highlighted = 1 - popup.highlighted.min(1);
                        cx.notify();
                    }
                }))
                .child(picture)
        });
        let turn = |id: &'static str, icon, label: &'static str, by: isize, disabled| {
            IconButton::new(id, icon)
                .label(label)
                .variant(ButtonVariant::MediaNavigation)
                .disabled(disabled)
                .on_click(cx.listener(move |this, _, _, cx| this.turn_image(by, cx)))
        };
        let turns = (count > 1).then(|| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(turn(
                    "expanded-previous",
                    IconName::ChevronLeft,
                    copy::PREVIOUS,
                    -1,
                    place == 0,
                ))
                .child(format!("{} / {count}", place + 1))
                .child(turn(
                    "expanded-next",
                    IconName::ChevronRight,
                    copy::NEXT,
                    1,
                    place + 1 == count,
                ))
        });
        let close = IconButton::new("expanded-close", IconName::X)
            .label(copy::CLOSE_PREVIEW)
            .variant(ButtonVariant::MediaClose)
            .on_click(cx.listener(|this, _, window, cx| this.close_popup(window, cx)));
        let viewport = window.viewport_size();
        let dialog = div()
            .id("expanded-image-dialog")
            .role(Role::Dialog)
            .aria_label(copy::EXPANDED)
            .track_focus(&focus)
            .occlude()
            .w(viewport.width)
            .h(viewport.height)
            .p_6()
            .flex()
            .flex_col()
            .items_center()
            .gap_3()
            .bg(colors.background.opacity(0.94))
            .text_color(colors.foreground)
            .text_sm()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                cx.stop_propagation();
                match event.keystroke.key.as_str() {
                    "escape" => this.close_popup(window, cx),
                    "left" => this.turn_image(-1, cx),
                    "right" => this.turn_image(1, cx),
                    _ => {}
                }
            }))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(sizes.radius_md)
                    .child(div().flex_1().min_w_0().truncate().child(held.name.clone()))
                    .children(turns)
                    .child(close),
            )
            .children(picture);
        let over = anchored().position(point(px(0.), px(0.))).child(dialog);
        Some(deferred(over).with_priority(2).into_any_element())
    }
}
