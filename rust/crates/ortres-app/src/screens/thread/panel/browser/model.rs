//! The browser tab's rules without drawing: the thread's preview sessions, the local servers, what
//! a failed load says and where a point of the panel lies on the page.

use std::collections::BTreeMap;

use ortres_shared::preview::is_loopback_host;
use serde_json::Value;

use super::strings;

/// `PREVIEW_ZOOM_LEVELS`
const ZOOM_LEVELS: [f64; 17] = [
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];

/// `PreviewNavStatus`
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Nav {
    #[default]
    Idle,
    Loading {
        url: String,
    },
    Loaded {
        url: String,
    },
    Failed {
        url: String,
        code: i64,
        description: String,
        /// The id and name of the file the address gave instead of a page.
        download: Option<(String, String)>,
    },
}

impl Nav {
    pub fn url(&self) -> &str {
        match self {
            Self::Idle => "",
            Self::Loading { url } | Self::Loaded { url } | Self::Failed { url, .. } => url,
        }
    }

    fn read(value: &Value) -> Self {
        let url = text(value, "url");
        match value.get("_tag").and_then(Value::as_str) {
            Some("Loading") => Self::Loading { url },
            Some("Success") => Self::Loaded { url },
            Some("LoadFailed") => failure(url, value),
            _ => Self::Idle,
        }
    }
}

fn failure(url: String, value: &Value) -> Nav {
    Nav::Failed {
        url,
        code: value
            .get("code")
            .and_then(Value::as_i64)
            .unwrap_or_default(),
        description: text(value, "description"),
        download: value
            .get("download")
            .filter(|download| download.is_object())
            .map(|download| (text(download, "id"), text(download, "fileName"))),
    }
}

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// `PreviewSessionSnapshot`
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub tab_id: String,
    pub nav: Nav,
    pub title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    /// `PreviewViewportSetting`, as it goes back to the server.
    pub viewport: Value,
    pub color_scheme: String,
    pub zoom: f64,
    pub profile_id: String,
    /// The server draws it, so this app can show it.
    pub on_server: bool,
    /// The server opened it for its own use and asks for no tab.
    pub hidden: bool,
    /// The last request to show the tab.
    reveal_request: Option<String>,
    updated_at: String,
}

impl Session {
    pub fn read(value: &Value) -> Option<Self> {
        let tab_id = value.get("tabId")?.as_str()?.to_owned();
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let on_server = value.get("runtime").and_then(Value::as_str) == Some("server");
        Some(Self {
            tab_id,
            nav: value.get("navStatus").map(Nav::read).unwrap_or_default(),
            title: value
                .get("navStatus")
                .map(|nav| text(nav, "title"))
                .unwrap_or_default(),
            can_go_back: flag("canGoBack"),
            can_go_forward: flag("canGoForward"),
            viewport: value
                .get("viewport")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({ "_tag": "fill" })),
            color_scheme: value
                .get("colorScheme")
                .and_then(Value::as_str)
                .unwrap_or("system")
                .to_owned(),
            zoom: value
                .get("zoomFactor")
                .and_then(Value::as_f64)
                .unwrap_or(1.0),
            profile_id: value
                .get("profileId")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned(),
            on_server,
            hidden: on_server && value.get("reveal").and_then(Value::as_bool) == Some(false),
            reveal_request: value
                .get("revealRequest")
                .and_then(|request| request.get("id")?.as_str())
                .map(str::to_owned),
            updated_at: text(value, "updatedAt"),
        })
    }

    /// What the page's tab is called, `surfaceTitle`; empty leaves it the browser's name.
    pub fn label(&self) -> &str {
        match self.title.trim() {
            _ if self.nav == Nav::Idle => "",
            "" => host_of(self.nav.url()),
            title => title,
        }
    }

    pub fn fills(&self) -> bool {
        self.viewport.get("_tag").and_then(Value::as_str) == Some("fill")
    }

    /// The size of a viewport that is not the panel's own.
    pub fn fixed_size(&self) -> Option<(u32, u32)> {
        let number =
            |key: &str| u32::try_from(self.viewport.get(key).and_then(Value::as_u64)?).ok();
        Some((number("width")?, number("height")?))
    }
}

/// The next zoom level from `zoom`, `previewState`'s steps.
pub fn step_zoom(zoom: f64, up: bool) -> f64 {
    let at = ZOOM_LEVELS
        .iter()
        .position(|level| (level - zoom).abs() < 0.005)
        .unwrap_or(7);
    let next = if up {
        (at + 1).min(ZOOM_LEVELS.len() - 1)
    } else {
        at.saturating_sub(1)
    };
    ZOOM_LEVELS[next]
}

