//! The entries of the settings sidebar and its search, ported from `settingsSearch.ts`.
//! `search.json` is that file's `SETTINGS_SEARCH_ITEMS` without the keybinding rows, which are
//! made from the commands the app knows.

use std::sync::LazyLock;

use gpui_kit::assets::IconName;
use serde_json::{Value, json};

use super::strings as s;
use crate::screens::settings::keybindings::{COMMANDS, DEFAULTS, command_label};

pub struct Group {
    pub heading: &'static str,
    /// Set apart by space alone; the heading is only read out.
    pub heading_hidden: bool,
    pub paths: &'static [&'static str],
}

const SECRETS_PATH: &str = "/settings/secrets";

pub const GROUPS: &[Group] = &[
    Group {
        heading: s::PREFERENCES,
        heading_hidden: true,
        paths: &[
            "/settings/general",
            "/settings/appearance",
            "/settings/chat",
            "/settings/diffs",
            "/settings/keybindings",
            "/settings/voice",
            "/settings/snap-shot",
        ],
    },
    Group {
        heading: s::AGENTS,
        heading_hidden: false,
        paths: &[
            "/settings/providers",
            "/settings/agent-profiles",
            "/settings/skills",
            "/settings/inference",
            "/settings/threads",
            "/settings/browser",
            "/settings/devices",
            "/settings/scheduled-tasks",
        ],
    },
    Group {
        heading: s::CODE,
        heading_hidden: false,
        paths: &[
            "/settings/projects",
            "/settings/source-control",
            "/settings/worktrees",
        ],
    },
    Group {
        heading: s::CONNECTIONS,
        heading_hidden: false,
        paths: &["/settings/connections", "/settings/access", SECRETS_PATH],
    },
    Group {
        heading: s::MORE,
        heading_hidden: true,
        paths: &[
            "/settings/maintenance",
            "/settings/labs",
            "/settings/about",
            "/settings/archived",
        ],
    },
];

pub fn label(path: &str) -> Option<&'static str> {
    Some(match path {
        "/settings/general" => s::GENERAL,
        "/settings/appearance" => s::APPEARANCE,
        "/settings/chat" => s::CHAT,
        "/settings/diffs" => s::DIFFS,
        "/settings/keybindings" => s::KEYBINDINGS,
        "/settings/voice" => s::VOICE,
        "/settings/snap-shot" => s::SNAP_SHOTS,
        "/settings/providers" => s::PROVIDERS,
        "/settings/agent-profiles" => s::AGENT_PROFILES,
        "/settings/skills" => s::SKILLS,
        "/settings/inference" => s::INFERENCE,
        "/settings/threads" => s::THREADS,
        "/settings/browser" => s::BROWSER,
        "/settings/devices" => s::DEVICES,
        "/settings/scheduled-tasks" => s::SCHEDULED_TASKS,
        "/settings/projects" => s::PROJECTS,
        "/settings/source-control" => s::SOURCE_CONTROL,
        "/settings/worktrees" => s::WORKTREES,
        "/settings/connections" => s::ENVIRONMENTS,
        "/settings/access" => s::ACCESS,
        SECRETS_PATH => s::SECRETS,
        "/settings/maintenance" => s::MAINTENANCE,
        "/settings/labs" => s::LABS,
        "/settings/about" => s::ABOUT,
        "/settings/archived" => s::ARCHIVE,
        "/settings/diagnostics" => s::DIAGNOSTICS,
        "/settings/open-source-licenses" => s::LICENSES,
        _ => return None,
    })
}

