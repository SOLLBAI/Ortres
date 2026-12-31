use gpui_kit::component::skeleton::Skeleton as KitSkeleton;
use gpui_kit::component::spinner::Spinner as KitSpinner;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Spinner size.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SpinnerSize {
    Xs,
    Sm,
    #[default]
    Md,
    Lg,
}

impl SpinnerSize {
    fn kit_size(self) -> Size {
        match self {
            Self::Xs => Size::XSmall,
            Self::Sm => Size::Small,
            Self::Lg => Size::Large,
            Self::Md => Size::Medium,
        }
    }
}

/// Spinner tone.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SpinnerTone {
    #[default]
    Current,
    Muted,
}

/// A loading spinner. It only animates while visible.
#[derive(IntoElement)]
pub struct Spinner {
    id: SharedString,
    size: SpinnerSize,
    tone: SpinnerTone,
    visible: bool,
    label: SharedString,
}

impl Spinner {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            size: SpinnerSize::Md,
            tone: SpinnerTone::Current,
            visible: true,
            label: "Loading".into(),
        }
    }

    pub fn size(mut self, size: SpinnerSize) -> Self {
        self.size = size;
        self
    }

    pub fn tone(mut self, tone: SpinnerTone) -> Self {
        self.tone = tone;
        self
    }

    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self
    }
}

impl RenderOnce for Spinner {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        if !self.visible {
            return div().id(ElementId::Name(self.id)).into_any_element();
        }
        let color = match self.tone {
            SpinnerTone::Current => cx.theme().foreground,
            SpinnerTone::Muted => cx.theme().muted_foreground,
        };
        KitSpinner::new()
            .with_size(self.size.kit_size())
            .color(color)
            .into_any_element()
    }
}

/// The shape of a skeleton placeholder.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SkeletonShape {
    #[default]
    Block,
    Card,
    Pill,
}

/// A loading placeholder that animates only while visible.
#[derive(IntoElement)]
pub struct Skeleton {
    id: SharedString,
    shape: SkeletonShape,
    visible: bool,
    secondary: bool,
    width: Pixels,
    height: Pixels,
}

impl Skeleton {
    pub fn new(id: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            shape: SkeletonShape::Block,
            visible: true,
            secondary: false,
            width: px(160.),
            height: px(16.),
        }
    }

    pub fn shape(mut self, shape: SkeletonShape) -> Self {
        self.shape = shape;
        self
    }

    pub fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    pub fn secondary(mut self, secondary: bool) -> Self {
        self.secondary = secondary;
        self
    }

    pub fn size(mut self, width: Pixels, height: Pixels) -> Self {
        self.width = width;
        self.height = height;
        self
    }
}

impl RenderOnce for Skeleton {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        if !self.visible {
            return div().id(ElementId::Name(self.id)).into_any_element();
        }
        let radius = match self.shape {
            SkeletonShape::Pill => self.height / 2.,
            SkeletonShape::Card => px(12.),
            SkeletonShape::Block => px(6.),
        };
        let height = match self.shape {
            SkeletonShape::Pill => self.height,
            SkeletonShape::Card => self.height.max(px(72.)),
            SkeletonShape::Block => self.height,
        };
        let mut skeleton = KitSkeleton::new().w(self.width).h(height).rounded(radius);
        if self.secondary {
            skeleton = skeleton.secondary();
        }
        div()
            .id(ElementId::Name(self.id))
            .child(skeleton)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn spinner_defaults_and_toggles_visibility() {
        let spinner = Spinner::new("loading");
        assert_eq!(spinner.size, SpinnerSize::Md);
        assert_eq!(spinner.tone, SpinnerTone::Current);
        assert!(spinner.visible);
        assert!(!spinner.visible(false).visible);
        assert_eq!(spinner.label.as_deref(), Some("Loading"));
    }

    #[test]
    fn skeleton_shapes_keep_size_and_visibility() {
        let skeleton = Skeleton::new("row")
            .shape(SkeletonShape::Card)
            .size(px(320.), px(120.))
            .secondary(true)
            .visible(false);
        assert_eq!(skeleton.shape, SkeletonShape::Card);
        assert_eq!(skeleton.width, px(320.));
        assert_eq!(skeleton.height, px(120.));
        assert!(skeleton.secondary);
        assert!(!skeleton.visible);
    }
}
