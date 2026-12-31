//! A theme and its file: `themePalette.ts` and `themePalettes.ts`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use super::color::{self, Oklch, Rgb};
use super::strings as copy;
use crate::theme::Appearance;

/// The colour of each role in `THEME_COLOR_ROLES`, as CSS.
pub type Colors = BTreeMap<String, String>;

const FILE_VERSION: u64 = 1;
const MAX_LABEL: usize = 48;
/// `THEME_CSS_MAX_LENGTH`
const MAX_CSS: usize = 100_000;
/// Dropping this name keeps a saved preference such as `dark` from meaning a file.
const RESERVED: &[&str] = &[
    "system",
    "light",
    "dark",
    "t3-chat",
    "grove",
    "ocean",
    "ember",
    "iris",
    "t3-chat-dark",
    "t3-grove",
    "t3-ocean",
    "t3-ember",
    "t3-iris",
];

#[derive(Clone, Debug, PartialEq)]
pub struct Collection {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Definition {
    pub id: String,
    pub label: String,
    pub appearance: Appearance,
    pub colors: Colors,
    /// The palette of the other appearance.
    pub other: Option<Colors>,
    pub collection: Option<Collection>,
    /// Made by the guided editor from two colours.
    pub managed: bool,
    pub css: Option<String>,
    pub artwork: bool,
}

struct BuiltIn {
    roles: Vec<String>,
    light: Colors,
    dark: Colors,
    themes: Vec<Definition>,
}

static BUILT_IN: LazyLock<BuiltIn> = LazyLock::new(|| {
    let value: Value = serde_json::from_str(include_str!("builtin.json")).unwrap_or_default();
    let colors = |value: &Value| {
        value
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(role, color)| Some((role.clone(), color::canonical(color.as_str()?)?)))
            .collect::<Colors>()
    };
    let themes = value["themes"].as_array().into_iter().flatten();
    BuiltIn {
        roles: value["roles"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|role| role.as_str().map(str::to_owned))
            .collect(),
        light: colors(&value["standard"]["light"]),
        dark: colors(&value["standard"]["dark"]),
        themes: themes
            .map(|theme| Definition {
                id: theme["id"].as_str().unwrap_or_default().to_owned(),
                label: theme["label"].as_str().unwrap_or_default().to_owned(),
                appearance: Appearance::Light,
                colors: colors(&theme["colors"]),
                other: Some(colors(&theme["variants"]["dark"])),
                collection: None,
                managed: false,
                css: None,
                artwork: theme["sidebarArtwork"] == true,
            })
            .collect(),
    }
});

pub fn built_in() -> &'static [Definition] {
    &BUILT_IN.themes
}

pub fn roles() -> &'static [String] {
    &BUILT_IN.roles
}

pub fn is_reserved(id: &str) -> bool {
    RESERVED.contains(&id)
}

pub fn opposite(appearance: Appearance) -> Appearance {
    match appearance {
        Appearance::Light => Appearance::Dark,
        Appearance::Dark => Appearance::Light,
    }
}

pub fn appearance_name(appearance: Appearance) -> &'static str {
    match appearance {
        Appearance::Light => "light",
        Appearance::Dark => "dark",
    }
}

pub fn appearance_from(name: &str) -> Option<Appearance> {
    match name {
        "light" => Some(Appearance::Light),
        "dark" => Some(Appearance::Dark),
        _ => None,
    }
}

/// `getStandardThemeColors`
pub fn standard_colors(appearance: Appearance) -> Colors {
    match appearance {
        Appearance::Light => BUILT_IN.light.clone(),
        Appearance::Dark => {
            let mut colors = BUILT_IN.dark.clone();
            colors.insert("canvas".to_owned(), color::css_of(color::BLACK));
            colors
        }
    }
}

/// `getDefaultThemeColors`: what a theme file leaves out comes from T3 Chat.
pub fn default_colors(appearance: Appearance) -> Colors {
    BUILT_IN
        .themes
        .first()
        .and_then(|theme| theme.colors_for(appearance))
        .cloned()
        .unwrap_or_default()
}

impl Definition {
    pub fn colors_for(&self, appearance: Appearance) -> Option<&Colors> {
        if appearance == self.appearance {
            Some(&self.colors)
        } else {
            self.other.as_ref()
        }
    }

