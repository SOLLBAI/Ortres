//! Opens screens the native desktop app does not render yet in the web UI (B13, #1468).
//!
//! The native app only owns the core screens. Everything else keeps working by opening the web
//! app on the matching page. ortresd alone hands out a credential that signs the browser in; with any
//! other server callers pass `None`, and the web UI asks to pair.

use std::process::{Command, Stdio};

use thiserror::Error;

/// A screen the native desktop app can route to. Anything not ported to egui yet maps to its web
/// route here; the paths mirror `apps/web/src/routes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Screen {
    Home,
    Thread {
        environment_id: String,
        thread_id: String,
    },
    LinkedThread {
        via_environment_id: String,
        linked_environment_id: String,
        linked_thread_id: String,
    },
    NewThread,
    Draft {
        draft_id: String,
    },
    Project {
        project_key: String,
    },
    PullRequests,
    Issues,
    Tasks,
    Workflows,
    Usage,
    Marketplace,
    Agents,
    NewAgent,
    EditAgent {
        agent_id: String,
    },
    TeamSettings {
        group_id: String,
    },
    Settings(SettingsSection),
}

/// Settings sections rendered by `apps/web/src/routes/_chat.settings.*.tsx`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    Root,
    About,
    Access,
    AgentProfiles,
    Appearance,
    Archived,
    Beta,
    Browser,
    Chat,
    Connections,
    Devices,
    Diagnostics,
    Diffs,
    General,
    Inference,
    Integrations,
    Keybindings,
    Labs,
    Maintenance,
    OpenSourceLicenses,
    Projects,
    Providers,
    ScheduledTasks,
    Secrets,
    Skills,
    SnapShot,
    SourceControl,
    Storage,
    Threads,
    Voice,
    Worktrees,
}

impl SettingsSection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Root => "",
            Self::About => "about",
            Self::Access => "access",
            Self::AgentProfiles => "agent-profiles",
            Self::Appearance => "appearance",
            Self::Archived => "archived",
            Self::Beta => "beta",
            Self::Browser => "browser",
            Self::Chat => "chat",
            Self::Connections => "connections",
            Self::Devices => "devices",
            Self::Diagnostics => "diagnostics",
            Self::Diffs => "diffs",
            Self::General => "general",
            Self::Inference => "inference",
            Self::Integrations => "integrations",
            Self::Keybindings => "keybindings",
            Self::Labs => "labs",
            Self::Maintenance => "maintenance",
            Self::OpenSourceLicenses => "open-source-licenses",
            Self::Projects => "projects",
            Self::Providers => "providers",
            Self::ScheduledTasks => "scheduled-tasks",
            Self::Secrets => "secrets",
            Self::Skills => "skills",
            Self::SnapShot => "snap-shot",
            Self::SourceControl => "source-control",
            Self::Storage => "storage",
            Self::Threads => "threads",
            Self::Voice => "voice",
            Self::Worktrees => "worktrees",
        }
    }
}

/// Why a screen could not be handed to the web UI.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum WebFallbackError {
    #[error("web app URL must start with http:// or https://")]
    InvalidBaseUrl,
    #[error("could not open the browser; open {url} manually")]
    LaunchFailed { url: String },
}

/// Whether the native app renders `screen` itself. Nothing is ported yet: B3 (#1458) adds the
/// shell and later B issues add screens, and each new native screen is marked here. Every other
/// screen goes through [`open_unported`].
pub fn is_ported(_screen: &Screen) -> bool {
    false
}

/// The web app path for `screen`, without the base URL.
pub fn web_path(screen: &Screen) -> String {
    match screen {
        Screen::Home => "/".to_string(),
        Screen::Thread {
            environment_id,
            thread_id,
        } => format!(
            "/{}/{}",
            encode_path_segment(environment_id),
            encode_path_segment(thread_id)
        ),
        Screen::LinkedThread {
            via_environment_id,
            linked_environment_id,
            linked_thread_id,
        } => format!(
            "/linked/{}/{}/{}",
            encode_path_segment(via_environment_id),
            encode_path_segment(linked_environment_id),
            encode_path_segment(linked_thread_id)
        ),
        // `/new` only opens links that bring a prompt. The start page opens a new thread, or offers to
        // add the first project.
        Screen::NewThread => "/".to_string(),
        Screen::Draft { draft_id } => format!("/draft/{}", encode_path_segment(draft_id)),
        Screen::Project { project_key } => {
            format!("/projects/{}", encode_path_segment(project_key))
        }
        Screen::PullRequests => "/pull-requests".to_string(),
        Screen::Issues => "/issues".to_string(),
        Screen::Tasks => "/tasks".to_string(),
        Screen::Workflows => "/workflows".to_string(),
        Screen::Usage => "/usage".to_string(),
        Screen::Marketplace => "/marketplace".to_string(),
        Screen::Agents => "/agents".to_string(),
        Screen::NewAgent => "/agents/new".to_string(),
        Screen::EditAgent { agent_id } => {
            format!("/agents/{}/edit", encode_path_segment(agent_id))
        }
        Screen::TeamSettings { group_id } => {
            format!("/agents/teams/{}/settings", encode_path_segment(group_id))
        }
        Screen::Settings(SettingsSection::Root) => "/settings".to_string(),
        Screen::Settings(section) => format!("/settings/{}", section.as_str()),
    }
}

