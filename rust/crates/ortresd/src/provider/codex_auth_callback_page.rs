#![allow(dead_code)]

//! Port of `apps/server/src/provider/CodexAuthCallbackPage.ts` (42 lines).
//!
//! Declarations: `codexAuthReturnUrl`, `escapeHtml`, `codexAuthCallbackPage`.
//! Depends on the `providerAuthReturnUrl` port (#2113, `ortres-shared`).

/// `codexAuthReturnUrl = providerAuthReturnUrl`.
pub fn codex_auth_return_url(value: Option<&str>) -> Option<String> {
    ortres_shared::provider_auth_return_url::provider_auth_return_url(value)
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

pub fn codex_auth_callback_page(success: bool, return_url: Option<&str>, nonce: &str) -> String {
    let destination = codex_auth_return_url(return_url);
    let title = if success {
        "You're signed in"
    } else {
        "Sign-in couldn't finish"
    };
    let description = if success {
        if destination.is_some() {
            "Returning to Ortres. You're ready to continue."
        } else {
            "Return to Ortres to continue. You can close this tab."
        }
    } else {
        "Return to Ortres and try signing in again."
    };
    let refresh = if success {
        match &destination {
            Some(destination) => format!(
                "<meta http-equiv=\"refresh\" content=\"1;url={}\">",
                escape_html(destination)
            ),
            None => String::new(),
        }
    } else {
        String::new()
    };
    let return_link = match &destination {
        Some(destination) => format!(
            "<a href=\"{}\">Return to Ortres</a>",
            escape_html(destination)
        ),
        None => String::new(),
    };
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<meta name=\"color-scheme\" content=\"light dark\"><title>{} · Ortres</title>\n{}\n<style>\n:root{{font-family:ui-sans-serif,system-ui,-apple-system,BlinkMacSystemFont,\"Segoe UI\",sans-serif;color:#18181b;background:#fafafa;color-scheme:light dark}}\n*{{box-sizing:border-box}}body{{margin:0;min-height:100svh;display:grid;place-items:center;padding:24px}}\nmain{{width:100%;max-width:440px;background:#fff;border:1px solid #e4e4e7;border-radius:20px;padding:32px;box-shadow:0 12px 40px #00000008}}\n.brand{{font-size:18px;letter-spacing:-.5px;margin-bottom:36px;color:#71717a}}.brand strong{{color:#18181b}}\n.status{{width:40px;height:40px;border-radius:50%;display:grid;place-items:center;background:{};color:{};margin-bottom:20px}}\nh1{{font-size:24px;font-weight:600;letter-spacing:-.7px;line-height:1.25;margin:0 0 12px}}p{{font-size:15px;line-height:1.6;color:#71717a;margin:0}}\na{{display:inline-flex;align-items:center;justify-content:center;margin-top:28px;padding:10px 16px;border-radius:8px;background:#2563eb;color:white;font-size:14px;font-weight:500;text-decoration:none}}a:focus-visible{{outline:3px solid #93c5fd;outline-offset:3px}}\n@media(prefers-color-scheme:dark){{:root{{color:#fafafa;background:#09090b}}main{{background:#18181b;border-color:#27272a;box-shadow:0 12px 40px #0003}}.brand,p{{color:#a1a1aa}}.brand strong{{color:#fafafa}}.status{{background:{};color:{}}}}}\n</style></head><body><main><div class=\"brand\"><strong>T3</strong> Code</div>\n<div class=\"status\" aria-hidden=\"true\"><svg width=\"22\" height=\"22\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\">{}</svg></div>\n<h1>{}</h1><p>{}</p>\n{}\n</main><script nonce=\"{}\">history.replaceState(null,\"\",\"/auth/callback\");</script></body></html>",
        escape_html(title),
        refresh,
        if success { "#ecfdf5" } else { "#fef2f2" },
        if success { "#059669" } else { "#dc2626" },
        if success { "#064e3b" } else { "#450a0a" },
        if success { "#34d399" } else { "#f87171" },
        if success {
            "<path d=\"m5 12 4 4L19 6\"/>"
        } else {
            "<path d=\"m6 6 12 12M6 18 18 6\"/>"
        },
        escape_html(title),
        description,
        return_link,
        escape_html(nonce),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn success_with_destination_refreshes_and_links_back() {
        let page = codex_auth_callback_page(
            true,
            Some("https://app.t3.codes/welcome?code=secret#agents:a-b_1"),
            "nonce-1",
        );
        assert!(
            page.contains("<title>You&#39;re signed in · Ortres</title>"),
            "{page}"
        );
        assert!(page.contains(
            "<meta http-equiv=\"refresh\" content=\"1;url=https://app.t3.codes/welcome#agents:a-b_1\">"
        ));
        assert!(page.contains("<p>Returning to Ortres. You're ready to continue.</p>"));
        assert!(page.contains(
            "<a href=\"https://app.t3.codes/welcome#agents:a-b_1\">Return to Ortres</a>"
        ));
        assert!(page.contains("background:#ecfdf5"));
        assert!(page.contains("color:#059669"));
        assert!(page.contains("<path d=\"m5 12 4 4L19 6\"/>"));
        assert!(page.contains(
            "<script nonce=\"nonce-1\">history.replaceState(null,\"\",\"/auth/callback\");</script>"
        ));
    }

    #[test]
    fn success_without_destination_omits_refresh_and_link() {
        let page = codex_auth_callback_page(true, None, "nonce-2");
        assert!(page.contains("<title>You&#39;re signed in · Ortres</title>"));
        assert!(!page.contains("http-equiv=\"refresh\""));
        assert!(page.contains("<p>Return to Ortres to continue. You can close this tab.</p>"));
        assert!(!page.contains("Return to Ortres</a>"));
    }

    #[test]
    fn failure_keeps_destination_link_without_refresh() {
        let page = codex_auth_callback_page(false, Some("ortres://app/welcome?x=1"), "nonce-3");
        assert!(
            page.contains("<title>Sign-in couldn&#39;t finish · Ortres</title>"),
            "{page}"
        );
        assert!(!page.contains("http-equiv=\"refresh\""));
        assert!(page.contains("<p>Return to Ortres and try signing in again.</p>"));
        assert!(page.contains("<a href=\"ortres://app/welcome\">Return to Ortres</a>"));
        assert!(page.contains("background:#fef2f2"));
        assert!(page.contains("color:#dc2626"));
        assert!(page.contains("<path d=\"m6 6 12 12M6 18 18 6\"/>"));
    }

    #[test]
    fn invalid_return_url_is_dropped() {
        let page = codex_auth_callback_page(true, Some("https://attacker.example/welcome"), "n");
        assert!(!page.contains("http-equiv=\"refresh\""));
        assert!(!page.contains("attacker.example"));
        assert!(page.contains("<p>Return to Ortres to continue. You can close this tab.</p>"));
    }

    #[test]
    fn escapes_html_in_title_destination_and_nonce() {
        let page = codex_auth_callback_page(false, None, "\"><script>alert(1)</script>");
        assert!(
            page.contains("nonce=\"&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;\""),
            "{page}"
        );
        assert!(!page.contains("\"><script>alert(1)</script>"));
        assert_eq!(escape_html("&<>\"'"), "&amp;&lt;&gt;&quot;&#39;");
    }

    #[test]
    fn codex_auth_return_url_delegates_to_provider_auth_return_url() {
        assert_eq!(codex_auth_return_url(None), None);
        assert_eq!(
            codex_auth_return_url(Some("ortres://app/welcome?x=1")),
            Some("ortres://app/welcome".to_string())
        );
    }
}
