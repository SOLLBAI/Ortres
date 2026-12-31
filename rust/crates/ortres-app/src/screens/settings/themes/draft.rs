//! The rules of the theme editor, without its window: `ThemeEditorPanel.tsx`.

use super::color;
use super::definition::{
    Colors, Definition, appearance_name, id_from_name, is_label, is_reserved, opposite, set_family,
    standard_colors, vivid,
};
use super::library::Library;
use super::strings as copy;
use crate::theme::Appearance;

/// One row of the advanced editor. The first role is the one shown; the others follow it.
pub struct Family {
    pub label: &'static str,
    pub role: &'static str,
    /// Further words the filter finds it by.
    roles: &'static [&'static str],
}

const fn family(label: &'static str, role: &'static str, roles: &'static [&'static str]) -> Family {
    Family { label, role, roles }
}

pub const GROUPS: &[(&str, &[Family])] = &[
    (
        copy::FOUNDATION,
        &[
            family(copy::BACKGROUND, "canvas", &["chrome", "toolbar"]),
            family("Surface", "surface", &[]),
            family("Raised surface", "surfaceRaised", &[]),
            family("Overlay", "surfaceOverlay", &[]),
            family(
                "Text",
                "text",
                &["toolbarForeground", "toolbarControlForeground"],
            ),
            family(
                "Muted text",
                "mutedForeground",
                &[
                    "textMuted",
                    "placeholder",
                    "secondaryLabel",
                    "iconMuted",
                    "sidebarMutedForeground",
                ],
            ),
            family("Border", "border", &["toolbarBorder", "sidebarBorder"]),
            family("Input", "input", &[]),
        ],
    ),
    (
        copy::BRAND,
        &[
            family(
                "Subtle surface",
                "secondary",
                &["secondaryForeground", "muted", "toolbarControl"],
            ),
            family(
                "Highlight surface",
                "accentSurface",
                &["accentSurfaceForeground", "toolbarControlHover"],
            ),
            family(
                copy::ACCENT,
                "accent",
                &[
                    "accentForeground",
                    "focus",
                    "update",
                    "updateForeground",
                    "updateSurface",
                    "terminalCursor",
                ],
            ),
            family(
                "Action",
                "messageAction",
                &["messageActionForeground", "messageActionHover"],
            ),
            family("Message surface", "messageSurface", &["messageForeground"]),
            family("Code surface", "codeBackground", &["codeForeground"]),
        ],
    ),
    (
        copy::SEARCH,
        &[
            family(
                "Search matches",
                "searchMatchBackground",
                &["searchMatchForeground"],
            ),
            family(
                "Current match",
                "searchMatchActiveBackground",
                &["searchMatchActiveForeground"],
            ),
        ],
    ),
    (
        copy::CONTEXT,
        &[
            family("Sidebar background", "sidebar", &["sidebarForeground"]),
            family("Sidebar controls", "sidebarControlSurface", &[]),
            family(
                "Sidebar selection",
                "sidebarRowSelected",
                &["sidebarRowHover", "sidebarRowActive"],
            ),
            family(
                "Terminal background",
                "terminalBackground",
                &[
                    "terminalForeground",
                    "terminalSelection",
                    "terminalScrollbar",
                    "terminalScrollbarHover",
                ],
            ),
        ],
    ),
    (
        copy::STATUS,
        &[
            family("Error", "error", &["errorForeground", "errorSurface"]),
            family(
                "Warning",
                "warning",
                &["warningForeground", "warningSurface"],
            ),
        ],
    ),
];

/// `getThemeRoleLabel`
fn role_label(role: &str) -> String {
    let named = match role {
        "canvas" => "Background",
        "toolbar" => "Toolbar background",
        "toolbarForeground" => "Toolbar text",
        "toolbarControlForeground" => "Toolbar control text",
        "accent" => "Accent color",
        "errorForeground" => "Error text",
        "errorSurface" => "Error background",
        "warningForeground" => "Warning text",
        "warningSurface" => "Warning background",
        "updateForeground" => "Update text",
        "updateSurface" => "Update background",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_owned();
    }
    let mut label = String::new();
    for c in role.chars() {
        if c.is_ascii_uppercase() {
            label.push(' ');
        }
        label.push(c);
    }
    label
}

