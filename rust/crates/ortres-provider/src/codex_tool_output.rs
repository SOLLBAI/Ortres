//! Codex MCP/dynamic tool output, MCP app resource URI and skill-mention rewrite, ported
//! from `apps/server/src/orchestration-v2/Adapters/CodexAdapterV2.ts` and
//! `packages/shared/src/{composerInlineTokens,mcpApp}.ts`.

use serde_json::{Map, Value};

use crate::tool_output::mcp_tool_result_output;

pub const MCP_APP_RESOURCE_SCHEME: &str = "ui://";

/// JavaScript whitespace (`\s`).
fn is_js_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{9}'..='\u{d}'
            | '\u{20}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// Unicode `\p{Sc}` code points as Node 24 (Unicode 17.0) has them.
fn is_currency_symbol(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x24
            | 0xa2..=0xa5
            | 0x58f
            | 0x60b
            | 0x7fe..=0x7ff
            | 0x9f2..=0x9f3
            | 0x9fb
            | 0xaf1
            | 0xbf9
            | 0xe3f
            | 0x17db
            | 0x20a0..=0x20c1
            | 0xa838
            | 0xfdfc
            | 0xfe69
            | 0xff04
            | 0xffe0..=0xffe1
            | 0xffe5..=0xffe6
            | 0x11fdd..=0x11fe0
            | 0x1e2ff
            | 0x1ecb0
    )
}

fn is_mention_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, ':' | '_' | '-')
}

/// `(?![0-9][0-9_]*(?:[kKmMbBtT]|[eE][0-9]+)?(?:\s|$))`: a price, not a skill mention.
fn looks_like_price(chars: &[char], start: usize) -> bool {
    let Some(first) = chars.get(start) else {
        return false;
    };
    if !first.is_ascii_digit() {
        return false;
    }
    let mut index = start + 1;
    while index < chars.len() && (chars[index].is_ascii_digit() || chars[index] == '_') {
        index += 1;
    }
    let boundary = |at: usize| at == chars.len() || is_js_space(chars[at]);
    if boundary(index) {
        return true;
    }
    if matches!(chars[index], 'k' | 'K' | 'm' | 'M' | 'b' | 'B' | 't' | 'T') && boundary(index + 1)
    {
        return true;
    }
    if matches!(chars[index], 'e' | 'E') {
        let digits_start = index + 1;
        let mut digits_end = digits_start;
        while digits_end < chars.len() && chars[digits_end].is_ascii_digit() {
            digits_end += 1;
        }
        if digits_end > digits_start && boundary(digits_end) {
            return true;
        }
    }
    false
}

/// Matches the skill regex at the currency sign at `sign_index`; returns the exclusive end of
/// group 2.
fn match_skill_mention(chars: &[char], sign_index: usize) -> Option<usize> {
    let start = sign_index + 1;
    if looks_like_price(chars, start) {
        return None;
    }
    let mut run_end = start;
    let mut has_letter = false;
    while run_end < chars.len() && is_mention_char(chars[run_end]) {
        if chars[run_end].is_ascii_alphabetic() {
            has_letter = true;
        }
        run_end += 1;
    }
    if !has_letter {
        return None;
    }
    let first = *chars.get(start)?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    if run_end < chars.len() && !is_js_space(chars[run_end]) {
        return None;
    }
    Some(run_end)
}

/// `codexSkillMentionText`: rewrites a skill typed with any currency sign (`€review`) to `$review`.
pub fn codex_skill_mention_text(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        // `(^|\s)`: at position 0 try the empty group 1 first, then a leading whitespace
        // (the regex backtracks between the alternatives).
        let mut candidates = [usize::MAX; 2];
        let mut count = 0usize;
        if index == 0 {
            candidates[count] = 0;
            count += 1;
        }
        if is_js_space(chars[index]) {
            candidates[count] = index + 1;
            count += 1;
        }
        let mut matched = false;
        for sign_index in candidates.into_iter().take(count) {
            if let Some(sign) = chars.get(sign_index)
                && is_currency_symbol(*sign)
                && let Some(end) = match_skill_mention(&chars, sign_index)
            {
                // Keep group 1 (the leading whitespace), swap the sign for `$`, keep group 2.
                for ch in &chars[index..sign_index] {
                    out.push(*ch);
                }
                out.push('$');
                for ch in &chars[sign_index + 1..end] {
                    out.push(*ch);
                }
                index = end;
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn non_null(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

/// `codexMcpToolOutput`. `item`: a Codex `mcpToolCall` item. `None` = TS `undefined`.
pub fn codex_mcp_tool_output(item: &Value) -> Option<Value> {
    let result_output = non_null(item.get("result")).and_then(|result| {
        mcp_tool_result_output(result.get("content"), result.get("structuredContent"))
    });
    let Some(error) = non_null(item.get("error")) else {
        return result_output;
    };
    let mut output = Map::new();
    if let Some(message) = error.get("message") {
        output.insert("error".to_string(), message.clone());
    }
    match result_output {
        None => Some(Value::Object(output)),
        Some(result) => {
            output.insert("result".to_string(), result);
            Some(Value::Object(output))
        }
    }
}

/// `CODEX_IMAGE_DATA_URL`: `^data:(image\/[a-z0-9.+-]+);base64,([A-Za-z0-9+/=]+)$` (ASCII
/// case-insensitive). Returns group 1 (original case) and group 2.
fn codex_image_data_url(value: &str) -> Option<(String, String)> {
    let bytes = value.as_bytes();
    let starts_ci = |offset: usize, needle: &[u8]| -> bool {
        bytes
            .get(offset..offset + needle.len())
            .is_some_and(|slice| slice.eq_ignore_ascii_case(needle))
    };
    if !starts_ci(0, b"data:") || !starts_ci(5, b"image/") {
        return None;
    }
    let mime_start = 5;
    let mut index = 11;
    let subtype_start = index;
    while index < bytes.len()
        && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'.' | b'+' | b'-'))
    {
        index += 1;
    }
    if index == subtype_start || !starts_ci(index, b";base64,") {
        return None;
    }
    let mime_end = index;
    index += b";base64,".len();
    let data_start = index;
    while index < bytes.len()
        && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'+' | b'/' | b'='))
    {
        index += 1;
    }
    if index == data_start || index != bytes.len() {
        return None;
    }
    Some((
        value[mime_start..mime_end].to_lowercase(),
        value[data_start..].to_string(),
    ))
}

