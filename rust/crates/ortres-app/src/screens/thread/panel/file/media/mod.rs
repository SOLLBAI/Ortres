//! Pictures of the project, drawn in the window. Sound and video open in the system's own
//! program through [`super::document`].

mod strings;

use std::sync::Arc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{Icon, IconName};
use gpui_kit::*;

use super::document::save_as;
use super::load::Place;
use crate::screens::thread::page::ThreadContext;
use crate::screens::thread::panel::shared::{count_label, file_name, message, tool_button};
use crate::theme::Theme;

pub const SCREEN_ID: &str = "D5";
pub const IMPLEMENTED: bool = true;

const ZOOM_STEP: f32 = 1.25;
const SMALLEST: f32 = 0.05;
const LARGEST: f32 = 8.;
/// Room around a picture that is fitted into the panel.
const MARGIN: f32 = 32.;

/// A picture is shown in a file tab, so its address shows the thread page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// No tab of its own: [`super::FileView`] shows the picture.
pub fn part(_: &Entity<ThreadContext>, _: &mut Window, _: &mut App) -> Option<AnyView> {
    None
}

pub struct ImageView {
    place: Place,
    image: Arc<Image>,
    /// `None` fits the picture into the panel.
    zoom: Option<f32>,
    scroll: ScrollHandle,
    focus: FocusHandle,
}

/// The largest scale, up to the real size, at which `image` fits into `room`.
fn fitting(image: Size<f32>, room: Size<f32>) -> f32 {
    if image.width <= 0. || image.height <= 0. || room.width <= 0. || room.height <= 0. {
        return 1.;
    }
    (room.width / image.width)
        .min(room.height / image.height)
        .min(1.)
}

impl ImageView {
    pub fn new(place: Place, format: ImageFormat, bytes: Vec<u8>, cx: &mut Context<Self>) -> Self {
        Self {
            place,
            image: Arc::new(Image::from_bytes(format, bytes)),
            zoom: None,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
        }
    }

    pub fn bytes(&self) -> &[u8] {
        self.image.bytes()
    }

    fn zoom_by(&mut self, factor: f32, scale: f32, cx: &mut Context<Self>) {
        self.zoom = Some((scale * factor).clamp(SMALLEST, LARGEST));
        cx.notify();
    }

    fn set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        self.zoom = zoom;
        cx.notify();
    }
}

impl Render for ImageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let Some(drawn) = self.image.clone().use_render_image(window, cx) else {
            return message("image-loading", strings::LOADING, &theme);
        };
        let pixels = drawn.size(0);
        let natural = size(
            i32::from(pixels.width) as f32,
            i32::from(pixels.height) as f32,
        );
        if natural.width <= 0. || natural.height <= 0. {
            return message("image-failed", strings::FAILED, &theme);
        }
        let room = self.scroll.bounds().size;
        let room = size(
            f32::from(room.width) - MARGIN,
            f32::from(room.height) - MARGIN,
        );
        let scale = self.zoom.unwrap_or_else(|| fitting(natural, room));
        let absolute = self.place.absolute();
        let relative = self.place.path.clone();
        let image = self.image.clone();
        let name = file_name(&relative).to_owned();
        div()
            .id("image")
            .track_focus(&self.focus)
            .tab_index(0)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "+" | "=" => this.zoom_by(ZOOM_STEP, scale, cx),
                    "-" => this.zoom_by(1. / ZOOM_STEP, scale, cx),
                    "0" => this.set_zoom(None, cx),
                    "1" => this.set_zoom(Some(1.), cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1()
                    .min_h(px(40.))
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(div().flex_1().min_w_0().truncate().child(format!(
                        "{} × {}",
                        count_label(natural.width as usize),
                        count_label(natural.height as usize)
                    )))
                    .child(
                        tool_button("image-zoom-out", IconName::Minus, strings::ZOOM_OUT, false)
                            .disabled(scale <= SMALLEST)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.zoom_by(1. / ZOOM_STEP, scale, cx);
                            })),
                    )
                    .child(
                        div()
                            .min_w(px(40.))
                            .text_center()
                            .child(format!("{}%", (scale * 100.).round())),
                    )
                    .child(
                        tool_button("image-zoom-in", IconName::Plus, strings::ZOOM_IN, false)
                            .disabled(scale >= LARGEST)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.zoom_by(ZOOM_STEP, scale, cx);
                            })),
                    )
                    .child(
                        tool_button(
                            "image-fit",
                            Icon::new(AssetIcon::Scan),
                            strings::FIT,
                            self.zoom.is_none(),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.set_zoom(None, cx))),
                    )
                    .child(
                        tool_button(
                            "image-actual",
                            IconName::Maximize,
                            strings::ACTUAL,
                            self.zoom == Some(1.),
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.set_zoom(Some(1.), cx))),
                    ),
            )
            .child(
                div()
                    .id("image-room")
                    .track_scroll(&self.scroll)
                    .overflow_scroll()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        div().m_auto().p_4().flex_none().child(
                            img(self.image.clone())
                                .w(px(natural.width * scale))
                                .h(px(natural.height * scale)),
                        ),
                    )
                    .context_menu(move |menu, _, _| {
                        let copy = |label: &'static str, text: String| {
                            PopupMenuItem::new(label).on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            })
                        };
                        let (saved, copied, name) = (image.clone(), image.clone(), name.clone());
                        menu.item(copy(strings::COPY_FULL_PATH, absolute.clone()))
                            .item(copy(strings::COPY_RELATIVE_PATH, relative.clone()))
                            .separator()
                            .item(PopupMenuItem::new(strings::SAVE).on_click(move |_, _, cx| {
                                save_as(&name, Arc::new(saved.bytes().to_vec()), cx);
                            }))
                            .item(PopupMenuItem::new(strings::COPY).on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_image(&copied));
                            }))
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn a_picture_is_made_smaller_to_fit_but_never_larger() {
        assert_eq!(fitting(size(1000., 500.), size(500., 500.)), 0.5);
        assert_eq!(fitting(size(100., 1000.), size(500., 500.)), 0.5);
        assert_eq!(fitting(size(10., 10.), size(500., 500.)), 1.);
        // Before the first frame the room is not measured yet.
        assert_eq!(fitting(size(10., 10.), size(-32., -32.)), 1.);
    }
}
