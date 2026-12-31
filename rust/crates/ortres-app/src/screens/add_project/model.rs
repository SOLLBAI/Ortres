//! The rules of adding a project: `client-runtime/operations/projects.ts`,
//! `state/projects.ts` and the source list of `CommandPalette.tsx`.

use ortres_paths::{
    is_absolute_path, is_explicit_relative_path, is_host_path, is_unc_path,
    is_windows_absolute_path, is_windows_drive_path, normalize_project_path_for_comparison,
    normalize_project_path_for_dispatch,
};
use ortres_shared::branch_names::new_project_folder_name;
use ortres_shared::clone_url::{clone_url_repository_path, is_scp_like_clone_url};
use serde_json::Value;

use super::strings;

/// A source control host, in the order of the web app's registry.
pub struct Host {
    pub kind: &'static str,
    /// The name in the list of sources.
    pub picker_label: &'static str,
    pub label: &'static str,
    pub path_hint: &'static str,
    pub https_by_default: bool,
    /// Whether a new repository can go to an account that the server does not name.
    pub owner: Owner,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Owner {
    /// The signed-in account, when the server names it.
    Account,
    /// Only with a named account.
    NamedAccount,
    /// The account does not say where a repository goes.
    None,
}

const fn host(
    kind: &'static str,
    label: &'static str,
    picker_label: &'static str,
    path_hint: &'static str,
    https_by_default: bool,
    owner: Owner,
) -> Host {
    Host {
        kind,
        picker_label,
        label,
        path_hint,
        https_by_default,
        owner,
    }
}

pub const HOSTS: [Host; 8] = [
    host(
        "github",
        "GitHub",
        "GitHub",
        "owner/repo",
        true,
        Owner::Account,
    ),
    host(
        "cursor-origin",
        "Cursor Origin",
        "Cursor Origin",
        "owner/repo",
        true,
        Owner::Account,
    ),
    host(
        "gitlab",
        "GitLab",
        "GitLab",
        "group/project",
        false,
        Owner::Account,
    ),
    host(
        "gitcafe",
        "GitCafe",
        "GitCafe",
        "owner/repo",
        false,
        Owner::NamedAccount,
    ),
    host(
        "tanstack-source",
        "TanStack Source",
        "TanStack Source",
        "owner/repo",
        true,
        Owner::Account,
    ),
    host(
        "forgejo",
        "Forgejo",
        "Forgejo / Gitea",
        "owner/repo",
        true,
        Owner::NamedAccount,
    ),
    host(
        "bitbucket",
        "Bitbucket",
        "Bitbucket",
        "workspace/repository",
        false,
        Owner::None,
    ),
    host(
        "azure-devops",
        "Azure DevOps",
        "Azure DevOps",
        "project/repository",
        false,
        Owner::None,
    ),
];

pub fn host_by_kind(kind: &str) -> Option<&'static Host> {
    HOSTS.iter().find(|host| host.kind == kind)
}

fn unix_root(value: &str) -> bool {
    value.starts_with('/')
}

fn windows_root(value: &str) -> bool {
    is_windows_drive_path(value) || is_unc_path(value)
}

fn separator(value: &str) -> char {
    if windows_root(value) {
        '\\'
    } else if unix_root(value) {
        '/'
    } else if value.contains('\\') {
        '\\'
    } else {
        '/'
    }
}

fn ends_with_separator(value: &str) -> bool {
    value.ends_with('/') || (!unix_root(value) && value.ends_with('\\'))
}

/// `ensureBrowseDirectoryPath`
pub fn directory_path(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() || ends_with_separator(trimmed) {
        return trimmed.to_owned();
    }
    format!("{trimmed}{}", separator(trimmed))
}

/// The root, the separator and the folders of an absolute path.
fn split_absolute(value: &str) -> Option<(String, char, Vec<&str>)> {
    if is_windows_drive_path(value) {
        let root = format!("{}\\", value.get(..2)?);
        let rest = value.get(root.len()..).unwrap_or_default();
        let segments = rest.split(['\\', '/']).filter(|part| !part.is_empty());
        return Some((root, '\\', segments.collect()));
    }
    if is_unc_path(value) {
        let mut segments: Vec<&str> = value
            .split(['\\', '/'])
            .filter(|part| !part.is_empty())
            .collect();
        if segments.len() < 2 {
            return None;
        }
        let root = format!("\\\\{}\\{}\\", segments[0], segments[1]);
        segments.drain(..2);
        return Some((root, '\\', segments));
    }
    let rest = value.strip_prefix('/')?;
    let segments = rest.split('/').filter(|part| !part.is_empty());
    Some(("/".to_owned(), '/', segments.collect()))
}

