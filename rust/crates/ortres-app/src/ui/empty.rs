use gpui_kit::component::Icon;
use gpui_kit::component::empty::{
    Empty as KitEmpty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia,
    EmptyMediaVariant as KitEmptyMediaVariant, EmptyTitle,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme::Theme;

/// Empty state size.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum EmptySize {
    Compact,
    #[default]
    Default,
    Hero,
}

/// Empty media variant.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum EmptyMediaVariant {
    #[default]
    Default,
    Icon,
}

/// A centered empty state with an optional icon, title, description and action.
#[derive(IntoElement)]
pub struct Empty {
    id: SharedString,
    size: EmptySize,
    media: Option<(Icon, EmptyMediaVariant)>,
    title: Option<SharedString>,
    description: Option<SharedString>,
    action: Option<AnyElement>,
}

impl Empty {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            size: EmptySize::Default,
            media: None,
            title: None,
            description: None,
            action: None,
        }
    }

    pub fn size(mut self, size: EmptySize) -> Self {
        self.size = size;
        self
    }

    pub fn icon(mut self, icon: impl Into<Icon>, variant: EmptyMediaVariant) -> Self {
        self.media = Some((icon.into(), variant));
        self
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for Empty {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (padding, gap) = match self.size {
            EmptySize::Compact => (16., 6.),
            EmptySize::Hero => (48., 16.),
            EmptySize::Default => (28., 10.),
        };
        let theme = Theme::installed(cx);
        // The title and description of the web's `Empty` at each size.
        let (title_size, title_line, words_size, words_line) = match self.size {
            EmptySize::Compact => (17., 24., 13., 18.),
            EmptySize::Hero => (30., 36., 14., 20.),
            EmptySize::Default => (20., 28., 14., 20.),
        };
        // The lines wrap inside the place, however narrow it is.
        let mut header = EmptyHeader::new().gap(px(4.)).w_full().min_w_0();
        if let Some((icon, variant)) = self.media {
            let media_variant = match variant {
                EmptyMediaVariant::Default => KitEmptyMediaVariant::Default,
                EmptyMediaVariant::Icon => KitEmptyMediaVariant::Icon,
            };
            let below = if self.size == EmptySize::Compact {
                0.
            } else {
                20.
            };
            let mut media = EmptyMedia::new().with_variant(media_variant).mb(px(below));
            if variant == EmptyMediaVariant::Icon {
                media = media
                    .size(px(36.))
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.card);
            }
            header = header.media(media.child(icon));
        }
        if let Some(title) = self.title {
            let title = EmptyTitle::new()
                .w_full()
                .min_w_0()
                .text_size(px(title_size))
                .line_height(px(title_line))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title);
            header = header.title(title);
        }
        if let Some(description) = self.description {
            let description = EmptyDescription::new()
                .w_full()
                .min_w_0()
                .text_size(px(words_size))
                .line_height(px(words_line))
                .child(description);
            header = header.description(description);
        }
        let empty = KitEmpty::new()
            .header(header)
            .when_some(self.action, |this, action| {
                this.content(EmptyContent::new().child(action))
            });
        div()
            .id(ElementId::Name(self.id))
            .p(px(padding))
            .child(empty)
            .when(gap > 0., |this| this.gap_2())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn empty_state_keeps_its_content() {
        let empty = Empty::new("no-threads")
            .size(EmptySize::Hero)
            .title("No threads yet")
            .description("Start a conversation to see it here.");
        assert_eq!(empty.size, EmptySize::Hero);
        assert_eq!(empty.title.as_deref(), Some("No threads yet"));
        assert!(empty.description.is_some());
        assert!(empty.media.is_none());
    }
}
