#![allow(dead_code)]
// The error carries the same fields as the TS tagged error.
#![allow(clippy::result_large_err)]
//! Port of `apps/server/src/project/ProjectFaviconResolver.ts`.
//!
//! Probes run concurrently and are joined in rank order: a hit never waits for a lower-ranked
//! probe, and a failure surfaces only if no earlier probe found a file.

use std::future::Future;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::FuturesOrdered;
use indexmap::IndexMap;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use tokio::sync::OnceCell;

use crate::assets::media_file::open_regular_file;
use crate::project::t3_project_file_loader::T3ProjectFileLoader;
use crate::workspace_paths::{WorkspacePathsError, expand_home_path, normalize_workspace_root};

const FAVICON_CACHE_CAPACITY: usize = 512;
const ICON_SOURCE_SCAN_BYTES: u64 = 128 * 1024;
const FAVICON_POSITIVE_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const FAVICON_NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);

const FAVICON_CANDIDATES: [&str; 23] = [
    "favicon.svg",
    "favicon.ico",
    "favicon.png",
    "public/favicon.svg",
    "public/favicon.ico",
    "public/favicon.png",
    "app/favicon.ico",
    "app/favicon.png",
    "app/icon.svg",
    "app/icon.png",
    "app/icon.ico",
    "src/favicon.ico",
    "src/favicon.svg",
    "src/app/favicon.ico",
    "src/app/icon.svg",
    "src/app/icon.png",
    "assets/icon.svg",
    "assets/icon.png",
    "assets/logo.svg",
    "assets/logo.png",
    ".idea/icon.svg",
    "Resources/AppIcon.icns",
    "AppIcon.icns",
];

// Flutter's default favicon ranks below icons a project declares in its source.
const FALLBACK_FAVICON_CANDIDATES: [&str; 1] = ["web/favicon.png"];

const ICON_SOURCE_FILES: [&str; 7] = [
    "index.html",
    "public/index.html",
    "app/routes/__root.tsx",
    "src/routes/__root.tsx",
    "app/root.tsx",
    "src/root.tsx",
    "src/index.html",
];

struct Patterns {
    html_link: Regex,
    html_attribute: Regex,
    icon_rel: Regex,
    icon_href: Regex,
    url_scheme: Regex,
}

