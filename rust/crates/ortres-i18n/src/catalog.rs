use std::collections::HashMap;
use std::path::Path;

use crate::message_key;

#[derive(Debug, thiserror::Error)]
pub enum CatalogError {
    #[error("could not read catalog: {0}")]
    Io(std::io::Error),
    #[error("could not parse catalog: {0}")]
    Json(serde_json::Error),
    #[error("catalog is not a JSON object")]
    NotAnObject,
}

#[derive(Debug, Default)]
pub struct Catalog {
    entries: HashMap<String, String>,
}

impl Catalog {
    pub fn load(path: &Path) -> Result<Catalog, CatalogError> {
        let text = std::fs::read_to_string(path).map_err(CatalogError::Io)?;
        let value: serde_json::Value = serde_json::from_str(&text).map_err(CatalogError::Json)?;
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

pub fn translate(
    catalog: &Catalog,
    message: &str,
    context: Option<&str>,
    vars: &[(&str, &str)],
) -> String {
    let template = catalog
        .entries
        .get(&message_key(message, context))
        .map_or(message, String::as_str);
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
            break;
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
