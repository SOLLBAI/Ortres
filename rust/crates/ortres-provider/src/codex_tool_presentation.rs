use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::mcp_tool_presentation::{
    HrefFn, McpToolPresentationInput, mcp_tool_presentation, normalize_mcp_http_url,
    normalize_mcp_text,
};
use crate::tool_activity_types::{
    McpToolPresentation, ToolActivityIcon, ToolActivityNativeAppReference, ToolActivitySource,
    ToolActivitySourceKind, ToolActivitySurface,
};

fn js_is_space(c: char) -> bool {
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

fn js_trim(value: &str) -> &str {
    value.trim_matches(js_is_space)
}

fn as_record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    match value {
        Some(Value::Object(object)) => Some(object),
        _ => None,
    }
}

fn field<'a>(record: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a Value> {
    record.and_then(|object| object.get(key))
}

fn non_null(value: Option<&Value>) -> Option<&Value> {
    value.filter(|value| !value.is_null())
}

fn protocol_of(href: &str) -> Option<String> {
    let colon = href.find(':')?;
    href.get(..=colon).map(str::to_lowercase)
}

fn normalized_image_url(value: Option<&Value>, href: HrefFn) -> Option<String> {
    let text = value?.as_str()?;
    if text.encode_utf16().count() > 4096 {
        return None;
    }
    let normalized = href(text)?;
    let protocol = protocol_of(&normalized)?;
    if protocol == "http:" || protocol == "https:" || protocol == "data:" {
        Some(normalized)
    } else {
        None
    }
}

fn normalized_app_id(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let app_id = js_trim(text);
    let length = app_id.encode_utf16().count();
    if length == 0 || length > 512 {
        return None;
    }
    if !app_id
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
    {
        return None;
    }
    Some(app_id.to_owned())
}

fn normalized_source_key_part(value: &str) -> String {
    js_trim(value).to_lowercase()
}

fn native_app_source_key(app_id: &str) -> String {
    let key = format!("native-app:{}", app_id.to_lowercase());
    if key.encode_utf16().count() <= 512 {
        return key;
    }
    let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
    let prefix = key.get(..512 - 64 - 1).unwrap_or("");
    format!("{prefix}:{digest}")
}

fn browser_display_name(value: Option<&Value>) -> Option<String> {
    let normalized = normalize_mcp_text(value, 160)?.to_lowercase();
    if normalized.is_empty() {
        return None;
    }
    if normalized.contains("chrome") || normalized == "chromium" {
        return Some("Chrome".to_owned());
    }
    if normalized.contains("edge") {
        return Some("Microsoft Edge".to_owned());
    }
    if normalized.contains("firefox") {
        return Some("Firefox".to_owned());
    }
    if normalized.contains("safari") {
        return Some("Safari".to_owned());
    }
    if normalized.contains("arc") {
        return Some("Arc".to_owned());
    }
    if normalized == "iab" || normalized.contains("in-app") {
        return Some("Browser".to_owned());
    }
    normalize_mcp_text(value, 160)
}

fn browser_native_app_reference(name: &str) -> Option<ToolActivityNativeAppReference> {
    match name {
        "Chrome" => Some(ToolActivityNativeAppReference::DisplayName {
            display_name: "Google Chrome".to_owned(),
        }),
        "Microsoft Edge" | "Firefox" | "Safari" | "Arc" => {
            Some(ToolActivityNativeAppReference::DisplayName {
                display_name: name.to_owned(),
            })
        }
        _ => None,
    }
}

fn app_display_name_from_id(app_id: &str) -> Option<String> {
    let name = match app_id.to_lowercase().as_str() {
        "com.apple.finder" => "Finder",
        "com.apple.safari" => "Safari",
        "com.google.chrome" => "Chrome",
        "com.microsoft.edgemac" => "Microsoft Edge",
        "org.mozilla.firefox" => "Firefox",
        "company.thebrowser.browser" => "Arc",
        _ => return None,
    };
    Some(name.to_owned())
}

