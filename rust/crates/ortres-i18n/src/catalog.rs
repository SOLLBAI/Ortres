use std::collections::HashMap;
use std::path::Path;

use crate::{jsx_message_key, message_key};

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("could not read catalog: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not parse catalog: {0}")]
    Json(#[from] serde_json::Error),
    #[error("catalog is not a JSON object")]
    NotAnObject,
}

#[derive(Debug, Default)]
pub struct Catalog {
    entries: HashMap<String, String>,
}

impl Catalog {
    pub fn load(path: &Path) -> Result<Catalog, CatalogError> {
        Catalog::parse(&std::fs::read_to_string(path)?)
    }

    /// A catalog file's contents: message key to translation.
    pub fn parse(text: &str) -> Result<Catalog, CatalogError> {
        let value: serde_json::Value = serde_json::from_str(text)?;
        let object = value.as_object().ok_or(CatalogError::NotAnObject)?;
        let mut entries = HashMap::new();
        for (key, value) in object {
            if let Some(text) = value.as_str() {
                entries.insert(key.clone(), text.to_owned());
            }
        }
        Ok(Catalog { entries })
    }

    pub fn empty() -> Catalog {
        Catalog {
            entries: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The web app writes a string either as a `gt()`/`msg()` message or, without a context, as
/// `<T>` text; the two have different keys.
fn find<'a>(catalog: &'a Catalog, message: &str, context: Option<&str>) -> Option<&'a String> {
    catalog
        .entries
        .get(&message_key(message, context))
        .or_else(|| match context {
            None => catalog.entries.get(&jsx_message_key(message)),
            Some(_) => None,
        })
}

/// Whether [`translate`] would find `message`.
pub fn contains(catalog: &Catalog, message: &str) -> bool {
    find(catalog, message, None).is_some()
}

pub fn translate(
    catalog: &Catalog,
    message: &str,
    context: Option<&str>,
    vars: &[(&str, &str)],
) -> String {
    let template = find(catalog, message, context).map_or(message, String::as_str);
    fill_placeholders(template, vars)
}

fn fill_placeholders(template: &str, vars: &[(&str, &str)]) -> String {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut copied = 0;
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index] != b'{' {
            index += 1;
            continue;
        }

        let mut depth = 1usize;
        let mut cursor = index + 1;
        let mut simple = true;
        while cursor < bytes.len() && depth > 0 {
            let byte = bytes[cursor];
            match byte {
                b'{' => {
                    depth += 1;
                    simple = false;
                }
                b'}' => depth -= 1,
                _ if depth == 1 && !(byte.is_ascii_alphanumeric() || byte == b'_') => {
                    simple = false;
                }
                _ => {}
            }
            cursor += 1;
        }

        if depth != 0 {
            index += 1;
            continue;
        }

        let closing = cursor - 1;
        if simple && closing > index + 1 {
            let name = &template[index + 1..closing];
            if let Some(value) = vars
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| *value)
            {
                out.push_str(&template[copied..index]);
                out.push_str(value);
                copied = cursor;
            }
        }
        index = cursor;
    }

    out.push_str(&template[copied..]);
    out
}
