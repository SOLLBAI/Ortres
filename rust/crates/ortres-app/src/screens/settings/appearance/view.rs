//! The Appearance page, built from the shared settings controls.

use std::collections::HashMap;

use gpui_kit::component::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::*;
use serde_json::{Value, json};

use super::{
    APPEARANCE_TILES, AppearanceModel, AppearanceSettings, CODE_SIZES, INTERFACE_SIZES,
    MAX_GLASS_OPACITY, MAX_PANEL_ANIMATION_DURATION_MS, MIN_GLASS_OPACITY, OnMutation,
    PROMPT_SIZES, TERMINAL_SIZES, copy,
};
use crate::theme::{MAX_CONTRAST, MIN_CONTRAST, Theme};
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Choice, InputField, InputSize, SettingResetButton,
    SettingsPageContainer, SettingsRow, SettingsSection, SettingsSectionVariant, Switch,
};

type Tile = (&'static str, &'static str, Option<&'static str>);

pub(super) fn tile_changes((_, mode, style): Tile) -> Vec<(&'static str, Value)> {
    let mut changes = vec![("appearanceMode", json!(mode))];
    changes.extend(style.map(|style| ("darkStyle", json!(style))));
    changes
}

pub(super) fn tile_is_active(settings: &AppearanceSettings, (_, mode, style): Tile) -> bool {
    settings.appearance_mode == mode && style.is_none_or(|style| settings.dark_style == style)
}

/// A slider's setting key, range, step, and the unit after its value.
struct Range {
    key: &'static str,
    label: &'static str,
    min: u16,
    max: u16,
    step: u16,
    unit: &'static str,
}

/// One font row: the family and size keys, and their copy.
struct Font {
    family: &'static str,
    size: &'static str,
    sizes: (u16, u16),
    title: &'static str,
    description: &'static str,
    reset: &'static str,
    size_label: &'static str,
    placeholder: &'static str,
}

const INTERFACE_FONT: Font = Font {
    family: "fontFamilySans",
    size: "fontSizeInterface",
    sizes: INTERFACE_SIZES,
    title: copy::INTERFACE_FONT,
    description: copy::INTERFACE_FONT_DESCRIPTION,
    reset: copy::RESET_INTERFACE_FONT,
    size_label: copy::INTERFACE_FONT_SIZE,
    placeholder: copy::SYSTEM_DEFAULT,
};

const PROMPT_FONT: Font = Font {
    family: "fontFamilyComposer",
    size: "fontSizePrompt",
    sizes: PROMPT_SIZES,
    title: copy::PROMPT_FONT,
    description: copy::PROMPT_FONT_DESCRIPTION,
    reset: copy::RESET_PROMPT_FONT,
    size_label: copy::PROMPT_FONT_SIZE,
    placeholder: copy::SYSTEM_DEFAULT,
};

const CODE_FONT: Font = Font {
    family: "fontFamilyCode",
    size: "fontSizeCode",
    sizes: CODE_SIZES,
    title: copy::CODE_FONT,
    description: copy::CODE_FONT_DESCRIPTION,
    reset: copy::RESET_CODE_FONT,
    size_label: copy::CODE_FONT_SIZE,
    placeholder: copy::SYSTEM_MONOSPACE,
};

/// The code font as the one monospace font, while fonts are not set separately.
const MONOSPACE_FONT: Font = Font {
    title: copy::MONOSPACE_FONT,
    description: copy::MONOSPACE_FONT_DESCRIPTION,
    reset: copy::RESET_MONOSPACE_FONT,
    ..CODE_FONT
};

const TERMINAL_FONT: Font = Font {
    family: "fontFamilyTerminal",
    size: "fontSizeTerminal",
    sizes: TERMINAL_SIZES,
    title: copy::TERMINAL_FONT,
    description: copy::TERMINAL_FONT_DESCRIPTION,
    reset: copy::RESET_TERMINAL_FONT,
    size_label: copy::TERMINAL_FONT_SIZE,
    placeholder: copy::SYSTEM_MONOSPACE,
};

pub struct AppearanceScreen {
    theme: Theme,
    model: AppearanceModel,
    on_mutation: OnMutation,
    sliders: HashMap<&'static str, (Entity<SliderState>, Subscription)>,
    inputs: HashMap<&'static str, (Entity<InputState>, Subscription)>,
    advanced_interface: bool,
    advanced_typography: bool,
    separate_fonts: bool,
}

impl AppearanceScreen {
    pub fn new(theme: Theme, model: AppearanceModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
            sliders: HashMap::new(),
            inputs: HashMap::new(),
            advanced_interface: false,
            advanced_typography: false,
            separate_fonts: false,
        }
    }

    pub fn model(&self) -> &AppearanceModel {
        &self.model
    }

    fn patch(&mut self, changes: &[(&str, Value)], cx: &mut Context<Self>) {
        self.model.mutate(changes, &self.on_mutation);
        self.theme = self.model.resolved_theme();
        cx.notify();
    }

    fn resettable(
        &self,
        row: SettingsRow,
        keys: &[&'static str],
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        if !self.model.can_write || keys.iter().all(|key| self.model.is_default(key)) {
            return row;
        }
        let changes: Vec<(&'static str, Value)> = keys
            .iter()
            .filter_map(|key| Some((*key, self.model.reset_value(key)?)))
            .collect();
        let id = SharedString::from(format!("appearance-reset-{}", keys[0]));
        let listener = cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
            for (key, _) in &changes {
                this.inputs.remove(key);
            }
            this.patch(&changes, cx);
        });
        row.reset_action(SettingResetButton::new(id, label).on_click(listener))
    }

    fn switch_row(
        &self,
        key: &'static str,
        title: &'static str,
        description: &'static str,
        aria: &'static str,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let checked = self.model.settings.value(key) == Some(json!(true));
        let switch = Switch::new(format!("appearance-{key}"))
            .checked(checked)
            .disabled(!self.model.can_write)
            .aria_label(aria)
            .on_change(cx.listener(move |this, next: &bool, _: &mut Window, cx| {
                this.patch(&[(key, json!(next))], cx);
            }));
        SettingsRow::new(format!("appearance-{key}-row"), title)
            .description(description)
            .control(switch)
    }

    /// A menu of stored values, each with the words shown for it.
    fn choice(
        &self,
        key: &'static str,
        label: &'static str,
        options: &[(&'static str, &'static str)],
        cx: &mut Context<Self>,
    ) -> Choice {
        let stored = self.model.settings.value(key);
        let value = stored.as_ref().and_then(Value::as_str).unwrap_or_default();
        Choice::new(
            SharedString::from(format!("appearance-{key}")),
            value.to_owned(),
        )
        .options(
            options
                .iter()
                .map(|(value, words)| (value.to_string(), words.to_string()))
                .collect::<Vec<_>>(),
        )
        .disabled(!self.model.can_write)
        .aria_label(label)
        .on_pick(
            cx.listener(move |this, value: &SharedString, _: &mut Window, cx| {
                this.patch(&[(key, json!(value.as_ref()))], cx);
            }),
        )
    }

    fn slider(
        &mut self,
        range: &Range,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let key = range.key;
        let value = self
            .model
            .settings
            .value(key)
            .and_then(|value| value.as_u64())
            .unwrap_or_default();
        let position = value as f32;
        let state = match self.sliders.get(key) {
            Some((state, _)) => state.clone(),
            None => {
                let state = cx.new(|_| {
                    SliderState::new()
                        .min(f32::from(range.min))
                        .max(f32::from(range.max))
                        .step(f32::from(range.step))
                        .default_value(position)
                });
                let subscription = cx.subscribe(&state, move |this, _, event: &SliderEvent, cx| {
                    let SliderEvent::Change(next) = event else {
                        return;
                    };
                    let next = next.start().round() as u64;
                    if this.model.settings.value(key) != Some(json!(next)) {
                        this.patch(&[(key, json!(next))], cx);
                    }
                });
                self.sliders.insert(key, (state.clone(), subscription));
                state
            }
        };
        if state.read(cx).value().start() != position {
            state.update(cx, |state, cx| state.set_value(position, window, cx));
        }
        let colors = &self.theme.colors;
        div()
            .w(rems(13.0))
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .min_w_12()
                    .px_2()
                    .py_1()
                    .flex()
                    .justify_center()
                    .rounded(self.theme.sizes.radius_md)
                    .bg(colors.muted)
                    .text_xs()
                    .child(format!("{value}{}", range.unit)),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Slider::new(&state)
                        .disabled(!self.model.can_write)
                        .accessibility_label(range.label),
                ),
            )
    }

    fn input(
        &mut self,
        font: &Font,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let key = font.family;
        if let Some((input, _)) = self.inputs.get(key) {
            return input.clone();
        }
        let value = self.model.settings.value(key);
        let value = value.as_ref().and_then(Value::as_str).unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(font.placeholder)
                .default_value(value.to_owned())
        });
        let subscription = cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let family = input.read(cx).value().trim().to_owned();
                if this.model.settings.value(key) != Some(json!(family)) {
                    this.patch(&[(key, json!(family))], cx);
                }
            }
        });
        self.inputs.insert(key, (input.clone(), subscription));
        input
    }

    fn font_row(
        &mut self,
        font: &Font,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsRow {
        let input = self.input(font, window, cx);
        let size_key = font.size;
        let size = self
            .model
            .settings
            .value(size_key)
            .and_then(|size| size.as_f64())
            .unwrap_or_default();
        let sizes = Choice::new(
            SharedString::from(format!("appearance-{size_key}")),
            format!("{size}"),
        )
        .options(
            (font.sizes.0..=font.sizes.1)
                .map(|size| (size.to_string(), format!("{size} px")))
                .collect::<Vec<_>>(),
        )
        .disabled(!self.model.can_write)
        .aria_label(font.size_label)
        .on_pick(
            cx.listener(move |this, value: &SharedString, _: &mut Window, cx| {
                if let Ok(size) = value.parse::<u16>() {
                    this.patch(&[(size_key, json!(size))], cx);
                }
            }),
        );
        let family = div().w(rems(11.0)).child(
            InputField::new(SharedString::from(font.family), input)
                .size(InputSize::Sm)
                .disabled(!self.model.can_write)
                .aria_label(copy::FONT_FAMILY.replace("{title}", font.title)),
        );
        let row = SettingsRow::new(format!("appearance-{}-row", font.family), font.title)
            .description(font.description)
            .control(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(family)
                    .child(sizes),
            );
        self.resettable(row, &[font.family, font.size], font.reset, cx)
    }

    /// The button that folds a section's power-user rows.
    fn advanced_toggle(
        &self,
        id: &'static str,
        open: bool,
        toggle: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> Div {
        let button = Button::new(id)
            .label(copy::ADVANCED)
            .icon(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::Xs)
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    toggle(this);
                    cx.notify();
                }),
            );
        div().flex().px_2().py_1().child(button)
    }

    fn mode_tiles(&self, cx: &mut Context<Self>) -> Div {
        let mut tiles = div().flex().flex_wrap().gap_2();
        for tile in APPEARANCE_TILES {
            let (label, mode, _) = tile;
            let aria = if mode == "system" {
                copy::FOLLOW_SYSTEM.to_owned()
            } else {
                copy::USE_APPEARANCE.replace("{appearance}", label)
            };
            let variant = if tile_is_active(&self.model.settings, tile) {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Outline
            };
            tiles = tiles.child(
                Button::new(SharedString::from(format!("appearance-tile-{label}")))
                    .label(label)
                    .variant(variant)
                    .size(ButtonSize::Sm)
                    .disabled(!self.model.can_write)
                    .aria_label(aria)
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                            this.patch(&tile_changes(tile), cx);
                        }),
                    ),
            );
        }
        tiles
    }

    fn interface_section(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let contrast = self.slider(
            &Range {
                key: "appearanceContrast",
                label: copy::CONTRAST,
                min: MIN_CONTRAST,
                max: MAX_CONTRAST,
                step: 5,
                unit: "%",
            },
            window,
            cx,
        );
        let contrast = SettingsRow::new("appearance-contrast-row", copy::CONTRAST)
            .description(copy::CONTRAST_DESCRIPTION)
            .control(contrast);
        let glass = self.slider(
            &Range {
                key: "glassOpacity",
                label: copy::GLASS_OPACITY,
                min: MIN_GLASS_OPACITY,
                max: MAX_GLASS_OPACITY,
                step: 5,
                unit: "%",
            },
            window,
            cx,
        );
        let glass = SettingsRow::new("appearance-glass-row", copy::GLASS_OPACITY)
            .description(copy::GLASS_OPACITY_DESCRIPTION)
            .control(glass);
        let chat = SettingsRow::new("appearance-chat-width-row", copy::CHAT_WIDTH)
            .description(copy::CHAT_WIDTH_DESCRIPTION)
            .control(self.choice(
                "chatWidth",
                copy::CHAT_WIDTH,
                &[
                    ("comfortable", copy::COMFORTABLE_DEFAULT),
                    ("wide", copy::WIDE),
                    ("full", copy::FULL),
                ],
                cx,
            ));
        let preview = SettingsRow::new("appearance-preview-width-row", copy::HTML_PREVIEW_WIDTH)
            .description(copy::HTML_PREVIEW_WIDTH_DESCRIPTION)
            .control(self.choice(
                "htmlPreviewWidth",
                copy::HTML_PREVIEW_WIDTH,
                &[
                    ("chat", copy::MATCH_CHAT_DEFAULT),
                    ("wide", copy::WIDE),
                    ("full", copy::FULL),
                ],
                cx,
            ));
        let effort = SettingsRow::new("appearance-effort-row", copy::EFFORT_DISPLAY)
            .description(copy::EFFORT_DISPLAY_DESCRIPTION)
            .control(self.choice(
                "effortDisplay",
                copy::EFFORT_DISPLAY,
                &[("label", copy::WORD_DEFAULT), ("bars", copy::BARS)],
                cx,
            ));
        let math = self.switch_row(
            "mathRenderingEnabled",
            copy::RENDER_MATH,
            copy::RENDER_MATH_DESCRIPTION,
            copy::RENDER_MATH,
            cx,
        );
        let mut section = SettingsSection::new("appearance-interface", copy::INTERFACE)
            .child(self.resettable(contrast, &["appearanceContrast"], copy::RESET_CONTRAST, cx))
            .child(self.resettable(glass, &["glassOpacity"], copy::RESET_GLASS_OPACITY, cx))
            .child(self.resettable(chat, &["chatWidth"], copy::RESET_CHAT_WIDTH, cx))
            .child(self.resettable(
                preview,
                &["htmlPreviewWidth"],
                copy::RESET_HTML_PREVIEW_WIDTH,
                cx,
            ))
            .child(self.resettable(effort, &["effortDisplay"], copy::RESET_EFFORT_DISPLAY, cx))
            .child(self.resettable(
                math,
                &["mathRenderingEnabled"],
                copy::RESET_MATH_RENDERING,
                cx,
            ))
            .child(self.advanced_toggle(
                "appearance-advanced-interface",
                self.advanced_interface,
                |this| this.advanced_interface = !this.advanced_interface,
                cx,
            ));
        if !self.advanced_interface {
            return section;
        }
        let animations = self.slider(
            &Range {
                key: "panelAnimationDurationMs",
                label: copy::PANEL_ANIMATION_DURATION,
                min: 0,
                max: MAX_PANEL_ANIMATION_DURATION_MS,
                step: 25,
                unit: " ms",
            },
            window,
            cx,
        );
        let animations = SettingsRow::new("appearance-animations-row", copy::PANEL_ANIMATIONS)
            .description(copy::PANEL_ANIMATIONS_DESCRIPTION)
            .control(animations);
        let environment = SettingsRow::new(
            "appearance-environment-row",
            copy::ENVIRONMENT_IDENTIFICATION,
        )
        .description(copy::ENVIRONMENT_IDENTIFICATION_DESCRIPTION)
        .control(self.choice(
            "environmentIdentificationMode",
            copy::ENVIRONMENT_IDENTIFICATION,
            &[
                ("artwork", copy::NONE),
                ("nightly-artwork", copy::NIGHTLY_ARTWORK),
                ("dev-artwork", copy::DEV_ARTWORK),
            ],
            cx,
        ));
        let composer = self.switch_row(
            "persistComposerContextStrip",
            copy::COMPOSER_CONTEXT,
            copy::COMPOSER_CONTEXT_DESCRIPTION,
            copy::KEEP_COMPOSER_CONTEXT,
            cx,
        );
        section = section
            .child(self.resettable(
                animations,
                &["panelAnimationDurationMs"],
                copy::RESET_PANEL_ANIMATIONS,
                cx,
            ))
            .child(self.resettable(
                environment,
                &["environmentIdentificationMode"],
                copy::RESET_ENVIRONMENT_IDENTIFICATION,
                cx,
            ))
            .child(self.resettable(
                composer,
                &["persistComposerContextStrip"],
                copy::RESET_COMPOSER_CONTEXT,
                cx,
            ));
        section
    }

    fn typography_section(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let monospace = self.switch_row(
            "fontMonospace",
            copy::USE_MONOSPACE_FONT,
            copy::USE_MONOSPACE_FONT_DESCRIPTION,
            copy::USE_MONOSPACE_FONT,
            cx,
        );
        let mut section =
            SettingsSection::new("appearance-typography", copy::TYPOGRAPHY).child(self.resettable(
                monospace,
                &["fontMonospace"],
                copy::RESET_USE_MONOSPACE_FONT,
                cx,
            ));
        let fonts: &[Font] = if self.separate_fonts {
            &[INTERFACE_FONT, PROMPT_FONT, CODE_FONT, TERMINAL_FONT]
        } else {
            &[INTERFACE_FONT, MONOSPACE_FONT]
        };
        for font in fonts {
            section = section.child(self.font_row(font, window, cx));
        }
        let wrap = self.switch_row(
            "wordWrap",
            copy::WORD_WRAP,
            copy::WORD_WRAP_DESCRIPTION,
            copy::WRAP_BY_DEFAULT,
            cx,
        );
        section = section
            .child(self.resettable(wrap, &["wordWrap"], copy::RESET_WORD_WRAP, cx))
            .child(self.advanced_toggle(
                "appearance-advanced-typography",
                self.advanced_typography,
                |this| this.advanced_typography = !this.advanced_typography,
                cx,
            ));
        if !self.advanced_typography {
            return section;
        }
        let separate = Switch::new("appearance-separate-fonts")
            .checked(self.separate_fonts)
            .aria_label(copy::SEPARATE_FONTS)
            .on_change(cx.listener(|this, next: &bool, _: &mut Window, cx| {
                this.separate_fonts = *next;
                cx.notify();
            }));
        section = section.child(
            SettingsRow::new("appearance-separate-fonts-row", copy::SEPARATE_FONTS)
                .description(copy::SEPARATE_FONTS_DESCRIPTION)
                .control(separate),
        );
        if cfg!(target_os = "macos") {
            let smoothing = self.switch_row(
                "fontSmoothing",
                copy::FONT_SMOOTHING,
                copy::FONT_SMOOTHING_DESCRIPTION,
                copy::FONT_SMOOTHING,
                cx,
            );
            section = section.child(self.resettable(
                smoothing,
                &["fontSmoothing"],
                copy::RESET_FONT_SMOOTHING,
                cx,
            ));
        }
        section
    }
}

impl Render for AppearanceScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tiles = SettingsSection::new("appearance-modes", copy::APPEARANCE_MODE)
            .variant(SettingsSectionVariant::Plain)
            .hide_title(true)
            .child(self.mode_tiles(cx));
        let page = SettingsPageContainer::new("settings-appearance-page")
            .child(tiles)
            .child(self.interface_section(window, cx))
            .child(self.typography_section(window, cx));
        div()
            .id("settings-appearance")
            .size_full()
            .overflow_y_scroll()
            .bg(self.theme.colors.background)
            .text_color(self.theme.colors.foreground)
            .child(page)
    }
}
