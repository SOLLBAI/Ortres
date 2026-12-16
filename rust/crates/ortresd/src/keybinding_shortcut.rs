#![allow(dead_code)]

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    pub key: String,
    pub meta_key: bool,
    pub ctrl_key: bool,
    pub shift_key: bool,
    pub alt_key: bool,
    pub mod_key: bool,
}

fn is_js_whitespace(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

fn normalize_key_token(token: &str) -> &str {
    match token {
        "space" => " ",
        "esc" => "escape",
        other => other,
    }
}

/// `parseKeybindingShortcut`; `None` where Node returns `null`.
pub fn parse_shortcut(value: &str) -> Option<Shortcut> {
    let mut tokens: Vec<String> = value
        .to_lowercase()
        .split('+')
        .map(|token| token.trim_matches(is_js_whitespace).to_owned())
        .collect();

    let mut trailing_empty_count = 0;
    while tokens.last().is_some_and(|token| token.is_empty()) {
        trailing_empty_count += 1;
        tokens.pop();
    }
    if trailing_empty_count == 2 {
        tokens.push("+".to_owned());
    } else if trailing_empty_count != 0 {
        return None;
    }
    if tokens.iter().any(|token| token.is_empty()) {
        return None;
    }
    if tokens.is_empty() {
        return None;
    }

    let mut key: Option<String> = None;
    let mut meta_key = false;
    let mut ctrl_key = false;
    let mut shift_key = false;
    let mut alt_key = false;
    let mut mod_key = false;

    for token in &tokens {
        match token.as_str() {
            "cmd" | "meta" => meta_key = true,
            "ctrl" | "control" => ctrl_key = true,
            "shift" => shift_key = true,
            "alt" | "option" => alt_key = true,
            "mod" => mod_key = true,
            _ => {
                if key.is_some() {
                    return None;
                }
                key = Some(normalize_key_token(token).to_owned());
            }
        }
    }

    Some(Shortcut {
        key: key?,
        meta_key,
        ctrl_key,
        shift_key,
        alt_key,
        mod_key,
    })
}

impl Shortcut {
    /// `{"key":…,"metaKey":…,"ctrlKey":…,"shiftKey":…,"altKey":…,"modKey":…}` in this key order.
    pub fn to_json(&self) -> Value {
        let mut json = Map::new();
        json.insert("key".to_owned(), Value::String(self.key.clone()));
        json.insert("metaKey".to_owned(), Value::Bool(self.meta_key));
        json.insert("ctrlKey".to_owned(), Value::Bool(self.ctrl_key));
        json.insert("shiftKey".to_owned(), Value::Bool(self.shift_key));
        json.insert("altKey".to_owned(), Value::Bool(self.alt_key));
        json.insert("modKey".to_owned(), Value::Bool(self.mod_key));
        Value::Object(json)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    fn parsed(value: &str) -> String {
        serde_json::to_string(&parse_shortcut(value).unwrap().to_json()).unwrap()
    }

    #[test]
    fn parses_modifier_combinations_and_normalised_keys() {
        assert_eq!(
            parsed("mod+shift+k"),
            r#"{"key":"k","metaKey":false,"ctrlKey":false,"shiftKey":true,"altKey":false,"modKey":true}"#
        );
        assert_eq!(
            parsed("Ctrl+Space"),
            r#"{"key":" ","metaKey":false,"ctrlKey":true,"shiftKey":false,"altKey":false,"modKey":false}"#
        );
        assert_eq!(
            parsed("cmd++"),
            r#"{"key":"+","metaKey":true,"ctrlKey":false,"shiftKey":false,"altKey":false,"modKey":false}"#
        );
        assert_eq!(
            parsed("+"),
            r#"{"key":"+","metaKey":false,"ctrlKey":false,"shiftKey":false,"altKey":false,"modKey":false}"#
        );
        assert_eq!(
            parsed("  Mod + Esc "),
            r#"{"key":"escape","metaKey":false,"ctrlKey":false,"shiftKey":false,"altKey":false,"modKey":true}"#
        );
        assert_eq!(
            parsed("option+k"),
            r#"{"key":"k","metaKey":false,"ctrlKey":false,"shiftKey":false,"altKey":true,"modKey":false}"#
        );
        assert_eq!(
            parsed("control+meta+alt+f6"),
            r#"{"key":"f6","metaKey":true,"ctrlKey":true,"shiftKey":false,"altKey":true,"modKey":false}"#
        );
    }

    #[test]
    fn rejects_malformed_shortcuts() {
        for value in ["a+", "mod+++", "mod++ +", "shift", "mod+a+b", "mod++k", ""] {
            assert_eq!(parse_shortcut(value), None, "{value:?}");
        }
    }

    #[test]
    fn trims_javascript_whitespace_but_not_u0085() {
        let bom = parsed("\u{feff}mod+k");
        let nbsp = parsed("\u{a0}mod+k");
        let expected = r#"{"key":"k","metaKey":false,"ctrlKey":false,"shiftKey":false,"altKey":false,"modKey":true}"#;
        assert_eq!(bom, expected);
        assert_eq!(nbsp, expected);

        let parsed_u0085 = parse_shortcut("mod+k\u{85}").unwrap();
        assert_eq!(
            parsed_u0085,
            Shortcut {
                key: "k\u{85}".to_owned(),
                meta_key: false,
                ctrl_key: false,
                shift_key: false,
                alt_key: false,
                mod_key: true,
            }
        );
    }
}
