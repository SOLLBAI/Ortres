//! Settings → Appearance (F8 pattern, #4170). State lives in recorded fixture data; every change
//! is one settings patch through the mutation callback (`server.updateSettings` in F4) and the
//! preview theme is resolved with F2's `Theme`, never colours of its own. Controls are private
//! according to the F3 `src/ui` contract (#4145) until F3 lands.

pub mod strings;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::theme::{
    Appearance, Contrast, DarkStyle, DiffColorScheme, FontPreferences, MAX_CONTRAST, MIN_CONTRAST,
    Theme, Typography,
};

pub use strings as copy;

type OnMutation = Arc<dyn Fn(&[(&str, Value)]) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub struct AppearanceSettings {
    pub appearance_mode: String,
    pub theme_id: String,
    pub dark_style: String,
    pub appearance_contrast: u16,
    pub diff_color_scheme: String,
    pub glass_opacity: u16,
    pub chat_width: String,
    pub font_family_interface: String,
    pub font_family_prompt: String,
    pub font_family_code: String,
    pub font_family_terminal: String,
    pub font_size_interface: f32,
    pub font_size_prompt: f32,
    pub font_size_code: f32,
    pub font_size_terminal: f32,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            appearance_mode: "system".to_owned(),
            theme_id: "default".to_owned(),
            dark_style: "gray".to_owned(),
            appearance_contrast: 100,
            diff_color_scheme: "red-green".to_owned(),
            glass_opacity: 80,
            chat_width: "comfortable".to_owned(),
            font_family_interface: String::new(),
            font_family_prompt: String::new(),
            font_family_code: String::new(),
            font_family_terminal: String::new(),
            font_size_interface: 16.0,
            font_size_prompt: 14.0,
            font_size_code: 13.0,
            font_size_terminal: 12.0,
        }
    }
}