    pub fn modes(&self) -> Vec<Appearance> {
        [Appearance::Light, Appearance::Dark]
            .into_iter()
            .filter(|mode| self.colors_for(*mode).is_some())
            .collect()
    }

    /// The appearance of a theme that has only one.
    pub fn single(&self) -> Option<Appearance> {
        self.other.is_none().then_some(self.appearance)
    }

    /// `serializeThemeFile`
    pub fn to_file(&self) -> Value {
        let mut file = self.shared();
        file.insert("name".to_owned(), json!(self.label));
        let mut result = Map::from_iter([("version".to_owned(), json!(FILE_VERSION))]);
        result.extend(file);
        Value::Object(result)
    }

    /// How the library keeps it.
    pub fn to_stored(&self) -> Value {
        let mut stored = self.shared();
        stored.insert("label".to_owned(), json!(self.label));
        if self.artwork {
            stored.insert("sidebarArtwork".to_owned(), json!(true));
        }
        Value::Object(stored)
    }

    fn shared(&self) -> Map<String, Value> {
        let mut shared = Map::new();
        let mut set = |key: &str, value: Value| {
            shared.insert(key.to_owned(), value);
        };
        set("id", json!(self.id));
        set("appearance", json!(appearance_name(self.appearance)));
        set("colors", json!(self.colors));
        if let Some(other) = &self.other {
            let name = appearance_name(opposite(self.appearance));
            set("variants", json!({ name: other }));
        }
        if let Some(collection) = &self.collection {
            set(
                "collection",
                json!({ "id": collection.id, "label": collection.label }),
            );
        }
        if self.managed {
            set("managed", json!(true));
        }
        if let Some(css) = &self.css {
            set("css", json!(css));
        }
        shared
    }

    /// `parseStoredTheme`: a colour that cannot be read falls back instead of losing the theme.
    pub fn from_stored(value: &Value) -> Option<Self> {
        let id = value["id"].as_str().filter(|id| is_id(id))?;
        if is_reserved(id) {
            return None;
        }
        let label = value["label"].as_str().filter(|label| is_label(label))?;
        let appearance = appearance_from(value["appearance"].as_str()?)?;
        let read = |colors: &Value, appearance: Appearance| {
            let mut result = default_colors(appearance);
            result.extend(known_colors(colors.as_object()?));
            Some(result)
        };
        let other = opposite(appearance);
        let variant = &value["variants"][appearance_name(other)];
        Some(Self {
            id: id.to_owned(),
            label: label.trim().to_owned(),
            appearance,
            colors: read(&value["colors"], appearance)?,
            other: match variant {
                Value::Null => None,
                colors => Some(read(colors, other)?),
            },
            collection: collection(&value["collection"]),
            managed: value["managed"] == true,
            css: theme_css(&value["css"]),
            artwork: value["sidebarArtwork"] == true,
        })
    }

    /// `renameTheme`: a copy under another name, outside its collection.
    pub fn renamed(&self, name: &str) -> Result<Self, String> {
        let id = id_from_name(name);
        if !is_label(name) {
            return Err(copy::NEEDS_NAME.to_owned());
        }
        if is_reserved(&id) {
            return Err(copy::reserved(&id));
        }
        Ok(Self {
            id,
            label: name.trim().to_owned(),
            collection: None,
            artwork: false,
            ..self.clone()
        })
    }
}

/// `lenientThemeColorOverrides`
pub fn known_colors(colors: &Map<String, Value>) -> Colors {
    colors
        .iter()
        .filter(|(role, _)| roles().contains(role))
        .filter_map(|(role, value)| Some((role.clone(), color::canonical(value.as_str()?)?)))
        .collect()
}

fn is_id(id: &str) -> bool {
    id.len() <= MAX_LABEL
        && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn is_label(label: &str) -> bool {
    (1..=MAX_LABEL).contains(&label.trim().encode_utf16().count())
}

fn theme_css(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|css| !css.is_empty() && css.encode_utf16().count() <= MAX_CSS)
        .map(str::to_owned)
}

