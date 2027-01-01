//! The installed themes and which of them is in use: the rules of `useTheme.ts` and the library
//! part of `themePalette.ts`. The web app keeps this in the browser's local storage; here it is in
//! the preferences file under the same names.

use gpui_kit::{App, Pixels, WindowAppearance, px};
use serde_json::{Map, Value, json};

use super::color;
use super::definition::{
    Colors, Definition, appearance_from, appearance_name, built_in, default_colors, is_reserved,
    known_colors, opposite, standard_colors, vivid,
};
use super::strings as copy;
use crate::live::{Live, PreferencesError, save_preferences};
use crate::theme::{
    Appearance, Contrast, DarkStyle, DiffColorScheme, FontPreferences, Theme, ThemeIdPalette,
    platform_code_font, platform_interface_font,
};

const THEME: &str = "ortres:theme";
const MODE: &str = "ortres:theme-appearance-mode";
const HALVES: &str = "ortres:theme-halves:v1";
/// The key of the web app's local storage for "Separate fonts".
pub const SEPARATE_FONTS: &str = "ortres:typography-advanced";
const THEMES: &str = "ortres:themes:v1";
/// `MIRRORED_CUSTOM_THEME_ID`: the theme of the Custom tile.
pub const CUSTOM_ID: &str = "custom";

