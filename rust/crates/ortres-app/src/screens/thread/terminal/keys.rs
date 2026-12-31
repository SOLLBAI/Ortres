//! The bytes a key sends to a shell, as xterm does. Text that a keyboard or an input method
//! types comes another way, through the input handler.

use gpui_kit::Keystroke;

/// `None` for a key that types text, and for one that means nothing to a terminal.
pub fn bytes(key: &Keystroke, application_cursor: bool) -> Option<String> {
    let modifiers = &key.modifiers;
    // The system's own keys.
    if modifiers.platform {
        return None;
    }
    let (shift, alt, control) = (modifiers.shift, modifiers.alt, modifiers.control);
    let held = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(control);
    let cursor = |letter: char| {
        if held > 1 {
            format!("\x1b[1;{held}{letter}")
        } else if application_cursor {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[{letter}")
        }
    };
    let numbered = |number: u8| {
        if held > 1 {
            format!("\x1b[{number};{held}~")
        } else {
            format!("\x1b[{number}~")
        }
    };
    let function = |letter: char| {
        if held > 1 {
            format!("\x1b[1;{held}{letter}")
        } else {
            format!("\x1bO{letter}")
        }
    };
    let escaped = |text: &str| {
        if alt {
            format!("\x1b{text}")
        } else {
            text.to_owned()
        }
    };
    Some(match key.key.as_str() {
        "enter" => escaped("\r"),
        "tab" if shift => "\x1b[Z".to_owned(),
        "tab" => escaped("\t"),
        "escape" => escaped("\x1b"),
        "backspace" if control => escaped("\x08"),
        "backspace" => escaped("\x7f"),
        "up" => cursor('A'),
        "down" => cursor('B'),
        "right" => cursor('C'),
        "left" => cursor('D'),
        "home" => cursor('H'),
        "end" => cursor('F'),
        "insert" => numbered(2),
        "delete" => numbered(3),
        "pageup" => numbered(5),
        "pagedown" => numbered(6),
        "f1" => function('P'),
        "f2" => function('Q'),
        "f3" => function('R'),
        "f4" => function('S'),
        "f5" => numbered(15),
        "f6" => numbered(17),
        "f7" => numbered(18),
        "f8" => numbered(19),
        "f9" => numbered(20),
        "f10" => numbered(21),
        "f11" => numbered(23),
        "f12" => numbered(24),
        "space" if control => escaped("\0"),
        // AltGr is Control and Alt together on Windows, and types text.
        _ if control && alt && key.key_char.is_some() => return None,
        name => {
            let mut letters = name.chars();
            let (Some(letter), None) = (letters.next(), letters.next()) else {
                return None;
            };
            if control {
                let code = match letter {
                    'a'..='z' => u32::from(letter) - u32::from('a') + 1,
                    '@' | '2' => 0,
                    '[' => 27,
                    '\\' => 28,
                    ']' => 29,
                    '^' | '6' => 30,
                    '_' | '-' | '/' => 31,
                    _ => return None,
                };
                escaped(&char::from_u32(code)?.to_string())
            } else if alt && letter.is_ascii() {
                let letter = if shift {
                    letter.to_ascii_uppercase()
                } else {
                    letter
                };
                format!("\x1b{letter}")
            } else {
                return None;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn sent(keys: &'static str, application_cursor: bool) -> Option<String> {
        let key = Keystroke::parse(keys).unwrap();
        bytes(&key, application_cursor)
    }

    #[test]
    fn sends_what_xterm_sends() {
        assert_eq!(sent("enter", false).as_deref(), Some("\r"));
        assert_eq!(sent("ctrl-c", false).as_deref(), Some("\x03"));
        assert_eq!(sent("up", false).as_deref(), Some("\x1b[A"));
        assert_eq!(sent("up", true).as_deref(), Some("\x1bOA"));
        assert_eq!(sent("ctrl-left", false).as_deref(), Some("\x1b[1;5D"));
        assert_eq!(sent("shift-tab", false).as_deref(), Some("\x1b[Z"));
        assert_eq!(sent("alt-b", false).as_deref(), Some("\x1bb"));
        assert_eq!(sent("a", false), None);
    }
}
