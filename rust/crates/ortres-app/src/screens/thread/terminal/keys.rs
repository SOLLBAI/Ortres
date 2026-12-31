//! The bytes a key sends to a shell, as xterm does. Text that a keyboard or an input method
//! types comes another way, through the input handler.

use gpui_kit::Keystroke;
use vt100::MouseProtocolEncoding;

/// The keys that move and delete in other text fields of the system, as shells know them.
fn editing(key: &Keystroke, is_mac: bool) -> Option<&'static str> {
    let held = &key.modifiers;
    if held.shift || held.control {
        return None;
    }
    match (key.key.as_str(), held.alt, held.platform) {
        ("left", true, false) => Some("\x1bb"),
        ("right", true, false) => Some("\x1bf"),
        ("left", false, true) if is_mac => Some("\x01"),
        ("right", false, true) if is_mac => Some("\x05"),
        ("backspace", false, true) if is_mac => Some("\x15"),
        // Clears the terminal.
        ("k", false, true) if is_mac => Some("\x0c"),
        _ => None,
    }
}

/// `None` for a key that types text, and for one that means nothing to a terminal.
pub fn bytes(key: &Keystroke, application_cursor: bool, is_mac: bool) -> Option<String> {
    if let Some(data) = editing(key, is_mac) {
        return Some(data.to_owned());
    }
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
        // AltGr is Control and Alt together on Windows, and types text. So does Option on a Mac.
        _ if alt && (control || is_mac) && key.key_char.is_some() => return None,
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

/// A mouse event for the program that asked for them, as xterm reports it. `button` is the
/// button's number with the held keys and the movement added. `None` where the old encodings
/// cannot say the cell in text.
pub fn mouse(
    button: u8,
    (row, col): (u16, u16),
    released: bool,
    encoding: MouseProtocolEncoding,
) -> Option<String> {
    let (row, col) = (u32::from(row) + 1, u32::from(col) + 1);
    if encoding == MouseProtocolEncoding::Sgr {
        let end = if released { 'm' } else { 'M' };
        return Some(format!("\x1b[<{button};{col};{row}{end}"));
    }
    // These cannot name the button that was let go.
    let button = if released { button & !3 | 3 } else { button };
    let most = if encoding == MouseProtocolEncoding::Utf8 {
        2047
    } else {
        127
    };
    let mut report = "\x1b[M".to_owned();
    for value in [u32::from(button), col, row] {
        let value = value + 32;
        report.push(char::from_u32(value).filter(|_| value <= most)?);
    }
    Some(report)
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn sent(keys: &'static str, application_cursor: bool) -> Option<String> {
        let key = Keystroke::parse(keys).unwrap();
        bytes(&key, application_cursor, false)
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

    #[test]
    fn names_the_cell_of_the_mouse() {
        let report = |released, encoding| mouse(0, (1, 2), released, encoding);
        let sgr = MouseProtocolEncoding::Sgr;
        assert_eq!(report(false, sgr).as_deref(), Some("\x1b[<0;3;2M"));
        assert_eq!(report(true, sgr).as_deref(), Some("\x1b[<0;3;2m"));
        let old = MouseProtocolEncoding::Default;
        assert_eq!(report(false, old).as_deref(), Some("\x1b[M #\""));
        assert_eq!(report(true, old).as_deref(), Some("\x1b[M##\""));
        assert_eq!(mouse(0, (0, 200), false, old), None);
    }

    #[test]
    fn a_mac_edits_the_line_as_in_other_text_fields() {
        let sent = |keys: &'static str, typed: Option<&str>, is_mac| {
            let mut key = Keystroke::parse(keys).unwrap();
            key.key_char = typed.map(str::to_owned);
            bytes(&key, false, is_mac)
        };
        for (keys, mac, elsewhere) in [
            ("alt-left", Some("\x1bb"), Some("\x1bb")),
            ("alt-right", Some("\x1bf"), Some("\x1bf")),
            ("cmd-left", Some("\x01"), None),
            ("cmd-right", Some("\x05"), None),
            ("cmd-backspace", Some("\x15"), None),
            ("cmd-k", Some("\x0c"), None),
            ("cmd-shift-k", None, None),
        ] {
            assert_eq!(sent(keys, None, true).as_deref(), mac, "{keys}");
            assert_eq!(sent(keys, None, false).as_deref(), elsewhere, "{keys}");
        }
        assert_eq!(sent("alt-l", Some("@"), true), None);
        assert_eq!(sent("alt-l", Some("l"), false).as_deref(), Some("\x1bl"));
    }
}