/// `getBrowseParentPath`
pub fn parent_path(value: &str) -> Option<String> {
    let trimmed = normalize_project_path_for_dispatch(value);
    if let Some((root, separator, segments)) = split_absolute(&trimmed) {
        let (_, parents) = segments.split_last()?;
        if parents.is_empty() {
            return Some(root);
        }
        return Some(format!(
            "{root}{}{separator}",
            parents.join(&separator.to_string())
        ));
    }
    let at = trimmed.rfind(['/', '\\'])?;
    trimmed.get(..=at).map(str::to_owned)
}

/// `inferProjectTitleFromPath`
pub fn project_title(value: &str) -> String {
    let normalized = normalize_project_path_for_dispatch(value);
    let last = match split_absolute(&normalized) {
        Some((_, _, segments)) => segments.last().map(|it| (*it).to_owned()),
        None => normalized
            .split(['/', '\\'])
            .rfind(|part| !part.is_empty())
            .map(str::to_owned),
    };
    last.unwrap_or(normalized)
}

/// `getAddProjectInitialQuery`
pub fn initial_path(base_directory: Option<&str>) -> String {
    let trimmed = base_directory.unwrap_or_default().trim();
    if trimmed.is_empty() {
        return "~/".to_owned();
    }
    let anchored = trimmed == "~"
        || is_absolute_path(trimmed)
        || trimmed.starts_with("~/")
        || is_explicit_relative_path(trimmed);
    if anchored {
        directory_path(trimmed)
    } else {
        directory_path(&format!("~/{trimmed}"))
    }
}

/// What the folder field asks for, as a path the server can add; the message when it cannot.
pub fn resolve_path(raw: &str, windows: bool) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if is_windows_absolute_path(trimmed) && !windows {
        return Err(strings::WINDOWS_PATHS_ONLY);
    }
    if is_explicit_relative_path(trimmed) {
        return Err(strings::RELATIVE_NEEDS_PROJECT);
    }
    Ok(normalize_project_path_for_dispatch(trimmed))
}

pub fn same_folder(left: &str, right: &str) -> bool {
    let left = normalize_project_path_for_comparison(left);
    !left.is_empty() && left == normalize_project_path_for_comparison(right)
}

/// `defaultHostCloneUrl`: `owner/name` on the first host.
fn shorthand_url(input: &str) -> Option<String> {
    let (owner, name) = input.split_once('/')?;
    let owner_ok = !owner.is_empty()
        && owner.len() <= 39
        && owner.starts_with(|first: char| first.is_ascii_alphanumeric())
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let name_ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !owner_ok || !name_ok {
        return None;
    }
    let end = if input.ends_with(".git") { "" } else { ".git" };
    Some(format!("https://github.com/{input}{end}"))
}

/// `normalizePastedCloneUrl`
pub fn pasted_clone_url(input: &str) -> String {
    let trimmed = input.trim();
    shorthand_url(trimmed)
        .or_else(|| page_repository_url(trimmed))
        .unwrap_or_else(|| trimmed.to_owned())
}

