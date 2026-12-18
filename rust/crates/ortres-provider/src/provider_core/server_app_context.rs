#![allow(dead_code)]

//! Ported from `packages/provider-core/src/server/appContext.ts`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppContextEntry {
    pub key: String,
    pub text: String,
    pub trusted: Option<bool>,
}

pub fn format_app_context_entry(entry: &AppContextEntry) -> String {
    if entry.trusted == Some(true) {
        format!("<{0}>{1}</{0}>", entry.key, entry.text)
    } else {
        format!("<external_{0}>{1}</external_{0}>", entry.key, entry.text)
    }
}

pub fn unsent_app_context(
    app_context: Option<&[AppContextEntry]>,
    seen: Option<&std::collections::HashMap<String, String>>,
    is_native_slash_command: bool,
) -> Vec<AppContextEntry> {
    if is_native_slash_command {
        return Vec::new();
    }
    let Some(ctx) = app_context else {
        return Vec::new();
    };
    if ctx.is_empty() {
        return Vec::new();
    }
    ctx.iter()
        .filter(|entry| {
            if let Some(seen_map) = seen {
                seen_map
                    .get(&entry.key)
                    .map(|v| v != &entry.text)
                    .unwrap_or(true)
            } else {
                true
            }
        })
        .cloned()
        .collect()
}

pub fn trusted_app_context_instructions(app_context: Option<&[AppContextEntry]>) -> String {
    let Some(ctx) = app_context else {
        return String::new();
    };
    ctx.iter()
        .filter(|e| e.trusted == Some(true))
        .map(format_app_context_entry)
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::collections::HashMap;

    fn entry(key: &str, text: &str, trusted: Option<bool>) -> AppContextEntry {
        AppContextEntry {
            key: key.to_string(),
            text: text.to_string(),
            trusted,
        }
    }

    #[test]
    fn formats_trusted_and_external() {
        assert_eq!(
            format_app_context_entry(&entry("note", "hello", Some(true))),
            "<note>hello</note>"
        );
        assert_eq!(
            format_app_context_entry(&entry("note", "hello", None)),
            "<external_note>hello</external_note>"
        );
    }

    #[test]
    fn filters_unsent() {
        let ctx = vec![entry("a", "1", None), entry("b", "2", None)];
        let mut seen = HashMap::new();
        seen.insert("a".to_string(), "1".to_string());
        let unsent = unsent_app_context(Some(&ctx), Some(&seen), false);
        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0].key, "b");
        assert!(unsent_app_context(Some(&ctx), Some(&seen), true).is_empty());
    }

    #[test]
    fn trusted_instructions_joined() {
        let ctx = vec![
            entry("k1", "t1", Some(true)),
            entry("k2", "t2", None),
            entry("k3", "t3", Some(true)),
        ];
        let instructions = trusted_app_context_instructions(Some(&ctx));
        assert_eq!(instructions, "<k1>t1</k1>\n\n<k3>t3</k3>");
    }
}
