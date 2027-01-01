//! Routes and deep links of the native shell (F5, #4147).
//!
//! Ported from the web app's router (`apps/web/src/routes/*`, `threadRoutes.ts`,
//! `customSchemePages.ts` and `components/sidebar/mainAppLocation.ts`). The web app
//! owns the address of every page; the native shell keeps the same path, query and
//! hash so a placeholder screen can open the web app on the same page and a deep
//! link opens the same place in both apps.

/// A path with its query and hash kept exactly as received. Query and hash stay
/// opaque for screens that have not been written yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Route {
    pathname: String,
    search: String,
    hash: String,
}

impl Route {
    /// Parse a path or a full `http(s)://host/...` link. Missing leading slash and
    /// the root path become `/`.
    pub fn parse(raw: &str) -> Self {
        let input = raw.trim();
        let without_origin = match input.find("://") {
            Some(scheme_end) => {
                let after_scheme = &input[scheme_end + 3..];
                match after_scheme.find('/') {
                    Some(path_start) => &after_scheme[path_start..],
                    None => "/",
                }
            }
            None => input,
        };
        let (before_hash, hash) = match without_origin.split_once('#') {
            Some((path, hash)) => (path, hash),
            None => (without_origin, ""),
        };
        let (path, search) = match before_hash.split_once('?') {
            Some((path, search)) => (path, search),
            None => (before_hash, ""),
        };
        let pathname = if path.is_empty() {
            "/".to_string()
        } else if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        Self {
            pathname,
            search: search.to_string(),
            hash: hash.to_string(),
        }
    }

    /// Parse and apply the web app's redirects.
    pub fn canonical(raw: &str) -> Self {
        Self::parse(raw).canonicalized()
    }

    pub fn pathname(&self) -> &str {
        &self.pathname
    }

    pub fn search(&self) -> &str {
        &self.search
    }

    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn href(&self) -> String {
        let mut href = self.pathname.clone();
        if !self.search.is_empty() {
            href.push('?');
            href.push_str(&self.search);
        }
        if !self.hash.is_empty() {
            href.push('#');
            href.push_str(&self.hash);
        }
        href
    }

