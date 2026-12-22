#![allow(dead_code)]

//! Port of `packages/shared/src/shell.ts` lines 605–926: command resolution cache, PATH directory
//! listings and the resolver cache ids.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

pub const COMMAND_RESOLUTION_CACHE_MAX_ENTRIES: usize = 512;
pub const COMMAND_RESOLUTION_CACHE_KEY_SEPARATOR: &str = "\0";
const COMMAND_RESOLUTION_CACHE_TTL_NANOS: i128 = 30_000_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct CommandResolutionCacheEntry {
    pub resolved_path: Option<String>,
    pub expires_at_nanos: i128,
}

/// `CommandResolutionCache` (insertion-ordered map; the oldest key is evicted first).
pub type CommandResolutionCache = Vec<(String, CommandResolutionCacheEntry)>;

#[derive(Debug, Clone, PartialEq)]
pub struct PathDirectoryListing {
    /// `None` = unknown (undefined), `Some(None)` = directory missing (null), `Some(Some(ms))` = mtime.
    pub modified: Option<Option<f64>>,
    /// Lowercased entry names; `None` when the directory cannot be listed.
    pub names: Option<HashSet<String>>,
    pub reusable: bool,
}

pub const PATH_DIRECTORY_LISTINGS_MAX_ENTRIES: usize = 1024;
pub const PATH_DIRECTORY_SETTLE_MS: f64 = 2_000.0;
pub static NO_DIRECTORY_NAMES: LazyLock<HashSet<String>> = LazyLock::new(HashSet::new);
pub const LISTED_NAME_PATTERN: &str = r"^[\w.+-]*[\w+-]$";

fn matches_listed_name_pattern(candidate: &str) -> bool {
    !candidate.is_empty()
        && candidate
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-'))
        && !candidate.ends_with('.')
}

pub fn is_absent_from_listing(names: Option<&HashSet<String>>, candidate: &str) -> bool {
    names.is_some_and(|names| {
        matches_listed_name_pattern(candidate) && !names.contains(&candidate.to_lowercase())
    })
}

pub fn is_reusable_listing(
    directory: &str,
    modified: f64,
    listed_at_ms: f64,
    is_absolute: impl Fn(&str) -> bool,
) -> bool {
    is_absolute(directory) && listed_at_ms - modified >= PATH_DIRECTORY_SETTLE_MS
}

fn now_millis() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64)
        .unwrap_or(0.0)
}

fn file_mtime_ms(metadata: &std::fs::Metadata) -> Option<f64> {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as f64)
}

fn directory_mtime(directory: &str) -> Option<Option<f64>> {
    match std::fs::metadata(directory) {
        Ok(metadata) if metadata.is_dir() => Some(file_mtime_ms(&metadata)),
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    }
}

pub(super) fn is_absolute_path(directory: &str) -> bool {
    Path::new(directory).is_absolute()
}

