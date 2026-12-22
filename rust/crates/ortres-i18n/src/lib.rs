use sha2::{Digest, Sha256};

mod catalog;
pub mod locales;

pub use catalog::{Catalog, CatalogError, contains, translate};

pub fn message_key(message: &str, context: Option<&str>) -> String {
    key(message, context, "ICU")
}

/// The key GT gives text written inside `<T>`, for plain text without elements or variables.
pub fn jsx_message_key(message: &str) -> String {
    key(message, None, "JSX")
}

fn key(message: &str, context: Option<&str>, data_format: &str) -> String {
    let mut json = String::from("{");
    if let Some(context) = context.filter(|value| !value.is_empty()) {
        push_pair(&mut json, "context", context);
        json.push(',');
    }
    push_pair(&mut json, "dataFormat", data_format);
    json.push(',');
    push_pair(&mut json, "source", message);
    json.push('}');

    let digest = Sha256::digest(json.as_bytes());
    format!("{digest:x}").chars().take(16).collect()
}

fn push_pair(json: &mut String, key: &str, value: &str) {
    json.push_str(&json_string(key));
    json.push(':');
    json.push_str(&json_string(value));
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| String::from("\"\""))
}