    /// The decoded value of `name` in the query.
    pub fn query(&self, name: &str) -> Option<String> {
        self.search
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(key, _)| *key == name)
            .map(|(_, value)| decode_query_component(value))
            .filter(|value| !value.is_empty())
    }

    pub fn with_pathname(&self, pathname: impl Into<String>) -> Self {
        Self {
            pathname: pathname.into(),
            search: self.search.clone(),
            hash: self.hash.clone(),
        }
    }

    pub fn with_search(&self, search: impl Into<String>) -> Self {
        Self {
            search: search.into(),
            ..self.clone()
        }
    }

    pub fn with_hash(&self, hash: impl Into<String>) -> Self {
        Self {
            hash: hash.into(),
            ..self.clone()
        }
    }

    /// The redirects the web router performs before a page renders.
    pub fn canonicalized(&self) -> Self {
        let path = self.pathname.as_str();
        if path == "/settings" {
            return self.with_pathname("/settings/general");
        }
        if let Some(rest) = path.strip_prefix("/threads/") {
            let segments: Vec<&str> = rest.split('/').collect();
            if segments.len() == 2 && !segments[0].is_empty() && !segments[1].is_empty() {
                return self.with_pathname(format!("/{}/{}", segments[0], segments[1]));
            }
        }
        if let Some(key) = path.strip_prefix("/projects/")
            && !key.is_empty()
            && !key.contains('/')
        {
            return Self {
                pathname: "/settings/projects".to_string(),
                search: format!("project={}", encode_query_component(key)),
                hash: String::new(),
            };
        }
        let renamed = match path {
            "/settings/integrations" => Some("/settings/browser"),
            "/settings/storage" => Some("/settings/maintenance"),
            "/settings/beta" => Some("/settings/labs"),
            _ => None,
        };
        if let Some(target) = renamed {
            return self.with_pathname(target);
        }
        if let Some(rest) = path.strip_prefix("/agents/") {
            let segments: Vec<&str> = rest.split('/').collect();
            if segments.len() == 2 && segments[1] == "edit" && !segments[0].is_empty() {
                return Self {
                    pathname: "/agents".to_string(),
                    search: String::new(),
                    hash: String::new(),
                };
            }
        }
        if is_split_settings_path(path) {
            let moved = match self.hash.as_str() {
                "authorized-clients" => Some("/settings/access"),
                "text-generation" => Some("/settings/threads"),
                "about" => Some("/settings/about"),
                _ => None,
            };
            if let Some(target) = moved {
                return self.with_pathname(target);
            }
        }
        self.clone()
    }

    /// Port of `apps/web/src/customSchemePages.ts:isChatPathname`.
    pub fn is_chat_pathname(&self) -> bool {
        is_chat_pathname(&self.pathname)
    }

    /// Port of `isAppModalPage`: Settings, Usage and the agent/team create frames
    /// open over the last main-app view.
    pub fn is_app_modal_page(&self) -> bool {
        is_app_modal_page(&self.pathname)
    }

    /// Port of `isSidebarUtilityPage`: these pages keep the previous main app view
    /// for the sidebar footer's back button.
    pub fn is_sidebar_utility_page(&self) -> bool {
        is_sidebar_utility_page(&self.pathname)
    }

    /// Port of `SHELL_LESS_PATHS` in `mainAppLocation.ts`.
    pub fn is_shell_less(&self) -> bool {
        is_shell_less_path(&self.pathname)
    }

    /// Whether AppSidebarLayout shows the thread sidebar on this route.
    pub fn shows_thread_sidebar(&self) -> bool {
        !hides_thread_sidebar(&self.pathname)
    }

    /// The thread or draft a title-bar action can act on (AppMenubar's `threadId ||
    /// draftId` params).
    pub fn has_thread(&self) -> bool {
        let clean = trim_trailing_slash(&self.pathname);
        let segments: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() == 2 && segments[0] == "draft" {
            return true;
        }
        segments.len() == 2 && !is_non_chat_segment(segments[0])
    }

    /// A chat, sent or new: the pages that have panels and terminals.
    pub fn is_chat(&self) -> bool {
        self.has_thread() || matches!(self.pathname(), "/" | "/new")
    }

    /// Read one query value, percent-decoding `+` as space. Only used for the
    /// handful of routes whose page depends on a query key.
    pub fn query_value(&self, key: &str) -> Option<String> {
        for pair in self.search.split('&') {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            if name == key {
                return Some(decode_query_component(value));
            }
        }
        None
    }

    pub fn has_query_key(&self, key: &str) -> bool {
        self.query_value(key).is_some()
    }

    /// Thread or draft target for route-reveal and modal returns:
    /// `("environmentId", "threadId")` or `("draft", draftId)`.
    pub fn thread_target(&self) -> Option<ThreadRouteTarget> {
        let clean = trim_trailing_slash(&self.pathname);
        let segments: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() == 2 && segments[0] == "draft" {
            return Some(ThreadRouteTarget::Draft {
                draft_id: segments[1].to_string(),
            });
        }
        if segments.len() == 2 && !is_non_chat_segment(segments[0]) {
            return Some(ThreadRouteTarget::Server {
                environment_id: segments[0].to_string(),
                thread_id: segments[1].to_string(),
            });
        }
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadRouteTarget {
    Server {
        environment_id: String,
        thread_id: String,
    },
    Draft {
        draft_id: String,
    },
}

pub fn is_chat_pathname(pathname: &str) -> bool {
    let clean = trim_trailing_slash(pathname);
    if clean == "/" || clean == "/new" {
        return true;
    }
    for prefix in ["/threads", "/draft", "/linked", "/projects"] {
        if clean == prefix || clean.starts_with(&format!("{prefix}/")) {
            return true;
        }
    }
    let segments: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    segments.len() == 2 && !is_non_chat_segment(segments[0])
}

pub fn normalize_route_scope(pathname: &str) -> String {
    let segment = pathname.split('/').nth(1).unwrap_or("");
    if is_non_chat_segment(segment) {
        format!("/{segment}")
    } else {
        "/".to_string()
    }
}

fn is_non_chat_segment(segment: &str) -> bool {
    matches!(
        segment,
        "approve-agent"
            | "connect"
            | "connect-agent"
            | "guest"
            | "issues"
            | "marketplace"
            | "pair"
            | "pull-requests"
            | "settings"
            | "usage"
            | "welcome"
            | "workflows"
            | "agents"
    )
}

/// What a modal page is called that is a window of its own, without the frame of Settings.
pub fn own_window_label(route: &Route) -> Option<&'static str> {
    let pathname = route.pathname();
    if pathname == "/usage" {
        Some("Usage")
    } else if pathname == "/agents/new" {
        let is_team = route.query_value("type").as_deref() == Some("team");
        Some(if is_team { "New team" } else { "New agent" })
    } else if pathname.starts_with("/agents/") && is_app_modal_page(pathname) {
        Some("Team settings")
    } else {
        None
    }
}

