//! The words of `ThemeSettings.tsx`, `ThemeEditorPanel.tsx`, `ThemeImportDialog.tsx` and the
//! errors of `themePalette.ts`.

pub const COLOR_SCHEME: &str = "Color scheme";
pub const THEMES: &str = "Themes";
pub const CREATE_THEME: &str = "Create theme";
pub const ADD_THEME: &str = "Add theme";
pub const ORTRES: &str = "Ortres";
pub const CUSTOM: &str = "Custom";
pub const SYSTEM: &str = "System";
pub const LIGHT: &str = "Light";
pub const DARK: &str = "Dark";
pub const OLED: &str = "OLED";
pub const FOLLOW_SYSTEM: &str = "Follow the system appearance";
pub const USE_CUSTOM: &str = "Use the custom color scheme";
pub const EDIT: &str = "Edit";
pub const EDIT_CUSTOM: &str = "Edit the custom color scheme";
pub const SET_AS_DEFAULT: &str = "Set as default";
pub const DUPLICATE_THEME: &str = "Duplicate theme";
pub const EDIT_THEME: &str = "Edit theme";
pub const EXPORT_THEME: &str = "Export theme file";
pub const REMOVE_THEME: &str = "Remove theme";
pub const REMOVE_THEMES: &str = "Remove themes";
pub const REMOVE_SELECTED: &str = "Remove selected";
pub const REMOVE_ONE_DESCRIPTION: &str =
    "You can bring it back anytime by importing its JSON file.";
pub const REMOVE_MANY_DESCRIPTION: &str = "Select the variants you want to remove. You can restore them by importing the extension again.";
pub const LIGHT_ONLY: &str = "Use for light mode only";
pub const DARK_ONLY: &str = "Use for dark mode only";
pub const BOTH_MODES: &str = "Use for both light and dark";
pub const SAVE_FAILED: &str = "Couldn’t save theme selection";
pub const REMOVE_FAILED: &str = "Couldn’t remove theme";
pub const EXPORT_FAILED: &str = "Couldn’t export theme";
pub const NOW_LIGHT: &str = "It’s now your light theme.";
pub const NOW_DARK: &str = "It’s now your dark theme.";
pub const NOW_ACTIVE: &str = "It’s now active.";

pub const COLORS_OBJECTS: &str = "Theme colors must be objects.";
pub const NO_ROLES: &str = "Add at least one color role to the theme file.";
pub const NOT_AN_OBJECT: &str = "Theme files must contain a JSON object.";
pub const WRONG_VERSION: &str = "This theme file uses an unsupported version. Expected 1.";
pub const NEEDS_NAME: &str = "Theme files need a name (48 characters or fewer).";
pub const NEEDS_APPEARANCE: &str = "Theme files need an appearance of \"light\" or \"dark\".";
pub const NEEDS_COLORS: &str = "Theme files need a colors object.";
pub const BAD_ID: &str = "Theme ids may only contain lowercase letters, numbers, and hyphens.";
pub const BAD_COLLECTION: &str = "Theme collections need a valid id and label.";
pub const BAD_CSS: &str = "Theme CSS must be text of 100000 characters or fewer.";
pub const VARIANTS_OBJECT: &str = "Theme variants must be an object.";
pub const VARIANT_NAMES: &str = "Theme variants may only be named \"light\" or \"dark\".";
pub const NOT_JSON: &str = "That theme file is not valid JSON.";
pub const VSCODE_THEME: &str = "VS Code theme";
pub const NO_EDITOR_BACKGROUND: &str = "That VS Code theme has no \"editor.background\" color, so there is nothing to build a palette from.";

pub fn unknown_role(role: &str) -> String {
    format!("\"{role}\" is not a supported theme color role.")
}
pub fn bad_color(role: &str) -> String {
    format!("The color for \"{role}\" must be a literal CSS color such as oklch(0.62 0.2 280).")
}
pub fn bad_seed(name: &str) -> String {
    format!("The theme's \"{name}\" must be a literal CSS color.")
}
pub fn reserved(id: &str) -> String {
    format!("The theme id \"{id}\" is reserved.")
}
pub fn repeated_variant(appearance: &str) -> String {
    format!("Theme variants must not repeat the base appearance \"{appearance}\".")
}
pub fn already_installed(label: &str) -> String {
    format!("A theme named \"{label}\" is already installed.")
}
pub fn too_many_copies(label: &str) -> String {
    format!("Too many copies of \"{label}\".")
}

