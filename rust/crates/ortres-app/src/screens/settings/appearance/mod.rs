//! Settings → Appearance (F8 pattern, #4170). State lives in recorded fixture data; every change
//! is one settings patch through the mutation callback (`server.updateSettings` in F4) and the
//! preview theme is resolved with F2's `Theme`, never colours of its own.

pub mod strings;
mod view;

pub use view::AppearanceScreen;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::theme::{
    Appearance, Contrast, DarkStyle, DiffColorScheme, FontPreferences, MAX_CONTRAST, MIN_CONTRAST,
    Theme, Typography,
};

pub use strings as copy;

pub const MIN_GLASS_OPACITY: u16 = 40;
pub const MAX_GLASS_OPACITY: u16 = 100;
pub const MAX_PANEL_ANIMATION_DURATION_MS: u16 = 400;
pub const INTERFACE_SIZES: (u16, u16) = (12, 20);
pub const PROMPT_SIZES: (u16, u16) = (12, 20);
pub const CODE_SIZES: (u16, u16) = (10, 18);
pub const TERMINAL_SIZES: (u16, u16) = (8, 20);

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
    pub html_preview_width: String,
    pub effort_display: String,
    pub math_rendering_enabled: bool,
    pub panel_animation_duration_ms: u16,
    pub environment_identification_mode: String,
    pub persist_composer_context_strip: bool,
    pub font_monospace: bool,
    pub font_smoothing: bool,
    pub word_wrap: bool,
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
            html_preview_width: "chat".to_owned(),
            effort_display: "label".to_owned(),
            math_rendering_enabled: false,
            panel_animation_duration_ms: 0,
            environment_identification_mode: "artwork".to_owned(),
            persist_composer_context_strip: false,
            font_monospace: false,
            font_smoothing: true,
            word_wrap: true,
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
        let mut settings = Self::default();
        for (key, value) in value.as_object().into_iter().flatten() {
            // A value the setting cannot hold keeps its default.
            let _ = apply(&mut settings, key, value);
        }
        settings
    }

    /// The stored value of one setting key.
    pub fn value(&self, key: &str) -> Option<Value> {
        Some(match key {
            "appearanceMode" => json!(self.appearance_mode),
            "themeId" => json!(self.theme_id),
            "darkStyle" => json!(self.dark_style),
            "appearanceContrast" => json!(self.appearance_contrast),
            "diffColorScheme" => json!(self.diff_color_scheme),
            "glassOpacity" => json!(self.glass_opacity),
            "chatWidth" => json!(self.chat_width),
            "htmlPreviewWidth" => json!(self.html_preview_width),
            "effortDisplay" => json!(self.effort_display),
            "mathRenderingEnabled" => json!(self.math_rendering_enabled),
            "panelAnimationDurationMs" => json!(self.panel_animation_duration_ms),
            "environmentIdentificationMode" => json!(self.environment_identification_mode),
            "persistComposerContextStrip" => json!(self.persist_composer_context_strip),
            "fontMonospace" => json!(self.font_monospace),
            "fontSmoothing" => json!(self.font_smoothing),
            "wordWrap" => json!(self.word_wrap),
            "fontFamilySans" => json!(self.font_family_interface),
            "fontFamilyComposer" => json!(self.font_family_prompt),
            "fontFamilyCode" => json!(self.font_family_code),
            "fontFamilyTerminal" => json!(self.font_family_terminal),
            "fontSizeInterface" => json!(self.font_size_interface),
            "fontSizePrompt" => json!(self.font_size_prompt),
            "fontSizeCode" => json!(self.font_size_code),
            "fontSizeTerminal" => json!(self.font_size_terminal),
            _ => return None,
        })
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
        self.defaults.value(key)
    }

    pub fn is_default(&self, key: &str) -> bool {
        self.settings.value(key) == self.reset_value(key)
    }
}

fn apply(settings: &mut AppearanceSettings, key: &str, value: &Value) -> Result<(), ()> {
    let text = || value.as_str().map(str::to_owned).ok_or(());
    let flag = || value.as_bool().ok_or(());
    let int = |min: u16, max: u16| {
        value
            .as_u64()
            .and_then(|number| u16::try_from(number).ok())
            .filter(|number| (min..=max).contains(number))
            .ok_or(())
    };
    match key {
        "appearanceMode" => settings.appearance_mode = text()?,
        "themeId" => settings.theme_id = text()?,
        "darkStyle" => settings.dark_style = text()?,
        "appearanceContrast" => settings.appearance_contrast = int(MIN_CONTRAST, MAX_CONTRAST)?,
        "diffColorScheme" => settings.diff_color_scheme = text()?,
        "glassOpacity" => settings.glass_opacity = int(MIN_GLASS_OPACITY, MAX_GLASS_OPACITY)?,
        "chatWidth" => settings.chat_width = text()?,
        "htmlPreviewWidth" => settings.html_preview_width = text()?,
        "effortDisplay" => settings.effort_display = text()?,
        "mathRenderingEnabled" => settings.math_rendering_enabled = flag()?,
        "panelAnimationDurationMs" => {
            settings.panel_animation_duration_ms = int(0, MAX_PANEL_ANIMATION_DURATION_MS)?
        }
        "environmentIdentificationMode" => settings.environment_identification_mode = text()?,
        "persistComposerContextStrip" => settings.persist_composer_context_strip = flag()?,
        "fontMonospace" => settings.font_monospace = flag()?,
        "fontSmoothing" => settings.font_smoothing = flag()?,
        "wordWrap" => settings.word_wrap = flag()?,
        "fontFamilySans" => settings.font_family_interface = text()?,
        "fontFamilyComposer" => settings.font_family_prompt = text()?,
        "fontFamilyCode" => settings.font_family_code = text()?,
        "fontFamilyTerminal" => settings.font_family_terminal = text()?,
        "fontSizeInterface" => settings.font_size_interface = clamp_size(value, INTERFACE_SIZES)?,
        "fontSizePrompt" => settings.font_size_prompt = clamp_size(value, PROMPT_SIZES)?,
        "fontSizeCode" => settings.font_size_code = clamp_size(value, CODE_SIZES)?,
        "fontSizeTerminal" => settings.font_size_terminal = clamp_size(value, TERMINAL_SIZES)?,
        _ => return Err(()),
    }
    Ok(())
}

fn clamp_size(value: &Value, (min, max): (u16, u16)) -> Result<f32, ()> {
    let size = value.as_f64().ok_or(())? as f32;
    if !size.is_finite() {
        return Err(());
    }
    Ok(size.clamp(f32::from(min), f32::from(max)))
}

/// What the Appearance tiles store. Dark and OLED are one mode with two dark styles.
pub const APPEARANCE_TILES: [(&str, &str, Option<&str>); 4] = [
    (copy::SYSTEM, "system", None),
    (copy::LIGHT, "light", None),
    (copy::DARK, "dark", Some("gray")),
    (copy::OLED, "dark", Some("oled")),
];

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