fn dynamic_content_output(content: &Value) -> Value {
    if content.get("type").and_then(Value::as_str) != Some("inputImage") {
        return content.clone();
    }
    let Some((mime_type, data)) = content
        .get("imageUrl")
        .and_then(Value::as_str)
        .and_then(codex_image_data_url)
    else {
        return content.clone();
    };
    let mut image = Map::new();
    image.insert("type".to_string(), Value::String("image".to_string()));
    image.insert("mimeType".to_string(), Value::String(mime_type));
    image.insert("data".to_string(), Value::String(data));
    Value::Object(image)
}

/// `codexDynamicToolOutput`. `item`: a Codex `dynamicToolCall` item. `None` = TS `undefined`.
pub fn codex_dynamic_tool_output(item: &Value) -> Option<Value> {
    if let Some(content_items) = non_null(item.get("contentItems")) {
        let mapped: Vec<Value> = content_items
            .as_array()
            .map(|items| items.iter().map(dynamic_content_output).collect())
            .unwrap_or_default();
        return Some(Value::Array(mapped));
    }
    if item.get("success") == Some(&Value::Bool(false)) {
        let mut output = Map::new();
        output.insert("success".to_string(), Value::Bool(false));
        return Some(Value::Object(output));
    }
    None
}

/// `codexMcpAppResourceUri`. `item`: any Codex dynamic/MCP tool item.
pub fn codex_mcp_app_resource_uri(item: &Value) -> Option<String> {
    if item.get("type").and_then(Value::as_str) != Some("mcpToolCall") {
        return None;
    }
    let ui_uri = item
        .get("mcpAppUi")
        .and_then(Value::as_object)
        .and_then(|ui| ui.get("resourceUri"));
    let context_uri = item
        .get("appContext")
        .and_then(Value::as_object)
        .and_then(|context| context.get("resourceUri"));
    let uri = non_null(ui_uri)
        .or_else(|| non_null(item.get("mcpAppResourceUri")))
        .or_else(|| non_null(context_uri));
    match uri {
        Some(Value::String(text)) if text.starts_with(MCP_APP_RESOURCE_SCHEME) => {
            Some(text.clone())
        }
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::{
        codex_dynamic_tool_output, codex_mcp_app_resource_uri, codex_mcp_tool_output,
        codex_skill_mention_text,
    };

    fn merge(mut base: Value, overrides: Value) -> Value {
        if let (Value::Object(base), Value::Object(extra)) = (&mut base, overrides) {
            for (name, value) in extra {
                base.insert(name, value);
            }
        }
        base
    }

    fn show(value: Option<Value>) -> String {
        match value {
            None => "None".to_string(),
            Some(value) => serde_json::to_string(&value).unwrap(),
        }
    }

    #[test]
    fn skill_mentions_rewrite_currency_signs() {
        let cases: [(&str, &str); 19] = [
            ("use €review now", "use $review now"),
            ("$fix", "$fix"),
            ("price $5 ok", "price $5 ok"),
            ("£10k", "£10k"),
            ("¥3e5 x", "¥3e5 x"),
            ("a$b", "a$b"),
            ("€a-b:c_d!", "€a-b:c_d!"),
            ("\n₹deploy", "\n$deploy"),
            ("€_x", "€_x"),
            ("€9lives", "$9lives"),
            ("€9_ z", "€9_ z"),
            ("€review€x", "€review€x"),
            ("€123abc", "$123abc"),
            ("€ review", "€ review"),
            ("x\u{a0}€rev", "x\u{a0}$rev"),
            ("€a €b", "$a $b"),
            ("€a\t€b", "$a\t$b"),
            ("€a  €b", "$a  $b"),
            ("\u{11FDD}x", "$x"),
        ];
        for (input, expected) in cases {
            assert_eq!(codex_skill_mention_text(input), expected, "input {input:?}");
        }
    }

    fn mcp_base() -> Value {
        json!({
            "type": "mcpToolCall",
            "id": "i",
            "server": "s",
            "tool": "t",
            "status": "completed",
            "arguments": {},
        })
    }

    #[test]
    fn mcp_tool_output_cases() {
        let cases: [(&str, &str); 5] = [
            (
                r#"{"result":{"content":[{"type":"text","text":"hi"}],"structuredContent":null}}"#,
                r#"[{"type":"text","text":"hi"}]"#,
            ),
            (
                r#"{"result":{"content":[{"type":"text","text":"hi"}],"structuredContent":{"a":1}}}"#,
                r#"{"a":1}"#,
            ),
            (r#"{"result":null,"error":null}"#, "None"),
            (r#"{"error":{"message":"boom"}}"#, r#"{"error":"boom"}"#),
            (
                r#"{"result":{"content":[{"type":"image","data":"AAAA","mimeType":"image/png"}]},"error":{"message":"boom"}}"#,
                r#"{"error":"boom","result":[{"type":"image","data":"AAAA","mimeType":"image/png"}]}"#,
            ),
        ];
        for (extras, expected) in cases {
            let item = merge(mcp_base(), serde_json::from_str(extras).unwrap());
            assert_eq!(
                show(codex_mcp_tool_output(&item)),
                expected,
                "extras {extras}"
            );
        }
    }

    fn dynamic_base() -> Value {
        json!({
            "type": "dynamicToolCall",
            "id": "d",
            "tool": "t",
            "status": "completed",
            "arguments": {},
        })
    }

    // CodexAdapterV2.test.ts:14087
    #[test]
    fn dynamic_tool_output_cases() {
        let item = merge(
            dynamic_base(),
            json!({
                "contentItems": [
                    {"type": "inputText", "text": "x"},
                    {"type": "inputImage", "imageUrl": "data:Image/PNG;base64,iVBOR="},
                    {"type": "inputImage", "imageUrl": "https://x/y.png"},
                    {"type": "inputImage", "imageUrl": "data:image/png;base64,"},
                    {"type": "inputImage", "imageUrl": "data:image/svg+xml;base64,PHN2Zz4="},
                    {"type": "inputImage", "imageUrl": "data:text/plain;base64,QQ=="},
                    {"type": "inputAudio", "audioUrl": "data:audio/wav;base64,AAAA"},
                ],
            }),
        );
        assert_eq!(
            show(codex_dynamic_tool_output(&item)),
            r#"[{"type":"inputText","text":"x"},{"type":"image","mimeType":"image/png","data":"iVBOR="},{"type":"inputImage","imageUrl":"https://x/y.png"},{"type":"inputImage","imageUrl":"data:image/png;base64,"},{"type":"image","mimeType":"image/svg+xml","data":"PHN2Zz4="},{"type":"inputImage","imageUrl":"data:text/plain;base64,QQ=="},{"type":"inputAudio","audioUrl":"data:audio/wav;base64,AAAA"}]"#
        );

        let cases: [(&str, &str); 4] = [
            (
                r#"{"contentItems":null,"success":false}"#,
                r#"{"success":false}"#,
            ),
            (r#"{"contentItems":null,"success":true}"#, "None"),
            (r#"{"success":null}"#, "None"),
            (r#"{"contentItems":[],"success":false}"#, "[]"),
        ];
        for (extras, expected) in cases {
            let item = merge(dynamic_base(), serde_json::from_str(extras).unwrap());
            assert_eq!(
                show(codex_dynamic_tool_output(&item)),
                expected,
                "extras {extras}"
            );
        }
    }

    #[test]
    fn mcp_app_resource_uri_cases() {
        let cases: [(&str, Option<&str>); 6] = [
            (
                r#"{"mcpAppUi":{"resourceUri":"ui://a/b"},"mcpAppResourceUri":"ui://c"}"#,
                Some("ui://a/b"),
            ),
            (
                r#"{"mcpAppUi":null,"mcpAppResourceUri":"ui://c","appContext":{"resourceUri":"ui://d"}}"#,
                Some("ui://c"),
            ),
            (r#"{"appContext":{"resourceUri":"ui://d"}}"#, Some("ui://d")),
            (r#"{"mcpAppResourceUri":"https://x"}"#, None),
            (
                r#"{"mcpAppUi":{"resourceUri":"https://x"},"mcpAppResourceUri":"ui://c"}"#,
                None,
            ),
            (r#"{"mcpAppResourceUri":"UI://c"}"#, None),
        ];
        for (extras, expected) in cases {
            let item = merge(mcp_base(), serde_json::from_str(extras).unwrap());
            assert_eq!(
                codex_mcp_app_resource_uri(&item),
                expected.map(str::to_string),
                "extras {extras}"
            );
        }
        let dynamic = merge(dynamic_base(), json!({"mcpAppResourceUri": "ui://c"}));
        assert_eq!(codex_mcp_app_resource_uri(&dynamic), None);
    }
}
