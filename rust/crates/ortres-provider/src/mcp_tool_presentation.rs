use serde_json::Value;

use crate::t3_mcp_tools::resolve_t3_mcp_tool_id;
use crate::tool_activity_types::{
    McpToolPresentation, ToolActivityIcon, ToolActivitySource, ToolActivitySourceKind,
};

/// Returns the WHATWG `href` of a URL string, or `None` when it does not parse.
pub type HrefFn<'a> = &'a dyn Fn(&str) -> Option<String>;

fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn normalize_text_str(value: &str, max_length: usize) -> Option<String> {
    let trimmed = value.trim_matches(is_js_space);
    let mut collapsed = String::with_capacity(trimmed.len());
    let mut in_space = false;
    for character in trimmed.chars() {
        if is_js_space(character) {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            collapsed.push(character);
            in_space = false;
        }
    }
    let length = collapsed.encode_utf16().count();
    if length > 0 && length <= max_length {
        Some(collapsed)
    } else {
        None
    }
}

/// `normalizeMcpText(value, maxLength)`; Node's default `maxLength` is 160.
pub fn normalize_mcp_text(value: Option<&Value>, max_length: usize) -> Option<String> {
    normalize_text_str(value?.as_str()?, max_length)
}

fn allowed_protocol(href: &str) -> bool {
    let Some(colon) = href.find(':') else {
        return false;
    };
    let Some(protocol) = href.get(..=colon) else {
        return false;
    };
    let lower = protocol.to_lowercase();
    lower == "https:" || lower == "http:"
}

/// `normalizeMcpHttpUrl`.
pub fn normalize_mcp_http_url(value: Option<&Value>, href: HrefFn) -> Option<String> {
    let text = value?.as_str()?;
    if text.encode_utf16().count() > 4096 {
        return None;
    }
    let normalized = href(text)?;
    if !allowed_protocol(&normalized) || normalized.encode_utf16().count() > 4096 {
        return None;
    }
    Some(normalized)
}

/// The input of `mcpToolPresentation`. Every field is the raw value: `None` = undefined.
/// JSON `null` counts as nullish too, exactly like `undefined`.
#[derive(Debug, Clone, Copy, Default)]
pub struct McpToolPresentationInput<'a> {
    pub tool_name: Option<&'a Value>,
    pub server_name: Option<&'a Value>,
    pub title: Option<&'a Value>,
    pub server_display_name: Option<&'a Value>,
    pub icon_url: Option<&'a Value>,
    pub icon_url_dark: Option<&'a Value>,
    pub source: Option<&'a Value>,
}

fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `/^mcp__(.+?)__(.+)$/i`.
fn qualified(value: &str) -> Option<(&str, &str)> {
    if value.len() < 5 {
        return None;
    }
    let prefix = value.get(..5)?;
    if !prefix.eq_ignore_ascii_case("mcp__") {
        return None;
    }
    let rest = value.get(5..)?;
    if rest.chars().any(is_line_terminator) {
        return None;
    }
    let mut utf16 = 0usize;
    for (byte, character) in rest.char_indices() {
        if utf16 >= 1 && rest.get(byte..).is_some_and(|tail| tail.starts_with("__")) {
            let after = rest.get(byte + 2..)?;
            if !after.is_empty() {
                return Some((rest.get(..byte)?, after));
            }
        }
        utf16 += character.len_utf16();
    }
    None
}

fn dashes_to_spaces(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut in_run = false;
    for character in value.chars() {
        if character == '_' || character == '-' {
            if !in_run {
                out.push(' ');
                in_run = true;
            }
        } else {
            out.push(character);
            in_run = false;
        }
    }
    out
}

/// `mcpToolPresentation` from provider-core.
pub fn mcp_tool_presentation(
    input: McpToolPresentationInput<'_>,
    href: HrefFn,
) -> McpToolPresentation {
    let source = match input.source {
        Some(Value::Object(object)) => Some(object),
        _ => None,
    };
    let qualified = match input.tool_name {
        Some(Value::String(text)) => qualified(text),
        _ => None,
    };
    let server = match input.server_name {
        Some(value) if !value.is_null() => normalize_mcp_text(Some(value), 160),
        _ => match qualified {
            Some((first, _)) => normalize_text_str(first, 160),
            None => normalize_mcp_text(input.server_display_name, 160),
        },
    };
    let tool = match qualified {
        Some((_, second)) => normalize_text_str(second, 160),
        None => normalize_mcp_text(input.tool_name, 160),
    };
    if let (Some(server), Some(tool)) = (&server, &tool) {
        let combined = format!("{server}.{tool}");
        if resolve_t3_mcp_tool_id(Some(&combined)).is_some() {
            return McpToolPresentation::default();
        }
    }
    let title = normalize_mcp_text(input.title, 160).or_else(|| match (&server, &tool) {
        (Some(_), Some(tool)) => normalize_text_str(&dashes_to_spaces(tool), 160),
        _ => None,
    });
    let Some(server) = server else {
        return McpToolPresentation {
            title,
            ..Default::default()
        };
    };
    let name = normalize_mcp_text(input.server_display_name, 160)
        .or_else(|| normalize_mcp_text(source.and_then(|object| object.get("name")), 160))
        .or_else(|| normalize_text_str(&dashes_to_spaces(&server), 160))
        .unwrap_or_else(|| server.clone());
    let logo_url = normalize_mcp_http_url(input.icon_url, href)
        .or_else(|| normalize_mcp_http_url(source.and_then(|object| object.get("logoUrl")), href));
    let logo_url_dark = normalize_mcp_http_url(input.icon_url_dark, href).or_else(|| {
        normalize_mcp_http_url(source.and_then(|object| object.get("logoUrlDark")), href)
    });
    let icon = logo_url.map(|logo_url| ToolActivityIcon::ThemedLogo {
        logo_url,
        logo_url_dark,
    });
    McpToolPresentation {
        title,
        tool_surface: None,
        tool_icon: icon.clone(),
        tool_source: Some(ToolActivitySource {
            key: format!("mcp:{}", server.to_lowercase()),
            name,
            kind: ToolActivitySourceKind::Integration,
            icon,
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn href(s: &str) -> Option<String> {
        ["http://", "https://", "data:", "javascript:", "file:"]
            .iter()
            .any(|prefix| s.starts_with(*prefix))
            .then(|| s.to_string())
    }

    #[test]
    fn ignores_bad_icon_urls_and_long_titles() {
        let tool_name = json!("get_weather");
        let server_name = json!("weather");
        let long_title = json!("x".repeat(161));
        let expected = r#"{"title":"get weather","toolSource":{"key":"mcp:weather","name":"weather","kind":"integration"}}"#;
        for icon in [
            "javascript:alert(1)".to_owned(),
            "file:///tmp/logo.png".to_owned(),
            "not a URL".to_owned(),
            format!("https://example.com/{}", "x".repeat(4096)),
        ] {
            let icon_value = json!(icon);
            let presentation = mcp_tool_presentation(
                McpToolPresentationInput {
                    tool_name: Some(&tool_name),
                    server_name: Some(&server_name),
                    title: Some(&long_title),
                    server_display_name: None,
                    icon_url: Some(&icon_value),
                    icon_url_dark: None,
                    source: None,
                },
                &href,
            );
            assert_eq!(serde_json::to_string(&presentation).unwrap(), expected);
        }
    }
}