static PATTERNS: LazyLock<Option<Patterns>> = LazyLock::new(|| {
    Some(Patterns {
        html_link: Regex::new(r"(?i)<link(?-u:\b)[^<>]*>").ok()?,
        // HTML attribute syntax: a name, then an optional quoted or unquoted value.
        html_attribute: Regex::new(
            r#"([^\t\n\x0c\r "'<>/=]+)(?:[\t\n\x0c\r ]*=[\t\n\x0c\r ]*(?:"([^"]*)"|'([^']*)'|([^\t\n\x0c\r >]+)))?"#,
        )
        .ok()?,
        // `rel` is an unordered, whitespace-separated token list; any `icon` token marks an icon link.
        icon_rel: Regex::new(
            r#"(?i)(?-u:\b)rel\s*:\s*(?:"(?:[^"]*[\t\n\x0c\r ])?icon[\t\n\x0c\r "]|'(?:[^']*[\t\n\x0c\r ])?icon[\t\n\x0c\r '])"#,
        )
        .ok()?,
        icon_href: Regex::new(r#"(?i)(?-u:\b)href\s*:\s*["']([^"'?#]+)"#).ok()?,
        url_scheme: Regex::new(r"(?i)^(?:[a-z][a-z0-9+.\-]*:|//)").ok()?,
    })
});

fn favicon_cache_key(cwd: &str, favicon_path: Option<&str>) -> String {
    format!("{}\0{cwd}", favicon_path.unwrap_or_default())
}

fn parse_favicon_cache_key(key: &str) -> (&str, Option<&str>) {
    match key.split_once('\0') {
        None => (key, None),
        Some(("", cwd)) => (cwd, None),
        Some((favicon_path, cwd)) => (cwd, Some(favicon_path)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaviconOperation {
    NormalizeWorkspace,
    ResolvePath,
    StatCandidate,
    ReadSource,
}

impl FaviconOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NormalizeWorkspace => "normalize-workspace",
            Self::ResolvePath => "resolve-path",
            Self::StatCandidate => "stat-candidate",
            Self::ReadSource => "read-source",
        }
    }
}

#[derive(Debug, Clone)]
pub enum FaviconCause {
    Workspace(WorkspacePathsError),
    Io(String),
}

#[derive(Debug, Clone)]
pub struct ProjectFaviconResolutionError {
    pub operation: FaviconOperation,
    pub workspace_root: String,
    pub relative_path: Option<String>,
    pub absolute_path: Option<String>,
    pub cause: FaviconCause,
}

impl ProjectFaviconResolutionError {
    pub fn message(&self) -> String {
        format!(
            "Failed to resolve project favicon during {} for workspace {}.",
            self.operation.as_str(),
            self.workspace_root
        )
    }
}

impl std::fmt::Display for ProjectFaviconResolutionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ProjectFaviconResolutionError {}

pub fn is_missing_workspace_root(error: &ProjectFaviconResolutionError) -> bool {
    error.operation == FaviconOperation::NormalizeWorkspace
        && matches!(
            error.cause,
            FaviconCause::Workspace(WorkspacePathsError::NotExists(_))
        )
}

fn extract_icon_hrefs(source: &str) -> Vec<String> {
    let Some(patterns) = PATTERNS.as_ref() else {
        return Vec::new();
    };
    let mut hrefs = Vec::new();
    for tag in patterns.html_link.find_iter(source) {
        // (value, quoted); the first occurrence of an attribute wins.
        let mut attributes: IndexMap<String, (&str, bool)> = IndexMap::new();
        let rest = tag.as_str().get("<link".len()..).unwrap_or_default();
        for captures in patterns.html_attribute.captures_iter(rest) {
            let Some(name) = captures.get(1) else {
                continue;
            };
            let quoted = captures.get(2).or_else(|| captures.get(3));
            let value = quoted
                .or_else(|| captures.get(4))
                .map_or("", |value| value.as_str());
            attributes
                .entry(name.as_str().to_lowercase())
                .or_insert((value, quoted.is_some()));
        }
        let is_icon = attributes.get("rel").is_some_and(|(rel, _)| {
            rel.to_lowercase()
                .split(['\t', '\n', '\x0c', '\r', ' '])
                .any(|token| token == "icon")
        });
        if !is_icon {
            continue;
        }
        // An unquoted `{...}` is a JSX expression, not a path.
        let Some(&(href, quoted)) = attributes.get("href") else {
            continue;
        };
        if !quoted && href.starts_with('{') {
            continue;
        }
        if let Some(path) = href
            .split(['?', '#'])
            .next()
            .filter(|path| !path.is_empty())
        {
            hrefs.push(path.to_string());
        }
    }
    for run in source.split('}') {
        if !patterns.icon_rel.is_match(run) {
            continue;
        }
        if let Some(href) = patterns
            .icon_href
            .captures(run)
            .and_then(|captures| captures.get(1))
        {
            hrefs.push(href.as_str().to_string());
        }
    }
    hrefs
}

/// `safeDecodeURIComponent`: the input unchanged when any escape is malformed.
pub(crate) fn safe_decode_uri_component(value: &str) -> String {
    fn decode(value: &str) -> Option<String> {
        let mut bytes = Vec::with_capacity(value.len());
        let mut rest = value.bytes();
        while let Some(byte) = rest.next() {
            if byte != b'%' {
                bytes.push(byte);
                continue;
            }
            let high = char::from(rest.next()?).to_digit(16)?;
            let low = char::from(rest.next()?).to_digit(16)?;
            bytes.push(u8::try_from(high * 16 + low).ok()?);
        }
        String::from_utf8(bytes).ok()
    }
    decode(value).unwrap_or_else(|| value.to_string())
}

fn resolve_icon_href(href: &str) -> Vec<String> {
    let trimmed = js_trim(href);
    // `data:`, `https:` and `//host` icons name no project file, and a long data URL fails `stat`.
    if PATTERNS
        .as_ref()
        .is_none_or(|patterns| patterns.url_scheme.is_match(trimmed))
    {
        return Vec::new();
    }
    // Browsers strip surrounding whitespace from URL attributes; file paths keep theirs.
    let clean = safe_decode_uri_component(trimmed.strip_prefix('/').unwrap_or(trimmed));
    // A decoded NUL fails `stat` instead of missing.
    if clean.contains('\0') {
        return Vec::new();
    }
    vec![
        format!(
            "public/{}",
            clean.trim_start_matches(std::path::is_separator)
        ),
        clean,
    ]
}

fn lexical(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// The lexical `resolveRelativePathWithinRoot`; `None` when the path leaves the root.
fn within_root(root: &str, relative: &str) -> Option<String> {
    let relative = js_trim(relative);
    if Path::new(relative).is_absolute() {
        return None;
    }
    let root = lexical(Path::new(root));
    let resolved = lexical(&root.join(relative));
    (resolved != root && resolved.starts_with(&root))
        .then(|| resolved.to_string_lossy().into_owned())
}

/// A missing file, a path through a file, or a symlink loop names no file.
fn is_missing(error: &std::io::Error) -> bool {
    let loop_or_bad_name: &[i32] = if cfg!(windows) {
        &[123, 1921]
    } else if cfg!(target_os = "macos") {
        &[62]
    } else {
        &[40]
    };
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
        || error
            .raw_os_error()
            .is_some_and(|code| loop_or_bad_name.contains(&code))
}

/// The start of a source file that may declare the icon. Blocking.
fn read_icon_source(path: &str) -> std::io::Result<Vec<u8>> {
    let mut source = Vec::new();
    open_regular_file(path)?
        .take(ICON_SOURCE_SCAN_BYTES)
        .read_to_end(&mut source)?;
    Ok(source)
}

type StatIsFile = Box<dyn Fn(String) -> BoxFuture<'static, std::io::Result<bool>> + Send + Sync>;
type NormalizeRoot = Arc<dyn Fn(&str, &str) -> Result<String, WorkspacePathsError> + Send + Sync>;

/// The filesystem and workspace calls the resolver makes.
struct FileSystem {
    stat_is_file: StatIsFile,
    normalize_workspace_root: NormalizeRoot,
}

impl FileSystem {
    fn node() -> Self {
        Self {
            stat_is_file: Box::new(|path| {
                Box::pin(async move {
                    tokio::fs::metadata(path)
                        .await
                        .map(|metadata| metadata.is_file())
                })
            }),
            normalize_workspace_root: Arc::new(|cwd, normalized| {
                normalize_workspace_root(cwd, normalized, false)
            }),
        }
    }
}

/// Joins concurrent probes in list order; dropping the rest interrupts them.
async fn first_in_order<F>(probes: impl Iterator<Item = F>) -> Resolution
where
    F: Future<Output = Resolution>,
{
    let mut probes: FuturesOrdered<F> = probes.collect();
    while let Some(found) = probes.next().await {
        if let Some(found) = found? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

fn io_error(
    operation: FaviconOperation,
    workspace_root: &str,
    relative_path: Option<&str>,
    absolute_path: &str,
    cause: &std::io::Error,
) -> ProjectFaviconResolutionError {
    ProjectFaviconResolutionError {
        operation,
        workspace_root: workspace_root.to_string(),
        relative_path: relative_path.map(str::to_string),
        absolute_path: Some(absolute_path.to_string()),
        cause: FaviconCause::Io(cause.to_string()),
    }
}

type Resolution = Result<Option<String>, ProjectFaviconResolutionError>;

/// One cache entry; the cell shares an in-flight lookup between callers.
type Entry = Arc<OnceCell<(Resolution, Option<Instant>)>>;

pub struct ProjectFaviconResolver {
    home: String,
    project_file_loader: T3ProjectFileLoader,
    cache: Mutex<IndexMap<String, Entry>>,
    file_system: FileSystem,
}

impl ProjectFaviconResolver {
    pub fn make(home: String, project_file_loader: T3ProjectFileLoader) -> Self {
        Self {
            home,
            project_file_loader,
            cache: Mutex::new(IndexMap::new()),
            file_system: FileSystem::node(),
        }
    }

    /// Whether `path` is a regular file; a path that names nothing is not an error.
    async fn is_file(&self, path: &str) -> std::io::Result<bool> {
        match (self.file_system.stat_is_file)(path.to_string()).await {
            Ok(is_file) => Ok(is_file),
            Err(error) if is_missing(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn find_existing_file(
        &self,
        project_cwd: &str,
        candidates: &[&str],
        filesystem_scope: bool,
    ) -> Resolution {
        for &relative in candidates {
            let absolute = if filesystem_scope && Path::new(relative).is_absolute() {
                relative.to_string()
            } else {
                match within_root(project_cwd, relative) {
                    Some(absolute) => absolute,
                    None => continue,
                }
            };
            let found = self.is_file(&absolute).await.map_err(|cause| {
                io_error(
                    FaviconOperation::StatCandidate,
                    project_cwd,
                    Some(relative),
                    &absolute,
                    &cause,
                )
            })?;
            if found {
                return Ok(Some(absolute));
            }
        }
        Ok(None)
    }

    async fn find_icon_from_source(&self, project_cwd: &str, source_file: &str) -> Resolution {
        let Some(source_path) = within_root(project_cwd, source_file) else {
            return Ok(None);
        };
        let fail = |operation, cause: std::io::Error| {
            io_error(
                operation,
                project_cwd,
                Some(source_file),
                &source_path,
                &cause,
            )
        };
        if !self
            .is_file(&source_path)
            .await
            .map_err(|cause| fail(FaviconOperation::StatCandidate, cause))?
        {
            return Ok(None);
        }
        let path = source_path.clone();
        let read = tokio::task::spawn_blocking(move || read_icon_source(&path)).await;
        let source = match read.map_err(std::io::Error::other).and_then(|read| read) {
            Ok(source) => source,
            Err(error) if is_missing(&error) => return Ok(None),
            Err(error) => return Err(fail(FaviconOperation::ReadSource, error)),
        };
        let candidates: Vec<String> = extract_icon_hrefs(&String::from_utf8_lossy(&source))
            .iter()
            .flat_map(|href| resolve_icon_href(href))
            .collect();
        let candidates: Vec<&str> = candidates.iter().map(String::as_str).collect();
        self.find_existing_file(project_cwd, &candidates, false)
            .await
    }

    async fn resolve_path_uncached(&self, cwd: &str, favicon_path: Option<&str>) -> Resolution {
        let expanded = expand_home_path(js_trim(cwd), &self.home);
        let normalized = std::path::absolute(&expanded).map_or(expanded, |path| {
            lexical(&path).to_string_lossy().into_owned()
        });
        let failed = |cause| ProjectFaviconResolutionError {
            operation: FaviconOperation::NormalizeWorkspace,
            workspace_root: cwd.to_string(),
            relative_path: None,
            absolute_path: None,
            cause,
        };
        let normalize = Arc::clone(&self.file_system.normalize_workspace_root);
        let root = cwd.to_owned();
        // It stats the folder, which may be on a share that does not answer.
        let project_cwd = tokio::task::spawn_blocking(move || normalize(&root, &normalized))
            .await
            .map_err(|error| failed(FaviconCause::Io(error.to_string())))?
            .map_err(|cause| failed(FaviconCause::Workspace(cause)))?;
        if let Some(favicon_path) = favicon_path
            && let Some(existing) = self
                .find_existing_file(&project_cwd, &[favicon_path], true)
                .await?
        {
            return Ok(Some(existing));
        }

        let project_file = self.project_file_loader.load(&project_cwd).await;
        if let Some(icon_path) = project_file
            .as_ref()
            .and_then(|file| file.get("iconPath"))
            .and_then(serde_json::Value::as_str)
            && let Some(existing) = self
                .find_existing_file(&project_cwd, &[icon_path], false)
                .await?
        {
            return Ok(Some(existing));
        }

        let root = project_cwd.as_str();
        let well_known = first_in_order(FAVICON_CANDIDATES.iter().map(|candidate| async move {
            self.find_existing_file(root, std::slice::from_ref(candidate), false)
                .await
        }))
        .await?;
        if well_known.is_some() {
            return Ok(well_known);
        }
        let source_declared = first_in_order(
            ICON_SOURCE_FILES
                .iter()
                .map(|source_file| self.find_icon_from_source(root, source_file)),
        )
        .await?;
        if source_declared.is_some() {
            return Ok(source_declared);
        }
        self.find_existing_file(&project_cwd, &FALLBACK_FAVICON_CANDIDATES, false)
            .await
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, IndexMap<String, Entry>> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn cached(&self, key: &str) -> Resolution {
        let entry = {
            let mut cache = self.cache();
            let now = Instant::now();
            let entry = cache
                .shift_remove(key)
                .filter(|entry| {
                    entry
                        .get()
                        .is_none_or(|(_, expires)| expires.is_some_and(|expires| now < expires))
                })
                .unwrap_or_default();
            cache.insert(key.to_string(), entry.clone());
            while cache.len() > FAVICON_CACHE_CAPACITY {
                cache.shift_remove_index(0);
            }
            entry
        };
        entry
            .get_or_init(|| async {
                let (cwd, favicon_path) = parse_favicon_cache_key(key);
                let result = self.resolve_path_uncached(cwd, favicon_path).await;
                let ttl = match &result {
                    Ok(Some(_)) => Some(FAVICON_POSITIVE_CACHE_TTL),
                    Ok(None) => Some(FAVICON_NEGATIVE_CACHE_TTL),
                    Err(error) => {
                        is_missing_workspace_root(error).then_some(FAVICON_NEGATIVE_CACHE_TTL)
                    }
                };
                (result, ttl.map(|ttl| Instant::now() + ttl))
            })
            .await
            .0
            .clone()
    }

    pub async fn resolve_path(&self, cwd: &str, favicon_path: Option<&str>) -> Resolution {
        let key = favicon_cache_key(cwd, favicon_path);
        let Some(cached) = self.cached(&key).await? else {
            return Ok(None);
        };
        if self.is_file(&cached).await.map_err(|cause| {
            io_error(FaviconOperation::StatCandidate, cwd, None, &cached, &cause)
        })? {
            return Ok(Some(cached));
        }
        self.cache().shift_remove(&key);
        self.cached(&key).await
    }

    /// Forgets cached lookups for a workspace whose files changed, such as a finished clone.
    pub fn invalidate(&self, cwd: &str) {
        self.cache()
            .retain(|key, _| parse_favicon_cache_key(key).0 != cwd);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn resolver() -> ProjectFaviconResolver {
        ProjectFaviconResolver::make(
            ortres_shared::host_process::home_directory(),
            crate::project::t3_project_file_loader::make(),
        )
    }

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn path_of(cwd: &Path, relative: &str) -> String {
        lexical(&cwd.join(relative)).to_string_lossy().into_owned()
    }

    fn write(cwd: &Path, relative: &str, contents: &str) {
        let path = cwd.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, contents).expect("write");
    }

    async fn resolve(resolver: &ProjectFaviconResolver, cwd: &Path) -> Option<String> {
        resolver
            .resolve_path(&cwd.to_string_lossy(), None)
            .await
            .expect("resolve")
    }

    async fn resolve_new(files: &[(&str, &str)]) -> (tempfile::TempDir, Option<String>) {
        let cwd = temp();
        for (relative, contents) in files {
            write(cwd.path(), relative, contents);
        }
        let resolved = resolve(&resolver(), cwd.path()).await;
        (cwd, resolved)
    }

    async fn expect_resolved(files: &[(&str, &str)], expected: Option<&str>) {
        let (cwd, resolved) = resolve_new(files).await;
        assert_eq!(resolved, expected.map(|path| path_of(cwd.path(), path)));
    }

    #[tokio::test]
    async fn finds_a_favicon_added_after_a_cached_miss_once_invalidated() {
        let cwd = temp();
        let resolver = resolver();
        assert_eq!(resolve(&resolver, cwd.path()).await, None);
        write(cwd.path(), "favicon.ico", "icon");
        assert_eq!(resolve(&resolver, cwd.path()).await, None);
        resolver.invalidate(&cwd.path().to_string_lossy());
        assert_eq!(
            resolve(&resolver, cwd.path()).await,
            Some(path_of(cwd.path(), "favicon.ico"))
        );
    }

    #[tokio::test]
    async fn falls_back_at_once_when_a_cached_favicon_is_deleted() {
        let cwd = temp();
        let resolver = resolver();
        write(cwd.path(), "favicon.svg", "<svg>favicon</svg>");
        assert!(resolve(&resolver, cwd.path()).await.is_some());
        std::fs::remove_file(cwd.path().join("favicon.svg")).expect("remove");
        assert_eq!(resolve(&resolver, cwd.path()).await, None);
    }

    #[tokio::test]
    async fn looks_up_a_missing_workspace_root_once_within_the_negative_cache_window() {
        let parent = temp();
        let cwd = parent.path().join("deleted-project");
        let key = cwd.to_string_lossy().into_owned();
        let lookups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut resolver = resolver();
        let counted = lookups.clone();
        resolver.file_system.normalize_workspace_root = Arc::new(move |cwd, normalized| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            normalize_workspace_root(cwd, normalized, false)
        });
        assert!(resolver.resolve_path(&key, None).await.is_err());
        let error = resolver.resolve_path(&key, None).await.expect_err("cached");
        assert!(is_missing_workspace_root(&error));
        assert_eq!(lookups.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn returns_a_found_favicon_without_waiting_for_lower_ranked_probes() {
        let cwd = temp();
        write(cwd.path(), "favicon.svg", "<svg>root</svg>");
        let stuck = path_of(cwd.path(), "favicon.ico");
        let mut resolver = resolver();
        let node = FileSystem::node().stat_is_file;
        resolver.file_system.stat_is_file = Box::new(move |path| {
            if path == stuck {
                Box::pin(std::future::pending())
            } else {
                node(path)
            }
        });
        assert_eq!(
            resolve(&resolver, cwd.path()).await,
            Some(path_of(cwd.path(), "favicon.svg"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_where_a_source_file_was_neither_holds_the_reader_nor_is_read() {
        let cwd = temp();
        let pipe = path_of(cwd.path(), "index.html");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.expect("mkfifo").success());
        assert!(read_icon_source(&pipe).is_err());
    }

    #[tokio::test]
    async fn applies_overrides_and_the_project_file() {
        expect_resolved(
            &[
                ("t3.json", r#"{ "iconPath": "brand/mark.svg" }"#),
                ("brand/mark.svg", "<svg>mark</svg>"),
                ("favicon.svg", "<svg>favicon</svg>"),
            ],
            Some("brand/mark.svg"),
        )
        .await;
        expect_resolved(
            &[("t3.json", "{ not json"), ("favicon.svg", "<svg/>")],
            Some("favicon.svg"),
        )
        .await;

        let cwd = temp();
        let pictures = temp();
        write(cwd.path(), "brand/custom.svg", "<svg>custom</svg>");
        write(cwd.path(), "favicon.svg", "<svg>automatic</svg>");
        write(pictures.path(), "custom.png", "image");
        let resolver = resolver();
        let root = cwd.path().to_string_lossy().into_owned();
        let external = path_of(pictures.path(), "custom.png");
        for (favicon_path, expected) in [
            ("brand/custom.svg", path_of(cwd.path(), "brand/custom.svg")),
            (external.as_str(), external.clone()),
            ("brand/missing.svg", path_of(cwd.path(), "favicon.svg")),
        ] {
            let resolved = resolver
                .resolve_path(&root, Some(favicon_path))
                .await
                .expect("resolve");
            assert_eq!(resolved, Some(expected));
        }
    }

    #[tokio::test]
    async fn does_not_resolve_a_project_file_icon_outside_the_workspace() {
        let parent = temp();
        let cwd = parent.path().join("app");
        write(parent.path(), "secret.svg", "<svg>secret</svg>");
        write(&cwd, "t3.json", r#"{ "iconPath": "../secret.svg" }"#);
        assert_eq!(resolve(&resolver(), &cwd).await, None);
    }

    #[tokio::test]
    async fn resolves_icon_hrefs_from_project_source_files() {
        let cwd = temp();
        let resolver = resolver();
        let data = "A".repeat(5000);
        write(
            cwd.path(),
            "index.html",
            &format!(
                r#"<link rel="icon" href="data:image/png;base64,{data}">
<link rel="icon" href="https://cdn.example.com/icon.svg">
<link rel="icon" href="/missing.svg">
<link rel="icon" href="//cdn.example.com/icon.svg">
<link rel="icon" href="/index.html/icon.svg">
<link rel="icon" href="/a%00b.svg">
<link rel="icon" href="/brand/logo.svg#mark">
<link rel="icon" href="/brand/late.svg">"#
            ),
        );
        write(cwd.path(), "public/brand/logo.svg", "<svg>brand</svg>");
        write(cwd.path(), "public/brand/late.svg", "<svg>late</svg>");
        write(
            cwd.path(),
            "public/cdn.example.com/icon.svg",
            "<svg>cdn</svg>",
        );
        write(cwd.path(), "web/favicon.png", "flutter");
        assert_eq!(
            resolve(&resolver, cwd.path()).await,
            Some(path_of(cwd.path(), "public/brand/logo.svg"))
        );
        // A cached icon whose `public` folder became a file falls back instead of failing.
        std::fs::remove_dir_all(cwd.path().join("public")).expect("remove");
        write(cwd.path(), "public", "not a folder");
        assert_eq!(
            resolve(&resolver, cwd.path()).await,
            Some(path_of(cwd.path(), "web/favicon.png"))
        );

        expect_resolved(&[("web/favicon.png", "flutter")], Some("web/favicon.png")).await;
        expect_resolved(
            &[
                (
                    "index.html",
                    r#"<link rel="icon" href=" brand/custom.svg ">"#,
                ),
                ("brand/custom.svg", "<svg/>"),
            ],
            Some("brand/custom.svg"),
        )
        .await;
        expect_resolved(
            &[
                (
                    "index.html",
                    "<link rel=\"apple-touch-icon\" href=\"touch.svg\"><link rel=\"icon's\" href=\"touch.svg\"><link rel=\"Icon\tshortcut\" href=\"brand.svg\">",
                ),
                ("touch.svg", "<svg/>"),
                ("brand.svg", "<svg/>"),
            ],
            Some("brand.svg"),
        )
        .await;
        expect_resolved(
            &[
                (
                    "index.html",
                    r#"<link rel=stylesheet data-rel=icon href=app.css><link href=app.css rel=icon/><link rel=icon href={icon} /><link rel=icon data-href=app.css title="href=app.css" href=brand.svg/>"#,
                ),
                ("app.css", "body {}"),
                ("brand.svg", "<svg/>"),
            ],
            Some("brand.svg"),
        )
        .await;
        expect_resolved(
            &[
                (
                    "index.html",
                    r#"<link rel="icon" title="preview href=app.css here" href="brand.svg">"#,
                ),
                ("app.css", "body {}"),
                ("brand.svg", "<svg/>"),
            ],
            Some("brand.svg"),
        )
        .await;
        expect_resolved(
            &[
                ("index.html", r#"<link rel="icon" href="/team%20mark.svg">"#),
                ("public/team mark.svg", "<svg/>"),
            ],
            Some("public/team mark.svg"),
        )
        .await;
        expect_resolved(
            &[
                ("index.html", r#"<link rel="icon" href="/100%.svg">"#),
                ("public/100%.svg", "<svg/>"),
            ],
            Some("public/100%.svg"),
        )
        .await;
    }

    #[tokio::test]
    async fn skips_source_metadata_beyond_the_scan_limit() {
        let padding = " ".repeat(128 * 1024);
        let html = format!(r#"<!-- {padding} --><link rel="icon" href="/brand/logo.svg">"#);
        expect_resolved(
            &[("index.html", &html), ("public/brand/logo.svg", "<svg/>")],
            None,
        )
        .await;
    }

    #[tokio::test]
    async fn resolves_icon_hrefs_from_object_literal_route_metadata() {
        let route = r#"export const Route = createRootRoute({
  head: () => ({
    links: [
      { rel: "stylesheet", href: "/app.css" },
      { rel: "icon", href: "https://cdn.example.com/icon.svg" },
      { rel: "icon shortcut", href: "/brand/logo.svg#mark" },
    ],
  }),
});"#;
        for (file, source) in [
            ("src/routes/__root.tsx", route),
            // regression: #5538 icon metadata without an href
            (
                "src/root.tsx",
                r#"const links = [{ rel: "icon" }, { rel: "icon", href: "/brand/logo.svg" }];"#,
            ),
        ] {
            expect_resolved(
                &[(file, source), ("public/brand/logo.svg", "<svg/>")],
                Some("public/brand/logo.svg"),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn skips_icon_metadata_paths_outside_the_workspace() {
        let root = temp();
        let cwd = root.path().join("parent").join("workspace");
        write(root.path(), "outside.svg", "<svg/>");
        write(root.path(), "parent/outside.svg", "<svg/>");
        write(
            &cwd,
            "index.html",
            r#"<link rel="icon" href="../../outside.svg"><link rel="icon" href="/%2e%2e%2f%2e%2e%2foutside.svg">"#,
        );
        assert_eq!(resolve(&resolver(), &cwd).await, None);
    }
}
