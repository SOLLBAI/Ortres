//! Choosing an avatar and a colour (`AvatarPicker.tsx`, `ColorField.tsx`).

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::base::Selectable;
use gpui_kit::component::Icon;
use gpui_kit::component::popover::Popover;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::kit::{AvatarSize, avatar, hint, pressable, stored_color};
use super::super::strings as page;
use super::super::workspace::form::ROLE_COLORS;
use super::strings as s;
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

const EMOJIS: [&str; 12] = [
    "🤖", "🦊", "🐙", "🦉", "🐝", "🌱", "🎨", "🛠️", "🧪", "📊", "🚀", "🧠",
];
const SIDE: usize = 64;
/// The header of a bitmap with an alpha channel (`BITMAPV4HEADER`).
const HEADER: usize = 14 + 108;

/// The chosen avatar, or `None` for the initials.
pub struct Picked(pub Option<String>);

pub struct AvatarPicker {
    name: String,
    color: String,
    value: Option<String>,
    failed: bool,
    look: Look,
    open: bool,
}

/// How the choices of a picture are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    /// The ready-made icons and the buttons beside the picture.
    #[default]
    Row,
    /// A large picture that opens its choices in a menu.
    Face,
    /// The picture of a team, which has no ready-made icons: a press asks for a file.
    Team,
    TeamLarge,
}

impl EventEmitter<Picked> for AvatarPicker {}

impl AvatarPicker {
    pub fn new() -> Self {
        Self {
            name: String::new(),
            color: String::new(),
            value: None,
            failed: false,
            look: Look::default(),
            open: false,
        }
    }

    pub fn look(&mut self, look: Look) {
        self.look = look;
    }

    pub fn follow(&mut self, name: &str, color: &str, value: Option<&str>) {
        self.name = name.to_owned();
        self.color = color.to_owned();
        self.value = value.map(str::to_owned);
    }

    fn pick(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.failed = false;
        self.open = false;
        self.value.clone_from(&value);
        cx.emit(Picked(value));
        cx.notify();
    }

    fn upload(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        cx.notify();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(s::UPLOAD_IMAGE.into()),
        });
        let renderer = cx.svg_renderer();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let picture = cx
                .background_spawn(async move { small_picture(&path, renderer) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if picture.is_some() {
                    this.pick(picture, cx);
                } else {
                    this.failed = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn face(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let (this, menu) = (cx.weak_entity(), theme.clone());
        let value = self.value.clone();
        let trigger = Face {
            name: self.name.clone(),
            color: self.color.clone(),
            value: self.value.clone(),
            open: self.open,
        };
        let popover = Popover::new("avatar-menu")
            .open(self.open)
            .on_open_change(cx.listener(|this, open: &bool, _, cx| {
                this.open = *open;
                cx.notify();
            }))
            .trigger(trigger)
            .content(move |_, _, _| {
                let (upload, clear) = (this.clone(), this.clone());
                div()
                    .w(px(200.))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        Button::new("avatar-upload")
                            .label(s::UPLOAD_IMAGE)
                            .icon(IconName::ImagePlus)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, _, cx| {
                                let _ = upload.update(cx, |this, cx| this.upload(cx));
                            }),
                    )
                    .child(super::controls::note(s::PICK_ICON, &menu))
                    .child(emojis(value.as_deref(), &this, &menu))
                    .when(value.is_some(), |this| {
                        this.child(
                            Button::new("avatar-clear")
                                .label(s::REMOVE_PICTURE)
                                .icon(IconName::X)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .on_click(move |_, _, cx| {
                                    let _ = clear.update(cx, |this, cx| this.pick(None, cx));
                                }),
                        )
                    })
            });
        div().flex().child(popover)
    }

    fn team(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        const GROUP: &str = "team-picture";
        let (size, radius) = if self.look == Look::TeamLarge {
            (AvatarSize::Xxl, px(36.))
        } else {
            (AvatarSize::Xl, px(28.))
        };
        let corner = if self.value.is_some() {
            radius
        } else {
            theme.sizes.radius_lg
        };
        let shade = black().opacity(0.6);
        let ring = theme.colors.ring;
        let part = |id: &'static str, label: &'static str, icon: IconName| {
            pressable(id, theme)
                .aria_label(label)
                .tooltip(hint(label))
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(2.))
                .rounded(corner)
                .text_size(theme.typography.text_3xs)
                .line_height(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(white().opacity(0.7))
                .opacity(0.)
                .group_hover(GROUP, |style| style.opacity(1.))
                .hover(|style| style.text_color(white()))
                .focus_visible(move |style| style.opacity(1.).bg(shade).border_color(ring))
                .child(Icon::new(icon).size_4())
        };
        let change = part("team-picture-change", s::CHANGE_PICTURE, IconName::Camera)
            .when(self.value.is_none(), |this| this.child(s::UPLOAD))
            .on_click(cx.listener(|this, _, _, cx| this.upload(cx)));
        let remove = self.value.is_some().then(|| {
            part("team-picture-remove", s::REMOVE_PICTURE, IconName::X)
                .on_click(cx.listener(|this, _, _, cx| this.pick(None, cx)))
        });
        div()
            .group(GROUP)
            .relative()
            .flex_none()
            .child(avatar(
                &self.name,
                &self.color,
                self.value.as_deref(),
                size,
                true,
                theme,
            ))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(corner)
                    .bg(shade)
                    .opacity(0.)
                    .group_hover(GROUP, |style| style.opacity(1.)),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .child(change)
                    .children(remove),
            )
    }

    fn row(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(avatar(
                        &self.name,
                        &self.color,
                        self.value.as_deref(),
                        AvatarSize::Lg,
                        false,
                        theme,
                    ))
                    .child(emojis(self.value.as_deref(), &cx.weak_entity(), theme)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        Button::new("avatar-upload")
                            .label(s::UPLOAD_IMAGE)
                            .icon(IconName::ImagePlus)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(|this, _, _, cx| this.upload(cx))),
                    )
                    .when(self.value.is_some(), |this| {
                        this.child(
                            Button::new("avatar-clear")
                                .label(s::CLEAR)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(|this, _, _, cx| this.pick(None, cx))),
                        )
                    }),
            )
    }
}