/// `None` for SnapShots, whose shape the kit lacks.
pub fn icon(path: &str) -> Option<IconName> {
    Some(match path {
        "/settings/general" => IconName::Settings2,
        "/settings/diagnostics" | "/settings/maintenance" => IconName::Wrench,
        "/settings/voice" => IconName::Mic,
        "/settings/appearance" => IconName::Palette,
        "/settings/chat" => IconName::MessageSquareText,
        "/settings/diffs" => IconName::FileDiff,
        "/settings/projects" => IconName::PanelsTopLeft,
        "/settings/keybindings" => IconName::Keyboard,
        "/settings/providers" => IconName::Bot,
        "/settings/agent-profiles" => IconName::UserRoundCog,
        "/settings/skills" => IconName::Blocks,
        "/settings/inference" => IconName::Cpu,
        "/settings/threads" => IconName::MessagesSquare,
        "/settings/browser" => IconName::Globe,
        "/settings/devices" => IconName::Smartphone,
        "/settings/scheduled-tasks" => IconName::CalendarClock,
        "/settings/source-control" => IconName::GitBranch,
        "/settings/worktrees" => IconName::FolderTree,
        "/settings/connections" => IconName::Server,
        "/settings/access" => IconName::ShieldCheck,
        SECRETS_PATH => IconName::KeyRound,
        "/settings/labs" => IconName::FlaskConical,
        "/settings/about" => IconName::Info,
        "/settings/archived" => IconName::Archive,
        _ => return None,
    })
}

/// Whether the entry of `path` is the chosen one; pages without an entry light their parent.
pub fn is_active(pathname: &str, path: &str) -> bool {
    let active = match pathname {
        "/settings/diagnostics" => "/settings/maintenance",
        "/settings/open-source-licenses" => "/settings/about",
        other => other,
    };
    active
        .strip_prefix(path)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// What the server and this computer offer.
#[derive(Clone, Copy, Default)]
pub struct Availability {
    pub environment: bool,
    pub secret_providers: bool,
    pub fast_worktree_checkout: bool,
    pub text_generators: bool,
}

impl Availability {
    pub fn from_config(config: Option<&Value>) -> Self {
        let Some(config) = config else {
            return Self::default();
        };
        Self {
            environment: true,
            secret_providers: config["featureFlags"]["secretProviders"] == true,
            fast_worktree_checkout: config["environment"]["capabilities"]["fastWorktreeCheckout"]
                == true,
            text_generators: config["managedPolicy"]["limits"]["providers"]["allowedDrivers"]
                .is_null(),
        }
    }

    /// The paths of a group that exist here.
    pub fn paths(self, group: &Group) -> impl Iterator<Item = &'static str> {
        group
            .paths
            .iter()
            .copied()
            .filter(move |path| *path != SECRETS_PATH || self.secret_providers)
    }

    fn offers(self, item: &Value) -> bool {
        let is = |flag: &str| item[flag] == true;
        let needs_server = [
            "environmentOnly",
            "providerSettingsOnly",
            "localBackendManagementOnly",
            "primaryEnvironmentOnly",
            "requiresThreadAutoSettlement",
        ];
        // The app has no cloud link, tunnel, peer link or WSL rows.
        let absent = [
            "cloudOnly",
            "wslAvailableOnly",
            "managedTunnelOnly",
            "peerLinksOnly",
        ];
        (self.environment || !needs_server.into_iter().any(is))
            && !absent.into_iter().any(is)
            && (!is("fastWorktreeCheckoutOnly") || self.fast_worktree_checkout)
            && (!is("textGeneratorsOnly") || self.text_generators)
            && (!is("secretProvidersOnly") || self.secret_providers)
            && (!is("macOnly") || cfg!(target_os = "macos"))
            && (!is("notMac") || !cfg!(target_os = "macos"))
            && (!is("windowsOnly") || cfg!(windows))
    }
}

/// Entries of `search.json` the search here leaves out, each with why the page has no such row.
/// A result must not lead to a page without its setting.
pub const NOT_BUILT: &[(&str, &str)] = &[
    ("cli-command", "the app installs no `t3` command"),
    (
        "font-smoothing",
        "the toolkit offers no choice of text smoothing",
    ),
    ("html-preview-width", "no HTML preview is drawn in the chat"),
    ("math-rendering", "Markdown here typesets no math"),
    ("panel-animations", "panels open at once, without animation"),
    (
        "setting-glass-opacity",
        "nothing here is drawn as blurred glass",
    ),
    (
        "transcription-test",
        "the voice page has no trial of a model",
    ),
    (
        "update-track",
        "an installed copy follows the track of its own version",
    ),
    ("wsl-backend", "the app has no WSL backend"),
];