pub fn is_app_modal_page(pathname: &str) -> bool {
    pathname == "/settings"
        || pathname.starts_with("/settings/")
        || pathname == "/usage"
        || pathname == "/agents/new"
        || (pathname.starts_with("/agents/teams/") && pathname.ends_with("/settings"))
}

pub fn is_sidebar_utility_page(pathname: &str) -> bool {
    pathname.starts_with("/projects/")
        || pathname == "/pull-requests"
        || pathname == "/issues"
        || pathname == "/workflows"
}

pub fn is_shell_less_path(pathname: &str) -> bool {
    matches!(pathname, "/pair" | "/connect" | "/connect-agent" | "/guest")
}

pub fn hides_thread_sidebar(pathname: &str) -> bool {
    pathname == "/marketplace"
        || pathname.starts_with("/agents")
        || pathname == "/pull-requests"
        || pathname == "/issues"
}

fn is_split_settings_path(pathname: &str) -> bool {
    matches!(
        pathname,
        "/settings/general"
            | "/settings/appearance"
            | "/settings/source-control"
            | "/settings/connections"
            | "/settings/integrations"
            | "/settings/storage"
            | "/settings/beta"
    )
}

fn trim_trailing_slash(pathname: &str) -> &str {
    let trimmed = pathname.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

fn encode_query_component(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn decode_query_component(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let high = hex_value(bytes[index + 1]);
                let low = hex_value(bytes[index + 2]);
                if let (Some(high), Some(low)) = (high, low) {
                    decoded.push((high << 4) | low);
                    index += 3;
                } else {
                    decoded.push(b'%');
                    index += 1;
                }
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_paths_and_full_urls() {
        assert_eq!(Route::parse("").href(), "/");
        assert_eq!(Route::parse("settings/general").href(), "/settings/general");
        assert_eq!(
            Route::parse("http://127.0.0.1:3773/agents?x=1#top").href(),
            "/agents?x=1#top"
        );
        assert_eq!(Route::parse("https://host").href(), "/");
        let route = Route::parse("/settings/projects?project=a&machine=b#row");
        assert_eq!(route.pathname(), "/settings/projects");
        assert_eq!(route.search(), "project=a&machine=b");
        assert_eq!(route.hash(), "row");
        assert_eq!(route.query_value("project").as_deref(), Some("a"));
    }

    #[test]
    fn canonicalises_web_redirects() {
        assert_eq!(Route::canonical("/settings").href(), "/settings/general");
        assert_eq!(
            Route::canonical("/threads/env-1/thread-2").href(),
            "/env-1/thread-2"
        );
        assert_eq!(
            Route::canonical("/projects/proj%20one").href(),
            "/settings/projects?project=proj%2520one"
        );
        assert_eq!(
            Route::canonical("/projects/proj-one").href(),
            "/settings/projects?project=proj-one"
        );
        assert_eq!(
            Route::canonical("/settings/integrations").href(),
            "/settings/browser"
        );
        assert_eq!(
            Route::canonical("/settings/storage").href(),
            "/settings/maintenance"
        );
        assert_eq!(Route::canonical("/settings/beta").href(), "/settings/labs");
        assert_eq!(
            Route::canonical("/settings/general#authorized-clients").pathname(),
            "/settings/access"
        );
        assert_eq!(
            Route::canonical("/settings/general#text-generation").pathname(),
            "/settings/threads"
        );
        assert_eq!(Route::canonical("/agents/agent-1/edit").href(), "/agents");
    }

    #[test]
    fn matches_web_route_predicates() {
        assert!(Route::parse("/").is_chat_pathname());
        assert!(Route::parse("/new").is_chat_pathname());
        assert!(Route::parse("/env-1/thread-2").is_chat_pathname());
        assert!(Route::parse("/draft/abc").is_chat_pathname());
        assert!(Route::parse("/threads/env-1/thread-2").is_chat_pathname());
        assert!(Route::parse("/linked/a/b/c").is_chat_pathname());
        assert!(!Route::parse("/agents").is_chat_pathname());
        assert!(!Route::parse("/settings/general").is_chat_pathname());
        assert!(!Route::parse("/marketplace").is_chat_pathname());
        assert!(!Route::parse("/usage").is_chat_pathname());
        assert!(Route::parse("/settings/general").is_app_modal_page());
        assert!(Route::parse("/usage").is_app_modal_page());
        assert!(Route::parse("/agents/new").is_app_modal_page());
        assert!(Route::parse("/agents/teams/t/settings").is_app_modal_page());
        assert!(!Route::parse("/agents").is_app_modal_page());
        assert!(Route::parse("/pull-requests").is_sidebar_utility_page());
        assert!(Route::parse("/issues").is_sidebar_utility_page());
        assert!(Route::parse("/workflows").is_sidebar_utility_page());
        assert!(Route::parse("/projects/x").is_sidebar_utility_page());
        assert!(!Route::parse("/").is_sidebar_utility_page());
        assert!(Route::parse("/pair").is_shell_less());
        assert!(Route::parse("/connect").is_shell_less());
        assert!(Route::parse("/connect-agent").is_shell_less());
        assert!(Route::parse("/guest").is_shell_less());
        assert!(!Route::parse("/approve-agent").is_shell_less());
        assert!(!Route::parse("/marketplace").shows_thread_sidebar());
        assert!(!Route::parse("/agents").shows_thread_sidebar());
        assert!(!Route::parse("/agents/new").shows_thread_sidebar());
        assert!(!Route::parse("/pull-requests").shows_thread_sidebar());
        assert!(!Route::parse("/issues").shows_thread_sidebar());
        assert!(Route::parse("/").shows_thread_sidebar());
    }

    #[test]
    fn reports_thread_targets() {
        assert_eq!(
            Route::parse("/env-1/thread-2").thread_target(),
            Some(ThreadRouteTarget::Server {
                environment_id: "env-1".to_string(),
                thread_id: "thread-2".to_string(),
            })
        );
        assert_eq!(
            Route::parse("/draft/d-1").thread_target(),
            Some(ThreadRouteTarget::Draft {
                draft_id: "d-1".to_string(),
            })
        );
        assert_eq!(Route::parse("/agents").thread_target(), None);
        assert_eq!(Route::parse("/env-1/thread-2/").thread_target(), {
            Some(ThreadRouteTarget::Server {
                environment_id: "env-1".to_string(),
                thread_id: "thread-2".to_string(),
            })
        });
        assert!(Route::parse("/env-1/thread-2").has_thread());
        assert!(Route::parse("/draft/d-1").has_thread());
        assert!(!Route::parse("/new").has_thread());
        assert!(!Route::parse("/linked/a/b/c").has_thread());
        assert!(!Route::parse("/agents").has_thread());
    }

    #[test]
    fn a_sent_and_a_new_chat_have_terminals() {
        for page in [
            "/",
            "/new",
            "/new?project=a",
            "/draft/d-1",
            "/env-1/thread-2",
        ] {
            assert!(Route::parse(page).is_chat(), "{page}");
        }
        for page in [
            "/agents",
            "/settings/general",
            "/usage",
            "/pull-requests",
            "/marketplace",
        ] {
            assert!(!Route::parse(page).is_chat(), "{page}");
        }
    }

    #[test]
    fn only_settings_pages_get_the_frame_of_settings() {
        let label = |page| own_window_label(&Route::parse(page));
        assert_eq!(label("/agents/new?type=agent&groupId=a"), Some("New agent"));
        assert_eq!(
            label("/agents/new?type=team&template=software-dev"),
            Some("New team")
        );
        assert_eq!(label("/agents/teams/a/settings"), Some("Team settings"));
        assert_eq!(label("/usage"), Some("Usage"));
        assert_eq!(label("/settings"), None);
        assert_eq!(label("/settings/projects?project=a"), None);
    }

    #[test]
    fn normalizes_route_scopes() {
        assert_eq!(normalize_route_scope("/marketplace/x"), "/marketplace");
        assert_eq!(normalize_route_scope("/settings/general"), "/settings");
        assert_eq!(normalize_route_scope("/env-1/thread-2"), "/");
        assert_eq!(normalize_route_scope("/"), "/");
    }
}