/// The ready-made icons, each one a press away.
fn emojis(value: Option<&str>, picker: &WeakEntity<AvatarPicker>, theme: &Theme) -> Div {
    let hover = theme.colors.accent;
    let emojis = EMOJIS.map(|emoji| {
        let picked = value == Some(emoji);
        let picker = picker.clone();
        pressable(SharedString::from(format!("avatar-{emoji}")), theme)
            .aria_label(page::with(s::USE_EMOJI, "emoji", emoji))
            .aria_selected(picked)
            .size(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .text_base()
            .border_color(if picked {
                theme.colors.primary.opacity(0.6)
            } else {
                theme.colors.border
            })
            .when(picked, |this| this.bg(theme.colors.primary.opacity(0.05)))
            .hover(move |style| style.bg(hover))
            .on_click(move |_, _, cx| {
                let _ = picker.update(cx, |this, cx| this.pick(Some(emoji.to_owned()), cx));
            })
            .child(emoji)
    });
    div().flex().flex_wrap().gap_1().children(emojis)
}

/// The large picture with a camera on its corner. The pointer over it says what a press does.
#[derive(IntoElement)]
struct Face {
    name: String,
    color: String,
    value: Option<String>,
    open: bool,
}

impl Selectable for Face {
    fn selected(mut self, selected: bool) -> Self {
        self.open = selected;
        self
    }

    fn is_selected(&self) -> bool {
        self.open
    }
}

impl RenderOnce for Face {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        const GROUP: &str = "avatar-face";
        let theme = Theme::installed(cx);
        pressable("avatar-face", theme)
            .aria_label(s::CHANGE_PICTURE)
            .group(GROUP)
            .relative()
            .flex_none()
            .rounded_full()
            .child(avatar(
                &self.name,
                &self.color,
                self.value.as_deref(),
                AvatarSize::Xxl,
                false,
                theme,
            ))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(2.))
                    .rounded_full()
                    .bg(black().opacity(0.6))
                    .text_size(theme.typography.text_3xs)
                    .line_height(px(14.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(white())
                    .opacity(if self.open { 1. } else { 0. })
                    .group_hover(GROUP, |style| style.opacity(1.))
                    .child(Icon::new(IconName::Camera).size_4())
                    .child(s::UPLOAD),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(-2.))
                    .right(px(-2.))
                    .size_6()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_2()
                    .border_color(theme.colors.background)
                    .bg(theme.colors.muted)
                    .text_color(theme.colors.foreground)
                    .child(Icon::new(IconName::Camera).size_3()),
            )
    }
}

impl Render for AvatarPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let choices = match self.look {
            Look::Row => self.row(&theme, cx),
            Look::Face => self.face(&theme, cx),
            Look::Team | Look::TeamLarge => self.team(&theme, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(
                matches!(self.look, Look::Team | Look::TeamLarge),
                Styled::items_center,
            )
            .child(choices)
            .when(self.failed, |this| {
                this.child(super::controls::problem(s::IMAGE_UNREADABLE, &theme))
            })
    }
}

/// The picture of a file as a 64 px bitmap address, so it stays small in the saved workspace.
fn small_picture(path: &Path, renderer: SvgRenderer) -> Option<String> {
    let kind = match path.extension()?.to_str()?.to_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg".to_owned(),
        "svg" => "image/svg+xml".to_owned(),
        other => format!("image/{other}"),
    };
    let format = ImageFormat::from_mime_type(&kind)?;
    let picture = Image::from_bytes(format, std::fs::read(path).ok()?)
        .to_image_data(renderer)
        .ok()?;
    let size = picture.size(0);
    let pixels = shrink(
        picture.as_bytes(0)?,
        usize::try_from(i32::from(size.width)).ok()?,
        usize::try_from(i32::from(size.height)).ok()?,
    )?;
    Some(format!(
        "data:image/bmp;base64,{}",
        encode_base64(&bitmap(&pixels))
    ))
}