static ITEMS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    let mut items: Vec<Value> =
        serde_json::from_str(include_str!("search.json")).unwrap_or_default();
    let mut commands: Vec<(String, &str)> = COMMANDS
        .iter()
        .map(|command| (command_label(command), *command))
        .collect();
    commands.sort();
    items.extend(commands.into_iter().map(|(title, command)| {
        let keys = DEFAULTS.iter().filter(|(_, of, _)| *of == command);
        let mut terms: Vec<&str> = keys.map(|(key, _, _)| *key).collect();
        let unbound = terms.is_empty();
        terms.insert(0, command);
        let mut item = json!({
            "id": format!("keybinding-{command}"),
            "title": title,
            "to": "/settings/keybindings",
            "searchTerms": terms,
            "secondary": true,
        });
        if unbound {
            item["targetId"] = json!("keybindings");
        }
        item
    }));
    items
});

/// The settings that have a row here, as entries of `search.json`.
pub fn offered(available: Availability) -> impl Iterator<Item = &'static Value> {
    ITEMS.iter().filter(move |item| {
        available.offers(item) && !NOT_BUILT.iter().any(|(id, _)| item["id"] == *id)
    })
}

/// What the palette matches an entry by: its name, then its section and hidden words.
pub fn terms(item: &Value) -> Vec<&str> {
    let hidden = item["searchTerms"].as_array().into_iter().flatten();
    let path = item["to"].as_str().unwrap_or_default();
    let mut terms = vec![item["title"].as_str().unwrap_or_default()];
    terms.extend(label(path));
    terms.extend(hidden.filter_map(Value::as_str));
    terms
}

/// What the search calls the entry `id`.
pub fn title(id: &str) -> Option<&'static str> {
    let item = ITEMS.iter().find(|item| item["id"] == id)?;
    item["title"].as_str()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub title: &'static str,
    pub path: &'static str,
    /// The row of the page, as the address names it.
    pub target: &'static str,
}

fn normalize(text: &str) -> String {
    let text = text.to_lowercase();
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The settings `query` finds, the best first.
pub fn search(query: &str, available: Availability) -> Vec<Found> {
    let query = normalize(query);
    if query.is_empty() {
        return Vec::new();
    }
    let tokens: Vec<&str> = query.split(' ').collect();
    let mut found: Vec<(bool, u8, usize, Found)> = Vec::new();
    for (index, item) in offered(available).enumerate() {
        let (Some(name), Some(path)) = (item["title"].as_str(), item["to"].as_str()) else {
            continue;
        };
        let title = normalize(name);
        let terms = item["searchTerms"].as_array().into_iter().flatten();
        let mut fields = vec![title.clone(), normalize(label(path).unwrap_or_default())];
        fields.extend(terms.filter_map(Value::as_str).map(normalize));
        let has = |token: &&str| fields.iter().any(|field| field.contains(token));
        if !tokens.iter().all(has) {
            continue;
        }
        let rank = if title == query {
            5
        } else if title.starts_with(&query) {
            4
        } else if title.contains(&query) {
            3
        } else if tokens.iter().all(|token| title.contains(token)) {
            2
        } else {
            u8::from(has(&query.as_str()))
        };
        let target = item["targetId"].as_str().or(item["id"].as_str());
        let entry = Found {
            title: name,
            path,
            target: target.unwrap_or_default(),
        };
        found.push((item["secondary"] == true, rank, index, entry));
    }
    found.sort_by(|a, b| (a.0, b.1, a.2).cmp(&(b.0, a.1, b.2)));
    found.into_iter().map(|(.., entry)| entry).collect()
}