/// The repository of a web page's address, such as a file or branch page (`repositoryUrlFromPage`
/// of the built-in source control definitions). `None` when the address is not such a page.
fn page_repository_url(input: &str) -> Option<String> {
    let (scheme, rest) = input.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let rest = rest.split(['?', '#']).next()?;
    let (authority, path) = rest.split_once('/')?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    let host = host.to_ascii_lowercase();
    let labelled = |name: &str| host.split('.').any(|label| label == name);
    let parts: Vec<&str> = path.split('/').collect();
    let filled = |at: usize| parts.get(at).is_some_and(|part| !part.is_empty());
    // `owner/name/<tree|blob|src>/something`
    let two_below = |markers: &[&str]| {
        let found = parts.get(2).is_some_and(|part| markers.contains(part));
        (filled(0) && filled(1) && found && filled(3)).then_some(2)
    };
    let gitlab = || {
        let at = parts.iter().position(|part| *part == "-")?;
        (at >= 2 && parts.len() > at + 1 && (0..at).all(filled)).then_some(at)
    };
    let forgejo = || {
        let at = parts
            .windows(2)
            .position(|pair| pair[0] == "src" && matches!(pair[1], "branch" | "tag" | "commit"))?;
        (at >= 2 && filled(at + 2) && (0..at).all(filled)).then_some(at)
    };
    let clone_path = path.trim_end_matches('/').ends_with(".git");
    let length = if host == "github.com" || host.ends_with(".ghe.com") || labelled("github") {
        two_below(&["tree", "blob"])
    } else if host == "bitbucket.org" || host.ends_with(".bitbucket.org") || labelled("bitbucket") {
        two_below(&["src"])
    } else if host == "git.cafe" || host == "staging.git.cafe" {
        two_below(&["tree", "blob"])
    } else if host == "source.tanstack.com" {
        two_below(&["tree", "blob"]).filter(|_| parts[0].starts_with('@'))
    } else if labelled("gitlab") {
        gitlab()
    } else if host == "codeberg.org" || labelled("forgejo") || labelled("gitea") {
        forgejo().filter(|_| !clone_path)
    } else if clone_path || forgejo().is_some() {
        // On an unknown host a `src/branch` page may as well be a nested GitLab group.
        None
    } else {
        gitlab()
    }?;
    Some(format!(
        "{scheme}://{authority}/{}",
        parts[..length].join("/")
    ))
}

/// `getFilesystemBrowseTabCompletion`: the only match of what is typed, or as far as all the
/// matches agree. The flag says the name is a whole folder.
pub fn tab_completion(names: &[&str], typed: &str) -> Option<(String, bool)> {
    let query = typed.to_lowercase();
    let matching: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| name.to_lowercase().starts_with(&query))
        .collect();
    let (first, others) = matching.split_first()?;
    if others.is_empty() {
        return Some(((*first).to_owned(), true));
    }
    let mut prefix: Vec<char> = first.chars().collect();
    for name in others {
        let shared = prefix
            .iter()
            .zip(name.chars())
            .take_while(|(left, right)| left.to_lowercase().eq(right.to_lowercase()))
            .count();
        prefix.truncate(shared);
    }
    let name: String = prefix.into_iter().collect();
    (name.to_lowercase().len() > query.len()).then_some((name, false))
}

/// An `owner/` with no repository, which GitHub would answer with a plain failure.
pub fn is_incomplete_owner(kind: &str, input: &str) -> bool {
    let trimmed = input.trim();
    let owner = trimmed.trim_end_matches('/');
    kind == "github"
        && trimmed.ends_with('/')
        && !owner.is_empty()
        && owner.len() <= 39
        && owner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

/// `getCloneDirectoryName`
fn directory_name(remote: &str) -> String {
    let trimmed = remote.trim();
    let local =
        !trimmed.contains("://") && (is_host_path(trimmed) || is_explicit_relative_path(trimmed));
    let bare = if local {
        trimmed
    } else if is_scp_like_clone_url(trimmed) {
        trimmed.split('?').next().unwrap_or_default()
    } else {
        trimmed.split(['?', '#']).next().unwrap_or_default()
    };
    let after_scheme = bare.split_once("://");
    let has_host = after_scheme.is_some() || is_scp_like_clone_url(bare);
    let path = after_scheme.map_or(bare, |(_, rest)| rest);
    let segments: Vec<&str> = path
        .split(['/', '\\', ':'])
        .filter(|part| !part.trim().is_empty())
        .collect();
    let last = segments.last().map_or("", |last| last.trim());
    let only_port =
        segments.len() == 2 && !last.is_empty() && last.chars().all(|c| c.is_ascii_digit());
    if has_host && (segments.len() < 2 || only_port) {
        return String::new();
    }
    last.strip_suffix(".git").unwrap_or(last).to_owned()
}

/// Where a clone goes unless the user says otherwise: below `base`, as `<repo>` or, like ghq,
/// `<host>/<owner>/<repo>`.
pub fn clone_destination(base: &str, remote: &str, repository: Option<&str>, ghq: bool) -> String {
    let name = ghq
        .then(|| clone_url_repository_path(remote))
        .flatten()
        .unwrap_or_else(|| directory_name(repository.unwrap_or(remote)));
    if name.is_empty() {
        return base.to_owned();
    }
    let base = directory_path(base);
    if base.ends_with('\\') {
        format!("{base}{}", name.replace('/', "\\"))
    } else {
        format!("{base}{name}")
    }
}

/// The destination after a folder was opened below `browsed`: the clone keeps its own folder
/// at the end.
pub fn destination_below(folder: &str, leaf: &str) -> String {
    if leaf.is_empty() || project_title(folder) == leaf {
        return directory_path(folder);
    }
    format!("{}{leaf}", directory_path(folder))
}

/// The folder to list for a field's text: its own when it ends a folder, else the one above.
pub fn browse_directory(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed == "~" {
        return "~/".to_owned();
    }
    if ends_with_separator(trimmed) {
        return trimmed.to_owned();
    }
    match trimmed.rfind(['/', '\\']) {
        Some(at) => trimmed.get(..=at).unwrap_or_default().to_owned(),
        None => String::new(),
    }
}

/// What follows the listed folder in the field, which narrows the list.
pub fn browse_filter<'a>(path: &'a str, directory: &str) -> &'a str {
    path.trim().strip_prefix(directory).unwrap_or_default()
}

