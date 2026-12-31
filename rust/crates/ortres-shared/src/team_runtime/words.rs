//! The lines the app itself writes in a team's chat. They are saved the way gt's `msg()` encodes
//! them, the shown English followed by its source and values, so every client can translate them.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::js_json;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let at = |index: usize| u32::from(chunk.get(index).copied().unwrap_or_default());
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for place in 0..4 {
            if place > chunk.len() {
                out.push('=');
            } else {
                let index = (bits >> (18 - 6 * place) & 63) as usize;
                out.push(char::from(ALPHABET[index]));
            }
        }
    }
    out
}

fn decode(text: &str) -> Option<Vec<u8>> {
    if text.is_empty() || !text.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut held) = (0u32, 0);
    for byte in text.trim_end_matches('=').bytes() {
        let value = ALPHABET.iter().position(|letter| *letter == byte)?;
        bits = bits << 6 | u32::try_from(value).ok()?;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held & 255) as u8);
        }
    }
    Some(out)
}

/// `hashSource` of gt: the key of a source text in the translation files.
fn hash(source: &str) -> String {
    let data = format!(
        r#"{{"dataFormat":"ICU","source":{}}}"#,
        js_json::stringify(&json!(source)).unwrap_or_default()
    );
    Sha256::digest(data.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `msg(source, values)`
pub fn msg(source: &str, values: &[(&str, Value)]) -> String {
    let mut shown = String::new();
    let mut rest = source;
    while let Some((before, after)) = rest.split_once('{') {
        shown.push_str(before);
        let (name, after) = after.split_once('}').unwrap_or((after, ""));
        match values.iter().find(|(key, _)| *key == name) {
            Some((_, Value::String(value))) => shown.push_str(value),
            Some((_, value)) => shown.push_str(&value.to_string()),
            None => {}
        }
        rest = after;
    }
    shown.push_str(rest);
    let mut options: Map<String, Value> = values
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect();
    options.insert("$_source".into(), json!(source));
    options.insert("$_hash".into(), json!(hash(source)));
    let options = encode(Value::Object(options).to_string().as_bytes());
    format!("{shown}:{options}")
}

/// `workspaceMessageText`: a line the app wrote, without its encoded part. A session reads this.
pub fn shown(stored: &str) -> &str {
    let Some((words, options)) = stored.rsplit_once(':') else {
        return stored;
    };
    let encoded = decode(options)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|options| options["$_source"].is_string());
    if encoded { words } else { stored }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_line_carries_its_source_and_values() {
        // The key of this text in apps/web/src/i18n/translations.
        assert_eq!(hash("Continuing @{name}."), "c10bd7eb672e15a5");
        let line = msg("Continuing @{name}.", &[("name", json!("Léo: 2"))]);
        assert_eq!(shown(&line), "Continuing @Léo: 2.");
        let options = decode(line.rsplit_once(':').map_or("", |(_, options)| options));
        let options: Value =
            serde_json::from_slice(&options.unwrap_or_default()).unwrap_or_default();
        assert_eq!(
            options,
            json!({ "name": "Léo: 2", "$_source": "Continuing @{name}.", "$_hash": "c10bd7eb672e15a5" })
        );
        assert_eq!(shown("note: this"), "note: this");
        assert_eq!(encode(b"Man"), "TWFu");
        assert_eq!(encode(b"Ma"), "TWE=");
        assert_eq!(encode(b"M"), "TQ==");
    }
}
