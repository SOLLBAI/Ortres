//! The pieces that every page of the Agents workspace draws (`WorkspaceChrome.tsx`).

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::strings as s;
use super::workspace::document::{Status, text};
use super::workspace::providers::{Provider, find, harness_label, model_label};
use super::workspace::{Activity, Phase, Workspace};
use crate::live::Live;
use crate::theme::{Theme, mix_srgb as blend};
use crate::ui::{Button, ButtonSize, ButtonVariant, Spinner, Tooltip};

/// A stored `#rrggbb` colour; the primary colour when it is something else.
pub fn stored_color(color: &str, theme: &Theme) -> Hsla {
    crate::theme::stored_color(color).unwrap_or(theme.colors.primary)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AvatarSize {
    Xs,
    Sm,
    Md,
    Lg,
}

/// `AgentAvatar`: the chosen emoji or text, else the initials of the name.
pub fn avatar(
    name: &str,
    color: &str,
    custom: Option<&str>,
    size: AvatarSize,
    square: bool,
    theme: &Theme,
) -> AnyElement {
    let color = stored_color(color, theme);
    let custom = custom.map(str::trim).filter(|custom| !custom.is_empty());
    let (side, letters, emoji) = match size {
        AvatarSize::Xs => (16., theme.typography.text_4xs, px(10.)),
        AvatarSize::Sm => (28., theme.typography.text_3xs, px(14.)),
        AvatarSize::Md => (36., theme.typography.text_2xs, px(16.)),
        AvatarSize::Lg => (44., px(12.), px(20.)),
    };
    let circle = div()
        .flex_none()
        .size(px(side))
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .rounded(if square && custom.is_none() {
            theme.sizes.radius_lg
        } else {
            px(side / 2.)
        })
        .bg(blend(color, 0.26, theme.colors.card))
        .border_1()
        .border_color(color.opacity(0.4))
        .text_color(theme.colors.foreground)
        .font_weight(FontWeight::SEMIBOLD);
    let Some(custom) = custom else {
        let initials: String = name
            .split_whitespace()
            .take(2)
            .filter_map(|word| word.chars().next())
            .flat_map(char::to_uppercase)
            .collect();
        return if initials.is_empty() {
            circle.child(Icon::new(IconName::Bot).size_4())
        } else {
            circle.text_size(letters).child(initials)
        }
        .into_any_element();
    };
    if let Some(image) = data_image(custom) {
        return circle
            .child(img(image).size_full().object_fit(ObjectFit::Cover))
            .into_any_element();
    }
    if custom.starts_with("https://") || custom.starts_with("http://") {
        return circle
            .child(
                img(SharedString::from(custom.to_owned()))
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .into_any_element();
    }
    circle
        .text_size(emoji)
        .child(custom.to_owned())
        .into_any_element()
}

/// The face on a card of the workflow, which grows with the canvas.
pub fn card_avatar(agent: &Value, side: Pixels, zoom: f32, theme: &Theme) -> Div {
    let color = stored_color(text(agent, "color"), theme);
    let custom = text(agent, "avatar").trim();
    let face = div()
        .flex_none()
        .size(side)
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .bg(blend(color, 0.28, theme.colors.card))
        .text_color(theme.colors.foreground)
        .font_weight(FontWeight::SEMIBOLD);
    if custom.is_empty() {
        let letters: String = text(agent, "name").chars().take(2).collect();
        return face
            .rounded(theme.sizes.radius_lg * zoom)
            .text_size(theme.typography.text_3xs * zoom)
            .child(letters.to_uppercase());
    }
    let face = face.rounded_full();
    match data_image(custom) {
        Some(image) => face.child(img(image).size_full().object_fit(ObjectFit::Cover)),
        None => face.text_size(px(16. * zoom)).child(custom.to_owned()),
    }
}

/// The picture in a `data:image/...;base64,` address.
fn data_image(address: &str) -> Option<std::sync::Arc<Image>> {
    let (kind, data) = address.strip_prefix("data:")?.split_once(";base64,")?;
    let format = ImageFormat::from_mime_type(kind)?;
    Some(std::sync::Arc::new(Image::from_bytes(
        format,
        decode_base64(data)?,
    )))
}

pub fn decode_base64(data: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(data.len() / 4 * 3);
    let (mut held, mut bits) = (0u32, 0u32);
    for byte in data.trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        held = held << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits & 0xff) as u8);
        }
    }
    Some(bytes)
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => s::IDLE,
            Self::Planning => s::STATUS_PLANNING,
            Self::Running => s::WORKING,
            Self::Waiting => s::STATUS_WAITING,
            Self::Blocked | Self::Attention | Self::Failed => s::STUCK,
            Self::Completed => s::STATUS_DONE,
            Self::Paused => s::PAUSED,
        }
    }

    pub fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Idle | Self::Paused => theme.colors.muted_foreground,
            Self::Planning | Self::Running => theme.colors.info,
            Self::Waiting | Self::Attention => theme.colors.warning,
            Self::Blocked | Self::Failed => theme.colors.error,
            Self::Completed => theme.colors.success,
        }
    }
}