impl Family {
    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        let labels = [self.role].into_iter().chain(self.roles.iter().copied());
        let words = labels.map(role_label).collect::<Vec<_>>().join(" ");
        format!("{} {words}", self.label)
            .to_lowercase()
            .contains(&query)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    pub colors: Colors,
    /// Changed through the two guided colours.
    guided: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub editing: Option<Definition>,
    pub name: String,
    pub appearance: Appearance,
    pub advanced: bool,
    pub css: String,
    light: Palette,
    dark: Palette,
    /// Leaving the advanced colours works the palette out again from the two guided ones.
    regenerate: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub theme: Definition,
    /// The edited theme, when its palettes moved into another one.
    pub retired: Option<String>,
    /// The theme is new or has one more palette, so it is chosen.
    pub choose: bool,
}

impl Draft {
    pub fn new(
        editing: Option<Definition>,
        seed: Option<Definition>,
        name: &str,
        appearance: Appearance,
    ) -> Self {
        let palette = |colors| Palette {
            colors,
            guided: false,
        };
        let source = editing.as_ref().or(seed.as_ref());
        let of = |appearance| {
            source
                .and_then(|theme| theme.colors_for(appearance))
                .cloned()
                .unwrap_or_else(|| standard_colors(appearance))
        };
        // Hand-tuned colours open in the advanced editor, which keeps them.
        let tuned = source.is_some_and(|theme| !theme.managed);
        Self {
            name: editing
                .as_ref()
                .map_or(name, |theme| &theme.label)
                .to_owned(),
            appearance: source
                .filter(|theme| theme.colors_for(appearance).is_none())
                .map_or(appearance, |theme| theme.appearance),
            advanced: tuned,
            regenerate: tuned,
            css: source.and_then(|it| it.css.clone()).unwrap_or_default(),
            light: palette(of(Appearance::Light)),
            dark: palette(of(Appearance::Dark)),
            editing,
        }
    }

    fn palette(&self, appearance: Appearance) -> &Palette {
        match appearance {
            Appearance::Light => &self.light,
            Appearance::Dark => &self.dark,
        }
    }

    fn palette_mut(&mut self, appearance: Appearance) -> &mut Palette {
        match appearance {
            Appearance::Light => &mut self.light,
            Appearance::Dark => &mut self.dark,
        }
    }

    pub fn colors(&self) -> &Colors {
        &self.palette(self.appearance).colors
    }

    pub fn color(&self, role: &str) -> &str {
        self.colors().get(role).map_or("", String::as_str)
    }