/// Builds the signed-in web UI URL for `screen`.
///
/// `credential` is the browser pairing credential, placed in the fragment as `#token=...` exactly
/// like `setPairingTokenOnUrl` in `packages/shared/src/remote.ts`. An empty credential is ignored.
pub fn web_url(
    base_url: &str,
    screen: &Screen,
    credential: Option<&str>,
) -> Result<String, WebFallbackError> {
    let base = normalize_base(base_url).ok_or(WebFallbackError::InvalidBaseUrl)?;
    let mut url = format!("{base}{}", web_path(screen));
    if let Some(token) = credential.map(str::trim).filter(|token| !token.is_empty()) {
        url.push_str("#token=");
        url.push_str(&encode_token(token));
    }
    Ok(url)
}

/// Opens `screen` in the user's browser and returns the URL that was opened.
///
/// When the browser cannot be started the error carries the URL so the UI can show it as a
/// fallback the user can copy.
pub fn open_unported(
    base_url: &str,
    screen: &Screen,
    credential: Option<&str>,
) -> Result<String, WebFallbackError> {
    let url = web_url(base_url, screen, credential)?;
    launch_in_browser(&url)?;
    Ok(url)
}

/// The clipboard-friendly message shown when a screen is opened in the web UI instead of natively.
pub fn fallback_message(url: &str) -> String {
    format!("This screen is not available in the native app yet. Open it in the web UI: {url}")
}

/// Starts the OS browser opener for `url` without waiting for it.
pub fn launch_in_browser(url: &str) -> Result<(), WebFallbackError> {
    let mut command = browser_command(url);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
        .spawn()
        .map(|_| ())
        .map_err(|_| WebFallbackError::LaunchFailed {
            url: url.to_string(),
        })
}

/// The platform command that hands `url` to the default browser.
pub fn browser_command(url: &str) -> Command {
    #[cfg(target_os = "windows")]
    {
        let mut command = Command::new("rundll32.exe");
        command.args(["url.dll,FileProtocolHandler", url]);
        command
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("open");
        command.arg(url);
        command
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let mut command = Command::new("xdg-open");
        command.arg(url);
        command
    }
}

fn normalize_base(base_url: &str) -> Option<&str> {
    let trimmed = base_url.trim().trim_end_matches('/');
    let scheme_end = trimmed.find("://")? + 3;
    let scheme = &trimmed[..scheme_end - 3];
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = &trimmed[scheme_end..];
    if authority.is_empty()
        || authority
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || matches!(ch, '?' | '#'))
    {
        return None;
    }
    Some(trimmed)
}

fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => push_percent_encoded(&mut encoded, byte),
        }
    }
    encoded
}

fn encode_token(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                encoded.push(char::from(byte));
            }
            b' ' => encoded.push('+'),
            _ => push_percent_encoded(&mut encoded, byte),
        }
    }
    encoded
}