fn list_path_directory(directory: &str) -> PathDirectoryListing {
    let modified = directory_mtime(directory);
    match modified {
        Some(None) => PathDirectoryListing {
            modified,
            names: Some(NO_DIRECTORY_NAMES.clone()),
            reusable: is_absolute_path(directory),
        },
        None => PathDirectoryListing {
            modified: None,
            names: None,
            reusable: false,
        },
        Some(Some(modified_ms)) => {
            let listed_at_ms = now_millis();
            let entries = std::fs::read_dir(directory).ok().map(|entries| {
                entries
                    .filter_map(|entry| entry.ok())
                    .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
                    .collect::<HashSet<_>>()
            });
            let names = entries.clone();
            let reusable = entries.is_some()
                && is_reusable_listing(directory, modified_ms, listed_at_ms, is_absolute_path);
            PathDirectoryListing {
                modified,
                names,
                reusable,
            }
        }
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// `PathDirectoryListings` cache: reusable listings are kept up to the capacity, newest wins with LRU.
#[derive(Default)]
pub struct PathDirectoryListings {
    entries: Mutex<Vec<(String, PathDirectoryListing)>>,
}

impl PathDirectoryListings {
    pub fn get(&self, directory: &str) -> PathDirectoryListing {
        if let Some((_, listing)) = lock(&self.entries)
            .iter()
            .find(|(candidate, _)| candidate == directory)
        {
            return listing.clone();
        }
        let listing = list_path_directory(directory);
        if !listing.reusable {
            return listing;
        }
        let mut entries = lock(&self.entries);
        entries.retain(|(candidate, _)| candidate != directory);
        if entries.len() >= PATH_DIRECTORY_LISTINGS_MAX_ENTRIES {
            entries.remove(0);
        }
        entries.push((directory.to_owned(), listing.clone()));
        listing
    }

    pub fn invalidate(&self, directory: &str) {
        lock(&self.entries).retain(|(candidate, _)| candidate != directory);
    }
}

/// Windows PATH directory listings for the process; each use rechecks the directory's mtime.
static PATH_DIRECTORY_LISTINGS: LazyLock<PathDirectoryListings> =
    LazyLock::new(make_path_directory_listings);

pub fn make_path_directory_listings() -> PathDirectoryListings {
    PathDirectoryListings::default()
}

type ResolverPathDirectoryListing = (String, f64, HashSet<String>);
static RESOLVER_PATH_DIRECTORY_LISTINGS: LazyLock<Mutex<Vec<ResolverPathDirectoryListing>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// The spawn resolver's counterpart of `PathDirectoryListings`, under the same rules.
pub fn list_resolver_path_directory(
    directory: &str,
    is_absolute: impl Fn(&str) -> bool,
) -> Option<HashSet<String>> {
    let metadata = match std::fs::metadata(directory) {
        Ok(metadata) if metadata.is_dir() => metadata,
        Ok(_) => return None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some(NO_DIRECTORY_NAMES.clone());
        }
        Err(_) => return None,
    };
    let modified = file_mtime_ms(&metadata)?;
    {
        let entries = lock(&RESOLVER_PATH_DIRECTORY_LISTINGS);
        if let Some((_, cached_modified, names)) = entries
            .iter()
            .find(|(candidate, _, _)| candidate == directory)
            && *cached_modified == modified
        {
            return Some(names.clone());
        }
    }
    {
        lock(&RESOLVER_PATH_DIRECTORY_LISTINGS).retain(|(candidate, _, _)| candidate != directory);
    }
    let listed_at_ms = now_millis();
    let names: HashSet<String> = match std::fs::read_dir(directory) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
            .collect(),
        Err(_) => return None,
    };
    if is_reusable_listing(directory, modified, listed_at_ms, is_absolute) {
        let mut entries = lock(&RESOLVER_PATH_DIRECTORY_LISTINGS);
        if entries.len() >= PATH_DIRECTORY_LISTINGS_MAX_ENTRIES {
            entries.remove(0);
        }
        entries.push((directory.to_owned(), modified, names.clone()));
    }
    Some(names)
}

static SPAWN_RESOLVER_CACHE_ID_COUNT: AtomicUsize = AtomicUsize::new(0);
static SPAWN_RESOLVER_CACHE_IDS: LazyLock<Mutex<HashMap<usize, usize>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `spawnResolverCacheId`; `resolver` is the resolver object's identity (its address).
pub fn spawn_resolver_cache_id(resolver: usize) -> usize {
    let mut ids = lock(&SPAWN_RESOLVER_CACHE_IDS);
    if let Some(known) = ids.get(&resolver) {
        return *known;
    }
    let id = SPAWN_RESOLVER_CACHE_ID_COUNT.fetch_add(1, Ordering::SeqCst);
    ids.insert(resolver, id);
    id
}

pub(super) fn cache_command_resolution(
    cache: &mut CommandResolutionCache,
    cache_key: &str,
    resolved_path: Option<String>,
    now_nanos: i128,
) {
    if cache.len() >= COMMAND_RESOLUTION_CACHE_MAX_ENTRIES {
        cache.remove(0);
    }
    let entry = CommandResolutionCacheEntry {
        resolved_path,
        expires_at_nanos: now_nanos + COMMAND_RESOLUTION_CACHE_TTL_NANOS,
    };
    if let Some(position) = cache.iter().position(|(key, _)| key == cache_key) {
        cache[position].1 = entry;
    } else {
        cache.push((cache_key.to_owned(), entry));
    }
}

