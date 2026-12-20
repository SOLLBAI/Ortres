#![allow(dead_code, clippy::unwrap_used, clippy::collapsible_if)]

//! Ported from `packages/shared/src/keybindingMatching.ts`.

use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutEventLike {
    pub key: String,
    pub code: Option<String>,
    pub shift_key: bool,
    pub alt_key: bool,
    pub meta_key: bool,
    pub ctrl_key: bool,
    pub repeat: Option<bool>,
    pub event_type: Option<String>,
    pub alt_graph: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutModifierStateLike {
    pub meta_key: bool,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeybindingShortcut {
    pub key: String,
    pub meta_key: bool,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
    pub mod_key: bool,
}

pub fn event_code_shortcut_keys() -> &'static HashMap<&'static str, &'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::new();
        m.insert("Backquote", "`");
        m.insert("Backslash", "\\");
        m.insert("BracketLeft", "[");
        m.insert("BracketRight", "]");
        m.insert("Comma", ",");
        m.insert("Digit0", "0");
        m.insert("Digit1", "1");
        m.insert("Digit2", "2");
        m.insert("Digit3", "3");
        m.insert("Digit4", "4");
        m.insert("Digit5", "5");
        m.insert("Digit6", "6");
        m.insert("Digit7", "7");
        m.insert("Digit8", "8");
        m.insert("Digit9", "9");
        m.insert("Equal", "=");
        m.insert("Minus", "-");
        m.insert("Period", ".");
        m.insert("Quote", "'");
        m.insert("Semicolon", ";");
        m.insert("Slash", "/");
        m
    })
}

pub const EVENT_CODE_SHORTCUT_KEYS: &[(&str, &str)] = &[
    ("Backquote", "`"),
    ("Backslash", "\\"),
    ("BracketLeft", "["),
    ("BracketRight", "]"),
    ("Comma", ","),
    ("Digit0", "0"),
    ("Digit1", "1"),
    ("Digit2", "2"),
    ("Digit3", "3"),
    ("Digit4", "4"),
    ("Digit5", "5"),
    ("Digit6", "6"),
    ("Digit7", "7"),
    ("Digit8", "8"),
    ("Digit9", "9"),
    ("Equal", "="),
    ("Minus", "-"),
    ("Period", "."),
    ("Quote", "'"),
    ("Semicolon", ";"),
    ("Slash", "/"),
];

fn us_mac_option_glyph_letters_map() -> &'static HashMap<&'static str, &'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = HashMap::new();
        m.insert("å", "a");
        m.insert("∫", "b");
        m.insert("ç", "c");
        m.insert("∂", "d");
        m.insert("ƒ", "f");
        m.insert("©", "g");
        m.insert("˙", "h");
        m.insert("∆", "j");
        m.insert("˚", "k");
        m.insert("¬", "l");
        m.insert("µ", "m");
        m.insert("ø", "o");
        m.insert("π", "p");
        m.insert("œ", "q");
        m.insert("®", "r");
        m.insert("ß", "s");
        m.insert("†", "t");
        m.insert("√", "v");
        m.insert("∑", "w");
        m.insert("≈", "x");
        m.insert("¥", "y");
        m.insert("Ω", "z");
        m
    })
}

pub const US_MAC_OPTION_GLYPH_LETTERS: &[(&str, &str)] = &[
    ("å", "a"),
    ("∫", "b"),
    ("ç", "c"),
    ("∂", "d"),
    ("ƒ", "f"),
    ("©", "g"),
    ("˙", "h"),
    ("∆", "j"),
    ("˚", "k"),
    ("¬", "l"),
    ("µ", "m"),
    ("ø", "o"),
    ("π", "p"),
    ("œ", "q"),
    ("®", "r"),
    ("ß", "s"),
    ("†", "t"),
    ("√", "v"),
    ("∑", "w"),
    ("≈", "x"),
    ("¥", "y"),
    ("Ω", "z"),
];

pub fn is_mac_platform(platform: &str) -> bool {
    let re = Regex::new(r"mac|iphone|ipad|ipod").unwrap();
    re.is_match(&platform.to_lowercase())
}

pub fn normalize_event_key(key: &str) -> String {
    let normalized = key.to_lowercase();
    if normalized == "esc" {
        return "escape".to_string();
    }
    normalized
}

pub type ShortcutKeyboardLayoutMap = HashMap<String, String>;

fn is_single_lowercase_letter(s: &str) -> bool {
    s.len() == 1 && s.chars().all(|c| c.is_ascii_lowercase())
}

fn is_single_alphanumeric(s: &str) -> bool {
    s.len() == 1
        && s.chars()
            .next()
            .map(|c| c.is_ascii_alphanumeric())
            .unwrap_or(false)
}

