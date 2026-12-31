//! Web fallback of an unwritten screen (F5, #4147).
//!
//! Until a screen issue fills its folder under `src/screens/` (or `src/shell/`
//! for the shell overlays), its folder opens the web app on the same page in
//! the external browser. The base address comes
//! from the connection layer (F4 `data/`); this module only joins it with the
//! route so the URL rules are testable without a server.

use super::route::Route;

/// Join a server base URL and a route. A trailing slash on the base and a
/// missing leading slash are both accepted; the route's query and hash stay
/// after the path.
pub fn web_url(base: &str, route: &Route) -> String {
    let base = base.trim().trim_end_matches('/');
    let href = route.href();
    if base.is_empty() {
        return href;
    }
    if href.starts_with('/') {
        format!("{base}{href}")
    } else {
        format!("{base}/{href}")
    }
}

/// Whether a base URL can be opened in a browser. F4 supplies local, remote or
/// relay addresses; an empty value means the connection is not ready yet.
pub fn has_web_base(base: Option<&str>) -> bool {
    base.is_some_and(|base| !base.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_base_url_and_route() {
        let route = Route::parse("/settings/chat?project=abc#voice");
        assert_eq!(
            web_url("http://127.0.0.1:3773/", &route),
            "http://127.0.0.1:3773/settings/chat?project=abc#voice"
        );
        assert_eq!(
            web_url("https://example.test", &route),
            "https://example.test/settings/chat?project=abc#voice"
        );
        assert_eq!(web_url("/", &route), "/settings/chat?project=abc#voice");
        assert_eq!(web_url("", &route), "/settings/chat?project=abc#voice");
    }

    #[test]
    fn detects_available_base() {
        assert!(!has_web_base(None));
        assert!(!has_web_base(Some("")));
        assert!(!has_web_base(Some("   ")));
        assert!(has_web_base(Some("http://localhost:1234")));
    }
}