pub(super) fn cache_get<'a>(
    cache: &'a CommandResolutionCache,
    key: &str,
) -> Option<&'a CommandResolutionCacheEntry> {
    cache
        .iter()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, entry)| entry)
}

fn path_entries_for_platform(path_value: &str, platform: &str) -> Vec<String> {
    let mut path_entries = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for entry in path_value.split(path_delimiter_for_platform(platform)) {
        let path_entry = if entry.is_empty() && !path_value.is_empty() && platform != "win32" {
            ".".to_owned()
        } else {
            normalize_path_entry(entry, platform)
        };
        if path_entry.is_empty() || seen.contains(&path_entry) {
            continue;
        }
        seen.insert(path_entry.clone());
        path_entries.push(path_entry);
    }
    path_entries
}

pub(super) fn path_search_cwd(path_value: &str, platform: &str) -> Option<Option<String>> {
    if platform == "win32" {
        return None;
    }
    if path_entries_for_platform(path_value, platform)
        .iter()
        .all(|entry| Path::new(entry).is_absolute())
    {
        return None;
    }
    match std::env::current_dir() {
        Ok(cwd) => Some(Some(cwd.to_string_lossy().into_owned())),
        Err(_) => Some(None),
    }
}

pub(super) fn path_delimiter_for_platform(platform: &str) -> &'static str {
    if platform == "win32" {
        super::WINDOWS_PATH_DELIMITER
    } else {
        super::POSIX_PATH_DELIMITER
    }
}

pub(super) fn resolve_path_environment_variable(env: &HashMap<String, String>) -> String {
    env.get("PATH")
        .or_else(|| env.get("Path"))
        .or_else(|| env.get("path"))
        .cloned()
        .unwrap_or_default()
}

pub(super) fn resolve_windows_path_extensions(env: &HashMap<String, String>) -> Vec<String> {
    let raw_value = env.get("PATHEXT").cloned().or_else(|| {
        env.iter()
            .find(|(key, _)| key.to_uppercase() == "PATHEXT")
            .map(|(_, value)| value.clone())
    });
    let fallback = vec![
        ".COM".to_owned(),
        ".EXE".to_owned(),
        ".BAT".to_owned(),
        ".CMD".to_owned(),
    ];
    let Some(raw_value) = raw_value.filter(|value| !value.is_empty()) else {
        return fallback;
    };
    let mut parsed: Vec<String> = Vec::new();
    for entry in raw_value.split(';') {
        let trimmed = crate::js_text::js_trim(entry);
        if trimmed.is_empty() {
            continue;
        }
        let extension = if trimmed.starts_with('.') {
            trimmed.to_uppercase()
        } else {
            format!(".{}", trimmed.to_uppercase())
        };
        if !parsed.contains(&extension) {
            parsed.push(extension);
        }
    }
    if parsed.is_empty() { fallback } else { parsed }
}

/// `path.join` on this host.
pub(super) fn join_path(directory: &str, name: &str) -> String {
    let joined = Path::new(directory).join(name);
    let joined = joined.to_string_lossy();
    if cfg!(windows) {
        ortres_paths::normalize_win32_path(&joined)
    } else {
        ortres_paths::normalize_posix_path(&joined)
    }
}

pub(super) fn path_extname(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{extension}"))
        .unwrap_or_default()
}

pub(super) fn normalize_path_entry(entry: &str, platform: &str) -> String {
    if platform == "win32" {
        crate::js_text::js_trim(entry)
            .trim_start_matches('"')
            .trim_end_matches('"')
            .to_owned()
    } else {
        entry.to_owned()
    }
}