/// The preview sessions of one thread, `previewStateStore.ts`.
#[derive(Debug, Default)]
pub struct Sessions {
    sessions: BTreeMap<String, Session>,
    active: Option<String>,
    epoch: Value,
    revision: u64,
    /// The server has listed them; before that, a missing page is not a closed one.
    loaded: bool,
}

impl Sessions {
    pub fn active(&self) -> Option<&Session> {
        self.sessions.get(self.active.as_deref()?)
    }

    pub fn get(&self, tab_id: &str) -> Option<&Session> {
        self.sessions.get(tab_id)
    }

    pub fn all(&self) -> impl Iterator<Item = &Session> {
        self.sessions.values()
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn show(&mut self, tab_id: &str) {
        self.active = Some(tab_id.to_owned());
    }

    fn latest(&self) -> Option<String> {
        self.sessions
            .values()
            .max_by(|a, b| a.updated_at.cmp(&b.updated_at))
            .map(|session| session.tab_id.clone())
    }

    pub fn remove(&mut self, tab_id: &str) {
        self.sessions.remove(tab_id);
        if self.active.as_deref() == Some(tab_id) {
            self.active = self.latest();
        }
    }

    /// A session that `preview.open`, `resize` or `adjust` returned.
    pub fn put(&mut self, snapshot: &Value) {
        let Some(session) = Session::read(snapshot) else {
            return;
        };
        if self
            .sessions
            .get(&session.tab_id)
            .is_some_and(|held| held.updated_at > session.updated_at)
        {
            return;
        }
        self.active = Some(session.tab_id.clone());
        self.sessions.insert(session.tab_id.clone(), session);
    }

    /// Whether this event of the thread asks to show a page that was not shown for it yet
    /// (`freshlyRevealedServerTabs`). Ask before [`Self::apply`].
    pub fn reveals(&self, event: &Value, thread_id: &str) -> bool {
        let ours = event.get("threadId").and_then(Value::as_str) == Some(thread_id);
        let Some(snapshot) = event.get("snapshot").filter(|_| ours) else {
            return false;
        };
        let Some(session) = Session::read(snapshot) else {
            return false;
        };
        if !session.on_server || snapshot.get("reveal").and_then(Value::as_bool) != Some(true) {
            return false;
        }
        let opened = event.get("type").and_then(Value::as_str) == Some("opened");
        match self.sessions.get(&session.tab_id) {
            Some(held) if session.reveal_request.is_some() => {
                held.reveal_request != session.reveal_request
            }
            Some(_) => false,
            None => opened,
        }
    }

    /// The answer of `preview.list`.
    pub fn list(&mut self, result: &Value) {
        let epoch = result.get("serverEpoch").cloned().unwrap_or_default();
        let revision = result.get("revision").and_then(Value::as_u64).unwrap_or(0);
        let same = self.epoch == epoch;
        if same && revision < self.revision {
            return;
        }
        let listed = result.get("sessions").and_then(Value::as_array);
        self.sessions = listed
            .into_iter()
            .flatten()
            .filter_map(Session::read)
            .map(|session| (session.tab_id.clone(), session))
            .collect();
        if !self
            .active
            .as_ref()
            .is_some_and(|tab| self.sessions.contains_key(tab))
        {
            self.active = self.latest();
        }
        self.epoch = epoch;
        self.revision = revision;
        self.loaded = true;
    }

    /// One event of `subscribePreviewEvents`, when it belongs to `thread_id`.
    pub fn apply(&mut self, event: &Value, thread_id: &str) {
        if event.get("threadId").and_then(Value::as_str) != Some(thread_id) {
            return;
        }
        let epoch = event.get("serverEpoch").cloned().unwrap_or_default();
        let revision = event.get("revision").and_then(Value::as_u64).unwrap_or(0);
        if (!self.epoch.is_null() && epoch != self.epoch) || revision < self.revision {
            return;
        }
        let tab_id = text(event, "tabId");
        match event.get("type").and_then(Value::as_str) {
            Some(kind @ ("opened" | "navigated" | "resized")) => {
                let Some(session) = event.get("snapshot").and_then(Session::read) else {
                    return;
                };
                if kind == "opened" || self.active.is_none() {
                    self.active = Some(session.tab_id.clone());
                }
                self.sessions.insert(session.tab_id.clone(), session);
            }
            Some("failed") => {
                if let Some(session) = self.sessions.get_mut(&tab_id) {
                    session.nav = failure(text(event, "url"), event);
                }
            }
            Some("closed") => self.remove(&tab_id),
            _ => return,
        }
        self.epoch = epoch;
        self.revision = revision;
    }
}

/// A `DiscoveredLocalServer`.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalServer {
    pub title: String,
    pub address: String,
    pub url: String,
}

