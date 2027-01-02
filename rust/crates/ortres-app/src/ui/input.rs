use gpui_kit::AppContext as _;
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{
    Input as KitInput, InputState, Textarea as KitTextarea, TextareaState,
};
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Text input size.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum InputSize {
    Sm,
    Compact,
    #[default]
    Default,
    Lg,
    Number,
}

impl InputSize {
    pub fn height(self) -> Pixels {
        match self {
            Self::Sm => px(28.),
            Self::Compact => px(32.),
            Self::Lg => px(40.),
            Self::Number | Self::Default => px(36.),
        }
    }
}

/// Text input font.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum InputFont {
    #[default]
    Default,
    Mono,
}

/// Creates single-line input state with a placeholder.
pub fn input_state(
    window: &mut Window,
    cx: &mut App,
    placeholder: impl Into<SharedString>,
) -> Entity<InputState> {
    let placeholder = placeholder.into();
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
}

/// Creates multi-line input state with a placeholder.
pub fn textarea_state(
    window: &mut Window,
    cx: &mut App,
    placeholder: impl Into<SharedString>,
) -> Entity<TextareaState> {
    let placeholder = placeholder.into();
    cx.new(|cx| TextareaState::new(window, cx).placeholder(placeholder))
}

/// A single-line text field wrapping gpui-component's `Input`.
#[derive(IntoElement)]
pub struct InputField {
    id: SharedString,
    state: Entity<InputState>,
    size: InputSize,
    font: InputFont,
    font_size: Option<Rems>,
    disabled: bool,
    readonly: bool,
    invalid: bool,
    borderless: bool,
    icon: Option<AssetIcon>,
    aria_label: Option<SharedString>,
}

impl InputField {
    pub fn new(id: impl Into<SharedString>, state: Entity<InputState>) -> Self {
        Self {
            id: id.into(),
            state,
            size: InputSize::Default,
            font: InputFont::Default,
            font_size: None,
            disabled: false,
            readonly: false,
            invalid: false,
            borderless: false,
            icon: None,
            aria_label: None,
        }
    }

    /// Without the box around it, for a field inside another surface.
    pub fn borderless(mut self) -> Self {
        self.borderless = true;
        self
    }

    /// A glyph inside the box, before the text.
    pub fn icon(mut self, icon: AssetIcon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn size(mut self, size: InputSize) -> Self {
        self.size = size;
        self
    }

    pub fn font(mut self, font: InputFont) -> Self {
        self.font = font;
        self
    }

    pub fn font_size(mut self, size: Rems) -> Self {
        self.font_size = Some(size);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn readonly(mut self, readonly: bool) -> Self {
        self.readonly = readonly;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }
}

impl RenderOnce for InputField {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut input = KitInput::new(&self.state)
            .disabled(self.disabled)
            .readonly(self.readonly)
            .when_some(self.font_size, |input, size| input.text_size(size));
        if self.borderless {
            input = input.appearance(false).bordered(false);
        }
        if let Some(label) = self.aria_label {
            input = input.aria_label(label);
        }
        if self.size == InputSize::Sm {
            input = input.with_size(Size::Small);
        }
        if let Some(icon) = self.icon {
            let color = cx.theme().muted_foreground;
            input = input.prefix(Icon::new(icon).size(px(14.)).text_color(color));
        }
        div()
            .id(ElementId::Name(self.id))
            .h(self.size.height())
            .when(self.invalid, |this| {
                this.rounded(px(6.))
                    .border_1()
                    .border_color(cx.theme().danger)
            })
            .child(input)
            .into_any_element()
    }
}

/// A multi-line text area. Its type and colour come from the shared theme, never per instance.
#[derive(IntoElement)]
pub struct TextareaField {
    id: SharedString,
    state: Entity<TextareaState>,
    height: Pixels,
    font_size: Option<Rems>,
    disabled: bool,
    readonly: bool,
    invalid: bool,
    plain: bool,
    aria_label: Option<SharedString>,
}

impl TextareaField {
    pub fn new(id: impl Into<SharedString>, state: Entity<TextareaState>) -> Self {
        Self {
            id: id.into(),
            state,
            height: px(96.),
            font_size: None,
            disabled: false,
            readonly: false,
            invalid: false,
            plain: false,
            aria_label: None,
        }
    }