pub(super) fn resolve_command_candidates(
    command: &str,
    platform: &str,
    windows_path_extensions: &[String],
    extname: fn(&str) -> String,
) -> Vec<String> {
    if platform != "win32" {
        return vec![command.to_owned()];
    }
    let extension = extname(command);
    let normalized_extension = extension.to_uppercase();
    if !extension.is_empty() && windows_path_extensions.contains(&normalized_extension) {
        let command_without_extension = &command[..command.len().saturating_sub(extension.len())];
        let mut candidates = Vec::new();
        for candidate in [
            command.to_owned(),
            format!("{command_without_extension}{normalized_extension}"),
            format!(
                "{command_without_extension}{}",
                normalized_extension.to_lowercase()
            ),
        ] {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
        return candidates;
    }
    let mut candidates = Vec::new();
    for candidate_extension in windows_path_extensions {
        for candidate in [
            format!("{command}{candidate_extension}"),
            format!("{command}{}", candidate_extension.to_lowercase()),
        ] {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    candidates
}
pub(super) fn is_executable_file(
    file_path: &str,
    platform: &str,
    windows_path_extensions: &[String],
) -> bool {
    let metadata = match std::fs::metadata(file_path) {
        Ok(metadata) if metadata.is_file() => metadata,
        _ => return false,
    };
    let _ = metadata;
    if platform == "win32" {
        let extension = Path::new(file_path)
            .extension()
            .map(|ext| format!(".{}", ext.to_string_lossy().to_uppercase()))
            .unwrap_or_default();
        if extension.is_empty() {
            return false;
        }
        return windows_path_extensions
            .iter()
            .any(|candidate| candidate == &extension);
    }
    super::can_execute_file(file_path)
}

pub(super) fn find_on_path(
    path_value: &str,
    command_candidates: &[String],
    platform: &str,
    windows_path_extensions: &[String],
    is_last: impl Fn(&str) -> bool,
    cwd: Option<&str>,
) -> Vec<String> {
    let path_entries = path_entries_for_platform(path_value, platform);
    let anchors_cwd = cwd.is_some()
        && path_value
            .split(path_delimiter_for_platform(platform))
            .find(|entry| entry.is_empty() || *entry == ".")
            == Some("");
    // Only Windows multiplies the candidates per directory; elsewhere a listing saves no probe.
    let listings = (platform == "win32").then(|| &*PATH_DIRECTORY_LISTINGS);
    let mut matches = Vec::new();
    for path_entry in &path_entries {
        let mut listing = listings.as_ref().map(|listings| listings.get(path_entry));
        if let (Some(listings), Some(current)) = (listings, &listing)
            && current.names.is_some()
            && current.modified != directory_mtime(path_entry)
        {
            listings.invalidate(path_entry);
            listing = Some(listings.get(path_entry));
        }
        let names = listing.as_ref().and_then(|listing| listing.names.as_ref());
        for candidate in command_candidates {
            if is_absent_from_listing(names, candidate) {
                continue;
            }
            // Probe what is returned: other relative entries stay relative, since the cached cwd
            // spelling goes stale when the directory is renamed.
            let match_string = match cwd {
                Some(cwd) if anchors_cwd && path_entry == "." => join_path(cwd, candidate),
                _ => join_path(path_entry, candidate),
            };
            if is_executable_file(&match_string, platform, windows_path_extensions) {
                matches.push(match_string.clone());
                if is_last(&match_string) {
                    return matches;
                }
                break;
            }
        }
    }
    matches
}

fn resolve_command_path_for_platform_inner(
    command: &str,
    platform: &str,
    env: &HashMap<String, String>,
    cache: &mut CommandResolutionCache,
    now_nanos: i128,
) -> Option<String> {
    let windows_path_extensions = if platform == "win32" {
        resolve_windows_path_extensions(env)
    } else {
        Vec::new()
    };
    let command_candidates =
        resolve_command_candidates(command, platform, &windows_path_extensions, path_extname);
    if command.contains('/') || command.contains('\\') {
        return command_candidates
            .iter()
            .find(|candidate| is_executable_file(candidate, platform, &windows_path_extensions))
            .cloned();
    }
    let path_value = resolve_path_environment_variable(env);
    if path_value.is_empty() {
        return None;
    }
    let cwd = path_search_cwd(&path_value, platform);
    let mut cache_key_parts = vec![
        platform.to_owned(),
        path_value.clone(),
        windows_path_extensions.join(";"),
        command.to_owned(),
    ];
    if let Some(Some(cwd)) = &cwd {
        cache_key_parts.push(cwd.clone());
    } else if let Some(None) = &cwd {
        cache_key_parts.push(String::new());
    }
    let cache_key = cache_key_parts.join(COMMAND_RESOLUTION_CACHE_KEY_SEPARATOR);
    let cached = if matches!(cwd, Some(None)) {
        None
    } else {
        cache_get(cache, &cache_key).filter(|entry| entry.expires_at_nanos > now_nanos)
    };
    if let Some(cached) = cached {
        return cached.resolved_path.clone();
    }
    let resolved_path = find_on_path(
        &path_value,
        &command_candidates,
        platform,
        &windows_path_extensions,
        |_| true,
        cwd.as_ref().and_then(|cwd| cwd.as_deref()),
    )
    .into_iter()
    .next();
    if !matches!(cwd, Some(None)) {
        cache_command_resolution(cache, &cache_key, resolved_path.clone(), now_nanos);
    }
    resolved_path
}

/// `resolveCommandPathForPlatform`; `env` is the process environment map.
pub fn resolve_command_path_for_platform(
    command: &str,
    platform: &str,
    env: &HashMap<String, String>,
    cache: &mut CommandResolutionCache,
    now_nanos: i128,
) -> Option<String> {
    resolve_command_path_for_platform_inner(command, platform, env, cache, now_nanos)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ortres-shell-cache-{name}-{}-{}",
            std::process::id(),
            SPAWN_RESOLVER_CACHE_ID_COUNT.load(Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn constants_match_the_typescript_cache_limits() {
        assert_eq!(COMMAND_RESOLUTION_CACHE_MAX_ENTRIES, 512);
        assert_eq!(COMMAND_RESOLUTION_CACHE_KEY_SEPARATOR, "\0");
        assert_eq!(PATH_DIRECTORY_LISTINGS_MAX_ENTRIES, 1024);
        assert_eq!(PATH_DIRECTORY_SETTLE_MS, 2_000.0);
        assert_eq!(LISTED_NAME_PATTERN, r"^[\w.+-]*[\w+-]$");
    }

    #[test]
    fn only_names_the_listing_can_rule_out_are_absent() {
        let mut names = HashSet::new();
        names.insert("git.exe".to_owned());
        assert!(!is_absent_from_listing(Some(&names), "GIT.EXE"));
        assert!(is_absent_from_listing(Some(&names), "node.exe"));
        assert!(!is_absent_from_listing(None, "node.exe"));
        assert!(!is_absent_from_listing(Some(&names), "git~1.exe"));
        assert!(!is_absent_from_listing(Some(&names), "trailing."));
        assert!(!is_absent_from_listing(Some(&names), ""));
        assert!(is_absent_from_listing(Some(&names), "a+b-c_1"));
    }

    #[test]
    fn a_listing_is_reusable_only_after_the_settle_window_and_for_absolute_directories() {
        let absolute = |path: &str| path.starts_with('/');
        assert!(is_reusable_listing("/bin", 1_000.0, 3_000.0, absolute));
        assert!(!is_reusable_listing("/bin", 1_000.0, 2_999.0, absolute));
        assert!(!is_reusable_listing("bin", 1_000.0, 5_000.0, absolute));
    }

    #[test]
    fn lists_resolver_directories_and_remembers_them_while_the_mtime_is_unchanged() {
        let dir = temp_dir("resolver");
        std::fs::write(dir.join("Tool.EXE"), b"").unwrap();
        let directory = dir.to_string_lossy().into_owned();
        let names = list_resolver_path_directory(&directory, |_| true).unwrap();
        assert!(names.contains("tool.exe"));
        let cached = list_resolver_path_directory(&directory, |_| true).unwrap();
        assert_eq!(cached, names);
        std::fs::write(dir.join("Other.EXE"), b"").unwrap();
        let refreshed = list_resolver_path_directory(&directory, |_| true).unwrap();
        assert!(refreshed.contains("other.exe"));
        assert!(
            list_resolver_path_directory("Z:\\definitely-missing-dir", |_| true)
                .is_some_and(|names| names.is_empty())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn path_directory_listings_cache_only_reusable_listings() {
        let dir = temp_dir("listings");
        let directory = dir.to_string_lossy().into_owned();
        let listings = make_path_directory_listings();
        let listing = listings.get(&directory);
        assert_eq!(listing.names, Some(HashSet::new()));
        listings.invalidate(&directory);
        let missing = listings.get("Z:\\definitely-missing-dir");
        assert_eq!(missing.modified, Some(None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn command_resolution_cache_evicts_the_oldest_entry_and_expires_after_thirty_seconds() {
        let mut cache: CommandResolutionCache = Vec::new();
        for index in 0..=COMMAND_RESOLUTION_CACHE_MAX_ENTRIES {
            cache_command_resolution(&mut cache, &format!("key-{index}"), None, 100);
        }
        assert_eq!(cache.len(), COMMAND_RESOLUTION_CACHE_MAX_ENTRIES);
        assert!(cache_get(&cache, "key-0").is_none());
        assert!(cache_get(&cache, "key-1").is_some());
        assert!(cache_get(&cache, "key-512").is_some());
        assert_eq!(
            cache_get(&cache, "key-1").unwrap().expires_at_nanos,
            30_000_000_100
        );
    }

    #[test]
    fn gives_each_resolver_a_stable_incrementing_cache_id() {
        let first = spawn_resolver_cache_id(0x1000);
        let second = spawn_resolver_cache_id(0x2000);
        assert_eq!(spawn_resolver_cache_id(0x1000), first);
        assert_ne!(first, second);
        assert_eq!(spawn_resolver_cache_id(0x2000), second);
    }

    #[test]
    fn resolves_commands_on_path_through_the_cache_and_canonical_key() {
        let dir = temp_dir("resolve");
        std::fs::write(dir.join("tool.EXE"), b"").unwrap();
        let directory = dir.to_string_lossy().into_owned();
        let mut env = HashMap::new();
        env.insert("PATH".to_owned(), directory.clone());
        env.insert("PATHEXT".to_owned(), ".COM;.EXE".to_owned());
        let mut cache: CommandResolutionCache = Vec::new();
        let resolved = resolve_command_path_for_platform("tool", "win32", &env, &mut cache, 100);
        assert_eq!(
            resolved,
            Some(
                Path::new(&directory)
                    .join("tool.EXE")
                    .to_string_lossy()
                    .into_owned()
            )
        );
        let cached = resolve_command_path_for_platform("tool", "win32", &env, &mut cache, 200);
        assert_eq!(cached, resolved);
        assert_eq!(cache.len(), 1);
        let key = &cache[0].0;
        assert!(key.starts_with("win32\0"));
        assert!(key.contains(COMMAND_RESOLUTION_CACHE_KEY_SEPARATOR));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn explicit_paths_skip_the_cache_and_empty_paths_resolve_nothing() {
        let dir = temp_dir("explicit");
        std::fs::write(dir.join("tool.exe"), b"").unwrap();
        let tool = dir.join("tool.exe").to_string_lossy().into_owned();
        let mut env = HashMap::new();
        env.insert("PATHEXT".to_owned(), ".EXE".to_owned());
        let mut cache: CommandResolutionCache = Vec::new();
        assert_eq!(
            resolve_command_path_for_platform(&tool, "win32", &env, &mut cache, 100),
            Some(tool)
        );
        assert!(cache.is_empty());
        env.insert("PATH".to_owned(), String::new());
        assert_eq!(
            resolve_command_path_for_platform("tool", "win32", &env, &mut cache, 100),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn still_visits_a_path_entry_that_differs_only_in_case() {
        let entries = path_entries_for_platform("C:\\bin;C:\\BIN", "win32");
        assert_eq!(entries, vec!["C:\\bin".to_owned(), "C:\\BIN".to_owned()]);
        let extensions = vec![".COM".to_owned(), ".EXE".to_owned()];
        let candidates = resolve_command_candidates(
            "definitely-not-installed",
            "win32",
            &extensions,
            path_extname,
        );
        assert_eq!(candidates.len(), 4);
        assert_eq!(entries.len() * candidates.len(), 8);
    }

    #[test]
    fn probes_lowercase_candidates_for_windows_path_extensions() {
        let extensions = vec![".CMD".to_owned()];
        assert_eq!(
            resolve_command_candidates("audit-command", "win32", &extensions, path_extname),
            vec![
                "audit-command.CMD".to_owned(),
                "audit-command.cmd".to_owned()
            ]
        );
        assert_eq!(
            resolve_command_candidates("audit-command.CMD", "win32", &extensions, path_extname),
            vec![
                "audit-command.CMD".to_owned(),
                "audit-command.cmd".to_owned()
            ]
        );
    }
}