/// The host and port of an address on this computer; every name of it counts as one.
fn local_port(url: &str) -> Option<u64> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (host, port.parse().ok()?),
        _ => (authority, if scheme == "http" { 80 } else { 443 }),
    };
    (matches!(scheme, "http" | "https") && is_loopback_host(host)).then_some(port)
}

/// `boundConfiguredLocalServerUrls`: the project's script addresses the server may be asked for.
pub fn bounded_urls<'a>(urls: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut bounded = Vec::<String>::new();
    for url in urls {
        let fits = url.len() <= 2048 && url.trim() == url && local_port(url).is_some();
        if fits && bounded.len() < 32 && !bounded.iter().any(|held| held == url) {
            bounded.push(url.to_owned());
        }
    }
    bounded
}

/// The servers of a `DiscoveredLocalServerList`: those of the project's scripts first, then by
/// port.
pub fn local_servers(list: &Value, configured: &[String]) -> Vec<LocalServer> {
    // A server that does not ask configured addresses itself is opened at the written one.
    let probes = list.get("configuredUrlProbing").and_then(Value::as_bool) != Some(false);
    let mut servers: Vec<(bool, u64, LocalServer)> = list
        .get("servers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|server| {
            let port = server.get("port")?.as_u64()?;
            let host = server.get("host")?.as_str()?;
            let written = configured
                .iter()
                .find(|url| is_loopback_host(host) && local_port(url) == Some(port));
            let url = match written {
                Some(url) if !probes => url.clone(),
                _ => server.get("url")?.as_str()?.to_owned(),
            };
            let title = server
                .get("processName")
                .and_then(Value::as_str)
                .unwrap_or(strings::LISTENING);
            let server = LocalServer {
                title: title.to_owned(),
                address: format!("{host}:{port}"),
                url,
            };
            Some((written.is_none(), port, server))
        })
        .collect();
    servers.sort_by_key(|(scanned, port, _)| (*scanned, *port));
    servers.into_iter().map(|(_, _, server)| server).collect()
}

/// `just now`, `5m ago`, `3h ago`, `2d ago`.
pub fn ago(then_ms: i64, now_ms: i64) -> String {
    let minutes = (now_ms - then_ms).max(0) / 60_000;
    match minutes {
        0 => strings::JUST_NOW.to_owned(),
        1..60 => format!("{minutes}m ago"),
        60..1440 => format!("{}h ago", minutes / 60),
        _ => format!("{}d ago", minutes / 1440),
    }
}

/// `friendlyUnreachableReason`
pub fn friendly_reason(description: &str) -> &str {
    match description {
        "ERR_NAME_NOT_RESOLVED" | "ERR_NAME_RESOLUTION_FAILED" => "DNS address could not be found",
        "ERR_CONNECTION_REFUSED" => "Connection refused",
        "ERR_SOCKS_CONNECTION_FAILED" => "Could not reach this port on the environment",
        "ERR_CONNECTION_RESET" => "Connection was reset",
        "ERR_CONNECTION_CLOSED" => "Connection was closed",
        "ERR_CONNECTION_TIMED_OUT" | "ERR_TIMED_OUT" => "Connection timed out",
        "ERR_INTERNET_DISCONNECTED" => "No internet connection",
        "ERR_CERT_AUTHORITY_INVALID" => "Certificate authority is not trusted",
        "ERR_CERT_COMMON_NAME_INVALID" => "Certificate hostname mismatch",
        "ERR_CERT_DATE_INVALID" => "Certificate is expired or not yet valid",
        "ERR_TOO_MANY_REDIRECTS" => "Too many redirects",
        "" => strings::NETWORK_ERROR,
        other => other,
    }
}

/// The host of an address as a failed load names it.
pub fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    host.rsplit_once('@').map_or(host, |(_, host)| host)
}

/// Where a point of the panel lies on the page, which is drawn whole and centred.
pub fn page_point(
    position: (f32, f32),
    stage: (f32, f32, f32, f32),
    frame: (f32, f32),
    page: (f64, f64),
    clamp: bool,
) -> Option<(f64, f64)> {
    let (left, top, width, height) = stage;
    let fit = (width / frame.0).min(height / frame.1);
    let drawn = (frame.0 * fit, frame.1 * fit);
    if !(drawn.0 > 0. && drawn.1 > 0.) {
        return None;
    }
    let x = f64::from(position.0 - left - (width - drawn.0) / 2.) * (page.0 / f64::from(drawn.0));
    let y = f64::from(position.1 - top - (height - drawn.1) / 2.) * (page.1 / f64::from(drawn.1));
    let inside = x >= 0. && y >= 0. && x <= page.0 && y <= page.1;
    (inside || clamp).then(|| (x.clamp(0., page.0), y.clamp(0., page.1)))
}