pub const ADD_A_THEME: &str = "Add a theme";
pub const THEME_FILE: &str = "Theme file";
pub const DROP_FILES: &str = "Drop Ortres or VS Code .json files";
pub const CHOOSE_FILES: &str = "Choose files";
pub const READING: &str = "Reading…";
pub const THEME_JSON: &str = "Theme JSON";
pub const JSON_EXAMPLE: &str = "{\n  \"version\": 1,\n  \"name\": \"Aurora\",\n  \"appearance\": \"light\",\n  \"colors\": { ... }\n}";
pub const READ_FAILED: &str = "Could not read that file. Paste the JSON below instead.";
pub const ALREADY_INSTALLED: &str = "Already installed";
pub const UPDATE_EXISTING: &str = "Update existing";
pub const KEEP_BOTH: &str = "Keep both";
pub const BACK: &str = "Back";
pub const CANCEL: &str = "Cancel";
pub const NOT_SELECTED: &str = "Theme added, but it could not be selected. Try again.";

pub fn too_large(size: &str, limit: &str) -> String {
    format!(
        "That file is {size}. Theme files are only a few KB, so this one was not read (limit {limit})."
    )
}

pub const FOUNDATION: &str = "Foundation";
pub const BRAND: &str = "Brand & content";
pub const SEARCH: &str = "Search";
pub const CONTEXT: &str = "Context";
pub const STATUS: &str = "Status";
pub const THEME_NAME: &str = "Theme name";
pub const NAME_EXAMPLE: &str = "e.g. Aurora";
pub const APPEARANCE: &str = "Appearance";
pub const COLORS: &str = "Colors";
pub const TWO_COLORS: &str = "Two colors, rest derived";
pub const FILTER_COLORS: &str = "Filter colors";
pub const ADVANCED: &str = "Advanced";
pub const USE_ADVANCED: &str = "Use advanced theme colors";
pub const NO_MATCHES: &str = "No matches.";
pub const BACKGROUND: &str = "Background";
pub const ACCENT: &str = "Accent";
pub const SELECT_COLOR: &str = "Select a color below";
pub const EXPAND: &str = "Expand the theme editor";
pub const MINIMIZE: &str = "Minimize the theme editor";
pub const CLOSE: &str = "Close the theme editor";
pub const SAVE_CHANGES: &str = "Save changes";
pub const ADD_LIGHT_PALETTE: &str = "Add light palette";
pub const ADD_DARK_PALETTE: &str = "Add dark palette";
pub const NAME_FIRST: &str = "Name your theme first.";
pub const CUSTOM_CSS: &str = "Custom CSS";
pub const CUSTOM_CSS_DESCRIPTION: &str = "Saved with this theme and included when you export it. Web and desktop only. Rules that load remote files are ignored.";

pub fn no_palette(label: &str, mode: &str) -> String {
    format!("“{label}” has no {mode} palette. Create a theme with the same name to add one.")
}
pub fn has_palette(label: &str, mode: &str) -> String {
    format!("“{label}” already has a {mode} palette.")
}
pub fn pick_another_name(label: &str, mode: &str) -> String {
    format!("“{label}” already has a {mode} palette. Pick another name.")
}
pub fn both_palettes(label: &str) -> String {
    format!("“{label}” already has light and dark palettes. Pick another name.")
}
pub fn different_css(label: &str) -> String {
    format!("“{label}” has different custom CSS. Use the same CSS or pick another name.")
}
pub fn merge_into(label: &str) -> String {
    format!("Merge into “{label}”")
}

pub const USE_LIGHT: &str = "Use Light appearance";
pub const USE_DARK: &str = "Use Dark appearance";
pub const USE_OLED: &str = "Use OLED appearance";
pub const RESET_CUSTOM: &str = "Reset the custom color scheme to a default look";
pub const FIRST_VARIANTS: &str = "Use the first variants for light and dark";

pub fn use_theme(label: &str) -> String {
    format!("Use {label} theme")
}
pub fn use_mode(label: &str, mode: &str) -> String {
    format!("Use {label} {mode} mode")
}
pub fn use_for(label: &str, mode: &str) -> String {
    format!("Use {label} for {mode} mode")
}
pub fn remove_one(label: &str) -> String {
    format!("Remove “{label}”?")
}
pub fn remove_many(label: &str) -> String {
    format!("Remove themes from “{label}”?")
}
pub fn added(labels: &[&str]) -> String {
    match labels {
        [label] => format!("{label} added"),
        labels => format!("{} themes added", labels.len()),
    }
}
pub fn updated(labels: &[&str]) -> String {
    match labels {
        [label] => format!("{label} updated"),
        labels => format!("{} themes updated", labels.len()),
    }
}
pub fn hex_value(label: &str) -> String {
    format!("{label} hex value")
}

pub const THEME_APPEARANCE: &str = "Theme appearance";