pub fn shortcut_key_from_event(
    event: &ShortcutEventLike,
    keyboard_layout_map: Option<&ShortcutKeyboardLayoutMap>,
) -> String {
    let layout_key = normalize_event_key(&event.key);
    if is_single_lowercase_letter(&layout_key) {
        return layout_key;
    }
    if let Some(code) = &event.code {
        if let Some(map) = keyboard_layout_map {
            if let Some(mapped) = map.get(code) {
                let mapped_lower = mapped.to_lowercase();
                if is_single_lowercase_letter(&mapped_lower) {
                    return mapped_lower;
                }
            }
        }
    }
    if event.alt_key {
        if let Some(us_letter) = us_mac_option_glyph_letters_map().get(event.key.as_str()) {
            let expected_code = format!("Key{}", us_letter.to_uppercase());
            if let Some(code) = &event.code {
                if code == &expected_code {
                    return us_letter.to_string();
                }
            }
        }
    }
    let is_zoom_plus = layout_key == "+" && !event.shift_key && !event.alt_key;
    if is_zoom_plus {
        if let Some(code) = &event.code {
            if !code.starts_with("Digit") {
                return layout_key;
            }
        } else {
            return layout_key;
        }
    }
    if let Some(code) = &event.code {
        if let Some(physical) = event_code_shortcut_keys().get(code.as_str()) {
            return physical.to_string();
        }
    }
    layout_key
}

pub fn resolve_event_keys(
    event: &ShortcutEventLike,
    keyboard_layout_map: Option<&ShortcutKeyboardLayoutMap>,
) -> HashSet<String> {
    let layout_key = normalize_event_key(&event.key);
    let mut keys = HashSet::new();
    keys.insert(layout_key.clone());

    let letter_code = event.code.as_ref().and_then(|code| {
        if code.starts_with("Key") && code.len() == 4 {
            let ch = code.chars().nth(3)?;
            if ch.is_ascii_uppercase() {
                Some(ch.to_string())
            } else {
                None
            }
        } else {
            None
        }
    });

    let shortcut_key = shortcut_key_from_event(event, keyboard_layout_map);

    if let Some(lc) = letter_code {
        if !is_single_lowercase_letter(&shortcut_key) {
            keys.insert(lc.to_lowercase());
        }
    }

    keys.insert(shortcut_key.clone());
    keys.insert(shortcut_key_from_event(event, None));

    keys
}

pub fn matches_keybinding_shortcut_modifiers(
    event: &ShortcutModifierStateLike,
    shortcut: &KeybindingShortcut,
    platform: &str,
) -> bool {
    let use_meta_for_mod = is_mac_platform(platform);
    let expected_meta = shortcut.meta_key || (shortcut.mod_key && use_meta_for_mod);
    let expected_ctrl = shortcut.ctrl_key || (shortcut.mod_key && !use_meta_for_mod);
    event.meta_key == expected_meta
        && event.ctrl_key == expected_ctrl
        && event.shift_key == shortcut.shift_key
        && event.alt_key == shortcut.alt_key
}