impl Activity {
    pub fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Running => theme.colors.info,
            Self::NeedsYou => theme.colors.warning,
            Self::Failed => theme.colors.error,
            Self::Idle => theme.colors.muted_foreground.opacity(0.4),
        }
    }
}

pub fn dot(color: Hsla) -> Div {
    div().flex_none().size(px(6.)).rounded_full().bg(color)
}

/// `StatusPill`, without its click.
pub fn status_pill(status: Status, failed: usize, waiting_for_you: bool, theme: &Theme) -> Div {
    let color = if waiting_for_you {
        theme.colors.warning
    } else {
        status.color(theme)
    };
    let mut label = if waiting_for_you {
        s::WAITING_FOR_YOU.to_owned()
    } else {
        status.label().to_owned()
    };
    if failed > 0 {
        label.push_str(&format!(" · {failed} failed"));
    }
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .rounded_full()
        .px_2()
        .py(px(2.))
        .line_height(px(14.))
        .text_size(theme.typography.text_3xs)
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .bg(color.opacity(0.14))
        .child(dot(color))
        .child(label)
}

/// A part of the page that acts like a button: Tab reaches it, Enter and Space press it.
pub fn pressable<I: Into<ElementId>>(
    id: I,
    theme: &Theme,
) -> impl StatefulInteractiveElement + ParentElement + Styled + IntoElement + use<I> {
    let ring = theme.colors.ring;
    div()
        .id(id)
        .role(Role::Button)
        .tab_index(0)
        .cursor_pointer()
        .border_1()
        .border_color(theme.colors.transparent)
        .focus_visible(move |style| style.border_color(ring))
        .test_support()
}

/// Lays a dialog over the whole window. Its first focus is `focus`, and Escape closes it.
pub fn modal(
    dialog: impl IntoElement,
    focus: &FocusHandle,
    window: &Window,
    on_escape: impl Fn(&mut Window, &mut App) + 'static,
) -> Deferred {
    let size = window.viewport_size();
    let layer = div()
        .relative()
        .w(size.width)
        .h(size.height)
        .occlude()
        .track_focus(focus)
        .on_key_down(move |event, window, cx| {
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                on_escape(window, cx);
            }
        })
        .child(dialog.into_any_element());
    deferred(anchored().position(point(px(0.), px(0.))).child(layer)).with_priority(10)
}

pub fn hint(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |window, cx| Tooltip::new(text.clone()).build(window, cx)
}

