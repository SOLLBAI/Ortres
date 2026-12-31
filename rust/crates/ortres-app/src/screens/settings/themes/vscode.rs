//! Theme files from people: Ortres files, and VS Code themes turned into a palette the way
//! `vscodeThemeImport.ts` does it.

use serde_json::{Map, Value, json};

use super::color::{self, Rgb};
use super::definition::{
    Colors, Definition, appearance_name, id_from_name, is_reserved, parse_file, standard_colors,
    vivid,
};
use super::strings as copy;
use crate::theme::Appearance;

/// VS Code writes its themes with comments and trailing commas.
fn plain_json(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut in_text = false;
    while let Some(c) = chars.next() {
        if in_text {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next());
            } else if c == '"' {
                in_text = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_text = true;
                out.push(c);
            }
            ('/', Some('/')) => while chars.next_if(|next| *next != '\n').is_some() {},
            ('/', Some('*')) => {
                let mut last = ' ';
                chars.next();
                for next in chars.by_ref() {
                    if last == '*' && next == '/' {
                        break;
                    }
                    last = next;
                }
            }
            ('}' | ']', _) => {
                let end = out.trim_end().len();
                if out[..end].ends_with(',') {
                    out.truncate(end - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// `parseThemeImport`
pub fn parse_import(source: &str) -> Result<Definition, String> {
    let value: Value =
        serde_json::from_str(&plain_json(source)).map_err(|_| copy::NOT_JSON.to_owned())?;
    if is_vscode(&value) {
        parse_vscode(&value)
    } else {
        parse_file(&value)
    }
}

fn is_vscode(value: &Value) -> bool {
    let colors = value["colors"].as_object();
    value["version"] != 1
        && (value["tokenColors"].is_array()
            || colors.is_some_and(|colors| colors.keys().any(|key| key.contains('.'))))
}

/// `humanizeThemeName`: a file name as a title.
pub fn humanize(raw: &str) -> String {
    let raw = raw.trim();
    if raw.contains(char::is_whitespace) || !raw.contains(['-', '_', '.']) {
        return raw.to_owned();
    }
    let words = raw.split(['-', '_', '.']).filter(|word| !word.is_empty());
    let words: Vec<String> = words
        .map(|word| {
            let mut letters = word.chars();
            let first = letters.next().into_iter().flat_map(char::to_uppercase);
            first.chain(letters).collect()
        })
        .collect();
    words.join(" ")
}

pub fn first_chars(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

/// A file's name without its folder and ending.
pub fn file_stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

struct Workbench<'a> {
    colors: Option<&'a Map<String, Value>>,
}

impl Workbench<'_> {
    fn get(&self, key: &str) -> Option<(Rgb, f64)> {
        let value = self.colors?.get(key)?.as_str()?.trim();
        let value = if value.starts_with('#') || value.contains('(') {
            value.to_owned()
        } else {
            format!("#{value}")
        };
        let color = color::parse(&value)?;
        Some((color::to_rgb(color.color), color.alpha))
    }

    /// The first colour given, painted over `base`: our roles are opaque.
    fn over(&self, base: Rgb, keys: &[&str]) -> Option<Rgb> {
        let (color, alpha) = keys.iter().find_map(|key| self.get(key))?;
        Some(color::mix(base, color, alpha).map(f64::round))
    }

    fn readable(&self, surface: Rgb, fallback: Rgb, keys: &[&str]) -> Rgb {
        let reads = |color: &Rgb| color::contrast(*color, surface) >= 4.5;
        let backup = if color::is_dark(surface) {
            color::WHITE
        } else {
            color::BLACK
        };
        self.over(surface, keys)
            .filter(reads)
            .or_else(|| Some(fallback).filter(reads))
            .unwrap_or(backup)
    }
}

fn apart(first: Rgb, second: Rgb) -> bool {
    color::contrast(first, second) >= 1.1
}

/// `parseVsCodeThemeFile`
pub fn parse_vscode(value: &Value) -> Result<Definition, String> {
    let file = Workbench {
        colors: value["colors"].as_object(),
    };
    let canvas = ["editor.background", "editorPane.background"]
        .iter()
        .find_map(|key| file.get(key))
        .ok_or(copy::NO_EDITOR_BACKGROUND)?
        .0
        .map(f64::round);
    let kind = value["type"].as_str().unwrap_or_default().to_lowercase();
    let appearance = match kind.as_str() {
        "light" | "hc-light" => Appearance::Light,
        "dark" | "hc-black" => Appearance::Dark,
        _ if color::is_dark(canvas) => Appearance::Dark,
        _ => Appearance::Light,
    };
    let standard = standard_colors(appearance);
    let of = |colors: &Colors, role: &str| {
        color::rgb_or(
            colors.get(role).map(String::as_str).unwrap_or_default(),
            color::BLACK,
        )
    };
    let raised = file.over(canvas, &["editorWidget.background", "dropdown.background"]);
    let usable =
        |color: &Rgb| apart(*color, canvas) && raised.is_none_or(|raised| apart(*color, raised));
    let standard_accent = of(&standard, "accent");
    let accent = [
        "focusBorder",
        "button.background",
        "textLink.foreground",
        "activityBarBadge.background",
        "progressBar.background",
        "badge.background",
    ]
    .iter()
    .filter_map(|key| file.over(canvas, &[*key]).map(|flat| (*key, flat)))
    .find(|(_, flat)| usable(flat));
    // The muted accent is mixed from the colour as written, before its own transparency.
    let (accent, written) = match accent {
        Some((key, flat)) => (flat, file.get(key).map_or(flat, |(color, _)| color)),
        None => {
            let color = [standard_accent, color::WHITE, color::BLACK]
                .into_iter()
                .find(usable)
                .unwrap_or(standard_accent);
            (color, color)
        }
    };
    let muted_accent = color::mix(canvas, written, 0.2);
    let derived = vivid(appearance, &color::hex(canvas), &color::hex(muted_accent));
    let base = |role: &str| of(&derived, role);
    let over = |keys: &[&str], role: &str| file.over(canvas, keys).unwrap_or_else(|| base(role));

    let sidebar = over(&["sideBar.background", "activityBar.background"], "sidebar");
    let terminal = over(
        &["terminal.background", "panel.background"],
        "terminalBackground",
    );
    let raised = raised.unwrap_or_else(|| base("surfaceRaised"));
    let action = file
        .over(canvas, &["button.background"])
        .filter(|button| apart(*button, canvas) && apart(*button, raised))
        .unwrap_or(accent);
    let gray = [128., 128., 128.];
    let input_fits = |color: &Rgb| apart(*color, canvas) && apart(*color, action);
    let input = ["input.background", "input.border"]
        .iter()
        .filter_map(|key| file.over(canvas, &[*key]))
        .chain([
            base("input"),
            base("surfaceRaised"),
            of(&standard, "input"),
            color::BLACK,
            color::WHITE,
            gray,
        ])
        .find(input_fits)
        .unwrap_or(gray);
    let found = over(
        &["editor.findMatchHighlightBackground"],
        "searchMatchBackground",
    );
    let found_active = over(
        &["editor.findMatchBackground"],
        "searchMatchActiveBackground",
    );
    // A dim status colour is lightened along its hue; one hidden in the canvas has none to keep.
    let status = |keys: &[&str], role: &str| {
        let specified = file.over(canvas, keys).filter(|it| apart(*it, canvas));
        let color = specified.map_or_else(
            || derived.get(role).cloned().unwrap_or_default(),
            color::hex,
        );
        color::readable_on(&color, &color::hex(canvas), 4.5)
    };

    let mut colors = derived.clone();
    colors.insert(
        "error".to_owned(),
        status(&["editorError.foreground", "errorForeground"], "error"),
    );
    colors.insert(
        "warning".to_owned(),
        status(&["editorWarning.foreground"], "warning"),
    );
    let mut set = |role: &str, color: Rgb| {
        colors.insert(role.to_owned(), color::hex(color));
    };
    let on = |surface: Rgb, role: &str, keys: &[&str]| file.readable(surface, base(role), keys);
    set("canvas", canvas);
    set(
        "text",
        on(canvas, "text", &["editor.foreground", "foreground"]),
    );
    set(
        "textMuted",
        on(
            canvas,
            "textMuted",
            &["descriptionForeground", "disabledForeground"],
        ),
    );
    set("surface", over(&["editorWidget.background"], "surface"));
    set("surfaceRaised", raised);
    set(
        "surfaceOverlay",
        over(
            &[
                "menu.background",
                "quickInput.background",
                "dropdown.background",
            ],
            "surfaceOverlay",
        ),
    );
    set(
        "border",
        over(
            &["panel.border", "editorGroup.border", "contrastBorder"],
            "border",
        ),
    );
    set("input", input);
    set(
        "placeholder",
        on(raised, "placeholder", &["input.placeholderForeground"]),
    );
    set(
        "accentSurface",
        over(
            &["list.activeSelectionBackground", "list.hoverBackground"],
            "accentSurface",
        ),
    );
    set(
        "codeBackground",
        over(&["textCodeBlock.background"], "codeBackground"),
    );
    set("searchMatchBackground", found);
    set(
        "searchMatchForeground",
        on(
            found,
            "searchMatchForeground",
            &[
                "editor.findMatchHighlightForeground",
                "editor.foreground",
                "foreground",
            ],
        ),
    );
    set("searchMatchActiveBackground", found_active);
    set(
        "searchMatchActiveForeground",
        on(
            found_active,
            "searchMatchActiveForeground",
            &[
                "editor.findMatchForeground",
                "editor.foreground",
                "foreground",
            ],
        ),
    );
    set("sidebar", sidebar);
    set(
        "sidebarForeground",
        on(sidebar, "sidebarForeground", &["sideBar.foreground"]),
    );
    for (role, keys) in [
        ("sidebarBorder", ["sideBar.border", ""]),
        ("sidebarRowHover", ["list.hoverBackground", ""]),
        (
            "sidebarRowActive",
            ["list.inactiveSelectionBackground", "list.hoverBackground"],
        ),
        ("sidebarRowSelected", ["list.activeSelectionBackground", ""]),
    ] {
        set(
            role,
            file.over(sidebar, &keys).unwrap_or_else(|| base(role)),
        );
    }
    set("terminalBackground", terminal);
    set(
        "terminalForeground",
        on(terminal, "terminalForeground", &["terminal.foreground"]),
    );
    for (role, keys) in [
        (
            "terminalCursor",
            ["terminalCursor.foreground", "editorCursor.foreground"],
        ),
        (
            "terminalSelection",
            ["terminal.selectionBackground", "editor.selectionBackground"],
        ),
        ("terminalScrollbar", ["scrollbarSlider.background", ""]),
    ] {
        set(
            role,
            file.over(terminal, &keys).unwrap_or_else(|| base(role)),
        );
    }
    set("accent", accent);
    set("focus", accent);
    set("messageAction", action);
    set(
        "messageActionForeground",
        on(action, "messageActionForeground", &["button.foreground"]),
    );
    set(
        "accentForeground",
        on(accent, "accentForeground", &["button.foreground"]),
    );

    let name = ["displayName", "name"]
        .iter()
        .filter_map(|key| value[*key].as_str())
        .map(humanize)
        .find(|name| !name.is_empty())
        .map_or(copy::VSCODE_THEME.to_owned(), |name| first_chars(&name, 48));
    let mut file = json!({
        "version": 1,
        "name": name,
        "appearance": appearance_name(appearance),
        "colors": colors,
    });
    let id = id_from_name(&name);
    if is_reserved(&id) {
        file["id"] = json!(format!("{id}-vscode"));
    }
    parse_file(&file)
}

/// `resolveThemeLabelCollisions`: files with one name inside are told apart by their file names,
/// then by a number.
pub fn tell_apart(entries: Vec<(Definition, String)>) -> Vec<Definition> {
    let ids: Vec<String> = entries.iter().map(|(theme, _)| theme.id.clone()).collect();
    let named: Vec<Definition> = entries
        .into_iter()
        .map(|(theme, file)| {
            if ids.iter().filter(|id| **id == theme.id).count() < 2 {
                return theme;
            }
            let name = first_chars(&humanize(file_stem(&file)), 48);
            if name.to_lowercase() == theme.label.to_lowercase() {
                return theme;
            }
            theme.renamed(&name).unwrap_or(theme)
        })
        .collect();
    let given: Vec<String> = named.iter().map(|theme| theme.id.clone()).collect();
    let mut seen: Vec<String> = Vec::new();
    named
        .into_iter()
        .map(|theme| {
            let theme = if seen.contains(&theme.id) {
                (2..100)
                    .filter_map(|number| {
                        let name = format!("{} {number}", first_chars(&theme.label, 45).trim_end());
                        theme.renamed(&name).ok()
                    })
                    .find(|copy| !given.contains(&copy.id) && !seen.contains(&copy.id))
                    .unwrap_or(theme)
            } else {
                theme
            };
            seen.push(theme.id.clone());
            theme
        })
        .collect()
}

/// The label without "light" and "dark".
fn shared_label(label: &str) -> String {
    let words = label.split_whitespace();
    let words = words.filter(|word| !matches!(word.to_lowercase().as_str(), "light" | "dark"));
    words.collect::<Vec<_>>().join(" ")
}

/// `pairVsCodeThemes`: "Night Light" and "Night Dark" become one theme.
pub fn pair(themes: Vec<Definition>) -> Vec<Definition> {
    let key = |theme: &Definition| {
        let key = shared_label(&theme.label);
        let pairs = theme.other.is_none()
            && key != theme.label
            && key.contains(|c: char| c.is_ascii_alphanumeric());
        pairs.then_some(key)
    };
    let keys: Vec<Option<String>> = themes.iter().map(key).collect();
    let mut result: Vec<Definition> = Vec::new();
    for (at, theme) in themes.iter().enumerate() {
        let group: Vec<&Definition> = themes
            .iter()
            .zip(&keys)
            .filter(|(_, key)| key.is_some() && **key == keys[at])
            .map(|(theme, _)| theme)
            .collect();
        let pair = match group.as_slice() {
            [first, second] if first.appearance != second.appearance => Some((*first, *second)),
            _ => None,
        };
        let css_agrees = |(first, second): &(&Definition, &Definition)| {
            first.css.is_none() || second.css.is_none() || first.css == second.css
        };
        let joined = pair.filter(css_agrees).and_then(|(first, second)| {
            let (light, dark) = if first.appearance == Appearance::Light {
                (first, second)
            } else {
                (second, first)
            };
            let name = first_chars(keys[at].as_deref()?, 48);
            let mut joined = light.renamed(&name).ok()?;
            joined.other = Some(dark.colors.clone());
            joined.css = light.css.clone().or_else(|| dark.css.clone());
            Some(joined)
        });
        match joined {
            Some(joined) if result.iter().any(|theme| theme.id == joined.id) => {}
            Some(joined) => result.push(joined),
            None => result.push(theme.clone()),
        }
    }
    result
}
