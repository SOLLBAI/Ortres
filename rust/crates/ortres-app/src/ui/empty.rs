use gpui_kit::component::IconName;
use gpui_kit::component::empty::{
    Empty as KitEmpty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia,
    EmptyMediaVariant as KitEmptyMediaVariant, EmptyTitle,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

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
    media: Option<(IconName, EmptyMediaVariant)>,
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

    pub fn icon(mut self, icon: IconName, variant: EmptyMediaVariant) -> Self {
        self.media = Some((icon, variant));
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
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let (padding, gap) = match self.size {
            EmptySize::Compact => (16., 6.),
            EmptySize::Hero => (48., 16.),
            EmptySize::Default => (28., 10.),
        };
        let mut header = EmptyHeader::new();
        if let Some((icon, variant)) = self.media {
            let media_variant = match variant {
                EmptyMediaVariant::Default => KitEmptyMediaVariant::Default,
                EmptyMediaVariant::Icon => KitEmptyMediaVariant::Icon,
            };
            header = header.media(
                EmptyMedia::new()
                    .with_variant(media_variant)
                    .child(gpui_kit::component::Icon::new(icon)),
            );
        }
        if let Some(title) = self.title {
            header = header.title(EmptyTitle::new().child(title));
        }
        if let Some(description) = self.description {
            header = header.description(EmptyDescription::new().child(description));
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