/// Whether a source can be used, and what to do when it cannot
/// (`buildAddProjectRemoteSourceReadiness`).
pub fn source_hint(discovery: Option<&Value>, kind: &str) -> Option<String> {
    let found = discovery
        .and_then(|found| found.get("sourceControlProviders")?.as_array())
        .and_then(|all| {
            all.iter()
                .find(|it| it.get("kind").and_then(Value::as_str) == Some(kind))
        });
    let Some(found) = found else {
        return Some(strings::PROVIDER_UNKNOWN.to_owned());
    };
    let text = |path: &str| found.pointer(path).and_then(Value::as_str);
    if text("/status") != Some("available") {
        return Some(text("/installHint").unwrap_or_default().to_owned());
    }
    if text("/auth/status") == Some("unauthenticated") {
        let label = text("/label").unwrap_or(kind);
        return Some(match text("/auth/detail/value") {
            Some(detail) => detail.to_owned(),
            None => strings::PROVIDER_SIGNED_OUT.replace("{provider}", label),
        });
    }
    None
}

/// The hosts Settings offers, the usable ones first, then by name.
pub fn offered_hosts(settings: Option<&Value>, discovery: Option<&Value>) -> Vec<&'static Host> {
    let offered = settings.and_then(|it| it.get("offeredSourceControlProviders"));
    let mut hosts: Vec<&Host> = HOSTS
        .iter()
        .filter(|host| {
            offered
                .and_then(|offered| offered.get(host.kind)?.as_bool())
                .unwrap_or(host.kind == HOSTS[0].kind)
        })
        .collect();
    hosts.sort_by_key(|host| {
        let unusable = source_hint(discovery, host.kind).is_some();
        (unusable, host.picker_label.to_lowercase())
    });
    hosts
}

/// A host a new project can publish to, and the account it goes under.
pub struct PublishTarget {
    pub host: &'static Host,
    pub owner: Option<String>,
}

/// `getNewProjectPublishTargets`
pub fn publish_targets(settings: Option<&Value>, discovery: Option<&Value>) -> Vec<PublishTarget> {
    let account = |kind: &str| {
        discovery?
            .get("sourceControlProviders")?
            .as_array()?
            .iter()
            .find(|it| it.get("kind").and_then(Value::as_str) == Some(kind))?
            .pointer("/auth/account/value")?
            .as_str()
            .map(str::to_owned)
    };
    let mut hosts = offered_hosts(settings, discovery);
    hosts.sort_by_key(|host| HOSTS.iter().position(|it| it.kind == host.kind));
    hosts
        .into_iter()
        .filter(|host| source_hint(discovery, host.kind).is_none())
        .filter_map(|host| {
            let owner = account(host.kind);
            match host.owner {
                Owner::Account => Some(PublishTarget { host, owner }),
                Owner::NamedAccount if owner.is_some() => Some(PublishTarget { host, owner }),
                Owner::NamedAccount | Owner::None => None,
            }
        })
        .collect()
}

/// `getNewProjectPathPreview`: where a project of this name would be made.
pub fn new_project_path(root: &str, name: &str) -> String {
    format!("{}{}", directory_path(root), new_project_folder_name(name))
}