fn push_percent_encoded(output: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    output.push('%');
    output.push(char::from(HEX[usize::from(byte >> 4)]));
    output.push(char::from(HEX[usize::from(byte & 0x0f)]));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread() -> Screen {
        Screen::Thread {
            environment_id: "env-1".to_string(),
            thread_id: "thread-2".to_string(),
        }
    }

    #[test]
    fn web_paths_match_web_routes() {
        assert_eq!(web_path(&Screen::Home), "/");
        assert_eq!(web_path(&thread()), "/env-1/thread-2");
        assert_eq!(web_path(&Screen::NewThread), "/");
        assert_eq!(
            web_path(&Screen::Draft {
                draft_id: "draft-1".to_string()
            }),
            "/draft/draft-1"
        );
        assert_eq!(
            web_path(&Screen::Project {
                project_key: "project-key".to_string()
            }),
            "/projects/project-key"
        );
        assert_eq!(web_path(&Screen::PullRequests), "/pull-requests");
        assert_eq!(web_path(&Screen::Issues), "/issues");
        assert_eq!(web_path(&Screen::Tasks), "/tasks");
        assert_eq!(web_path(&Screen::Workflows), "/workflows");
        assert_eq!(web_path(&Screen::Usage), "/usage");
        assert_eq!(web_path(&Screen::Marketplace), "/marketplace");
        assert_eq!(web_path(&Screen::Agents), "/agents");
        assert_eq!(web_path(&Screen::NewAgent), "/agents/new");
        assert_eq!(
            web_path(&Screen::EditAgent {
                agent_id: "agent-1".to_string()
            }),
            "/agents/agent-1/edit"
        );
        assert_eq!(
            web_path(&Screen::TeamSettings {
                group_id: "group-1".to_string()
            }),
            "/agents/teams/group-1/settings"
        );
        assert_eq!(
            web_path(&Screen::Settings(SettingsSection::Root)),
            "/settings"
        );
        assert_eq!(
            web_path(&Screen::Settings(SettingsSection::AgentProfiles)),
            "/settings/agent-profiles"
        );
        assert_eq!(
            web_path(&Screen::Settings(SettingsSection::SourceControl)),
            "/settings/source-control"
        );
        assert_eq!(
            web_path(&Screen::LinkedThread {
                via_environment_id: "via".to_string(),
                linked_environment_id: "remote".to_string(),
                linked_thread_id: "thread".to_string(),
            }),
            "/linked/via/remote/thread"
        );
    }

    #[test]
    fn web_paths_encode_dynamic_segments() {
        let screen = Screen::Thread {
            environment_id: "env/one".to_string(),
            thread_id: "thread two?#".to_string(),
        };
        assert_eq!(web_path(&screen), "/env%2Fone/thread%20two%3F%23");
    }

    #[test]
    fn web_url_trims_base_and_adds_token_fragment() {
        assert_eq!(
            web_url("http://127.0.0.1:3773/", &thread(), Some("pair-code")),
            Ok("http://127.0.0.1:3773/env-1/thread-2#token=pair-code".to_string())
        );
        assert_eq!(
            web_url("https://host.example.ts.net", &Screen::PullRequests, None),
            Ok("https://host.example.ts.net/pull-requests".to_string())
        );
        assert_eq!(
            web_url("https://host.example.ts.net/", &Screen::Home, Some("  ")),
            Ok("https://host.example.ts.net/".to_string())
        );
    }

    #[test]
    fn web_url_encodes_token_like_url_search_params() {
        assert_eq!(
            web_url("https://host.example.test", &Screen::Home, Some("a b+c&d")),
            Ok("https://host.example.test/#token=a+b%2Bc%26d".to_string())
        );
    }

    #[test]
    fn web_url_rejects_unsafe_bases() {
        for base in [
            "",
            "localhost:3773",
            "ftp://host.example.test",
            "file:///tmp/index.html",
            "javascript://alert(1)",
            "https://",
            "https://host.example.test/has space",
            "https://host.example.test/?x=1",
            "https://host.example.test/#frag",
        ] {
            assert!(
                matches!(
                    web_url(base, &Screen::Home, None),
                    Err(WebFallbackError::InvalidBaseUrl)
                ),
                "expected {base:?} to be rejected"
            );
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn browser_command_hands_url_as_one_argument() {
        let command = browser_command("http://127.0.0.1:3773/pull-requests#token=abc");
        assert_eq!(command.get_program(), "rundll32.exe");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec![
                "url.dll,FileProtocolHandler",
                "http://127.0.0.1:3773/pull-requests#token=abc"
            ]
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn browser_command_hands_url_as_one_argument() {
        let command = browser_command("http://127.0.0.1:3773/pull-requests#token=abc");
        let expected = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        assert_eq!(command.get_program(), expected);
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec!["http://127.0.0.1:3773/pull-requests#token=abc"]
        );
    }

    #[test]
    fn open_unported_validates_before_launching() {
        assert_eq!(
            open_unported("ftp://host.example.test", &Screen::Home, None),
            Err(WebFallbackError::InvalidBaseUrl)
        );
    }

    #[test]
    fn fallback_message_includes_the_web_url() {
        let message = fallback_message("https://host.example.test/settings/providers");
        assert!(message.contains("https://host.example.test/settings/providers"));
    }

    #[test]
    fn nothing_is_ported_yet() {
        assert!(!is_ported(&Screen::Home));
        assert!(!is_ported(&thread()));
        assert!(!is_ported(&Screen::Settings(SettingsSection::Root)));
    }
}