    /// The installed theme this draft would become a part of, because it has the same name.
    pub fn merge_target<'a>(&self, library: &'a Library) -> Option<&'a Definition> {
        let name = self.name.trim().to_lowercase();
        if name.is_empty() {
            return None;
        }
        let id = id_from_name(&self.name);
        let own = self.editing.as_ref().map(|theme| &theme.id);
        library.custom.iter().find(|theme| {
            Some(&theme.id) != own && (theme.id == id || theme.label.trim().to_lowercase() == name)
        })
    }

    /// Why `appearance` cannot be edited now.
    pub fn lock_reason(&self, appearance: Appearance, library: &Library) -> Option<String> {
        let mode = appearance_name(appearance);
        if let Some(theme) = &self.editing {
            return theme
                .colors_for(appearance)
                .is_none()
                .then(|| copy::no_palette(&theme.label, mode));
        }
        let target = self.merge_target(library)?;
        target
            .colors_for(appearance)
            .is_some()
            .then(|| copy::has_palette(&target.label, mode))
    }

    /// After a new name: a palette the other theme already has gives way to the one it lacks.
    pub fn follow_merge(&mut self, library: &Library) {
        let single = self.merge_target(library).and_then(Definition::single);
        if self.editing.is_none() && single == Some(self.appearance) {
            self.appearance = opposite(self.appearance);
        }
    }

    fn guided(&self, appearance: Appearance) -> Colors {
        let colors = &self.palette(appearance).colors;
        let defaults = standard_colors(appearance);
        let seed = |role: &str| {
            colors
                .get(role)
                .filter(|value| color::parse(value).is_some())
                .or_else(|| defaults.get(role))
                .cloned()
                .unwrap_or_default()
        };
        vivid(appearance, &seed("canvas"), &seed("accent"))
    }

    pub fn set_color(&mut self, role: &str, value: &str) {
        let appearance = self.appearance;
        if self.advanced {
            let colors = set_family(appearance, self.colors(), role, value);
            self.palette_mut(appearance).colors = colors;
            self.regenerate = true;
            return;
        }
        self.palette_mut(appearance)
            .colors
            .insert(role.to_owned(), value.to_owned());
        let colors = self.guided(appearance);
        *self.palette_mut(appearance) = Palette {
            colors,
            guided: true,
        };
    }

    pub fn set_advanced(&mut self, advanced: bool) {
        self.advanced = advanced;
        if advanced || !self.regenerate {
            return;
        }
        let both = self.editing.as_ref().is_some_and(|it| it.other.is_some());
        let modes = if both {
            vec![Appearance::Light, Appearance::Dark]
        } else {
            vec![self.appearance]
        };
        for appearance in modes {
            let colors = self.guided(appearance);
            *self.palette_mut(appearance) = Palette {
                colors,
                guided: true,
            };
        }
        self.regenerate = false;
    }

    fn final_colors(&self, appearance: Appearance) -> Colors {
        let palette = self.palette(appearance);
        if !self.advanced && palette.guided {
            self.guided(appearance)
        } else {
            palette.colors.clone()
        }
    }

    pub fn save(&self, library: &Library) -> Result<Saved, String> {
        if self.name.trim().is_empty() {
            return Err(copy::NAME_FIRST.to_owned());
        }
        let own_css = (!self.css.trim().is_empty()).then(|| self.css.clone());
        let target = self.merge_target(library);
        if let Some(target) = target {
            let differs = target.css.is_some() && own_css.is_some() && target.css != own_css;
            if differs {
                return Err(copy::different_css(&target.label));
            }
            let mut theme = target.clone();
            theme.managed = target.managed && !self.advanced;
            theme.css = own_css.or_else(|| target.css.clone());
            let (modes, retired) = match &self.editing {
                Some(editing) => (editing.modes(), Some(editing.id.clone())),
                None => (vec![self.appearance], None),
            };
            if self.editing.is_none() && target.colors_for(self.appearance).is_some() {
                return Err(copy::both_palettes(&target.label));
            }
            for mode in modes {
                if target.colors_for(mode).is_some() {
                    return Err(copy::pick_another_name(
                        &target.label,
                        appearance_name(mode),
                    ));
                }
                theme.other = Some(self.final_colors(mode));
            }
            return Ok(Saved {
                theme,
                retired,
                choose: true,
            });
        }
        if !is_label(&self.name) {
            return Err(copy::NEEDS_NAME.to_owned());
        }
        let theme = match &self.editing {
            Some(editing) => Definition {
                label: self.name.trim().to_owned(),
                colors: self.final_colors(editing.appearance),
                other: editing
                    .other
                    .is_some()
                    .then(|| self.final_colors(opposite(editing.appearance))),
                managed: !self.advanced,
                css: own_css,
                ..editing.clone()
            },
            None => {
                let id = id_from_name(&self.name);
                if is_reserved(&id) {
                    return Err(copy::reserved(&id));
                }
                Definition {
                    id,
                    label: self.name.trim().to_owned(),
                    appearance: self.appearance,
                    colors: self.final_colors(self.appearance),
                    other: None,
                    collection: None,
                    managed: !self.advanced,
                    css: own_css,
                    artwork: false,
                }
            }
        };
        Ok(Saved {
            theme,
            retired: None,
            choose: self.editing.is_none(),
        })
    }
}