/// Fills a square with the middle of a picture. Each point is the mean of the pixels under it.
fn shrink(pixels: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    let edge = width.min(height);
    if edge == 0 {
        return None;
    }
    let (left, top) = ((width - edge) / 2, (height - edge) / 2);
    let span = |at: usize| {
        let from = at * edge / SIDE;
        from..((at + 1) * edge / SIDE).max(from + 1)
    };
    let mut small = Vec::with_capacity(SIDE * SIDE * 4);
    for y in 0..SIDE {
        for x in 0..SIDE {
            let mut sum = [0usize; 4];
            let mut count = 0;
            for row in span(y) {
                for column in span(x) {
                    let start = ((top + row) * width + left + column) * 4;
                    for (sum, value) in sum.iter_mut().zip(pixels.get(start..start + 4)?) {
                        *sum += usize::from(*value);
                    }
                    count += 1;
                }
            }
            small.extend(sum.map(|sum| (sum / count) as u8));
        }
    }
    Some(small)
}

/// A bitmap file of `SIDE` × `SIDE` blue-green-red-alpha pixels, top row first.
fn bitmap(pixels: &[u8]) -> Vec<u8> {
    let side = SIDE as i32;
    let mut file = Vec::with_capacity(HEADER + pixels.len());
    file.extend(b"BM");
    for word in [(HEADER + pixels.len()) as u32, 0, HEADER as u32, 108] {
        file.extend(word.to_le_bytes());
    }
    file.extend(side.to_le_bytes());
    file.extend((-side).to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend(32u16.to_le_bytes());
    // Compression 3 reads the channels through the masks after the sizes.
    for word in [3, pixels.len() as u32, 2835, 2835, 0, 0] {
        file.extend(word.to_le_bytes());
    }
    for mask in [0x00ff_0000u32, 0x0000_ff00, 0x0000_00ff, 0xff00_0000] {
        file.extend(mask.to_le_bytes());
    }
    file.extend(b"BGRs");
    file.resize(HEADER, 0);
    file.extend(pixels);
    file
}

fn encode_base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut held = [0u8; 3];
        for (held, byte) in held.iter_mut().zip(chunk) {
            *held = *byte;
        }
        let word = u32::from_be_bytes([0, held[0], held[1], held[2]]);
        for at in 0..4 {
            if at > chunk.len() {
                text.push('=');
            } else {
                let index = word >> (18 - 6 * at) & 63;
                text.push(char::from(LETTERS[index as usize]));
            }
        }
    }
    text
}

/// A row of the agent colours. `label` names each one with its colour in `{color}`.
pub fn swatches(
    id: &'static str,
    label: &'static str,
    value: &str,
    ring: bool,
    theme: &Theme,
    on_pick: impl Fn(&'static str, &mut Window, &mut App) + 'static,
) -> Div {
    let on_pick = std::rc::Rc::new(on_pick);
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.))
        .children(ROLE_COLORS.map(|color| {
            let picked = value == color;
            let on_pick = on_pick.clone();
            pressable(SharedString::from(format!("{id}-{color}")), theme)
                .aria_label(page::with(label, "color", color))
                .aria_selected(picked)
                .rounded_full()
                .bg(stored_color(color, theme))
                .map(|this| {
                    if ring {
                        this.relative()
                            .size_5()
                            .border_color(theme.colors.border)
                            .when(picked, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .inset(px(-4.))
                                        .rounded_full()
                                        .border_2()
                                        .border_color(theme.colors.ring),
                                )
                            })
                    } else {
                        this.size_6()
                            .border_2()
                            .when(picked, |this| this.border_color(theme.colors.foreground))
                    }
                })
                .on_click(move |_, window, cx| on_pick(color, window, cx))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn a_picture_becomes_a_small_square_that_can_be_read_again() {
        let (width, height) = (200, 100);
        let pixels: Vec<u8> = (0..width * height)
            .flat_map(|at| {
                let left = at % width < 100;
                if left {
                    [10, 20, 30, 255]
                } else {
                    [200, 100, 50, 255]
                }
            })
            .collect();
        let small = shrink(&pixels, width, height).unwrap_or_default();
        assert_eq!(small.len(), SIDE * SIDE * 4);
        assert_eq!(small.first_chunk::<4>(), Some(&[10, 20, 30, 255]));
        assert_eq!(small.last_chunk::<4>(), Some(&[200, 100, 50, 255]));

        let file = bitmap(&small);
        assert_eq!(file.len(), HEADER + small.len());
        let renderer = SvgRenderer::new(std::sync::Arc::new(()));
        let read = Image::from_bytes(ImageFormat::Bmp, file)
            .to_image_data(renderer)
            .ok();
        let read = read.as_ref().and_then(|read| read.as_bytes(0));
        assert_eq!(read, Some(small.as_slice()));
    }
}
