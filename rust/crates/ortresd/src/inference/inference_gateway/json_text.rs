//! JSON that is changed and sent on, written as Node writes it.

use std::borrow::Cow;

use ortres_shared::js_json::{self, Hidden, hide, in_key_order};
use serde_json::Value;

/// `JSON.parse(text)`, which can be written back with each lone surrogate escape it holds.
pub struct JsonText {
    pub value: Value,
    marks: Hidden<'static, 1>,
}

impl JsonText {
    pub fn parse(text: &str) -> Option<Self> {
        let marks = |marked| Hidden {
            texts: [Cow::Borrowed("")],
            marked,
        };
        let Some(hidden) = hide([text]) else {
            return Some(Self {
                value: js_json::parse(text)?,
                marks: marks(false),
            });
        };
        let [readable] = &hidden.texts;
        Some(Self {
            value: serde_json::from_str(readable).ok()?,
            marks: marks(hidden.marked),
        })
    }

    /// `JSON.stringify(value)`, of this value or a part of it.
    pub fn stringify(&self, value: &Value) -> Option<String> {
        let written = if has_index_key(value) {
            js_json::stringify(&in_key_order(value))
        } else {
            js_json::stringify(value)
        };
        Some(self.marks.show(written.ok()?))
    }

    /// `canonicalJson`: sorted keys, so equal content always serializes to equal bytes.
    pub fn canonical(&self, value: &Value) -> Option<String> {
        let mut text = String::new();
        write_canonical(value, &mut text)?;
        Some(self.marks.show(text))
    }
}

/// Those that JavaScript moves to the front.
fn has_index_key(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(has_index_key),
        Value::Object(entries) => entries.iter().any(|(key, value)| {
            key.starts_with(|it: char| it.is_ascii_digit()) || has_index_key(value)
        }),
        _ => false,
    }
}

fn write_canonical(value: &Value, text: &mut String) -> Option<()> {
    match value {
        Value::Array(items) => {
            text.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    text.push(',');
                }
                write_canonical(item, text)?;
            }
            text.push(']');
        }
        Value::Object(entries) => {
            let mut entries: Vec<_> = entries.iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            text.push('{');
            for (index, (key, value)) in entries.into_iter().enumerate() {
                if index > 0 {
                    text.push(',');
                }
                text.push_str(&serde_json::to_string(key).ok()?);
                text.push(':');
                write_canonical(value, text)?;
            }
            text.push('}');
        }
        scalar => text.push_str(&js_json::stringify(scalar).ok()?),
    }
    Some(())
}