pub type Change = (&'static str, Value);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    System,
    Only(Appearance),
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Only(appearance) => appearance_name(appearance),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    System,
    Light,
    Dark,
    Oled,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Library {
    values: Value,
    /// Everything stored, with entries of a newer app that this one cannot read.
    stored: Vec<Value>,
    pub custom: Vec<Definition>,
    pub published: Vec<Definition>,
    pub system: Appearance,
}

impl Library {
    pub fn new(values: Value, config: Option<&Value>, system: Appearance) -> Self {
        let stored = values[THEMES].as_array().cloned().unwrap_or_default();
        let custom = stored.iter().filter_map(Definition::from_stored).collect();
        let published = config
            .and_then(|config| config["environmentThemes"].as_array())
            .into_iter()
            .flatten()
            .filter_map(published)
            .collect();
        Self {
            values,
            stored,
            custom,
            published,
            system,
        }
    }

    /// The recorded library, for pictures and tests.
    pub fn recorded() -> Self {
        let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let preferences = value["preferences"].clone();
        Self::new(preferences, Some(&value["config"]), Appearance::Light)
    }

    pub fn read(cx: &App) -> Self {
        let live = Live::get(cx);
        let values = live.map(|live| live.preferences().values().clone());
        let config = live.and_then(Live::server_config);
        let system = match cx.window_appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Appearance::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => Appearance::Light,
        };
        Self::new(values.unwrap_or_default(), config.as_deref(), system)
    }

    #[cfg(test)]
    pub fn values(&self) -> &Value {
        &self.values
    }

    pub fn find(&self, id: &str) -> Option<&Definition> {
        built_in()
            .iter()
            .chain(&self.custom)
            .chain(&self.published)
            .find(|theme| theme.id == id)
    }

    pub fn is_installed(&self, id: &str) -> bool {
        self.stored.iter().any(|theme| theme["id"] == id)
    }

    /// The theme chosen for both appearances; `None` is the standard one.
    pub fn base(&self) -> Option<&Definition> {
        self.find(self.values[THEME].as_str()?)
    }

    pub fn mode(&self) -> Mode {
        match self.values[MODE].as_str() {
            Some("system") => return Mode::System,
            Some(name) => {
                if let Some(appearance) = appearance_from(name) {
                    return Mode::Only(appearance);
                }
            }
            None => {}
        }
        match self.values[THEME].as_str().unwrap_or("system") {
            name if appearance_from(name).is_some() => {
                appearance_from(name).map_or(Mode::System, Mode::Only)
            }
            _ => self
                .base()
                .map_or(Mode::System, |theme| Mode::Only(theme.appearance)),
        }
    }

    fn half_id(&self, appearance: Appearance) -> Option<&str> {
        self.values[HALVES][appearance_name(appearance)].as_str()
    }

    fn half(&self, appearance: Appearance) -> Option<&Definition> {
        self.find(self.half_id(appearance)?)
            .filter(|theme| theme.colors_for(appearance).is_some())
    }

    /// The theme painted in `appearance`.
    pub fn owner(&self, appearance: Appearance) -> Option<&Definition> {
        self.half(appearance).or_else(|| self.base())
    }

    /// `resolveThemeAppearance`: a theme with one palette decides it.
    pub fn appearance(&self) -> Appearance {
        let wanted = match self.mode() {
            Mode::System => self.system,
            Mode::Only(appearance) => appearance,
        };
        if self.half(wanted).is_some() {
            return wanted;
        }
        match self.base() {
            Some(theme) if theme.colors_for(wanted).is_none() => theme.appearance,
            _ => wanted,
        }
    }

    /// Every theme, the built-in ones first.
    pub fn all(&self) -> impl Iterator<Item = &Definition> {
        built_in().iter().chain(&self.custom).chain(&self.published)
    }

    /// `APPEARANCE_OPTIONS`.
    pub const LOOKS: [&'static str; 4] = ["System", "Light", "Dark", "OLED"];

    /// Which of [`Self::LOOKS`] is in use.
    pub fn look(&self) -> usize {
        match (self.mode(), self.dark_style()) {
            (Mode::System, _) => 0,
            (Mode::Only(Appearance::Light), _) => 1,
            (Mode::Only(Appearance::Dark), DarkStyle::Gray) => 2,
            (Mode::Only(Appearance::Dark), DarkStyle::Oled) => 3,
        }
    }

    pub fn choose_look(&self, look: usize) -> Vec<Change> {
        let (mode, style) = match look {
            0 => (Mode::System, None),
            1 => (Mode::Only(Appearance::Light), None),
            2 => (Mode::Only(Appearance::Dark), Some("gray")),
            _ => (Mode::Only(Appearance::Dark), Some("oled")),
        };
        self.choose_mode(mode, style)
    }

    pub fn active(&self) -> Option<&Definition> {
        self.owner(self.appearance())
    }

    pub fn dark_style(&self) -> DarkStyle {
        if self.values["darkStyle"] == "oled" {
            DarkStyle::Oled
        } else {
            DarkStyle::Gray
        }
    }

    /// `setTheme`: one theme for both appearances replaces a mix, and the mode stays.
    pub fn choose(&self, theme: &str) -> Vec<Change> {
        vec![
            (MODE, json!(self.mode().name())),
            (HALVES, Value::Null),
            (THEME, json!(theme)),
        ]
    }

    /// The standard look, in the mode in use.
    pub fn choose_standard(&self) -> Vec<Change> {
        self.choose(self.mode().name())
    }

    pub fn choose_mode(&self, mode: Mode, dark_style: Option<&'static str>) -> Vec<Change> {
        let mut changes = Vec::new();
        // A standard tile also leaves a theme somebody made.
        if self
            .active()
            .is_some_and(|theme| self.is_installed(&theme.id))
        {
            changes = self.choose(mode.name());
            changes.retain(|(key, _)| *key != MODE);
        }
        changes.push((MODE, json!(mode.name())));
        if let Some(style) = dark_style {
            changes.push(("darkStyle", json!(style)));
        }
        changes
    }

    fn halves(&self, light: Option<&str>, dark: Option<&str>) -> Change {
        let mut halves = Map::new();
        for (name, id) in [("light", light), ("dark", dark)] {
            if let Some(id) = id {
                halves.insert(name.to_owned(), json!(id));
            }
        }
        let value = if halves.is_empty() {
            Value::Null
        } else {
            Value::Object(halves)
        };
        (HALVES, value)
    }

    /// `assignHalf`: one appearance gets `theme`, or the standard look with `None`.
    pub fn choose_half(&self, appearance: Appearance, theme: Option<&str>) -> Vec<Change> {
        let other = opposite(appearance);
        let other_id = self.half_id(other);
        let place = |own, kept| match appearance {
            Appearance::Light => self.halves(own, kept),
            Appearance::Dark => self.halves(kept, own),
        };
        // To give one appearance back to the standard look, the base moves to the other half.
        if let (None, Some(base)) = (theme, self.base()) {
            let mut changes = self.choose_standard();
            changes.retain(|(key, _)| *key != HALVES);
            changes.push(place(None, Some(other_id.unwrap_or(&base.id))));
            return changes;
        }
        vec![place(theme, other_id)]
    }

    /// A theme with one palette takes its half, any other both.
    pub fn choose_card(&self, theme: &Definition) -> Vec<Change> {
        match theme.single() {
            Some(appearance) => self.choose_half(appearance, Some(&theme.id)),
            None => self.choose(&theme.id),
        }
    }

    fn save(stored: Vec<Value>) -> Change {
        (THEMES, Value::Array(stored))
    }

    /// Adds `themes`, or replaces the installed ones with the same ids.
    pub fn install(&self, themes: &[Definition]) -> Change {
        let mut stored = self.stored.clone();
        for theme in themes {
            let value = theme.to_stored();
            match stored.iter_mut().find(|old| old["id"] == *theme.id) {
                Some(old) => *old = value,
                None => stored.push(value),
            }
        }
        Self::save(stored)
    }

    /// Takes `retired` away while its palettes move into `theme`.
    pub fn merge(&self, theme: &Definition, retired: &str) -> Change {
        let (key, value) = self.install(std::slice::from_ref(theme));
        let Value::Array(mut stored) = value else {
            return (key, value);
        };
        stored.retain(|old| old["id"] != *retired);
        Self::save(stored)
    }

    pub fn remove(&self, ids: &[String]) -> Vec<Change> {
        let gone = |id: &str| ids.iter().any(|removed| removed == id);
        let mut changes = Vec::new();
        if self.base().is_some_and(|theme| gone(&theme.id)) {
            changes = self.choose_standard();
            changes.retain(|(key, _)| *key != HALVES);
        }
        let keep = |appearance| self.half_id(appearance).filter(|id| !gone(id));
        changes.push(self.halves(keep(Appearance::Light), keep(Appearance::Dark)));
        let mut stored = self.stored.clone();
        stored.retain(|theme| !theme["id"].as_str().is_some_and(gone));
        changes.push(Self::save(stored));
        changes
    }

    /// The Custom tile. A new one starts from the standard light look.
    pub fn choose_custom(&self) -> Vec<Change> {
        let mut changes = self.choose(CUSTOM_ID);
        if !self.is_installed(CUSTOM_ID) {
            changes.push(self.install(&[standard_custom(copy::CUSTOM, Base::Light)]));
        }
        changes
    }

    /// `resetCustomSchemeToDefault`
    pub fn reset_custom(&self, base: Base) -> Change {
        let label = self.find(CUSTOM_ID).map_or(copy::CUSTOM, |it| &it.label);
        self.install(&[standard_custom(label, base)])
    }

    /// The theme with every preference that changes how the app looks.
    pub fn theme(&self) -> Theme {
        let appearance = self.appearance();
        let colors = self.active().and_then(|it| it.colors_for(appearance));
        self.painted(appearance, colors)
    }

    pub fn painted(&self, appearance: Appearance, colors: Option<&Colors>) -> Theme {
        let values = &self.values;
        // The user's own families come before the one of the platform, as in the web app's CSS.
        let family = |key: &str, platform: &str| {
            let names = values[key].as_str().unwrap_or_default().trim();
            if names.is_empty() {
                platform.to_owned()
            } else {
                format!("{names}, {platform}")
            }
        };
        let size = |key: &str, fallback: f32| values[key].as_f64().map_or(fallback, |it| it as f32);
        let code = family("fontFamilyCode", platform_code_font());
        let code_size = size("fontSizeCode", 13.);
        // Without "Separate fonts" the terminal follows the monospace font, as in the web app.
        let (terminal, terminal_size) = if values[SEPARATE_FONTS] == true {
            let terminal = family("fontFamilyTerminal", platform_code_font());
            (terminal, size("fontSizeTerminal", 12.))
        } else {
            (code.clone(), code_size)
        };
        let fonts = FontPreferences {
            interface_font_size: size("fontSizeInterface", 16.),
            prompt_font_size: size("fontSizePrompt", 14.),
            code_font_size: code_size,
            terminal_font_size: terminal_size,
            interface_font_family: Some(if values["fontMonospace"] == true {
                code.clone()
            } else {
                family("fontFamilySans", platform_interface_font())
            }),
            code_font_family: Some(code),
            terminal_font_family: Some(terminal),
        };
        let contrast = values["appearanceContrast"].as_u64().unwrap_or(100);
        let diff = if values["diffColorScheme"] == "blue-orange" {
            DiffColorScheme::BlueOrange
        } else {
            DiffColorScheme::Default
        };
        let theme = Theme::resolve(
            appearance,
            self.dark_style(),
            Contrast::clamped(u16::try_from(contrast).unwrap_or(u16::MAX)),
            diff,
            &fonts,
        );
        let mut theme = match colors {
            Some(colors) => theme.with_palette(&palette(colors)),
            None => theme,
        };
        // The lane of the messages and the message box (`data-chat-width`).
        theme.sizes.chat_content_max_width = match values["chatWidth"].as_str() {
            Some("wide") => theme.sizes.chat_content_wide_max_width,
            Some("full") => FULL_WIDTH,
            _ => theme.sizes.chat_content_max_width,
        };
        theme
    }
}

/// Wider than any window.
const FULL_WIDTH: Pixels = px(100_000.);

/// The roles the native theme knows, by their names there.
fn palette(colors: &Colors) -> ThemeIdPalette {
    let mut palette = ThemeIdPalette::new();
    for role in crate::theme::THEME_ID_ROLES {
        let name = match role {
            "terminal-selection-background" => "terminalSelection".to_owned(),
            role => camel_case(role),
        };
        if let Some(paint) = colors.get(&name).and_then(|value| color::paint(value)) {
            palette = palette.set(role, paint);
        }
    }
    palette
}

fn camel_case(role: &str) -> String {
    let mut words = role.split('-');
    let mut name = words.next().unwrap_or_default().to_owned();
    for word in words {
        let mut letters = word.chars();
        name.extend(letters.next().map(|first| first.to_ascii_uppercase()));
        name.push_str(letters.as_str());
    }
    name
}

fn standard_custom(label: &str, base: Base) -> Definition {
    let gray = || {
        let mut colors = standard_colors(Appearance::Dark);
        colors.extend(super::preview::standard(Appearance::Dark, DarkStyle::Gray));
        // The card's accent is a softer grey than the accent of the theme.
        colors.extend(
            standard_colors(Appearance::Dark)
                .into_iter()
                .filter(|(role, _)| role == "accent" || role == "messageAction"),
        );
        colors
    };
    let light = standard_colors(Appearance::Light);
    let (appearance, colors, other) = match base {
        Base::System => (Appearance::Light, light, Some(gray())),
        Base::Light => (Appearance::Light, light, None),
        Base::Dark => (Appearance::Dark, gray(), None),
        Base::Oled => (Appearance::Dark, standard_colors(Appearance::Dark), None),
    };
    Definition {
        id: CUSTOM_ID.to_owned(),
        label: label.to_owned(),
        appearance,
        colors,
        other,
        collection: None,
        managed: false,
        css: None,
        artwork: true,
    }
}

/// `publishedThemeDefinitions`: a theme the connected computer offers.
fn published(theme: &Value) -> Option<Definition> {
    let id = theme["id"].as_str().filter(|id| !is_reserved(id))?;
    let appearance = appearance_from(theme["appearance"].as_str()?)?;
    let own = theme["colors"].as_object().map(known_colors);
    let other = opposite(appearance);
    let variant = theme["variants"][appearance_name(other)].as_object();
    let variant = variant.map(known_colors);
    let seeds = theme["canvas"].as_str().zip(theme["accent"].as_str());
    let has_colors = |colors: &Option<Colors>| colors.as_ref().is_some_and(|it| !it.is_empty());
    if seeds.is_none() && !has_colors(&own) && !has_colors(&variant) {
        return None;
    }
    let managed = seeds.is_some() && own.is_none() && variant.is_none();
    let mut colors = match seeds {
        Some((canvas, accent)) => vivid(appearance, canvas, accent),
        None => default_colors(appearance),
    };
    colors.extend(own.unwrap_or_default());
    Some(Definition {
        id: id.to_owned(),
        label: theme["name"].as_str().unwrap_or(id).to_owned(),
        appearance,
        colors,
        other: variant.map(|variant| {
            let mut colors = default_colors(other);
            colors.extend(variant);
            colors
        }),
        collection: None,
        managed,
        css: theme["css"].as_str().map(str::to_owned),
        artwork: false,
    })
}

/// Saves `changes` and paints the app with them at once.
pub fn save(changes: &[Change], cx: &mut App) -> Result<(), PreferencesError> {
    let result = save_preferences(cx, changes);
    apply(cx);
    result
}

/// Paints the app with the stored choice, or with the theme being edited. It happens after the
/// current update, which may be one of the editor itself.
pub fn apply(cx: &mut App) {
    cx.defer(|cx| {
        let library = Library::read(cx);
        let theme = super::editor::painted(&library, cx).unwrap_or_else(|| library.theme());
        let theme = theme.with_installed_fonts(cx);
        if cx.try_global::<Theme>() != Some(&theme) {
            crate::shell::set_theme(theme, cx);
        }
    });
}