impl AppearanceSettings {
    fn from_json(value: &Value) -> Self {
        let defaults = Self::default();
        let text = |key: &str, fallback: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or(fallback)
                .to_owned()
        };
        let int = |key: &str, fallback: u16| {
            value
                .get(key)
                .and_then(Value::as_u64)
                .map(|v| v as u16)
                .unwrap_or(fallback)
        };
        let number = |key: &str, fallback: f32| {
            value
                .get(key)
                .and_then(Value::as_f64)
                .map(|v| v as f32)
                .unwrap_or(fallback)
        };
        Self {
            appearance_mode: text("appearanceMode", &defaults.appearance_mode),
            theme_id: text("themeId", &defaults.theme_id),
            dark_style: text("darkStyle", &defaults.dark_style),
            appearance_contrast: int("appearanceContrast", defaults.appearance_contrast),
            diff_color_scheme: text("diffColorScheme", &defaults.diff_color_scheme),
            glass_opacity: int("glassOpacity", defaults.glass_opacity),
            chat_width: text("chatWidth", &defaults.chat_width),
            font_family_interface: text("fontFamilyInterface", &defaults.font_family_interface),
            font_family_prompt: text("fontFamilyPrompt", &defaults.font_family_prompt),
            font_family_code: text("fontFamilyCode", &defaults.font_family_code),
            font_family_terminal: text("fontFamilyTerminal", &defaults.font_family_terminal),
            font_size_interface: number("fontSizeInterface", defaults.font_size_interface),
            font_size_prompt: number("fontSizePrompt", defaults.font_size_prompt),
            font_size_code: number("fontSizeCode", defaults.font_size_code),
            font_size_terminal: number("fontSizeTerminal", defaults.font_size_terminal),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppearanceModel {
    pub settings: AppearanceSettings,
    pub defaults: AppearanceSettings,
    pub system_dark: bool,
    pub palette: Map<String, Value>,
    pub can_write: bool,
}

impl AppearanceModel {
    pub fn from_fixture(value: &Value) -> Self {
        Self {
            settings: AppearanceSettings::from_json(
                &value.get("settings").cloned().unwrap_or_else(|| json!({})),
            ),
            defaults: AppearanceSettings::default(),
            system_dark: value
                .get("systemDark")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            palette: value
                .get("palette")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    /// The resolved appearance and contrast preview, built through F2 tokens.
    pub fn resolved_theme(&self) -> Theme {
        let appearance = match self.settings.appearance_mode.as_str() {
            "light" => Appearance::Light,
            "dark" => Appearance::Dark,
            _ if self.system_dark => Appearance::Dark,
            _ => Appearance::Light,
        };
        let dark_style = if self.settings.dark_style == "oled" {
            DarkStyle::Oled
        } else {
            DarkStyle::Gray
        };
        let diff = if self.settings.diff_color_scheme == "blue-orange" {
            DiffColorScheme::BlueOrange
        } else {
            DiffColorScheme::Default
        };
        let preferences = FontPreferences {
            interface_font_size: self.settings.font_size_interface,
            prompt_font_size: self.settings.font_size_prompt,
            code_font_size: self.settings.font_size_code,
            terminal_font_size: self.settings.font_size_terminal,
            interface_font_family: Some(self.settings.font_family_interface.clone()),
            code_font_family: Some(self.settings.font_family_code.clone()),
        };
        Theme::resolve(
            appearance,
            dark_style,
            Contrast::clamped(self.settings.appearance_contrast),
            diff,
            &preferences,
        )
    }

    pub fn typography(&self) -> Typography {
        self.resolved_theme().typography
    }

    pub fn mutate(&mut self, changes: &[(&str, Value)], on_mutation: &OnMutation) {
        if !self.can_write {
            return;
        }
        for (key, value) in changes {
            let _ = apply(&mut self.settings, key, value);
        }
        on_mutation(changes);
    }

    pub fn reset_value(&self, key: &str) -> Option<Value> {
        Some(match key {
            "darkStyle" => json!(self.defaults.dark_style),
            "appearanceContrast" => json!(self.defaults.appearance_contrast),
            "diffColorScheme" => json!(self.defaults.diff_color_scheme),
            "glassOpacity" => json!(self.defaults.glass_opacity),
            "chatWidth" => json!(self.defaults.chat_width),
            "fontSizeInterface" => json!(self.defaults.font_size_interface),
            "fontSizePrompt" => json!(self.defaults.font_size_prompt),
            "fontSizeCode" => json!(self.defaults.font_size_code),
            "fontSizeTerminal" => json!(self.defaults.font_size_terminal),
            _ => return None,
        })
    }

    pub fn is_default(&self, key: &str) -> bool {
        self.reset_value(key).is_some_and(|default| match key {
            "darkStyle" => json!(self.settings.dark_style) == default,
            "appearanceContrast" => json!(self.settings.appearance_contrast) == default,
            "diffColorScheme" => json!(self.settings.diff_color_scheme) == default,
            "glassOpacity" => json!(self.settings.glass_opacity) == default,
            "chatWidth" => json!(self.settings.chat_width) == default,
            "fontSizeInterface" => json!(self.settings.font_size_interface) == default,
            "fontSizePrompt" => json!(self.settings.font_size_prompt) == default,
            "fontSizeCode" => json!(self.settings.font_size_code) == default,
            "fontSizeTerminal" => json!(self.settings.font_size_terminal) == default,
            _ => true,
        })
    }
}

fn apply(settings: &mut AppearanceSettings, key: &str, value: &Value) -> Result<(), ()> {
    match key {
        "appearanceMode" => settings.appearance_mode = value.as_str().ok_or(())?.to_owned(),
        "themeId" => settings.theme_id = value.as_str().ok_or(())?.to_owned(),
        "darkStyle" => settings.dark_style = value.as_str().ok_or(())?.to_owned(),
        "appearanceContrast" => {
            let contrast = value.as_u64().ok_or(())?;
            if !(u64::from(MIN_CONTRAST)..=u64::from(MAX_CONTRAST)).contains(&contrast) {
                return Err(());
            }
            settings.appearance_contrast = contrast as u16;
        }
        "diffColorScheme" => settings.diff_color_scheme = value.as_str().ok_or(())?.to_owned(),
        "glassOpacity" => settings.glass_opacity = value.as_u64().ok_or(())? as u16,
        "chatWidth" => settings.chat_width = value.as_str().ok_or(())?.to_owned(),
        "fontFamilyInterface" => {
            settings.font_family_interface = value.as_str().ok_or(())?.to_owned()
        }
        "fontFamilyPrompt" => settings.font_family_prompt = value.as_str().ok_or(())?.to_owned(),
        "fontFamilyCode" => settings.font_family_code = value.as_str().ok_or(())?.to_owned(),
        "fontFamilyTerminal" => {
            settings.font_family_terminal = value.as_str().ok_or(())?.to_owned()
        }
        "fontSizeInterface" => {
            settings.font_size_interface = clamp_size(value, 12.0, 20.0)?;
        }
        "fontSizePrompt" => settings.font_size_prompt = clamp_size(value, 12.0, 20.0)?,
        "fontSizeCode" => settings.font_size_code = clamp_size(value, 10.0, 18.0)?,
        "fontSizeTerminal" => settings.font_size_terminal = clamp_size(value, 8.0, 20.0)?,
        _ => return Err(()),
    }
    Ok(())
}

fn clamp_size(value: &Value, min: f32, max: f32) -> Result<f32, ()> {
    let size = value.as_f64().ok_or(())? as f32;
    if !size.is_finite() {
        return Err(());
    }
    Ok(size.clamp(min, max))
}

pub struct AppearanceScreen {
    theme: Theme,
    model: AppearanceModel,
    on_mutation: OnMutation,
}

impl AppearanceScreen {
    pub fn new(theme: Theme, model: AppearanceModel, on_mutation: OnMutation) -> Self {
        Self {
            theme,
            model,
            on_mutation,
        }
    }

    pub fn model(&self) -> &AppearanceModel {
        &self.model
    }

    fn patch(&mut self, changes: Vec<(&'static str, Value)>, cx: &mut Context<Self>) {
        let pairs: Vec<(&str, Value)> = changes;
        self.model.mutate(&pairs, &self.on_mutation);
        self.theme = self.model.resolved_theme();
        cx.notify();
    }
}

impl Render for AppearanceScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let muted = theme.colors.muted_foreground;
        let heading = |text: &'static str| {
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(muted)
                .child(text)
        };
        let row = |title: &'static str, description: &'static str, control: AnyElement| {
            let row = div()
                .flex()
                .flex_col()
                .gap_1()
                .py_3()
                .border_b_1()
                .border_color(theme.colors.border)
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .gap_4()
                        .child(div().child(title))
                        .child(control),
                );
            if description.is_empty() {
                row.into_any_element()
            } else {
                row.child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(muted)
                        .child(description),
                )
                .into_any_element()
            }
        };
        let step = |key: &'static str, delta: i64, cx: &mut Context<Self>| {
            let current = match key {
                "appearanceContrast" => i64::from(self.model.settings.appearance_contrast),
                "glassOpacity" => i64::from(self.model.settings.glass_opacity),
                _ => 0,
            };
            let next = (current + delta).clamp(0, 200);
            let value = json!(next);
            div()
                .id(SharedString::from(format!("step-{key}-{delta}")))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .child(if delta < 0 { "-" } else { "+" })
                .cursor_pointer()
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.patch(vec![(key, value.clone())], cx);
                    }),
                )
                .into_any_element()
        };
        let cycle = |key: &'static str,
                     options: &'static [&'static str],
                     label: SharedString,
                     cx: &mut Context<Self>| {
            let current = match key {
                "appearanceMode" => self.model.settings.appearance_mode.as_str(),
                "darkStyle" => self.model.settings.dark_style.as_str(),
                "diffColorScheme" => self.model.settings.diff_color_scheme.as_str(),
                "chatWidth" => self.model.settings.chat_width.as_str(),
                "themeId" => self.model.settings.theme_id.as_str(),
                _ => "",
            };
            let next = options
                .iter()
                .position(|option| **option == *current)
                .map(|index| options[(index + 1) % options.len()])
                .unwrap_or(options[0]);
            let value = json!(next);
            div()
                .id(SharedString::from(format!("cycle-{key}")))
                .px_2()
                .py_1()
                .rounded(theme.sizes.radius_sm)
                .border_1()
                .border_color(theme.colors.border)
                .bg(theme.colors.secondary)
                .text_color(theme.colors.secondary_foreground)
                .child(label)
                .cursor_pointer()
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                        this.patch(vec![(key, value.clone())], cx);
                    }),
                )
                .into_any_element()
        };

        let modes = cycle(
            "appearanceMode",
            &["system", "light", "dark"],
            "Appearance".into(),
            cx,
        );
        let dark = if self.model.settings.appearance_mode == "dark" {
            cycle("darkStyle", &["gray", "oled"], copy::GRAY.into(), cx)
        } else {
            div().into_any_element()
        };
        let contrast = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded(theme.sizes.radius_sm)
                    .bg(theme.colors.muted)
                    .child(format!("{}%", self.model.settings.appearance_contrast)),
            )
            .child(step("appearanceContrast", -5, cx))
            .child(step("appearanceContrast", 5, cx))
            .into_any_element();
        let glass = div()
            .flex()
            .items_center()
            .gap_2()
            .child(format!("{}%", self.model.settings.glass_opacity))
            .child(step("glassOpacity", -5, cx))
            .child(step("glassOpacity", 5, cx))
            .into_any_element();
        let diff = cycle(
            "diffColorScheme",
            &["red-green", "blue-orange"],
            if self.model.settings.diff_color_scheme == "blue-orange" {
                copy::BLUE_ORANGE
            } else {
                copy::DEFAULT
            }
            .into(),
            cx,
        );
        let width = cycle(
            "chatWidth",
            &["comfortable", "wide", "full"],
            if self.model.settings.chat_width == "wide" {
                copy::WIDE
            } else if self.model.settings.chat_width == "full" {
                copy::FULL
            } else {
                copy::COMFORTABLE
            }
            .into(),
            cx,
        );
        let theme_id = cycle(
            "themeId",
            &["default", "light", "dark"],
            self.model.settings.theme_id.clone().into(),
            cx,
        );
        let typography = self.model.typography();

        div()
            .id("settings-appearance")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(760.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(div().text_size(px(20.0)).child(copy::COLORS_AND_THEMES))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .rounded(theme.sizes.radius_xl)
                            .border_1()
                            .border_color(theme.colors.border)
                            .bg(theme.colors.card)
                            .px_4()
                            .children([
                                row("Appearance", "", modes),
                                row("Dark style", "", dark),
                                row("Theme", "", theme_id),
                            ]),
                    )
                    .child(heading(copy::INTERFACE))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .rounded(theme.sizes.radius_xl)
                            .border_1()
                            .border_color(theme.colors.border)
                            .bg(theme.colors.card)
                            .px_4()
                            .children([
                                row(copy::CONTRAST, copy::CONTRAST_DESCRIPTION, contrast),
                                row(copy::GLASS_OPACITY, copy::GLASS_OPACITY_DESCRIPTION, glass),
                                row(copy::CHAT_WIDTH, copy::CHAT_WIDTH_DESCRIPTION, width),
                                row(copy::DIFF_COLORS, "", diff),
                            ]),
                    )
                    .child(heading(copy::TYPOGRAPHY))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .rounded(theme.sizes.radius_xl)
                            .border_1()
                            .border_color(theme.colors.border)
                            .bg(theme.colors.card)
                            .px_4()
                            .children([
                                row(
                                    "Interface font",
                                    copy::INTERFACE_FONT_DESCRIPTION,
                                    div()
                                        .text_size(typography.interface_size)
                                        .child(self.model.settings.font_family_interface.clone())
                                        .into_any_element(),
                                ),
                                row(
                                    "Prompt font",
                                    copy::PROMPT_FONT_DESCRIPTION,
                                    div()
                                        .text_size(typography.prompt_size)
                                        .child(self.model.settings.font_family_prompt.clone())
                                        .into_any_element(),
                                ),
                                row(
                                    "Code font",
                                    copy::CODE_FONT_DESCRIPTION,
                                    div()
                                        .text_size(typography.code_size)
                                        .child(self.model.settings.font_family_code.clone())
                                        .into_any_element(),
                                ),
                                row(
                                    "Terminal font",
                                    copy::TERMINAL_FONT_DESCRIPTION,
                                    div()
                                        .text_size(typography.terminal_size)
                                        .child(self.model.settings.font_family_terminal.clone())
                                        .into_any_element(),
                                ),
                            ]),
                    ),
            )
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: AppearanceModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<AppearanceScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| AppearanceScreen::new(theme, model, on_mutation))
    })
}

pub fn patch_value(changes: &[(&str, Value)]) -> Value {
    let mut map = Map::new();
    for (key, value) in changes {
        map.insert((*key).to_owned(), value.clone());
    }
    Value::Object(map)
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S6";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