fn native_app_reference(value: Option<&Value>) -> Option<ToolActivityNativeAppReference> {
    let app = as_record(value)?;
    match field(Some(app), "kind").and_then(Value::as_str) {
        Some("appId") => {
            let app_id = normalized_app_id(field(Some(app), "appId"))?;
            Some(ToolActivityNativeAppReference::AppId { app_id })
        }
        Some("displayName") => {
            let display_name = normalize_mcp_text(field(Some(app), "displayName"), 160)?;
            Some(ToolActivityNativeAppReference::DisplayName { display_name })
        }
        _ => None,
    }
}

fn themed_logo_icon(
    records: &[Option<&Map<String, Value>>],
    href: HrefFn,
) -> Option<ToolActivityIcon> {
    for record in records {
        let record = *record;
        let Some(logo_url) = normalized_image_url(field(record, "logoUrl"), href) else {
            continue;
        };
        let dark_raw = non_null(field(record, "logoUrlDark"))
            .or_else(|| non_null(field(record, "logoDarkUrl")));
        let logo_url_dark = normalized_image_url(dark_raw, href);
        return Some(ToolActivityIcon::ThemedLogo {
            logo_url,
            logo_url_dark,
        });
    }
    None
}

/// `mcpToolPresentation` from CodexToolPresentation.ts. `item` is one Codex `mcpToolCall` item.
pub fn codex_mcp_tool_presentation(item: &Value, href: HrefFn) -> McpToolPresentation {
    let item_record = item.as_object();
    let result = as_record(field(item_record, "result"));
    let metadata = as_record(field(result, "_meta"));
    let surface = as_record(field(metadata, "codex/toolSurface"));
    let source_metadata_value = field(metadata, "source");
    let source_metadata = as_record(source_metadata_value);
    let app_context = as_record(field(item_record, "appContext"));
    let source_logo = themed_logo_icon(&[surface, source_metadata, app_context], href);
    let surface_kind = field(surface, "kind").and_then(Value::as_str);

    if surface_kind == Some("browserUse") {
        let screenshot = as_record(field(surface, "screenshot"));
        let browser_use = as_record(field(metadata, "browser_use"));
        let no_tabs: [Value; 0] = [];
        let open_tabs: &[Value] = match field(surface, "openTabs") {
            Some(Value::Array(tabs)) => tabs.as_slice(),
            _ => &no_tabs,
        };
        let mut latest_open_tab: Option<&Map<String, Value>> = None;
        for tab in open_tabs.iter().rev() {
            let record = as_record(Some(tab));
            if normalize_mcp_http_url(field(record, "url"), href).is_some() {
                latest_open_tab = record;
                break;
            }
        }
        let candidates = [
            (screenshot, field(screenshot, "pageUrl")),
            (browser_use, field(browser_use, "url")),
            (latest_open_tab, field(latest_open_tab, "url")),
        ];
        let mut selected_record: Option<&Map<String, Value>> = None;
        let mut page_url: Option<String> = None;
        for (record, url) in candidates {
            if let Some(normalized) = normalize_mcp_http_url(url, href) {
                selected_record = record;
                page_url = Some(normalized);
                break;
            }
        }
        let favicon_url = normalized_image_url(
            non_null(field(selected_record, "faviconUrl"))
                .or_else(|| non_null(field(selected_record, "favIconUrl"))),
            href,
        );
        let favicon_url_dark = normalized_image_url(
            non_null(field(selected_record, "faviconUrlDark"))
                .or_else(|| non_null(field(selected_record, "favIconUrlDark"))),
            href,
        );
        let name = browser_display_name(field(app_context, "appName"))
            .or_else(|| browser_display_name(field(surface, "browserFamily")))
            .or_else(|| browser_display_name(field(surface, "backend")))
            .unwrap_or_else(|| "Browser".to_owned());
        let native_browser_icon = browser_native_app_reference(&name);
        let source_icon = source_logo
            .clone()
            .or_else(|| native_browser_icon.map(|app| ToolActivityIcon::NativeApp { app }));
        let name_part = normalized_source_key_part(&name);
        let source_key_part = if name_part.is_empty() {
            "browser".to_owned()
        } else {
            name_part
        };
        let tool_icon = page_url.map(|page_url| ToolActivityIcon::Website {
            page_url,
            favicon_url,
            favicon_url_dark,
        });
        let kind = if name == "Browser" {
            ToolActivitySourceKind::Browser
        } else {
            ToolActivitySourceKind::Integration
        };
        return McpToolPresentation {
            title: None,
            tool_surface: Some(ToolActivitySurface::Browser),
            tool_icon,
            tool_source: Some(ToolActivitySource {
                key: format!("browser-use:{source_key_part}"),
                name,
                kind,
                icon: source_icon,
            }),
        };
    }

    if surface_kind == Some("computerUse") {
        let app = native_app_reference(field(surface, "app"));
        let args = as_record(field(item_record, "arguments"));
        let argument_app_name = normalize_mcp_text(field(args, "appName"), 160)
            .or_else(|| normalize_mcp_text(field(args, "application"), 160))
            .or_else(|| normalize_mcp_text(field(args, "app"), 160));
        let name = normalize_mcp_text(field(app_context, "appName"), 160)
            .or(argument_app_name)
            .or_else(|| match &app {
                Some(ToolActivityNativeAppReference::DisplayName { display_name }) => {
                    Some(display_name.clone())
                }
                _ => None,
            })
            .or_else(|| match &app {
                Some(ToolActivityNativeAppReference::AppId { app_id }) => {
                    app_display_name_from_id(app_id)
                }
                _ => None,
            })
            .unwrap_or_else(|| "Computer Use".to_owned());
        let source_icon = source_logo.clone().or_else(|| {
            app.as_ref().map(|reference| ToolActivityIcon::NativeApp {
                app: reference.clone(),
            })
        });
        let source_key = match &app {
            Some(ToolActivityNativeAppReference::AppId { app_id }) => native_app_source_key(app_id),
            Some(ToolActivityNativeAppReference::DisplayName { display_name }) => {
                format!(
                    "native-app-name:{}",
                    normalized_source_key_part(display_name)
                )
            }
            None => "computer-use".to_owned(),
        };
        return McpToolPresentation {
            title: None,
            tool_surface: Some(ToolActivitySurface::Computer),
            tool_icon: app
                .clone()
                .map(|reference| ToolActivityIcon::NativeApp { app: reference }),
            tool_source: Some(ToolActivitySource {
                key: source_key,
                name,
                kind: ToolActivitySourceKind::Computer,
                icon: source_icon,
            }),
        };
    }

    let integration_server_name = non_null(field(app_context, "connectorId"))
        .or_else(|| non_null(field(item_record, "server")));
    let source_value = source_metadata_value.filter(|value| value.is_object());
    let icon_url = match &source_logo {
        Some(ToolActivityIcon::ThemedLogo { logo_url, .. }) => {
            Some(Value::String(logo_url.clone()))
        }
        _ => None,
    };
    let icon_url_dark = match &source_logo {
        Some(ToolActivityIcon::ThemedLogo {
            logo_url_dark: Some(logo_url_dark),
            ..
        }) => Some(Value::String(logo_url_dark.clone())),
        _ => None,
    };
    mcp_tool_presentation(
        McpToolPresentationInput {
            tool_name: field(item_record, "tool"),
            server_name: integration_server_name,
            title: field(app_context, "actionName"),
            server_display_name: field(app_context, "appName"),
            icon_url: icon_url.as_ref(),
            icon_url_dark: icon_url_dark.as_ref(),
            source: source_value,
        },
        href,
    )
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

    fn merge(base: &mut Value, extra: Value) {
        if let (Some(target), Some(source)) = (base.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
    }

    fn item(extra: Value) -> Value {
        let mut base = json!({"type": "mcpToolCall", "id": "i", "status": "completed"});
        merge(&mut base, extra);
        base
    }

    fn presented(extra: Value) -> String {
        serde_json::to_string(&codex_mcp_tool_presentation(&item(extra), &href)).unwrap()
    }

    #[test]
    fn presents_codex_mcp_tool_calls() {
        let cases: &[(Value, &str)] = &[
            (
                json!({
                    "server": "browser",
                    "tool": "navigate",
                    "appContext": {"appName": "Google Chrome"},
                    "result": {"_meta": {"codex/toolSurface": {
                        "kind": "browserUse",
                        "screenshot": {
                            "pageUrl": "https://example.com/docs",
                            "faviconUrl": "https://example.com/favicon.ico",
                            "favIconUrlDark": "data:image/png;base64,AAAA",
                        },
                    }}},
                }),
                r#"{"toolSurface":"browser","toolIcon":{"_tag":"website","pageUrl":"https://example.com/docs","faviconUrl":"https://example.com/favicon.ico","faviconUrlDark":"data:image/png;base64,AAAA"},"toolSource":{"key":"browser-use:chrome","name":"Chrome","kind":"integration","icon":{"_tag":"native-app","app":{"_tag":"display-name","displayName":"Google Chrome"}}}}"#,
            ),
            (
                json!({
                    "server": "browser",
                    "tool": "navigate",
                    "result": {"_meta": {"codex/toolSurface": {"kind": "browserUse", "backend": "iab"}}},
                }),
                r#"{"toolSurface":"browser","toolSource":{"key":"browser-use:browser","name":"Browser","kind":"browser"}}"#,
            ),
            (
                json!({
                    "server": "browser",
                    "tool": "navigate",
                    "result": {"_meta": {"codex/toolSurface": {
                        "kind": "browserUse",
                        "browserFamily": "Arc",
                        "logoUrl": "https://cdn.example.com/arc.png",
                        "logoDarkUrl": "https://cdn.example.com/arc-dark.png",
                        "openTabs": [{"url": "https://a.example.com/"}, {"url": "file:///x"}, "junk"],
                    }}},
                }),
                r#"{"toolSurface":"browser","toolIcon":{"_tag":"website","pageUrl":"https://a.example.com/"},"toolSource":{"key":"browser-use:arc","name":"Arc","kind":"integration","icon":{"_tag":"themed-logo","logoUrl":"https://cdn.example.com/arc.png","logoUrlDark":"https://cdn.example.com/arc-dark.png"}}}"#,
            ),
            (
                json!({
                    "server": "browser",
                    "tool": "navigate",
                    "result": {"_meta": {
                        "codex/toolSurface": {"kind": "browserUse", "browserFamily": "Microsoft Edge Beta"},
                        "browser_use": {"url": "http://b.example.com/x", "favIconUrl": "javascript:alert(1)"},
                    }},
                }),
                r#"{"toolSurface":"browser","toolIcon":{"_tag":"website","pageUrl":"http://b.example.com/x"},"toolSource":{"key":"browser-use:microsoft edge","name":"Microsoft Edge","kind":"integration","icon":{"_tag":"native-app","app":{"_tag":"display-name","displayName":"Microsoft Edge"}}}}"#,
            ),
            (
                json!({
                    "server": "computer",
                    "tool": "click",
                    "result": {"_meta": {"codex/toolSurface": {
                        "kind": "computerUse",
                        "app": {"kind": "appId", "appId": " com.apple.Finder "},
                    }}},
                }),
                r#"{"toolSurface":"computer","toolIcon":{"_tag":"native-app","app":{"_tag":"app-id","appId":"com.apple.Finder"}},"toolSource":{"key":"native-app:com.apple.finder","name":"Finder","kind":"computer","icon":{"_tag":"native-app","app":{"_tag":"app-id","appId":"com.apple.Finder"}}}}"#,
            ),
            (
                json!({
                    "server": "computer",
                    "tool": "click",
                    "arguments": {"appName": "  Visual   Studio  Code "},
                    "result": {"_meta": {"codex/toolSurface": {
                        "kind": "computerUse",
                        "app": {"kind": "displayName", "displayName": "Code"},
                    }}},
                }),
                r#"{"toolSurface":"computer","toolIcon":{"_tag":"native-app","app":{"_tag":"display-name","displayName":"Code"}},"toolSource":{"key":"native-app-name:code","name":"Visual Studio Code","kind":"computer","icon":{"_tag":"native-app","app":{"_tag":"display-name","displayName":"Code"}}}}"#,
            ),
            (
                json!({
                    "server": "computer",
                    "tool": "click",
                    "arguments": {"app": 5},
                    "result": {"_meta": {"codex/toolSurface": {
                        "kind": "computerUse",
                        "app": {"kind": "appId", "appId": "bad id!"},
                    }}},
                }),
                r#"{"toolSurface":"computer","toolSource":{"key":"computer-use","name":"Computer Use","kind":"computer"}}"#,
            ),
            (
                json!({
                    "server": "computer",
                    "tool": "click",
                    "appContext": {"appName": "Figma", "logoUrl": "https://figma.example/logo.png"},
                    "result": {"_meta": {"codex/toolSurface": {"kind": "computerUse"}}},
                }),
                r#"{"toolSurface":"computer","toolSource":{"key":"computer-use","name":"Figma","kind":"computer","icon":{"_tag":"themed-logo","logoUrl":"https://figma.example/logo.png"}}}"#,
            ),
            (
                json!({
                    "server": "weather_api",
                    "tool": "get_weather",
                    "result": {"_meta": {"source": {
                        "name": "Weather Co",
                        "logoUrl": "https://w.example/l.png",
                        "logoUrlDark": "https://w.example/d.png",
                    }}},
                }),
                r#"{"title":"get weather","toolIcon":{"_tag":"themed-logo","logoUrl":"https://w.example/l.png","logoUrlDark":"https://w.example/d.png"},"toolSource":{"key":"mcp:weather_api","name":"Weather Co","kind":"integration","icon":{"_tag":"themed-logo","logoUrl":"https://w.example/l.png","logoUrlDark":"https://w.example/d.png"}}}"#,
            ),
            (
                json!({
                    "server": "x",
                    "tool": "search_docs",
                    "appContext": {"connectorId": "notion", "appName": "Notion", "actionName": "Search pages"},
                    "result": null,
                }),
                r#"{"title":"Search pages","toolSource":{"key":"mcp:notion","name":"Notion","kind":"integration"}}"#,
            ),
            (
                json!({"server": "t3-code", "tool": "delegate_task", "result": null}),
                "{}",
            ),
            (
                json!({
                    "server": "weather",
                    "tool": "get_weather",
                    "appContext": {"logoUrl": "javascript:alert(1)"},
                    "result": null,
                }),
                r#"{"title":"get weather","toolSource":{"key":"mcp:weather","name":"weather","kind":"integration"}}"#,
            ),
            (
                json!({"server": "", "tool": "mcp__github__create_issue", "result": null}),
                "{}",
            ),
        ];
        for (index, (extra, expected)) in cases.iter().enumerate() {
            assert_eq!(presented(extra.clone()), *expected, "case {}", index + 2);
        }
    }

    #[test]
    fn hashes_an_overlong_native_app_key() {
        let long_id = "A".repeat(510);
        let item = item(json!({
            "server": "computer",
            "tool": "click",
            "result": {"_meta": {"codex/toolSurface": {
                "kind": "computerUse",
                "app": {"kind": "appId", "appId": long_id},
            }}},
        }));
        let presentation = codex_mcp_tool_presentation(&item, &href);
        assert_eq!(
            presentation.tool_icon,
            Some(ToolActivityIcon::NativeApp {
                app: ToolActivityNativeAppReference::AppId {
                    app_id: long_id.clone(),
                },
            })
        );
        let source = presentation.tool_source.expect("tool source");
        assert_eq!(source.name, "Computer Use");
        assert_eq!(source.kind, ToolActivitySourceKind::Computer);
        assert_eq!(
            source.key,
            format!(
                "native-app:{}:0be806457f8fb3402169bf2ab1911ccd6757207d23159f69054f8a6e8c064187",
                "a".repeat(436)
            )
        );
    }
}
