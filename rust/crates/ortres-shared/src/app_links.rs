#![allow(dead_code)]

//! Port of `packages/shared/src/appLinks.ts`.

/// Schemes the browser engine loads itself; every other scheme names an app the OS opens.
pub const BROWSER_PROTOCOLS: [&str; 11] = [
    "about:",
    "blob:",
    "chrome:",
    "data:",
    "devtools:",
    "file:",
    "filesystem:",
    "http:",
    "https:",
    "javascript:",
    "view-source:",
];

/// `browserProtocols` (the TS `ReadonlySet<string>`).
pub fn browser_protocols() -> &'static [&'static str] {
    &BROWSER_PROTOCOLS
}

/// The normalized URL when it is an app link, such as `obsidian:` or `mailto:`, otherwise null.
pub fn app_link_url(raw_url: &str) -> Option<String> {
    let url = url::Url::parse(raw_url).ok()?;
    let protocol = format!("{}:", url.scheme());
    if BROWSER_PROTOCOLS.contains(&protocol.as_str()) {
        return None;
    }
    Some(url.to_string())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn accepts_schemes_another_app_opens() {
        assert_eq!(
            app_link_url("obsidian://open?vault=vault&file=Note").as_deref(),
            Some("obsidian://open?vault=vault&file=Note")
        );
        assert_eq!(
            app_link_url("t3-thread://v2/env/thread").as_deref(),
            Some("t3-thread://v2/env/thread")
        );
        assert_eq!(
            app_link_url("mailto:a@example.com").as_deref(),
            Some("mailto:a@example.com")
        );
    }

    #[test]
    fn rejects_schemes_the_browser_loads_itself_and_non_urls() {
        for url in [
            "https://example.com",
            "http://example.com",
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "data:text/html,x",
            "file:///etc/passwd",
            "blob:https://example.com/id",
            "about:blank",
            "view-source:https://example.com",
            "chrome://settings",
            "filesystem:https://example.com/temporary/a",
            "not a url",
        ] {
            assert_eq!(app_link_url(url), None, "{url}");
        }
        assert_eq!(browser_protocols().len(), 11);
    }
}