/// `PanelSection`: one part of the team panel, set apart by a wide band.
pub fn panel_section(
    title: Option<SharedString>,
    action: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    div()
        .border_t_4()
        .border_color(theme.colors.muted)
        .p_3()
        .when_some(title, |this, title| {
            this.child(
                div()
                    .mb_2()
                    .min_h(px(28.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .children(action),
            )
        })
}

/// An icon, a title and a line under it in the middle of an empty place.
pub fn centered(
    icon: IconName,
    title: impl Into<SharedString>,
    detail: Option<SharedString>,
    theme: &Theme,
) -> Div {
    div()
        .flex_1()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_1()
        .p_8()
        .text_center()
        .child(
            Icon::new(icon)
                .size(px(32.))
                .text_color(theme.colors.muted_foreground),
        )
        .child(
            div()
                .mt_2()
                .line_height(px(28.))
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .when_some(detail, |this, detail| {
            this.child(
                div()
                    .max_w(px(384.))
                    .text_sm()
                    .line_height(px(20.))
                    .text_color(theme.colors.muted_foreground)
                    .child(detail),
            )
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    Warning,
    Error,
}

/// A line across the top of the page: read-only, not saved, a change that was undone.
pub fn notice(
    kind: Notice,
    icon: IconName,
    title: &'static str,
    detail: Option<SharedString>,
    action: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    let colors = &theme.colors;
    let (border, surface, words) = match kind {
        Notice::Warning => (
            colors.warning.opacity(0.4),
            colors.warning_surface,
            colors.warning_foreground,
        ),
        Notice::Error => (
            colors.destructive.opacity(0.4),
            colors.destructive.opacity(0.1),
            colors.destructive_foreground,
        ),
    };
    div()
        .flex_none()
        .flex()
        .items_start()
        .gap_2()
        .border_b_1()
        .border_color(border)
        .bg(surface)
        .text_color(words)
        .px_3()
        .py_2()
        .child(Icon::new(icon).size_4().mt(px(2.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(title))
                .when_some(detail.filter(|text| !text.is_empty()), |this, detail| {
                    this.child(div().text_size(theme.typography.text_3xs).child(detail))
                }),
        )
        .children(action)
}

/// The notice of a client that may read the workspace but not change it.
pub fn read_only(theme: &Theme) -> AnyElement {
    notice(
        Notice::Warning,
        IconName::Lock,
        s::READ_ONLY,
        Some(s::READ_ONLY_DETAIL.into()),
        None,
        theme,
    )
    .into_any_element()
}

/// What stands in place of a page while there is no workspace to show.
pub fn without_workspace(
    workspace: &Entity<Workspace>,
    theme: &Theme,
    cx: &App,
) -> Option<AnyElement> {
    let centered = |icon, title: &'static str, detail: SharedString| {
        centered(icon, title, Some(detail), theme)
    };
    let shown = match workspace.read(cx).phase() {
        Phase::Ready => return None,
        Phase::Disconnected => {
            let reason = Live::get(cx).and_then(|live| live.error().cloned());
            centered(
                IconName::Unplug,
                s::NOT_CONNECTED,
                reason.unwrap_or_else(|| s::NOT_CONNECTED_DETAIL.into()),
            )
        }
        Phase::Loading => div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(Spinner::new("agents-loading").label(s::LOADING)),
        Phase::NoPermission => centered(
            IconName::Lock,
            s::NO_PERMISSION,
            s::NO_PERMISSION_DETAIL.into(),
        ),
        Phase::Failed(error) => {
            let workspace = workspace.downgrade();
            centered(IconName::CircleAlert, s::LOAD_FAILED, error.clone()).child(
                Button::new("agents-reload")
                    .label(s::TRY_AGAIN)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(move |_, _, cx| {
                        let _ = workspace.update(cx, |workspace, cx| workspace.reload(cx));
                    }),
            )
        }
        Phase::NoProject => centered(IconName::Bot, s::AGENT_WORKSPACE, s::ADD_A_PROJECT.into()),
    };
    Some(shown.into_any_element())
}

/// `ProviderModelLabel`, with the provider's name where the web app has its logo.
pub fn provider_model(providers: &[Provider], agent: &Value) -> String {
    let id = text(agent, "providerInstanceId");
    let model = match model_label(providers, id, text(agent, "model")) {
        model if model.is_empty() => harness_label(agent).to_owned(),
        model => model,
    };
    // A routed model id such as "router/vendor/model" reads as its last part.
    let model = model.rsplit('/').next().unwrap_or_default().to_owned();
    match find(providers, id) {
        Some(provider) if provider.label != model => format!("{} · {model}", provider.label),
        _ => model,
    }
}

/// A list that draws only the rows in sight and keeps its place when rows come and go.
pub struct Rows {
    pub state: ListState,
    ids: Vec<String>,
}

impl Rows {
    pub fn new(alignment: ListAlignment) -> Self {
        Self {
            state: ListState::new(0, alignment, px(200.)),
            ids: Vec::new(),
        }
    }

    pub fn last(&self) -> Option<&String> {
        self.ids.last()
    }

    /// Takes the ids of the rows as they are now. The heights are measured again.
    pub fn follow(&mut self, ids: Vec<String>) {
        let same = |pair: &(&String, &String)| pair.0 == pair.1;
        let start = self.ids.iter().zip(&ids).take_while(same).count();
        let most = self.ids.len().min(ids.len()) - start;
        let end = self
            .ids
            .iter()
            .rev()
            .zip(ids.iter().rev())
            .take(most)
            .take_while(same)
            .count();
        let old = start..self.ids.len() - end;
        let new = ids.len() - end - start;
        if !old.is_empty() || new > 0 {
            self.state.splice(old, new);
        }
        self.state.remeasure();
        self.ids = ids;
    }
}