pub fn matches_keybinding_shortcut(
    event: &ShortcutEventLike,
    shortcut: &KeybindingShortcut,
    platform: &str,
    keyboard_layout_map: Option<&ShortcutKeyboardLayoutMap>,
) -> bool {
    if !is_mac_platform(platform) && event.alt_graph && !is_single_alphanumeric(&event.key) {
        return false;
    }
    let modifier_state = ShortcutModifierStateLike {
        meta_key: event.meta_key,
        ctrl_key: event.ctrl_key,
        shift_key: event.shift_key,
        alt_key: event.alt_key,
    };
    if !matches_keybinding_shortcut_modifiers(&modifier_state, shortcut, platform) {
        return false;
    }
    let map = if is_mac_platform(platform) && event.alt_key {
        keyboard_layout_map
    } else {
        None
    };
    resolve_event_keys(event, map).contains(&shortcut.key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn event_with(
        key: &str,
        code: Option<&str>,
        shift: bool,
        alt: bool,
        meta: bool,
        ctrl: bool,
        alt_graph: bool,
    ) -> ShortcutEventLike {
        ShortcutEventLike {
            key: key.to_string(),
            code: code.map(|s| s.to_string()),
            shift_key: shift,
            alt_key: alt,
            meta_key: meta,
            ctrl_key: ctrl,
            repeat: None,
            event_type: None,
            alt_graph,
        }
    }

    fn shortcut(key: &str) -> KeybindingShortcut {
        KeybindingShortcut {
            key: key.to_string(),
            meta_key: false,
            ctrl_key: false,
            shift_key: false,
            alt_key: false,
            mod_key: false,
        }
    }

    #[test]
    fn is_mac_platform_matches() {
        assert_eq!(is_mac_platform("MacIntel"), true);
        assert_eq!(is_mac_platform("iPad"), true);
        assert_eq!(is_mac_platform("darwin"), false);
        assert_eq!(is_mac_platform("Linux x86_64"), false);
    }

    #[test]
    fn shortcut_key_fallback_to_physical_code_when_unidentified() {
        let ev = event_with(
            "Unidentified",
            Some("Comma"),
            false,
            false,
            false,
            false,
            false,
        );
        assert_eq!(shortcut_key_from_event(&ev, None), ",");
    }

    #[test]
    fn keeps_unshifted_plus_as_zoom_key_unless_digit_row() {
        let ev1 = event_with("+", Some("Equal"), false, false, false, false, false);
        assert_eq!(shortcut_key_from_event(&ev1, None), "+");
        let ev2 = event_with("+", Some("Digit1"), false, false, false, false, false);
        assert_eq!(shortcut_key_from_event(&ev2, None), "1");
        let ev3 = event_with("+", Some("Equal"), true, false, false, false, false);
        assert_eq!(shortcut_key_from_event(&ev3, None), "=");
    }

    #[test]
    fn adds_physical_letter_when_layout_types_punctuation() {
        let ev = event_with(",", Some("KeyW"), false, false, false, false, false);
        let keys = resolve_event_keys(&ev, None);
        assert_eq!(keys.contains(","), true);
        assert_eq!(keys.contains("w"), true);
    }

    #[test]
    fn maps_mod_key_to_meta_on_mac_and_ctrl_elsewhere() {
        let mod_s = KeybindingShortcut {
            key: "s".to_string(),
            meta_key: false,
            ctrl_key: false,
            shift_key: false,
            alt_key: false,
            mod_key: true,
        };

        let meta_true = ShortcutModifierStateLike {
            meta_key: true,
            ctrl_key: false,
            shift_key: false,
            alt_key: false,
        };
        let ctrl_true = ShortcutModifierStateLike {
            meta_key: false,
            ctrl_key: true,
            shift_key: false,
            alt_key: false,
        };

        assert_eq!(
            matches_keybinding_shortcut_modifiers(&meta_true, &mod_s, "MacIntel"),
            true
        );
        assert_eq!(
            matches_keybinding_shortcut_modifiers(&ctrl_true, &mod_s, "MacIntel"),
            false
        );
        assert_eq!(
            matches_keybinding_shortcut_modifiers(&ctrl_true, &mod_s, "Win32"),
            true
        );
        assert_eq!(
            matches_keybinding_shortcut_modifiers(&meta_true, &mod_s, "Win32"),
            false
        );
    }

    #[test]
    fn rejects_extra_modifier() {
        let ctrl_shift_s = KeybindingShortcut {
            key: "s".to_string(),
            meta_key: false,
            ctrl_key: true,
            shift_key: true,
            alt_key: false,
            mod_key: false,
        };
        let with_alt = ShortcutModifierStateLike {
            meta_key: false,
            ctrl_key: true,
            shift_key: true,
            alt_key: true,
        };
        assert_eq!(
            matches_keybinding_shortcut_modifiers(&with_alt, &ctrl_shift_s, "Win32"),
            false
        );
    }

    #[test]
    fn treats_alt_graph_as_typing_off_macos() {
        let ctrl_alt_euro = KeybindingShortcut {
            key: "€".to_string(),
            meta_key: false,
            ctrl_key: true,
            shift_key: false,
            alt_key: true,
            mod_key: false,
        };
        let typed = event_with("€", None, false, true, false, true, false);
        let alt_graph = event_with("€", None, false, true, false, true, true);

        assert_eq!(
            matches_keybinding_shortcut(&typed, &ctrl_alt_euro, "Win32", None),
            true
        );
        assert_eq!(
            matches_keybinding_shortcut(&alt_graph, &ctrl_alt_euro, "Win32", None),
            false
        );
        assert_eq!(
            matches_keybinding_shortcut(&alt_graph, &ctrl_alt_euro, "MacIntel", None),
            true
        );
    }

    #[test]
    fn constants_preserved() {
        assert_eq!(EVENT_CODE_SHORTCUT_KEYS.len(), 21);
        assert!(event_code_shortcut_keys().contains_key("Comma"));
        assert_eq!(US_MAC_OPTION_GLYPH_LETTERS.len(), 22);
        assert!(us_mac_option_glyph_letters_map().contains_key("π"));
    }

    #[test]
    fn normalize_event_key_esc() {
        assert_eq!(normalize_event_key("esc"), "escape");
        assert_eq!(normalize_event_key("Escape"), "escape");
        assert_eq!(normalize_event_key("A"), "a");
    }
}
