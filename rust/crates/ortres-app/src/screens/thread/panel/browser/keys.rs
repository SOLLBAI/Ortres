//! A key press as the server's browser takes it: the DOM's `key`, `code` and `keyCode`.

/// The DOM names of a key that GPUI calls `name` and that typed `typed`.
pub struct DomKey {
    pub key: String,
    pub code: String,
    pub key_code: Option<u32>,
}

impl DomKey {
    pub fn read(name: &str, typed: Option<&str>) -> Self {
        let (key, code, key_code) = named(name)
            .map(|(key, code, key_code)| (key.to_owned(), code.to_owned(), Some(key_code)))
            .unwrap_or_else(|| printed(name, typed));
        Self {
            key,
            code,
            key_code,
        }
    }

    /// The text the press types; `None` with Ctrl or Meta, and for keys that type nothing.
    pub fn text(&self, shortcut: bool) -> Option<&str> {
        if shortcut {
            None
        } else if self.key == "Enter" {
            Some("\r")
        } else {
            (self.key.chars().count() == 1).then_some(self.key.as_str())
        }
    }
}

fn named(name: &str) -> Option<(&'static str, &'static str, u32)> {
    Some(match name {
        "enter" => ("Enter", "Enter", 13),
        "escape" => ("Escape", "Escape", 27),
        "backspace" => ("Backspace", "Backspace", 8),
        "tab" => ("Tab", "Tab", 9),
        "space" => (" ", "Space", 32),
        "delete" => ("Delete", "Delete", 46),
        "insert" => ("Insert", "Insert", 45),
        "home" => ("Home", "Home", 36),
        "end" => ("End", "End", 35),
        "pageup" => ("PageUp", "PageUp", 33),
        "pagedown" => ("PageDown", "PageDown", 34),
        "left" => ("ArrowLeft", "ArrowLeft", 37),
        "up" => ("ArrowUp", "ArrowUp", 38),
        "right" => ("ArrowRight", "ArrowRight", 39),
        "down" => ("ArrowDown", "ArrowDown", 40),
        "f1" => ("F1", "F1", 112),
        "f2" => ("F2", "F2", 113),
        "f3" => ("F3", "F3", 114),
        "f4" => ("F4", "F4", 115),
        "f5" => ("F5", "F5", 116),
        "f6" => ("F6", "F6", 117),
        "f7" => ("F7", "F7", 118),
        "f8" => ("F8", "F8", 119),
        "f9" => ("F9", "F9", 120),
        "f10" => ("F10", "F10", 121),
        "f11" => ("F11", "F11", 122),
        "f12" => ("F12", "F12", 123),
        _ => return None,
    })
}

/// A key that prints: letters, digits and punctuation of the US layout.
fn printed(name: &str, typed: Option<&str>) -> (String, String, Option<u32>) {
    let key = typed.filter(|text| !text.is_empty()).unwrap_or(name);
    let mut chars = name.chars();
    let (Some(first), None) = (chars.next(), chars.next()) else {
        return (key.to_owned(), String::new(), None);
    };
    let (code, key_code) = match first {
        'a'..='z' => {
            let upper = first.to_ascii_uppercase();
            (format!("Key{upper}"), Some(u32::from(upper)))
        }
        '0'..='9' => (format!("Digit{first}"), Some(u32::from(first))),
        _ => {
            let (code, key_code) = match first {
                '-' => ("Minus", 189),
                '=' => ("Equal", 187),
                '[' => ("BracketLeft", 219),
                ']' => ("BracketRight", 221),
                '\\' => ("Backslash", 220),
                ';' => ("Semicolon", 186),
                '\'' => ("Quote", 222),
                '`' => ("Backquote", 192),
                ',' => ("Comma", 188),
                '.' => ("Period", 190),
                '/' => ("Slash", 191),
                _ => ("", 0),
            };
            (code.to_owned(), (key_code != 0).then_some(key_code))
        }
    };
    (key.to_owned(), code, key_code)
}