fn collection(value: &Value) -> Option<Collection> {
    let id = value["id"].as_str()?;
    let label = value["label"].as_str().filter(|label| is_label(label))?;
    let valid = id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".:-".contains(c));
    valid.then(|| Collection {
        id: id.to_owned(),
        label: label.trim().to_owned(),
    })
}

/// `themeIdFromName`
pub fn id_from_name(name: &str) -> String {
    let label = name.trim().to_lowercase();
    let mut id = String::new();
    for c in label.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            id.push(c);
        } else if !id.ends_with('-') {
            id.push('-');
        }
    }
    let id: String = id.trim_matches('-').chars().take(MAX_LABEL).collect();
    if !id.is_empty() {
        return id;
    }
    if label.is_empty() {
        return "custom-theme".to_owned();
    }
    // A name without ASCII letters still needs an id of its own.
    let hash = label.encode_utf16().fold(2_166_136_261_u32, |hash, unit| {
        (hash ^ u32::from(unit)).wrapping_mul(16_777_619)
    });
    let mut digits = Vec::new();
    let mut rest = hash;
    while rest > 0 {
        digits.push(char::from_digit(rest % 36, 36).unwrap_or('0'));
        rest /= 36;
    }
    format!("theme-{}", digits.iter().rev().collect::<String>())
}

fn overrides(value: &Value) -> Result<Colors, String> {
    let colors = value.as_object().ok_or(copy::COLORS_OBJECTS)?;
    let mut result = Colors::new();
    for (role, value) in colors {
        if !roles().contains(role) {
            return Err(copy::unknown_role(role));
        }
        let color = value.as_str().and_then(color::canonical);
        result.insert(role.clone(), color.ok_or_else(|| copy::bad_color(role))?);
    }
    if result.is_empty() {
        return Err(copy::NO_ROLES.to_owned());
    }
    Ok(result)
}

/// `parseThemeFile`
pub fn parse_file(value: &Value) -> Result<Definition, String> {
    let file = value.as_object().ok_or(copy::NOT_AN_OBJECT)?;
    if value["version"].as_f64() != Some(FILE_VERSION as f64) {
        return Err(copy::WRONG_VERSION.to_owned());
    }
    let name = value["name"].as_str().filter(|name| is_label(name));
    let name = name.ok_or(copy::NEEDS_NAME)?;
    let appearance = value["appearance"].as_str().and_then(appearance_from);
    let appearance = appearance.ok_or(copy::NEEDS_APPEARANCE)?;
    if !value["colors"].is_object() {
        return Err(copy::NEEDS_COLORS.to_owned());
    }
    let id = match file.get("id") {
        None => id_from_name(name),
        Some(id) => id
            .as_str()
            .filter(|id| is_id(id))
            .ok_or(copy::BAD_ID)?
            .to_owned(),
    };
    if is_reserved(&id) {
        return Err(copy::reserved(&id));
    }
    let own = overrides(&value["colors"])?;
    let group = collection(&value["collection"]);
    if file.contains_key("collection") && group.is_none() {
        return Err(copy::BAD_COLLECTION.to_owned());
    }
    let css = theme_css(&value["css"]);
    if file.get("css").is_some_and(|css| css.as_str() != Some("")) && css.is_none() {
        return Err(copy::BAD_CSS.to_owned());
    }
    let mut colors = match (file.get("canvas"), file.get("accent")) {
        (Some(canvas), Some(accent)) => {
            let seed = |name: &str, value: &Value| {
                let value = value.as_str().filter(|value| color::parse(value).is_some());
                value.map(str::to_owned).ok_or_else(|| copy::bad_seed(name))
            };
            vivid(
                appearance,
                &seed("canvas", canvas)?,
                &seed("accent", accent)?,
            )
        }
        _ => default_colors(appearance),
    };
    colors.extend(own);
    let mut other = None;
    if let Some(variants) = file.get("variants") {
        for (name, variant) in variants.as_object().ok_or(copy::VARIANTS_OBJECT)? {
            let mode = appearance_from(name).ok_or(copy::VARIANT_NAMES)?;
            if mode == appearance {
                return Err(copy::repeated_variant(name));
            }
            let mut colors = default_colors(mode);
            colors.extend(overrides(variant)?);
            other = Some(colors);
        }
    }
    Ok(Definition {
        id,
        label: name.trim().to_owned(),
        appearance,
        colors,
        other,
        collection: group,
        managed: value["managed"] == true,
        css,
        artwork: false,
    })
}

