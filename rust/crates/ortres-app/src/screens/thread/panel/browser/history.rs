//! The addresses opened before, per project (`browserHistoryStore.ts`). They are kept in the
//! preferences under a name of this app's own, without the names and passwords of a URL.

use ortres_shared::preview::{is_loopback_host, normalize_preview_url};
use serde_json::{Map, Value, json};

pub const PREFERENCE: &str = "nativeBrowserHistory";
const MAX_ENTRIES: usize = 50;
const MAX_PROJECTS: usize = 20;
const MAX_URL_LENGTH: usize = 2048;
const MAX_TITLE_LENGTH: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Visit {
    pub url: String,
    pub title: Option<String>,
    /// Milliseconds since 1970.
    pub at: i64,
}

/// The scheme, the host with its port, and the rest of a URL, without a name and password.
fn parts(url: &str) -> Option<(&str, &str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, rest) = rest.split_at(end);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    Some((scheme, host, rest))
}

fn normalize(url: &str) -> Option<String> {
    let url = normalize_preview_url(url).ok()?;
    let (scheme, host, rest) = parts(&url)?;
    let url = format!("{scheme}://{host}{rest}");
    (url.len() <= MAX_URL_LENGTH).then_some(url)
}

/// What makes two addresses the same visit: every name of this computer is one.
fn key(url: &str) -> String {
    let Some((scheme, host, rest)) = parts(url) else {
        return url.to_owned();
    };
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => (name, port),
        _ => (host, ""),
    };
    let name = if is_loopback_host(name) || name == "0.0.0.0" {
        "local"
    } else {
        name
    };
    format!("{scheme}://{name}:{port}{rest}")
}

/// `host/path?search#hash`
pub fn label(url: &str) -> String {
    match parts(url) {
        Some((_, host, "/")) => host.to_owned(),
        Some((_, host, rest)) => format!("{host}{rest}"),
        None => url.to_owned(),
    }
}

/// The project's visits, the newest first.
pub fn read(stored: Option<&Value>, project: &str) -> Vec<Visit> {
    stored
        .and_then(|stored| stored.get(project)?.as_array())
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some(Visit {
                url: entry.get("url")?.as_str()?.to_owned(),
                title: entry
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                at: entry.get("at").and_then(Value::as_i64).unwrap_or(0),
            })
        })
        .collect()
}

/// The stored value with the project's visits replaced. The projects visited longest ago go.
pub fn write(stored: Option<&Value>, project: &str, visits: &[Visit]) -> Value {
    let mut projects = stored
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(Map::new);
    let entries = visits
        .iter()
        .map(|visit| json!({ "url": visit.url, "title": visit.title, "at": visit.at }));
    projects.insert(project.to_owned(), entries.collect());
    while projects.len() > MAX_PROJECTS {
        let newest = |entries: &Value| entries[0]["at"].as_i64().unwrap_or(0);
        let Some(oldest) = projects
            .iter()
            .min_by_key(|(_, entries)| newest(entries))
            .map(|(project, _)| project.clone())
        else {
            break;
        };
        projects.remove(&oldest);
    }
    Value::Object(projects)
}

/// Puts `url` first.
pub fn record(visits: &mut Vec<Visit>, url: &str, at: i64) {
    let Some(url) = normalize(url) else {
        return;
    };
    let wanted = key(&url);
    let held = visits
        .iter()
        .position(|visit| key(&visit.url) == wanted)
        .map(|index| visits.remove(index));
    visits.insert(
        0,
        Visit {
            url,
            title: held.and_then(|visit| visit.title),
            at,
        },
    );
    visits.truncate(MAX_ENTRIES);
}

/// Names the visit of `url` after the page. Whether anything changed.
pub fn name(visits: &mut [Visit], url: &str, title: &str) -> bool {
    let title: String = title.trim().chars().take(MAX_TITLE_LENGTH).collect();
    let Some(url) = normalize(url).filter(|_| !title.is_empty()) else {
        return false;
    };
    let wanted = key(url.trim_end_matches('/'));
    let found = visits
        .iter_mut()
        .find(|visit| key(visit.url.trim_end_matches('/')) == wanted);
    match found {
        Some(visit) if visit.title.as_deref() != Some(title.as_str()) => {
            visit.title = Some(title);
            true
        }
        _ => false,
    }
}