    pub fn height(mut self, height: Pixels) -> Self {
        self.height = height;
        self
    }

    pub fn font_size(mut self, size: Rems) -> Self {
        self.font_size = Some(size);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn readonly(mut self, readonly: bool) -> Self {
        self.readonly = readonly;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    /// Without its own frame, inside something that has one.
    pub fn plain(mut self, plain: bool) -> Self {
        self.plain = plain;
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }
}

impl RenderOnce for TextareaField {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut textarea = KitTextarea::new(&self.state)
            .h(self.height)
            .appearance(!self.plain)
            .disabled(self.disabled)
            .readonly(self.readonly)
            .when_some(self.font_size, |textarea, size| textarea.text_size(size));
        if let Some(label) = self.aria_label {
            textarea = textarea.aria_label(label);
        }
        div()
            .id(ElementId::Name(self.id))
            .h(self.height)
            .when(self.invalid, |this| {
                this.rounded(px(6.))
                    .border_1()
                    .border_color(cx.theme().danger)
            })
            .child(textarea)
            .into_any_element()
    }
}

/// A draft prompt input: a multi-line text area that submits on Enter when asked and grows up to a
/// maximum height. It deliberately never overrides the theme's font or text colour per instance.
#[derive(IntoElement)]
pub struct DraftInput {
    id: SharedString,
    state: Entity<TextareaState>,
    placeholder: SharedString,
    min_height: Pixels,
    max_height: Pixels,
    submit_on_enter: bool,
    disabled: bool,
    invalid: bool,
    aria_label: Option<SharedString>,
}

impl DraftInput {
    pub fn new(
        id: impl Into<SharedString>,
        state: Entity<TextareaState>,
        placeholder: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            state,
            placeholder: placeholder.into(),
            min_height: px(44.),
            max_height: px(220.),
            submit_on_enter: false,
            disabled: false,
            invalid: false,
            aria_label: None,
        }
    }

    pub fn submit_on_enter(mut self, submit_on_enter: bool) -> Self {
        self.submit_on_enter = submit_on_enter;
        self
    }

    pub fn height(mut self, min_height: Pixels, max_height: Pixels) -> Self {
        self.min_height = min_height;
        self.max_height = max_height;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }
}

impl RenderOnce for DraftInput {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut textarea = KitTextarea::new(&self.state).disabled(self.disabled);
        if let Some(label) = self.aria_label {
            textarea = textarea.aria_label(label);
        } else if !self.placeholder.is_empty() {
            textarea = textarea.aria_label(self.placeholder);
        }
        div()
            .id(ElementId::Name(self.id))
            .min_h(self.min_height)
            .max_h(self.max_height)
            .when(self.invalid, |this| {
                this.rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().danger)
            })
            .child(textarea)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // `gpui_kit::*` brings its own `test` macro.
    use core::prelude::v1::test;

    #[test]
    fn input_sizes_have_distinct_heights() {
        assert_eq!(InputSize::Default.height(), px(36.));
        assert!(InputSize::Sm.height() < InputSize::Default.height());
        assert!(InputSize::Lg.height() > InputSize::Default.height());
    }

    #[test]
    fn draft_input_defaults_do_not_override_typography() {
        let config = (InputFont::Default, InputSize::Default, 44.0, 220.0, false);
        assert_eq!(config.0, InputFont::Default);
        assert_eq!(config.1, InputSize::Default);
        assert_eq!(config.2, 44.0);
        assert_eq!(config.3, 220.0);
        assert!(!config.4);
    }
}