/// `standardStatusColors`
fn status_colors(canvas: Rgb) -> [(&'static str, String); 6] {
    let dark = color::is_dark(canvas);
    // error, its text, warning, its text
    let standard: [Rgb; 4] = if dark {
        [
            [251., 65., 74.],
            [255., 100., 103.],
            [254., 154., 0.],
            [255., 185., 0.],
        ]
    } else {
        [
            [251., 44., 54.],
            [193., 0., 7.],
            [254., 154., 0.],
            [187., 77., 0.],
        ]
    };
    let surface = |of: Rgb| color::mix(canvas, of, if dark { 0.16 } else { 0.08 });
    let text = |of: Rgb, on: Rgb| {
        color::css_in_gamut(color::readable_shade(color::to_oklch(of), on, 4.6, dark))
    };
    let [error, error_text, warning, warning_text] = standard;
    let (error_surface, warning_surface) = (surface(error), surface(warning));
    [
        ("error", color::css_of(error)),
        ("errorForeground", text(error_text, error_surface)),
        ("errorSurface", color::css_of(error_surface)),
        ("warning", color::css_of(warning)),
        ("warningForeground", text(warning_text, warning_surface)),
        ("warningSurface", color::css_of(warning_surface)),
    ]
}

/// `createVividThemeColors`: a whole palette out of a background and an accent.
pub fn vivid(appearance: Appearance, background: &str, accent: &str) -> Colors {
    let canvas_rgb = color::rgb_or(background, canvas_fallback(appearance));
    let accent_rgb = color::rgb_or(accent, ACCENT_FALLBACK);
    let canvas = color::to_oklch(canvas_rgb);
    let accent = color::to_oklch(accent_rgb);
    let dark = color::is_dark(canvas_rgb);
    let h = if accent.c < 0.02 { canvas.h } else { accent.h };
    let tint = (accent.c * 0.22).clamp(0.008, 0.045);
    let pick = |in_dark: f64, in_light: f64| if dark { in_dark } else { in_light };
    let step = pick(1., -1.);
    let at = |delta: f64, c: f64| Oklch {
        l: (canvas.l + step * delta).clamp(0.05, 0.98),
        c,
        h,
    };
    let share = |most: f64, of: f64| most.min(accent.c * of);
    let base = Oklch {
        l: pick(0.95, 0.2),
        c: share(0.035, 0.25),
        h,
    };
    let text = color::to_rgb(color::readable_shade(base, canvas_rgb, 7., dark));
    let action = Oklch {
        l: (accent.l + pick(0.06, -0.02)).clamp(0.35, 0.85),
        c: (accent.c * 0.9).max(0.06),
        h: (h + 50.) % 360.,
    };
    let action_rgb = color::to_rgb(action);
    let action_hover = Oklch {
        l: action.l + pick(0.06, -0.06),
        ..action
    };
    let sidebar = at(0.045, tint * 1.4);
    let raised = at(0.05, tint);
    let secondary = at(pick(0.1, 0.06), share(0.09, 0.5));
    let muted = at(pick(0.06, 0.04), share(0.06, 0.35));
    let highlight = at(pick(0.13, 0.08), share(0.11, 0.55));
    let message = at(pick(0.16, 0.1), share(0.13, 0.6));
    let update = at(pick(0.14, 0.09), share(0.12, 0.55));
    let found = color::to_rgb(at(0.22, 0.12_f64.min(accent.c)));
    let found_active = color::to_rgb(at(0.4, 0.18_f64.min(accent.c)));

    let shade = color::css_in_gamut;
    let flat = color::css_of;
    let text_on = |on: Oklch| shade(color::readable_shade(base, color::to_rgb(on), 4.6, dark));
    let soft_on = |on: Oklch| flat(color::soft_text(color::to_rgb(on), text, 4.6));
    let text_muted = flat(color::muted_text(canvas_rgb, text));
    let sidebar_muted = flat(color::muted_text(color::to_rgb(sidebar), text));

    let mut colors = default_colors(appearance);
    let mut set = |role: &str, value: String| {
        colors.insert(role.to_owned(), value);
    };
    for (role, value) in status_colors(canvas_rgb) {
        set(role, value);
    }
    for role in ["canvas", "chrome", "toolbar", "terminalBackground"] {
        set(role, flat(canvas_rgb));
    }
    for role in [
        "toolbarForeground",
        "toolbarControlForeground",
        "text",
        "codeForeground",
        "terminalForeground",
    ] {
        set(role, flat(text));
    }
    for role in ["textMuted", "secondaryLabel", "iconMuted"] {
        set(role, text_muted.clone());
    }
    for role in ["focus", "accent", "update", "terminalCursor"] {
        set(role, flat(accent_rgb));
    }
    let toolbar_border = at(pick(0.14, 0.1), share(0.08, 0.4));
    set("toolbarBorder", shade(toolbar_border));
    set("toolbarControl", shade(at(pick(0.09, 0.05), tint * 1.3)));
    let control_hover = at(pick(0.14, 0.09), tint * 1.6);
    set("toolbarControlHover", shade(control_hover));
    set("surface", shade(at(0.015, tint)));
    set("surfaceRaised", shade(raised));
    set("surfaceOverlay", shade(at(0.075, tint)));
    set("border", shade(at(pick(0.16, 0.12), share(0.07, 0.35))));
    set("input", shade(at(pick(0.21, 0.16), share(0.08, 0.4))));
    set("accentForeground", flat(color::foreground_on(accent_rgb)));
    set("secondary", shade(secondary));
    set("secondaryForeground", text_on(secondary));
    set("muted", shade(muted));
    set("mutedForeground", soft_on(muted));
    set("placeholder", soft_on(raised));
    set("updateForeground", text_on(update));
    set("updateSurface", shade(update));
    set("accentSurface", shade(highlight));
    set("accentSurfaceForeground", text_on(highlight));
    set("messageSurface", shade(message));
    set("messageForeground", text_on(message));
    set("messageAction", flat(action_rgb));
    set(
        "messageActionForeground",
        flat(color::foreground_on(action_rgb)),
    );
    set("messageActionHover", shade(action_hover));
    set("codeBackground", shade(at(0.035, tint * 0.8)));
    set("searchMatchBackground", flat(found));
    set("searchMatchForeground", flat(color::foreground_on(found)));
    set("searchMatchActiveBackground", flat(found_active));
    set(
        "searchMatchActiveForeground",
        flat(color::foreground_on(found_active)),
    );
    set("sidebar", shade(sidebar));
    set("sidebarForeground", text_on(sidebar));
    set("sidebarMutedForeground", sidebar_muted);
    let sidebar_control = at(pick(0.1, 0.07), tint * 1.5);
    set("sidebarControlSurface", shade(sidebar_control));
    let row = |in_dark, in_light, most, of| shade(at(pick(in_dark, in_light), share(most, of)));
    set("sidebarRowHover", row(0.08, 0.06, 0.08, 0.45));
    set("sidebarRowActive", row(0.12, 0.09, 0.1, 0.55));
    set("sidebarRowSelected", row(0.14, 0.1, 0.11, 0.6));
    set("sidebarBorder", row(0.17, 0.12, 0.08, 0.4));
    set("terminalSelection", row(0.18, 0.12, 0.12, 0.55));
    set("terminalScrollbar", shade(at(pick(0.22, 0.16), tint)));
    let scrollbar_hover = at(pick(0.3, 0.22), tint);
    set("terminalScrollbarHover", shade(scrollbar_hover));
    colors
}

const ACCENT_FALLBACK: Rgb = [168., 67., 112.];

fn canvas_fallback(appearance: Appearance) -> Rgb {
    match appearance {
        Appearance::Dark => [24., 15., 27.],
        Appearance::Light => [250., 245., 250.],
    }
}

/// `updateThemeColorFamily`: sets one role and the roles that follow it.
pub fn set_family(appearance: Appearance, colors: &Colors, role: &str, value: &str) -> Colors {
    let mut next = colors.clone();
    let mut set = |role: &str, value: String| {
        next.insert(role.to_owned(), value);
    };
    let Some(parsed) = color::parse(value) else {
        set(role, value.to_owned());
        return next;
    };
    let chosen = color::css(parsed.color, parsed.alpha);
    let stored = |role: &str| colors.get(role).map(String::as_str).unwrap_or_default();
    let canvas = color::rgb_or(stored("canvas"), canvas_fallback(appearance));
    let accent = color::rgb_or(stored("accent"), ACCENT_FALLBACK);
    let selected = color::to_rgb(parsed.color);
    let selected_on = |on: Rgb| color::mix(on, selected, parsed.alpha);
    let flat_selected = selected_on(canvas);
    let dark = color::is_dark(canvas);
    let flat = color::css_of;
    let text_on = |on: Rgb| flat(color::foreground_on(on));
    let tone_on = |on: Rgb| {
        color::css_in_gamut(color::readable_shade(
            parsed.color,
            on,
            4.6,
            color::is_dark(on),
        ))
    };
    set(role, chosen.clone());
    match role {
        "canvas" => {
            for role in ["chrome", "toolbar"] {
                set(role, chosen.clone());
            }
        }
        "text" => {
            for role in ["toolbarForeground", "toolbarControlForeground"] {
                set(role, chosen.clone());
            }
        }
        "mutedForeground" => {
            for role in [
                "textMuted",
                "placeholder",
                "secondaryLabel",
                "iconMuted",
                "sidebarMutedForeground",
            ] {
                set(role, chosen.clone());
            }
        }
        "border" => {
            for role in ["toolbarBorder", "sidebarBorder"] {
                set(role, chosen.clone());
            }
        }
        "secondary" => {
            set("secondaryForeground", text_on(flat_selected));
            set("muted", chosen.clone());
            set("toolbarControl", chosen);
        }
        "accentSurface" => {
            set("accentSurfaceForeground", text_on(flat_selected));
            set("toolbarControlHover", chosen);
        }
        "accent" => {
            let update = color::mix(canvas, flat_selected, if dark { 0.32 } else { 0.16 });
            set("accentForeground", text_on(flat_selected));
            set("updateForeground", tone_on(update));
            set("updateSurface", flat(update));
            for role in ["focus", "update", "terminalCursor"] {
                set(role, chosen.clone());
            }
        }
        "messageAction" => {
            let text = color::foreground_on(flat_selected);
            let toward = if color::is_light_foreground(text) {
                color::BLACK
            } else {
                color::WHITE
            };
            let hover = color::to_oklch(color::mix(selected, toward, 0.12));
            set("messageActionForeground", flat(text));
            set("messageActionHover", color::css(hover, parsed.alpha));
        }
        "messageSurface" => set("messageForeground", text_on(flat_selected)),
        "searchMatchBackground" => {
            set(role, flat(flat_selected));
            set("searchMatchForeground", text_on(flat_selected));
        }
        "searchMatchActiveBackground" => {
            set(role, flat(flat_selected));
            set("searchMatchActiveForeground", text_on(flat_selected));
        }
        "codeBackground" => set("codeForeground", text_on(flat_selected)),
        "sidebar" => set("sidebarForeground", text_on(flat_selected)),
        "sidebarRowSelected" => {
            let sidebar = color::rgb_or(stored("sidebar"), canvas);
            let row = selected_on(sidebar);
            set("sidebarRowHover", flat(color::mix(sidebar, row, 0.5)));
            set("sidebarRowActive", flat(color::mix(sidebar, row, 0.8)));
        }
        "terminalBackground" => {
            let text = color::foreground_on(flat_selected);
            let dark = color::is_dark(flat_selected);
            let blend = |over: Rgb, in_dark: f64, in_light: f64| {
                flat(color::mix(
                    flat_selected,
                    over,
                    if dark { in_dark } else { in_light },
                ))
            };
            set("terminalForeground", flat(text));
            set("terminalSelection", blend(accent, 0.35, 0.18));
            set("terminalScrollbar", blend(text, 0.42, 0.22));
            set("terminalScrollbarHover", blend(text, 0.55, 0.32));
        }
        "error" | "warning" => {
            let surface = color::mix(canvas, flat_selected, if dark { 0.16 } else { 0.08 });
            set(&format!("{role}Foreground"), tone_on(surface));
            set(&format!("{role}Surface"), flat(surface));
        }
        _ => {}
    }
    next
}
