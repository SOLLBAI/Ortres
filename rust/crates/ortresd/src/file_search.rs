//! `projects.searchEntries`, and `projects.listEntries` without `directoryPath`,
//! ported from `WorkspaceEntries.search`/`list` and the "paths" variant of
//! `WorkspaceSearchIndex` (apps/server/src/workspace/). The index is
//! fff-search 0.11.0, the core Node loads as `fff_c.dll` through
//! `@ff-labs/fff-node`, created and queried with the parameters fff-c passes.
//!
//! ortresd owns the per-workspace index while it answers these requests, so Node
//! never builds one and its `refresh` calls find nothing to refresh. fff's own
//! watcher keeps the file list current, as it does in Node; the watcher's events
//! also reload git's extra ignore rules and invalidate the symlink scan, which
//! Node does on `refresh`. An index is released after `IDLE_TTL` without a search.
//! The npm build of fff walks with zlob, which applies `.gitignore` files outside a
//! repository too; this crate's ripgrep walk does not, so `Ignored` holds those rules.
//! It also applies `.ignore` files to watched changes, where this crate asks only git.
//! `None` from any function here hands the request back to Node.

mod catch_up;
pub mod contents;

use crate::git;
use crate::ignore_patterns::{IgnoreDecision, IgnoreFile};
use crate::list_entries::{is_absolute, relative_path_of, resolve};
use fff_search::file_picker::FilePicker;
use fff_search::{
    DirSearchConfig, FFFMode, FilePickerOptions, FuzzySearchOptions, MixedItemRef,
    MixedSearchConfig, PaginationArgs, QueryParser, SharedFilePicker, SharedFrecency, WatchEvent,
    WatchEventKind, WatchId, WatchOptions,
};
use futures::future::{BoxFuture, Shared};
use futures::{FutureExt, StreamExt};
use ortres_fs::collation::{Unsortable, alone, check_sortable};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, SystemTime};
use tokio::time::Instant;

/// `WORKSPACE_INDEX_IDLE_TTL` in WorkspaceSearchIndex.ts.
pub const IDLE_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_ENTRIES: usize = 25_000;
const PAGE_SIZE: usize = MAX_ENTRIES + 2;
const SCAN_TIMEOUT: Duration = Duration::from_secs(15);
const SCAN_POLL: Duration = Duration::from_millis(50);
/// fff 0.11 disables filename fallback above this match count per base/overflow segment.
const FILENAME_FALLBACK_MAX_MATCHES: usize = 15_000;
const UNWATCHED_SYMLINK_SCAN_TTL: Duration = Duration::from_secs(2);
const SYMLINK_RESCAN_WAIT: Duration = Duration::from_millis(5);
const SYMLINK_DIRECTORY_PAGE_SIZE: usize = 1_000;
const SYMLINK_SCAN_THREADS: usize = 8;
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
const GIT_MAX_OUTPUT: usize = 16 * 1024 * 1024;
/// The least time between reloads of git's ignored paths while files keep changing.
const IGNORED_RELOAD_PAUSE: Duration = Duration::from_secs(1);
const WORKTREE_LIST_TIMEOUT: Duration = Duration::from_secs(5);
/// `PROJECT_FAVICON_EXTENSIONS` in packages/shared/src/projectFavicon.ts.
const IMAGE_EXTENSIONS: &[&str] = &[
    ".avif", ".bmp", ".gif", ".ico", ".heic", ".heif", ".jpeg", ".jpg", ".png", ".svg", ".tif",
    ".tiff", ".webp", ".icns",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    File,
    Directory,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Directory => "directory",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub path: String,
    pub kind: Kind,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub entries: Vec<Entry>,
    pub truncated: bool,
}

/// The validated `ProjectSearchEntriesInput`.
pub struct SearchInput {
    pub cwd: String,
    pub query: String,
    pub limit: usize,
    pub kind: Option<Kind>,
    pub image_only: bool,
}

/// The per-workspace indexes, keyed by normalized root, like `WorkspaceSearchIndexMap`.
pub struct Indexes {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    idle_ttl: Duration,
}

struct Slot {
    index: tokio::sync::OnceCell<Option<Arc<Index>>>,
    last_searched: Mutex<Instant>,
}

impl Default for Indexes {
    fn default() -> Self {
        Indexes {
            slots: Mutex::new(HashMap::new()),
            idle_ttl: IDLE_TTL,
        }
    }
}

impl Indexes {
    async fn get(self: &Arc<Self>, git: &str, cwd: &str) -> Option<Arc<Index>> {
        let slot = {
            let mut slots = self.slots.lock().ok()?;
            slots
                .entry(cwd.to_string())
                .or_insert_with(|| {
                    Arc::new(Slot {
                        index: tokio::sync::OnceCell::new(),
                        last_searched: Mutex::new(Instant::now()),
                    })
                })
                .clone()
        };
        if let Ok(mut last) = slot.last_searched.lock() {
            *last = Instant::now();
        }
        let index = slot
            .index
            .get_or_init(|| async {
                let index = Index::create(git, cwd).await;
                if index.is_some() {
                    tokio::spawn(release_when_idle(
                        Arc::downgrade(self),
                        cwd.to_string(),
                        slot.clone(),
                        self.idle_ttl,
                    ));
                }
                index
            })
            .await
            .clone();
        if index.is_none() {
            self.remove(cwd, &slot);
        }
        index
    }

    fn remove(&self, cwd: &str, slot: &Arc<Slot>) {
        if let Ok(mut slots) = self.slots.lock()
            && slots
                .get(cwd)
                .is_some_and(|current| Arc::ptr_eq(current, slot))
        {
            slots.remove(cwd);
        }
    }
}

async fn release_when_idle(indexes: Weak<Indexes>, cwd: String, slot: Arc<Slot>, ttl: Duration) {
    loop {
        let Some(last) = slot.last_searched.lock().ok().map(|last| *last) else {
            return;
        };
        if Instant::now() >= last + ttl {
            break;
        }
        tokio::time::sleep_until(last + ttl).await;
    }
    if let Some(indexes) = indexes.upgrade() {
        indexes.remove(&cwd, &slot);
    }
}

/// `ProjectSearchEntriesInput` as its schema decodes it. Its strings are trimmed
/// with JavaScript's `trim`, and the codec reads a `null` optional key as absent.
pub fn is_valid_input(payload: &Value) -> bool {
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .is_some_and(|cwd| !js_trim(cwd).is_empty());
    let query = payload
        .get("query")
        .and_then(Value::as_str)
        .is_some_and(|query| js_trim(query).encode_utf16().count() <= 256);
    let limit = payload
        .get("limit")
        .and_then(Value::as_u64)
        .is_some_and(|limit| (1..=200).contains(&limit));
    let kind = payload.get("kind").is_none_or(|kind| {
        kind.is_null()
            || kind
                .as_str()
                .is_some_and(|kind| matches!(kind, "file" | "directory"))
    });
    let image_only = payload
        .get("imageOnly")
        .is_none_or(|value| value.is_null() || value.is_boolean());
    cwd && query && limit && kind && image_only
}

pub fn parse_input(payload: &Value) -> Option<SearchInput> {
    Some(SearchInput {
        cwd: js_trim(payload.get("cwd")?.as_str()?).to_string(),
        query: js_trim(payload.get("query")?.as_str()?).to_string(),
        limit: usize::try_from(payload.get("limit")?.as_u64()?).ok()?,
        kind: match payload.get("kind").and_then(Value::as_str) {
            Some("file") => Some(Kind::File),
            Some("directory") => Some(Kind::Directory),
            _ => None,
        },
        image_only: payload.get("imageOnly").and_then(Value::as_bool) == Some(true),
    })
}

pub fn to_json(found: &Found) -> Option<Value> {
    let is_padded = |entry: &Entry| js_trim(&entry.path) != entry.path || entry.path.is_empty();
    // `ProjectEntry.path` is trimmed on encode; Node would rewrite or refuse these.
    if !alone() && found.entries.iter().any(is_padded) {
        return None;
    }
    let entries: Vec<Value> = found
        .entries
        .iter()
        .filter(|entry| !is_padded(entry))
        .map(|entry| json!({ "path": entry.path, "kind": entry.kind.as_str() }))
        .collect();
    Some(json!({ "entries": entries, "truncated": found.truncated }))
}

/// `WorkspaceEntries.search`.
pub async fn search(
    indexes: &Arc<Indexes>,
    git: &str,
    home: &str,
    input: &SearchInput,
) -> Option<Found> {
    let cwd_input = input.cwd.clone();
    let home = home.to_string();
    let cwd =
        tokio::task::spawn_blocking(move || ortres_fs::ignored::workspace_root(&cwd_input, &home))
            .await
            .ok()??;
    let query = normalize_query(&input.query);
    let index = indexes.get(git, &cwd).await?;
    let result = index
        .search(&query, input.limit, input.kind, input.image_only)
        .await?;
    if input.kind == Some(Kind::Directory) || input.image_only {
        return Some(result);
    }
    let worktree_files = find_nested_worktree_files(git, &cwd, &input.query, &result.entries).await;
    if worktree_files.is_empty() {
        return Some(result);
    }
    let mut entries = worktree_files;
    entries.extend(result.entries);
    let truncated = result.truncated || entries.len() > input.limit;
    entries.truncate(input.limit);
    Some(Found { entries, truncated })
}

/// `ProjectListEntriesInput` without `directoryPath`, which Node answers from the index.
pub fn is_valid_list_input(payload: &Value) -> bool {
    payload
        .get("cwd")
        .and_then(Value::as_str)
        .is_some_and(|cwd| !js_trim(cwd).is_empty())
        && payload.get("directoryPath").is_none_or(Value::is_null)
}

/// `WorkspaceEntries.list` without `directoryPath`. `Some(Err(Unsortable))` when a path may
/// sort unlike Node's collation.
pub async fn list(
    indexes: &Arc<Indexes>,
    git: &str,
    home: &str,
    cwd: &str,
) -> Option<Result<Found, Unsortable>> {
    let cwd_input = js_trim(cwd).to_string();
    let home = home.to_string();
    let cwd =
        tokio::task::spawn_blocking(move || ortres_fs::ignored::workspace_root(&cwd_input, &home))
            .await
            .ok()??;
    indexes.get(git, &cwd).await?.list().await
}

/// `withDirectoryAncestors`: a `Map` keyed by path, so a repeated path keeps its
/// first position and its last entry.
fn with_directory_ancestors(entries: Vec<Entry>) -> Vec<Entry> {
    let mut positions: HashMap<String, usize> = HashMap::with_capacity(entries.len());
    let mut result: Vec<Entry> = Vec::with_capacity(entries.len());
    for entry in &entries {
        match positions.get(&entry.path) {
            Some(&position) => {
                if let Some(slot) = result.get_mut(position) {
                    *slot = entry.clone();
                }
            }
            None => {
                positions.insert(entry.path.clone(), result.len());
                result.push(entry.clone());
            }
        }
    }
    for entry in &entries {
        let mut parent = parent_of(&entry.path);
        while let Some(path) = parent.filter(|path| !path.is_empty()) {
            if !positions.contains_key(path) {
                positions.insert(path.to_string(), result.len());
                result.push(Entry {
                    path: path.to_string(),
                    kind: Kind::Directory,
                });
            }
            parent = parent_of(path);
        }
    }
    result
}

/// `normalizeSearchQuery(query, { trimLeadingPattern: /^[@./]+/ })`.
fn normalize_query(query: &str) -> String {
    let trimmed = js_trim(query);
    trimmed.trim_start_matches(['@', '.', '/']).to_lowercase()
}

/// JavaScript's `\s` and `String.prototype.trim` set.
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

/// `scoreSubsequenceMatch` over UTF-16 code units; `None` when `query` is not a subsequence.
fn score_subsequence(value: &str, query: &str) -> Option<i64> {
    let value: Vec<u16> = value.encode_utf16().collect();
    let query: Vec<u16> = query.encode_utf16().collect();
    if query.is_empty() {
        return Some(0);
    }
    let mut query_index = 0;
    let mut first: Option<usize> = None;
    let mut previous: Option<usize> = None;
    let mut gap_penalty: i64 = 0;
    for (value_index, unit) in value.iter().enumerate() {
        if query.get(query_index) != Some(unit) {
            continue;
        }
        let first_index = *first.get_or_insert(value_index);
        if let Some(previous) = previous {
            gap_penalty += (value_index - previous - 1) as i64;
        }
        previous = Some(value_index);
        query_index += 1;
        if query_index == query.len() {
            let span_penalty = (value_index - first_index + 1) as i64 - query.len() as i64;
            let length_penalty = 64.min(value.len() as i64 - query.len() as i64);
            return Some(first_index as i64 * 2 + gap_penalty * 3 + span_penalty + length_penalty);
        }
    }
    None
}

fn is_image_path(path: &str) -> bool {
    let lower = path.to_lowercase();
    IMAGE_EXTENSIONS
        .iter()
        .any(|extension| lower.ends_with(extension))
}

/// `IMAGE_SEARCH_CONSTRAINT`: a glob ANDed with the query's other constraints.
fn image_constraint() -> String {
    let extensions: Vec<String> = IMAGE_EXTENSIONS
        .iter()
        .map(|extension| {
            extension
                .trim_start_matches('.')
                .chars()
                .map(|letter| {
                    if letter.is_ascii_lowercase() {
                        format!("[{letter}{}]", letter.to_ascii_uppercase())
                    } else {
                        letter.to_string()
                    }
                })
                .collect()
        })
        .collect();
    format!("**/*.{{{}}}", extensions.join(","))
}

fn is_lone_fuzzy_path(query: &str) -> bool {
    let trimmed = js_trim(query);
    !trimmed.contains(is_js_whitespace)
        && (trimmed.starts_with('/')
            || (trimmed.ends_with('/') && !trimmed.starts_with(['*', '!', '\\'])))
}

fn to_posix(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

fn trim_directory_separator(path: &str) -> &str {
    path.strip_suffix('/').unwrap_or(path)
}

fn parent_of(path: &str) -> Option<&str> {
    path.rfind('/').map(|index| &path[..index])
}

fn normalized_entry_path(raw: &str) -> String {
    trim_directory_separator(&to_posix(raw)).to_string()
}

fn is_within(entry_path: &str, directory: &str) -> bool {
    directory.is_empty()
        || entry_path
            .strip_prefix(directory)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_ignored_path(ignored: &HashSet<String>, relative_path: &str) -> bool {
    if ignored.is_empty() {
        return false;
    }
    let normalized = normalized_entry_path(relative_path);
    let mut candidate = Some(normalized.as_str());
    while let Some(path) = candidate.filter(|path| !path.is_empty()) {
        if ignored.contains(path) {
            return true;
        }
        candidate = parent_of(path);
    }
    false
}

/// Paths in fff's results that Node does not answer with.
struct Ignored {
    /// What git ignores beyond the `.gitignore` files fff reads. Node drops these from
    /// fff's results as well, after fff has counted them.
    paths: HashSet<String>,
    /// What Node's fff never indexes and this crate's may.
    unindexed: Mutex<UnindexedRules>,
    in_repository: bool,
    /// Whether any indexed folder holds one of those rules, once the scan is over.
    has_rules: OnceLock<bool>,
}

/// `.ignore` files everywhere, because fff's watcher asks only git whether to add a changed
/// file, and `.gitignore` files outside a repository.
struct UnindexedRules {
    overrides: IgnoreFileDecider,
    gitignore: Option<IgnoreFileDecider>,
    folders: HashMap<String, bool>,
}

impl UnindexedRules {
    fn new(cwd: &str, in_repository: bool) -> Self {
        UnindexedRules {
            overrides: IgnoreFileDecider::new(cwd),
            gitignore: (!in_repository).then(|| IgnoreFileDecider::named(cwd, ".gitignore")),
            folders: HashMap::new(),
        }
    }

    /// A walk does not enter an ignored folder, so nothing below one is re-included.
    fn hides(&mut self, path: &str, is_folder: bool) -> bool {
        path.match_indices('/')
            .any(|(end, _)| self.hides_folder(&path[..end]))
            || if is_folder {
                self.hides_folder(path)
            } else {
                self.decides_ignored(path, false)
            }
    }

    fn hides_folder(&mut self, path: &str) -> bool {
        if let Some(hidden) = self.folders.get(path) {
            return *hidden;
        }
        let hidden = self.decides_ignored(path, true);
        self.folders.insert(path.to_string(), hidden);
        hidden
    }

    fn decides_ignored(&mut self, path: &str, is_folder: bool) -> bool {
        self.overrides
            .decide(path, is_folder)
            .or_else(|| self.gitignore.as_mut()?.decide(path, is_folder))
            == Some(IgnoreDecision::Ignored)
    }
}

impl Ignored {
    async fn load(git: &str, cwd: &str) -> Self {
        let paths = load_ignored_paths(git, cwd).await;
        let root = cwd.to_string();
        let in_repository = tokio::task::spawn_blocking(move || {
            Path::new(&root)
                .ancestors()
                .any(|folder| folder.join(".git").exists())
        })
        .await
        .unwrap_or(true);
        Ignored {
            paths,
            unindexed: Mutex::new(UnindexedRules::new(cwd, in_repository)),
            in_repository,
            has_rules: OnceLock::new(),
        }
    }

    /// Whether an ignore file keeps this fff path out of Node's index. Reads files.
    fn hides(&self, raw: &str, kind: Kind) -> Option<bool> {
        let mut rules = self.unindexed.lock().ok()?;
        Some(rules.hides(&normalized_entry_path(raw), kind == Kind::Directory))
    }

    fn without_hidden(&self, items: Vec<Item>) -> Option<Vec<Item>> {
        let mut visible = Vec::with_capacity(items.len());
        for item in items {
            if !self.hides(&item.raw, item.kind)? {
                visible.push(item);
            }
        }
        Some(visible)
    }
}

/// One item of an fff result page, with fff's relative path.
#[derive(Clone)]
struct Item {
    raw: String,
    kind: Kind,
}

struct Page {
    items: Vec<Item>,
    total_matched: usize,
    total_files: usize,
}

#[derive(Clone, Copy)]
enum Mode {
    Files,
    Directories,
    Mixed,
}

/// One `fff_search`, `fff_search_directories` or `fff_search_mixed` call as fff-c makes it.
fn fff_page(
    picker: &SharedFilePicker,
    mode: Mode,
    query: &str,
    offset: usize,
    limit: usize,
) -> Option<Page> {
    let guard = picker.read().ok()?;
    let picker = guard.as_ref()?;
    let options = |combo: i32, min_combo: u32| FuzzySearchOptions {
        max_threads: 0,
        current_file: None,
        project_path: Some(picker.base_path()),
        combo_boost_score_multiplier: combo,
        min_combo_count: min_combo,
        pagination: PaginationArgs { offset, limit },
    };
    Some(match mode {
        Mode::Files => {
            let parsed = QueryParser::default().parse(query);
            let result = picker.fuzzy_search(&parsed, None, options(100, 3));
            Page {
                items: result
                    .items
                    .iter()
                    .map(|item| Item {
                        raw: item.relative_path(picker),
                        kind: Kind::File,
                    })
                    .collect(),
                total_matched: result.total_matched,
                total_files: result.total_files,
            }
        }
        Mode::Directories => {
            let parsed = QueryParser::new(DirSearchConfig).parse(query);
            let result = picker.fuzzy_search_directories(&parsed, options(0, 0));
            Page {
                items: result
                    .items
                    .iter()
                    .map(|item| Item {
                        raw: item.relative_path(picker),
                        kind: Kind::Directory,
                    })
                    .collect(),
                total_matched: result.total_matched,
                total_files: 0,
            }
        }
        Mode::Mixed => {
            let parsed = QueryParser::new(MixedSearchConfig).parse(query);
            let result = picker.fuzzy_search_mixed(&parsed, None, options(100, 3));
            Page {
                items: result
                    .items
                    .iter()
                    .map(|item| match item {
                        MixedItemRef::File(file) => Item {
                            raw: file.relative_path(picker),
                            kind: Kind::File,
                        },
                        MixedItemRef::Dir(dir) => Item {
                            raw: dir.relative_path(picker),
                            kind: Kind::Directory,
                        },
                    })
                    .collect(),
                total_matched: result.total_matched,
                total_files: result.total_files,
            }
        }
    })
}

fn map_file_result(page: &Page, limit: usize, image_only: bool) -> Found {
    let entries: Vec<Entry> = page
        .items
        .iter()
        .map(|item| normalized_entry_path(&item.raw))
        .filter(|path| !path.is_empty() && (!image_only || is_image_path(path)))
        .map(|path| Entry {
            path,
            kind: Kind::File,
        })
        .collect();
    let truncated = entries.len() > limit || page.total_matched > page.items.len();
    Found {
        entries: entries.into_iter().take(limit).collect(),
        truncated,
    }
}

fn root_directory_count(page: &Page) -> i64 {
    i64::from(
        page.items
            .iter()
            .any(|item| item.kind == Kind::Directory && item.raw.is_empty()),
    )
}

fn map_directory_result(page: &Page, limit: usize) -> Found {
    let entries: Vec<Entry> = page
        .items
        .iter()
        .map(|item| normalized_entry_path(&item.raw))
        .filter(|path| !path.is_empty())
        .map(|path| Entry {
            path,
            kind: Kind::Directory,
        })
        .take(limit)
        .collect();
    Found {
        entries,
        truncated: page.total_matched as i64 - root_directory_count(page) > limit as i64,
    }
}

fn map_mixed_result(page: &Page, limit: usize) -> Found {
    let mut entries = Vec::new();
    for item in &page.items {
        let path = normalized_entry_path(&item.raw);
        if !path.is_empty() {
            entries.push(Entry {
                path,
                kind: item.kind,
            });
        }
        if entries.len() >= limit {
            break;
        }
    }
    Found {
        entries,
        truncated: page.total_matched as i64 - root_directory_count(page) > limit as i64,
    }
}

/// `mergeSymlinkMatches`: each link goes before the first index result that matches less closely.
fn merge_symlink_matches(
    indexed: Found,
    link_paths: &HashSet<String>,
    symlinks: &[Entry],
    query: &str,
    limit: usize,
) -> Found {
    if link_paths.is_empty() {
        return indexed;
    }
    let by_path: HashMap<&str, &Entry> = symlinks
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect();
    let score = |entry: &Entry| score_subsequence(&entry.path.to_lowercase(), query);
    let indexed_paths: HashSet<&str> = indexed
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    let mut pending: Vec<(i64, &Entry)> = symlinks
        .iter()
        .filter(|entry| !indexed_paths.contains(entry.path.as_str()))
        .filter_map(|entry| score(entry).map(|score| (score, entry)))
        .collect();
    pending.sort_by_key(|(score, _)| *score);
    let mut entries: Vec<Entry> = Vec::new();
    let mut next = 0;
    for indexed_entry in &indexed.entries {
        let entry = if link_paths.contains(&indexed_entry.path) {
            match by_path.get(indexed_entry.path.as_str()) {
                Some(entry) => *entry,
                None => continue,
            }
        } else {
            indexed_entry
        };
        let entry_score = score(entry).unwrap_or(i64::MAX);
        while let Some((score, pending_entry)) = pending.get(next) {
            if *score >= entry_score {
                break;
            }
            entries.push((*pending_entry).clone());
            next += 1;
        }
        entries.push(entry.clone());
    }
    entries.extend(pending.iter().skip(next).map(|(_, entry)| (*entry).clone()));
    let truncated = indexed.truncated || entries.len() > limit;
    entries.truncate(limit);
    Found { entries, truncated }
}

struct LinkScan {
    entries: Vec<Entry>,
    link_paths: HashSet<String>,
    index_complete: bool,
}

type PendingScan = Shared<BoxFuture<'static, Option<Arc<LinkScan>>>>;

#[derive(Default)]
struct LinkState {
    last: Option<Arc<LinkScan>>,
    expires_at: Option<Instant>,
    pending: Option<PendingScan>,
}

/// What fff's watcher callback reads and marks, from fff's watcher thread.
struct WatchShared {
    cwd: String,
    root: String,
    link_scan_stale: AtomicBool,
    known_link_paths: Mutex<Arc<HashSet<String>>>,
    /// Wakes the task that reloads git's ignored paths, which Node does on `refresh`.
    ignored_changed: tokio::sync::Notify,
    closed: AtomicBool,
}

impl WatchShared {
    fn is_known_link(&self, absolute: &str) -> bool {
        let Some(known) = self.known_link_paths.lock().ok().map(|known| known.clone()) else {
            return false;
        };
        let target = resolve(&[absolute]);
        [&self.cwd, &self.root]
            .iter()
            .any(|base| known.contains(&to_posix(&relative_path_of(base, &target))))
    }

    /// `onWatchBatch`: anything but edits to ordinary files may change links or ignore rules.
    fn on_batch(&self, events: &[WatchEvent]) {
        let edits_only = events.iter().all(|event| {
            let path = event.path.to_string_lossy();
            matches!(event.kind, WatchEventKind::Modified)
                && !is_ignore_file(&path)
                && !self.is_known_link(&path)
        });
        if !edits_only {
            self.link_scan_stale.store(true, Ordering::SeqCst);
            self.ignored_changed.notify_one();
        }
    }
}

/// `/(^|[\\/])\.(git)?ignore$/`.
fn is_ignore_file(path: &str) -> bool {
    [".ignore", ".gitignore"].iter().any(|name| {
        path.strip_suffix(name)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with(['/', '\\']))
    })
}

struct Index {
    git: String,
    cwd: String,
    root: String,
    picker: SharedFilePicker,
    _owner: PickerOwner,
    initial_scan_timed_out: bool,
    ignored: RwLock<Arc<Ignored>>,
    links: Mutex<LinkState>,
    watch: Arc<WatchShared>,
    watch_id: Mutex<Option<WatchId>>,
    /// True once what changed before the watch is listed; closed if that was given up.
    #[cfg_attr(not(test), allow(dead_code))]
    caught_up: tokio::sync::watch::Receiver<bool>,
}

impl Drop for Index {
    fn drop(&mut self) {
        self.watch.closed.store(true, Ordering::SeqCst);
        self.watch.ignored_changed.notify_one();
    }
}

/// Owns an fff picker and destroys it as `fff_destroy` does when dropped.
struct PickerOwner(SharedFilePicker);

impl Drop for PickerOwner {
    fn drop(&mut self) {
        let picker = self.0.clone();
        // Stopping fff's watcher joins its threads, so it stays off the async runtime.
        std::thread::spawn(move || {
            picker.shutdown_watches_and_wait();
            if let Ok(mut guard) = picker.write() {
                drop(guard.take());
            }
        });
    }
}

impl Index {
    /// `WorkspaceSearchIndex.make` for the "paths" variant.
    async fn create(git: &str, cwd: &str) -> Option<Arc<Index>> {
        let walked_since = SystemTime::now();
        let picker = start_picker(cwd, false, true).await?;
        Index::adopt(git, cwd, picker, walked_since, true).await
    }

    /// The index over a picker that has been asked to walk `cwd` since `walked_since`.
    async fn adopt(
        git: &str,
        cwd: &str,
        picker: SharedFilePicker,
        walked_since: SystemTime,
        wait_for_scan: bool,
    ) -> Option<Arc<Index>> {
        // Dropped on any early return below, which hands the search back to Node.
        let owner = PickerOwner(picker.clone());
        let ignored = Ignored::load(git, cwd).await;
        let initial_scan_timed_out = wait_for_scan && !wait_for_index_ready(&picker).await?;
        let real_cwd = cwd.to_string();
        let root = tokio::task::spawn_blocking(move || {
            ortres_fs::read_file::node_realpath(&real_cwd).unwrap_or(real_cwd)
        })
        .await
        .ok()?;
        let watch = Arc::new(WatchShared {
            cwd: cwd.to_string(),
            root: root.clone(),
            link_scan_stale: AtomicBool::new(false),
            known_link_paths: Mutex::new(Arc::new(HashSet::new())),
            ignored_changed: tokio::sync::Notify::new(),
            closed: AtomicBool::new(false),
        });
        let (done, caught_up) = tokio::sync::watch::channel(false);
        let index = Arc::new(Index {
            git: git.to_string(),
            cwd: cwd.to_string(),
            root,
            picker,
            _owner: owner,
            initial_scan_timed_out,
            ignored: RwLock::new(Arc::new(ignored)),
            links: Mutex::new(LinkState::default()),
            watch,
            watch_id: Mutex::new(None),
            caught_up,
        });
        tokio::spawn(reload_ignored_on_change(Arc::downgrade(&index)));
        tokio::spawn(catch_up::catch_up(
            Arc::downgrade(&index),
            walked_since,
            done,
        ));
        index.ensure_watching().await;
        Some(index)
    }

    fn ignored(&self) -> Arc<Ignored> {
        self.ignored
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether `ignored` can hide anything through an ignore file.
    async fn has_unindexed(&self, ignored: &Ignored) -> bool {
        if let Some(known) = ignored.has_rules.get() {
            return *known;
        }
        let complete = !self.is_scanning().await;
        let found = if ignored.in_repository {
            self.has_ignore_file().await
        } else {
            self.has_any_rules_file().await
        };
        if complete {
            *ignored.has_rules.get_or_init(|| found)
        } else {
            found
        }
    }

    /// Asks the index, because a repository can have too many folders to look into each.
    async fn has_ignore_file(&self) -> bool {
        const BEST_MATCHES: usize = 200;
        let root = Path::new(&self.cwd).join(".ignore");
        tokio::task::spawn_blocking(move || root.exists())
            .await
            .unwrap_or(true)
            || self
                .page(Mode::Files, ".ignore", 0, BEST_MATCHES)
                .await
                .is_none_or(|page| {
                    page.items.iter().any(|item| {
                        normalized_entry_path(&item.raw).rsplit('/').next() == Some(".ignore")
                    })
                })
    }

    async fn has_any_rules_file(&self) -> bool {
        let mut directories = self.list_all_directories().await;
        directories.push(String::new());
        let cwd = self.cwd.clone();
        tokio::task::spawn_blocking(move || {
            directories.iter().any(|directory| {
                let folder = Path::new(&cwd).join(directory);
                folder.join(".gitignore").exists() || folder.join(".ignore").exists()
            })
        })
        .await
        .unwrap_or(true)
    }

    async fn progress(&self) -> Option<fff_search::file_picker::ScanProgress> {
        let picker = self.picker.clone();
        tokio::task::spawn_blocking(move || {
            let guard = picker.read().ok()?;
            Some(guard.as_ref()?.get_scan_progress())
        })
        .await
        .ok()
        .flatten()
    }

    async fn is_scanning(&self) -> bool {
        self.progress()
            .await
            .is_none_or(|progress| progress.is_scanning)
    }

    async fn page(&self, mode: Mode, query: &str, offset: usize, limit: usize) -> Option<Page> {
        let picker = self.picker.clone();
        let query = query.to_string();
        tokio::task::spawn_blocking(move || fff_page(&picker, mode, &query, offset, limit))
            .await
            .ok()
            .flatten()
    }

    /// `searchVisible`: grows the first page until hidden entries cannot crowd visible ones out.
    async fn search_visible(&self, mode: Mode, query: &str, page_size: usize) -> Option<Page> {
        let ignored = self.ignored();
        let filtered = self.has_unindexed(&ignored).await;
        let mut size = page_size;
        loop {
            let fetch_size = size;
            let page = if filtered {
                self.search_unhidden(&ignored, mode, query, fetch_size)
                    .await?
            } else {
                self.page(mode, query, 0, fetch_size).await?
            };
            if ignored.paths.is_empty() {
                return Some(page);
            }
            let fetched = page.items.len();
            let items: Vec<Item> = page
                .items
                .into_iter()
                .filter(|item| !is_ignored_path(&ignored.paths, &item.raw))
                .collect();
            if items.len() >= page_size || fetched >= page.total_matched || fetch_size >= PAGE_SIZE
            {
                let hidden = fetched - items.len();
                return Some(Page {
                    items,
                    total_matched: page.total_matched.saturating_sub(hidden),
                    total_files: page.total_files,
                });
            }
            size = PAGE_SIZE.min(fetch_size * 4);
        }
    }

    /// The page an index without the files that ignore files hide would give. It holds one
    /// match more than asked before cutting, so the total tells whether more are left.
    async fn search_unhidden(
        &self,
        ignored: &Arc<Ignored>,
        mode: Mode,
        query: &str,
        page_size: usize,
    ) -> Option<Page> {
        let mut size = page_size.saturating_add(1);
        loop {
            let page = self.page(mode, query, 0, size).await?;
            let fetched = page.items.len();
            let rules = ignored.clone();
            let mut items = tokio::task::spawn_blocking(move || rules.without_hidden(page.items))
                .await
                .ok()??;
            if items.len() > page_size || fetched >= page.total_matched || fetched < size {
                let total_matched = items.len();
                items.truncate(page_size);
                return Some(Page {
                    items,
                    total_matched,
                    total_files: page.total_files,
                });
            }
            size = size.saturating_mul(4).min(page.total_matched);
        }
    }

    async fn search(
        self: &Arc<Self>,
        raw_query: &str,
        limit: usize,
        kind: Option<Kind>,
        image_only: bool,
    ) -> Option<Found> {
        // fff reads "[" and "{" as glob syntax with no escape; "{" goes only if the glob finds nothing.
        let query = raw_query.replace('[', "");
        let incomplete = self.initial_scan_timed_out && self.is_scanning().await;
        let mut found = self.search_names(&query, limit, kind, image_only).await?;
        if found.entries.is_empty() && query.contains('{') {
            found = self
                .search_names(&query.replace('{', ""), limit, kind, image_only)
                .await?;
        }
        found.truncated = incomplete || found.truncated;
        Some(found)
    }

    /// `WorkspaceSearchIndex.list`: the whole index with folder ancestors, sorted by
    /// `localeCompare`. A stable sort, like JavaScript's, so paths ICU ranks equal keep
    /// fff's order.
    async fn list(self: &Arc<Self>) -> Option<Result<Found, Unsortable>> {
        let collator = ortres_fs::browse::COLLATOR.as_ref()?;
        let incomplete = self.initial_scan_timed_out && self.is_scanning().await;
        let page = self.search_visible(Mode::Mixed, "", PAGE_SIZE).await?;
        let mapped = map_mixed_result(&page, MAX_ENTRIES);
        let (symlinks, link_paths) = self.list_symlink_entries().await?;
        // fff's watcher can index a link the scan rejected; only accepted links are listed.
        let mut entries = with_directory_ancestors(
            mapped
                .entries
                .into_iter()
                .filter(|entry| !link_paths.contains(&entry.path))
                .chain(symlinks)
                .collect(),
        );
        if let Err(unsortable) = check_sortable(entries.iter().map(|entry| entry.path.as_str())) {
            return Some(Err(unsortable));
        }
        entries.sort_by(|left, right| collator.compare(&left.path, &right.path));
        let truncated = incomplete || mapped.truncated || entries.len() > MAX_ENTRIES;
        entries.truncate(MAX_ENTRIES);
        Some(Ok(Found { entries, truncated }))
    }

    async fn search_names(
        self: &Arc<Self>,
        query: &str,
        limit: usize,
        kind: Option<Kind>,
        image_only: bool,
    ) -> Option<Found> {
        let (all_symlinks, link_paths) = self.list_symlink_entries().await?;
        let symlinks: Vec<Entry> = all_symlinks
            .into_iter()
            .filter(|entry| {
                if image_only {
                    entry.kind == Kind::File && is_image_path(&entry.path)
                } else {
                    kind.is_none_or(|kind| entry.kind == kind)
                }
            })
            .collect();
        let index_limit = (limit + link_paths.len()).saturating_sub(symlinks.len());
        let page_size = (index_limit + 1).max(1);
        let merge =
            |indexed: Found| merge_symlink_matches(indexed, &link_paths, &symlinks, query, limit);
        if kind == Some(Kind::File) || image_only {
            if image_only && is_lone_fuzzy_path(query) {
                let page = self.search_visible(Mode::Files, query, PAGE_SIZE).await?;
                return Some(merge(map_file_result(&page, index_limit, true)));
            }
            let file_query = if image_only {
                format!("{query} {}", image_constraint())
            } else {
                query.to_string()
            };
            let mut page = self
                .search_visible(Mode::Files, &file_query, page_size)
                .await?;
            if image_only
                && !js_trim(query).is_empty()
                && page.total_files > FILENAME_FALLBACK_MAX_MATCHES
                && page.total_matched > 0
            {
                let unfiltered = self.page(Mode::Files, query, 0, 1).await?;
                if unfiltered.total_matched > FILENAME_FALLBACK_MAX_MATCHES {
                    page = self.search_visible(Mode::Files, query, PAGE_SIZE).await?;
                }
            }
            return Some(merge(map_file_result(&page, index_limit, image_only)));
        }
        if kind == Some(Kind::Directory) {
            let page = self
                .search_visible(Mode::Directories, query, page_size)
                .await?;
            return Some(merge(map_directory_result(&page, index_limit)));
        }
        let page = self.search_visible(Mode::Mixed, query, page_size).await?;
        Some(merge(map_mixed_result(&page, index_limit)))
    }

    /// fff refuses subscriptions until its watcher is up, so each scan retries.
    async fn ensure_watching(&self) -> bool {
        if self.watch_id.lock().is_ok_and(|id| id.is_some()) {
            return true;
        }
        let picker = self.picker.clone();
        let shared = Arc::downgrade(&self.watch);
        let subscribed = tokio::task::spawn_blocking(move || {
            picker
                .watch("", WatchOptions::default(), move |_, events| {
                    if let Some(shared) = shared.upgrade() {
                        shared.on_batch(events);
                    }
                })
                .ok()
        })
        .await
        .ok()
        .flatten();
        match (subscribed, self.watch_id.lock()) {
            (Some(id), Ok(mut slot)) => {
                *slot = Some(id);
                true
            }
            _ => false,
        }
    }

    /// `listSymlinkEntries`: one scan at a time; after the first, a stale result is
    /// answered from unless the rescan finishes within `SYMLINK_RESCAN_WAIT`.
    async fn list_symlink_entries(self: &Arc<Self>) -> Option<(Vec<Entry>, HashSet<String>)> {
        let (pending, last) = {
            let mut state = self.links.lock().ok()?;
            if state
                .expires_at
                .is_some_and(|expires_at| Instant::now() >= expires_at)
            {
                self.watch.link_scan_stale.store(true, Ordering::SeqCst);
            }
            if state.pending.is_none()
                && (state.last.is_none() || self.watch.link_scan_stale.load(Ordering::SeqCst))
            {
                state.pending = Some(self.start_symlink_scan());
            }
            (state.pending.clone(), state.last.clone())
        };
        let result = match (pending, last) {
            (Some(pending), None) => pending.await?,
            (Some(pending), Some(last)) => tokio::time::timeout(SYMLINK_RESCAN_WAIT, pending)
                .await
                .ok()
                .flatten()
                .unwrap_or(last),
            (None, last) => last?,
        };
        let ignored = self.ignored();
        Some((
            result
                .entries
                .iter()
                .filter(|entry| !is_ignored_path(&ignored.paths, &entry.path))
                .cloned()
                .collect(),
            result.link_paths.clone(),
        ))
    }

    fn start_symlink_scan(self: &Arc<Self>) -> PendingScan {
        self.watch.link_scan_stale.store(false, Ordering::SeqCst);
        let index = self.clone();
        let task = tokio::spawn(async move {
            let watched = index.ensure_watching().await;
            let scan = Arc::new(index.scan_symlink_entries().await);
            if let Ok(mut known) = index.watch.known_link_paths.lock() {
                *known = Arc::new(scan.link_paths.clone());
            }
            if let Ok(mut state) = index.links.lock() {
                state.last = Some(scan.clone());
                state.expires_at = (!(watched && scan.index_complete))
                    .then(|| Instant::now() + UNWATCHED_SYMLINK_SCAN_TTL);
                state.pending = None;
            }
            scan
        });
        task.map(Result::ok).boxed().shared()
    }

    /// The folders Node's fff would have indexed.
    async fn list_indexed_directories(&self) -> Vec<String> {
        let directories = self.list_all_directories().await;
        let ignored = self.ignored();
        if !self.has_unindexed(&ignored).await {
            return directories;
        }
        tokio::task::spawn_blocking(move || {
            directories
                .into_iter()
                .filter(|directory| ignored.hides(directory, Kind::Directory) != Some(true))
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    async fn list_all_directories(&self) -> Vec<String> {
        let mut directories = Vec::new();
        let mut offset = 0;
        loop {
            let Some(page) = self
                .page(Mode::Directories, "", offset, SYMLINK_DIRECTORY_PAGE_SIZE)
                .await
            else {
                return directories;
            };
            directories.extend(
                page.items
                    .iter()
                    .map(|item| normalized_entry_path(&item.raw))
                    .filter(|directory| !directory.is_empty()),
            );
            if page.items.len() < SYMLINK_DIRECTORY_PAGE_SIZE {
                return directories;
            }
            offset += SYMLINK_DIRECTORY_PAGE_SIZE;
        }
    }

    /// `scanSymlinkEntries`: fff skips links, so they are read from the folders it indexed.
    async fn scan_symlink_entries(&self) -> LinkScan {
        let index_complete = !self.is_scanning().await;
        let mut directories = vec![String::new()];
        directories.extend(self.list_indexed_directories().await);
        let cwd = self.cwd.clone();
        let root = self.root.clone();
        let scanned =
            tokio::task::spawn_blocking(move || scan_directories(&cwd, &root, &directories))
                .await
                .unwrap_or_default();
        let candidates: Vec<Entry> = scanned
            .iter()
            .flat_map(|directory| directory.links.iter().cloned())
            .collect();
        let link_paths: HashSet<String> = scanned
            .iter()
            .flat_map(|directory| directory.link_paths.iter().cloned())
            .collect();
        if candidates.is_empty() {
            return LinkScan {
                entries: candidates,
                link_paths,
                index_complete,
            };
        }
        let mut ignore_files: Vec<(&str, IgnoreFile)> = scanned
            .iter()
            .filter_map(|directory| {
                directory
                    .ignore_file
                    .as_deref()
                    .map(|contents| (directory.directory.as_str(), IgnoreFile::parse(contents)))
            })
            .collect();
        ignore_files
            .sort_by_key(|(directory, _)| std::cmp::Reverse(directory.encode_utf16().count()));
        let decisions: Vec<Option<IgnoreDecision>> = candidates
            .iter()
            .map(|entry| decide_by_ignore_files(entry, &ignore_files))
            .collect();
        let mut repositories: Vec<&str> = vec![""];
        repositories.extend(
            scanned
                .iter()
                .filter(|directory| directory.is_repository && !directory.directory.is_empty())
                .map(|directory| directory.directory.as_str()),
        );
        repositories.sort_by_key(|repository| std::cmp::Reverse(repository.encode_utf16().count()));
        let mut groups: Vec<(String, Vec<Entry>)> = Vec::new();
        for (entry, decision) in candidates.iter().zip(&decisions) {
            if decision.is_some() {
                continue;
            }
            let repository = repositories
                .iter()
                .find(|repository| is_within(&entry.path, repository) && entry.path != **repository)
                .copied()
                .unwrap_or("");
            match groups.iter_mut().find(|(name, _)| name == repository) {
                Some((_, entries)) => entries.push(entry.clone()),
                None => groups.push((repository.to_string(), vec![entry.clone()])),
            }
        }
        let ignored: HashSet<String> = futures::stream::iter(groups)
            .map(|(repository, entries)| async move {
                list_git_ignored(&self.git, &self.cwd, &repository, &entries).await
            })
            .buffer_unordered(4)
            .collect::<Vec<Vec<String>>>()
            .await
            .into_iter()
            .flatten()
            .collect();
        let entries = candidates
            .into_iter()
            .zip(decisions)
            .filter(|(entry, decision)| match decision {
                None => !ignored.contains(&entry.path),
                Some(decision) => *decision == IgnoreDecision::Included,
            })
            .map(|(entry, _)| entry)
            .collect();
        LinkScan {
            entries,
            link_paths,
            index_complete,
        }
    }
}

/// Reloads git's ignored paths after watched changes, as Node's `refresh` does after writes.
async fn reload_ignored_on_change(index: Weak<Index>) {
    loop {
        let Some(changed) = index.upgrade().map(|index| index.watch.clone()) else {
            return;
        };
        changed.ignored_changed.notified().await;
        if changed.closed.load(Ordering::SeqCst) {
            return;
        }
        let Some(current) = index.upgrade() else {
            return;
        };
        let ignored = Ignored::load(&current.git, &current.cwd).await;
        let hides_folders = !ignored.in_repository;
        if let Ok(mut slot) = current.ignored.write() {
            *slot = Arc::new(ignored);
        }
        if hides_folders {
            // A link scan since the change read the folders the old rules left.
            current.watch.link_scan_stale.store(true, Ordering::SeqCst);
        }
        drop(current);
        // Changes during the reload leave a permit, so they are picked up after this pause.
        tokio::time::sleep(IGNORED_RELOAD_PAUSE).await;
    }
}

/// Asks fff to walk `cwd`; with `watch`, it watches the folder once the walk is over.
async fn start_picker(cwd: &str, content_index: bool, watch: bool) -> Option<SharedFilePicker> {
    let picker = SharedFilePicker::default();
    let base_path = cwd.to_string();
    let shared = picker.clone();
    tokio::task::spawn_blocking(move || {
        FilePicker::new_with_shared_state(
            shared,
            SharedFrecency::default(),
            FilePickerOptions {
                base_path,
                enable_mmap_cache: false,
                enable_content_indexing: content_index,
                watch,
                mode: FFFMode::Neovim,
                cache_budget: None,
                follow_symlinks: false,
                enable_fs_root_scanning: false,
                enable_home_dir_scanning: false,
                git_recency: Default::default(),
            },
        )
    })
    .await
    .ok()?
    .ok()?;
    Some(picker)
}

/// `waitForIndexReady`: `Some(false)` when the scan outlasts `SCAN_TIMEOUT`.
async fn wait_for_index_ready(picker: &SharedFilePicker) -> Option<bool> {
    let deadline = Instant::now() + SCAN_TIMEOUT;
    loop {
        let shared = picker.clone();
        let progress = tokio::task::spawn_blocking(move || {
            let guard = shared.read().ok()?;
            Some(guard.as_ref()?.get_scan_progress())
        })
        .await
        .ok()
        .flatten()?;
        if !progress.is_scanning && progress.is_warmup_complete {
            return Some(true);
        }
        if Instant::now() >= deadline {
            return Some(false);
        }
        tokio::time::sleep(SCAN_POLL).await;
    }
}

/// `decideByIgnoreFiles`, with `ignore_files` deepest folder first.
fn decide_by_ignore_files(
    entry: &Entry,
    ignore_files: &[(&str, IgnoreFile)],
) -> Option<IgnoreDecision> {
    for (directory, file) in ignore_files {
        if !is_within(&entry.path, directory) || entry.path == *directory {
            continue;
        }
        let relative = if directory.is_empty() {
            entry.path.as_str()
        } else {
            &entry.path[directory.len() + 1..]
        };
        // A link is never a folder to a folder-only rule, whatever it targets.
        if let Some(decision) = file.decide(relative, false) {
            return Some(decision);
        }
    }
    None
}

#[derive(Default)]
struct ScannedDirectory {
    directory: String,
    links: Vec<Entry>,
    link_paths: Vec<String>,
    is_repository: bool,
    ignore_file: Option<String>,
}

fn scan_directories(cwd: &str, root: &str, directories: &[String]) -> Vec<ScannedDirectory> {
    let chunk = directories.len().div_ceil(SYMLINK_SCAN_THREADS).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = directories
            .chunks(chunk)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|directory| scan_directory(cwd, root, directory))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap_or_default())
            .collect()
    })
}

/// How libuv's `readdir` classifies a child: on Windows any reparse point is a link.
#[derive(PartialEq, Eq)]
enum DirentType {
    File,
    Directory,
    Link,
    Other,
}

fn dirent_type(entry: &std::fs::DirEntry) -> DirentType {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        let Ok(metadata) = entry.metadata() else {
            return DirentType::Other;
        };
        let attributes = metadata.file_attributes();
        if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            DirentType::Link
        } else if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            DirentType::Directory
        } else {
            DirentType::File
        }
    }
    #[cfg(not(windows))]
    {
        match entry.file_type() {
            Ok(kind) if kind.is_symlink() => DirentType::Link,
            Ok(kind) if kind.is_dir() => DirentType::Directory,
            Ok(kind) if kind.is_file() => DirentType::File,
            _ => DirentType::Other,
        }
    }
}

fn join_entry_path(directory: &str, name: &str) -> String {
    if directory.is_empty() {
        name.to_string()
    } else {
        format!("{directory}/{name}")
    }
}

/// Effect's `readFileString`: UTF-8 with replacement characters and no BOM.
fn read_text(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

/// `scanDirectory`: the links in one indexed folder that resolve inside the workspace.
fn scan_directory(cwd: &str, root: &str, directory: &str) -> ScannedDirectory {
    let folder = resolve(&[cwd, directory]);
    let mut scanned = ScannedDirectory {
        directory: directory.to_string(),
        ..ScannedDirectory::default()
    };
    let Ok(children) = std::fs::read_dir(&folder) else {
        return scanned;
    };
    for child in children.flatten() {
        let name = child.file_name().to_string_lossy().into_owned();
        let kind = dirent_type(&child);
        if name == ".git" {
            scanned.is_repository = true;
        }
        if name == ".ignore" && kind == DirentType::File {
            scanned.ignore_file = read_text(&Path::new(&folder).join(&name));
        }
        if kind != DirentType::Link {
            continue;
        }
        let entry_path = join_entry_path(directory, &name);
        scanned.link_paths.push(entry_path.clone());
        let absolute = resolve(&[cwd, &entry_path]);
        let (Ok(target), Ok(metadata)) = (
            ortres_fs::read_file::node_realpath(&absolute),
            std::fs::metadata(&absolute),
        ) else {
            continue;
        };
        let relative = relative_path_of(root, &resolve(&[&target]));
        let separator = std::path::MAIN_SEPARATOR;
        if relative == ".."
            || relative.starts_with(&format!("..{separator}"))
            || is_absolute(&relative)
            || relative.split(separator).any(|part| part == ".git")
            || !(metadata.is_dir() || metadata.is_file())
        {
            continue;
        }
        scanned.links.push(Entry {
            path: entry_path,
            kind: if metadata.is_dir() {
                Kind::Directory
            } else {
                Kind::File
            },
        });
    }
    scanned
}

/// `listGitIgnoredPaths` with the `.ignore` overrides of `loadIgnoredPaths`: what Git
/// ignores beyond the `.gitignore` files fff reads (info/exclude, global excludes).
async fn load_ignored_paths(git: &str, cwd: &str) -> HashSet<String> {
    let args = [
        "-c",
        "core.fsmonitor=false",
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "-z",
    ];
    let Some(run) = git::exited(git, &args, cwd, None, GIT_TIMEOUT, GIT_MAX_OUTPUT).await else {
        return HashSet::new();
    };
    if run.code != Some(0) || run.stdout_truncated {
        return HashSet::new();
    }
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let cwd = cwd.to_string();
    tokio::task::spawn_blocking(move || {
        let mut decider = IgnoreFileDecider::new(&cwd);
        stdout
            .split('\0')
            .filter(|entry| !entry.is_empty())
            .map(to_posix)
            .filter_map(|entry| {
                let relative = trim_directory_separator(&entry).to_string();
                (decider.decide(&relative, entry.ends_with('/')) != Some(IgnoreDecision::Included))
                    .then_some(relative)
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// `makeIgnoreFileDecider`: the nearest `.ignore` with a pattern matching the path decides.
struct IgnoreFileDecider {
    cwd: String,
    name: &'static str,
    files: HashMap<String, Option<IgnoreFile>>,
}

impl IgnoreFileDecider {
    fn new(cwd: &str) -> Self {
        Self::named(cwd, ".ignore")
    }

    fn named(cwd: &str, name: &'static str) -> Self {
        IgnoreFileDecider {
            cwd: cwd.to_string(),
            name,
            files: HashMap::new(),
        }
    }

    fn decide(&mut self, relative_path: &str, is_folder: bool) -> Option<IgnoreDecision> {
        let segments: Vec<&str> = relative_path.split('/').collect();
        for ancestor in (0..segments.len()).rev() {
            let directory = segments[..ancestor].join("/");
            let (cwd, name) = (&self.cwd, self.name);
            let file = self.files.entry(directory.clone()).or_insert_with(|| {
                read_text(&Path::new(&resolve(&[cwd, &directory])).join(name))
                    .map(|contents| IgnoreFile::parse(&contents))
            });
            let relative = if directory.is_empty() {
                relative_path
            } else {
                &relative_path[directory.len() + 1..]
            };
            if let Some(decision) = file
                .as_ref()
                .and_then(|file| file.decide(relative, is_folder))
            {
                return Some(decision);
            }
        }
        None
    }
}

/// `git check-ignore` over entries of one repository: those it ignores, or `None` when git
/// cannot answer.
async fn check_ignore(
    git: &str,
    cwd: &str,
    repository: &str,
    entries: &[Entry],
) -> Option<Vec<String>> {
    let mut stdin = Vec::new();
    for entry in entries {
        let relative = if repository.is_empty() {
            entry.path.as_str()
        } else {
            &entry.path[repository.len() + 1..]
        };
        stdin.extend_from_slice(b"./");
        stdin.extend_from_slice(relative.as_bytes());
        stdin.push(0);
    }
    let repository_cwd = resolve(&[cwd, repository]);
    let args = [
        "-c",
        "core.fsmonitor=false",
        "check-ignore",
        "--no-index",
        "-z",
        "--stdin",
    ];
    let run = git::exited(
        git,
        &args,
        &repository_cwd,
        Some(stdin),
        GIT_TIMEOUT,
        GIT_MAX_OUTPUT,
    )
    .await;
    if run.as_ref().is_some_and(|run| run.code == Some(1)) {
        return Some(Vec::new());
    }
    let run = run.filter(|run| run.code == Some(0) && !run.stdout_truncated)?;
    let ignored = String::from_utf8_lossy(&run.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(|path| {
            let relative = path.strip_prefix("./").unwrap_or(path);
            if repository.is_empty() {
                relative.to_string()
            } else {
                format!("{repository}/{relative}")
            }
        })
        .collect();
    Some(ignored)
}

/// `listGitIgnored`: each repository answers for the links it owns.
async fn list_git_ignored(
    git: &str,
    cwd: &str,
    repository: &str,
    entries: &[Entry],
) -> Vec<String> {
    if let Some(ignored) = check_ignore(git, cwd, repository, entries).await {
        return ignored;
    }
    // Outside git no rules apply; any other failure hides the repository's links.
    let repository_cwd = resolve(&[cwd, repository]);
    let inside = git::exited(
        git,
        &["rev-parse", "--git-dir"],
        &repository_cwd,
        None,
        GIT_TIMEOUT,
        GIT_MAX_OUTPUT,
    )
    .await
    .is_some_and(|run| run.code == Some(0));
    if inside {
        entries.iter().map(|entry| entry.path.clone()).collect()
    } else {
        Vec::new()
    }
}

/// `findNestedWorktreeFiles`: the index skips gitignored folders where worktrees often live,
/// so a path relative to one is found when it names an existing file exactly.
async fn find_nested_worktree_files(
    git: &str,
    cwd: &str,
    query: &str,
    indexed: &[Entry],
) -> Vec<Entry> {
    let relative_path = js_trim(query).replace('\\', "/");
    if !relative_path.contains('/')
        || relative_path.ends_with('/')
        || is_absolute(&relative_path)
        || ortres_paths::is_windows_absolute_path(&relative_path)
        || relative_path.split('/').any(|segment| segment == "..")
        || indexed.iter().any(|entry| {
            entry.kind == Kind::File
                && (entry.path == relative_path
                    || entry
                        .path
                        .strip_suffix(relative_path.as_str())
                        .is_some_and(|rest| rest.ends_with('/')))
        })
    {
        return Vec::new();
    }
    let list = |z: bool| async move {
        let args: &[&str] = if z {
            &["worktree", "list", "--porcelain", "-z"]
        } else {
            &["worktree", "list", "--porcelain"]
        };
        git::exited(git, args, cwd, None, WORKTREE_LIST_TIMEOUT, 1024 * 1024)
            .await
            .filter(|run| run.code == Some(0))
            .map(|run| String::from_utf8_lossy(&run.stdout).into_owned())
    };
    let listed = match list(true).await {
        Some(listed) => listed,
        None => match list(false).await {
            Some(listed) => listed.replace('\n', "\0"),
            None => return Vec::new(),
        },
    };
    let cwd = cwd.to_string();
    tokio::task::spawn_blocking(move || {
        let real_cwd = ortres_fs::read_file::node_realpath(&cwd).unwrap_or(cwd);
        let separator = std::path::MAIN_SEPARATOR;
        listed
            .split("\0\0")
            .filter_map(|record| {
                let fields: Vec<&str> = record.split('\0').collect();
                let worktree = fields
                    .iter()
                    .find_map(|field| field.strip_prefix("worktree "))?;
                // A `prunable` record's directory is gone; another checkout may now sit there.
                if fields.iter().any(|field| field.starts_with("prunable")) {
                    return None;
                }
                let relative_root = relative_path_of(&real_cwd, &resolve(&[worktree]));
                (!(relative_root.is_empty()
                    || relative_root == ".."
                    || relative_root.starts_with(&format!("..{separator}"))
                    || is_absolute(&relative_root)))
                .then(|| relative_root.split(separator).collect::<Vec<_>>().join("/"))
            })
            .filter_map(|relative_root| {
                let candidate = format!("{relative_root}/{relative_path}");
                std::fs::metadata(resolve(&[&real_cwd, &candidate]))
                    .is_ok_and(|metadata| metadata.is_file())
                    .then_some(Entry {
                        path: candidate,
                        kind: Kind::File,
                    })
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

#[cfg(test)]
#[path = "file_search/gitignore_tests.rs"]
mod gitignore_tests;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_queries_like_node() {
        assert_eq!(normalize_query("@./Src/App"), "src/app");
        assert_eq!(normalize_query("@ Foo"), " foo");
        assert_eq!(normalize_query(""), "");
    }

    #[test]
    fn scores_subsequences_like_search_ranking() {
        assert_eq!(score_subsequence("abc", ""), Some(0));
        assert_eq!(score_subsequence("abc", "abc"), Some(0));
        assert_eq!(score_subsequence("xaybc", "abc"), Some(2 + 3 + 1 + 2));
        assert_eq!(score_subsequence("abc", "abd"), None);
    }

    #[test]
    fn builds_the_image_constraint() {
        let constraint = image_constraint();
        assert!(constraint.starts_with("**/*.{[aA][vV][iI][fF],[bB][mM][pP],"));
        assert!(constraint.ends_with(",[iI][cC][nN][sS]}"));
    }

    #[test]
    fn recognizes_lone_fuzzy_paths() {
        assert!(is_lone_fuzzy_path("/src"));
        assert!(is_lone_fuzzy_path("src/"));
        assert!(!is_lone_fuzzy_path("*src/"));
        assert!(!is_lone_fuzzy_path("a b/"));
        assert!(!is_lone_fuzzy_path("src"));
    }

    #[test]
    fn hides_ignored_paths_and_their_children() {
        let ignored: HashSet<String> = ["build".to_string()].into();
        assert!(is_ignored_path(&ignored, "build/out.js"));
        assert!(is_ignored_path(&ignored, "build/"));
        assert!(!is_ignored_path(&ignored, "builder/x"));
    }

    #[test]
    fn merges_links_by_score() {
        let entry = |path: &str, kind| Entry {
            path: path.to_string(),
            kind,
        };
        let indexed = Found {
            entries: vec![entry("abc", Kind::File), entry("xxabc", Kind::File)],
            truncated: false,
        };
        let links = vec![entry("xabc", Kind::Directory)];
        let link_paths: HashSet<String> = ["xabc".to_string(), "gone".to_string()].into();
        let merged = merge_symlink_matches(indexed, &link_paths, &links, "abc", 10);
        let paths: Vec<&str> = merged.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["abc", "xabc", "xxabc"]);
        assert!(!merged.truncated);
    }

    #[test]
    fn validates_input_like_the_schema() {
        assert!(is_valid_input(
            &json!({ "cwd": "C:/p", "query": "", "limit": 1 })
        ));
        assert!(is_valid_input(
            &json!({ "cwd": "C:/p", "query": "a", "limit": 200, "kind": "file", "imageOnly": true })
        ));
        assert!(is_valid_input(
            &json!({ "cwd": " C:/p ", "query": " a\u{3000}", "limit": 1, "kind": null, "imageOnly": null })
        ));
        assert!(is_valid_input(
            &json!({ "cwd": "C:/p", "query": format!(" {}", "a".repeat(256)), "limit": 1 })
        ));
        let parsed = parse_input(&json!({ "cwd": " C:/p", "query": "\u{feff}a ", "limit": 3 }))
            .expect("parsed");
        assert_eq!((parsed.cwd.as_str(), parsed.query.as_str()), ("C:/p", "a"));
        for bad in [
            json!({ "cwd": " ", "query": "a", "limit": 1 }),
            json!({ "cwd": "", "query": "a", "limit": 1 }),
            json!({ "cwd": "C:/p", "query": "a", "limit": 0 }),
            json!({ "cwd": "C:/p", "query": "a", "limit": 201 }),
            json!({ "cwd": "C:/p", "query": "a", "limit": 1.5 }),
            json!({ "cwd": "C:/p", "query": "a", "limit": "1" }),
            json!({ "cwd": "C:/p", "query": "a", "limit": 1, "kind": "dir" }),
            json!({ "cwd": "C:/p", "query": "a", "limit": 1, "imageOnly": "yes" }),
            json!({ "cwd": "C:/p", "query": "a".repeat(257), "limit": 1 }),
            json!({ "cwd": "C:/p", "limit": 1 }),
        ] {
            assert!(!is_valid_input(&bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn searches_a_workspace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/components")).expect("mkdir");
        std::fs::write(root.join("src/components/Button.tsx"), "x").expect("write");
        std::fs::write(root.join("src/logo.png"), "x").expect("write");
        std::fs::write(root.join("README.md"), "x").expect("write");
        let indexes = Arc::new(Indexes::default());
        let cwd = root.to_string_lossy().into_owned();
        let search = |query: &str, kind: Option<Kind>, image_only: bool| {
            let indexes = indexes.clone();
            let input = SearchInput {
                cwd: cwd.clone(),
                query: query.to_string(),
                limit: 10,
                kind,
                image_only,
            };
            async move {
                search(&indexes, "git", "", &input)
                    .await
                    .expect("answered")
                    .entries
                    .into_iter()
                    .map(|entry| (entry.path, entry.kind))
                    .collect::<Vec<_>>()
            }
        };
        let found = search("button", None, false).await;
        assert_eq!(
            found.first(),
            Some(&("src/components/Button.tsx".to_string(), Kind::File))
        );
        let found = search("comp", Some(Kind::Directory), false).await;
        assert_eq!(found, [("src/components".to_string(), Kind::Directory)]);
        let found = search("", None, true).await;
        assert_eq!(found, [("src/logo.png".to_string(), Kind::File)]);
    }

    #[test]
    fn validates_list_input_like_the_schema() {
        assert!(is_valid_list_input(&json!({ "cwd": " C:/p " })));
        assert!(is_valid_list_input(
            &json!({ "cwd": "C:/p", "directoryPath": null })
        ));
        for bad in [
            json!({ "cwd": " " }),
            json!({ "cwd": 1 }),
            json!({}),
            json!({ "cwd": "C:/p", "directoryPath": "" }),
            json!({ "cwd": "C:/p", "directoryPath": 1 }),
        ] {
            assert!(!is_valid_list_input(&bad), "{bad}");
        }
    }

    #[test]
    fn adds_directory_ancestors_like_a_map() {
        let entry = |path: &str, kind| Entry {
            path: path.to_string(),
            kind,
        };
        let listed = with_directory_ancestors(vec![
            entry("a/b/c.txt", Kind::File),
            entry("x", Kind::File),
            entry("a/b", Kind::File),
            entry("x", Kind::Directory),
        ]);
        assert_eq!(
            listed,
            [
                entry("a/b/c.txt", Kind::File),
                entry("x", Kind::Directory),
                entry("a/b", Kind::File),
                entry("a", Kind::Directory),
            ]
        );
    }

    #[tokio::test]
    async fn lists_a_workspace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        std::fs::create_dir_all(root.join("src/components")).expect("mkdir");
        std::fs::write(root.join("src/components/Button.tsx"), "x").expect("write");
        std::fs::write(root.join("README.md"), "x").expect("write");
        std::fs::write(root.join("_b.md"), "x").expect("write");
        let indexes = Arc::new(Indexes::default());
        let cwd = root.to_string_lossy().into_owned();
        let listed = list(&indexes, "git", "", &cwd)
            .await
            .expect("answered")
            .expect("sortable");
        let paths: Vec<(&str, Kind)> = listed
            .entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry.kind))
            .collect();
        assert_eq!(
            paths,
            [
                ("_b.md", Kind::File),
                ("README.md", Kind::File),
                ("src", Kind::Directory),
                ("src/components", Kind::Directory),
                ("src/components/Button.tsx", Kind::File),
            ]
        );
        assert!(!listed.truncated);

        // A path icu4x may order unlike Node (here Han) leaves the whole listing to Node.
        std::fs::write(root.join("文档.md"), "x").expect("write");
        let indexes = Arc::new(Indexes::default());
        assert_eq!(list(&indexes, "git", "", &cwd).await, Some(Err(Unsortable)));
    }

    #[tokio::test]
    async fn releases_an_idle_index() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.txt"), "x").expect("write");
        let ttl = Duration::from_secs(1);
        let input = SearchInput {
            cwd: dir.path().to_string_lossy().into_owned(),
            query: "a".to_string(),
            limit: 5,
            kind: None,
            image_only: false,
        };
        let held = |indexes: &Indexes| indexes.slots.lock().map(|slots| slots.len()).unwrap_or(0);
        // Each check holds only inside its window, so a run the machine slowed past one
        // is inconclusive and runs again rather than passing or failing by luck.
        for _ in 0..5 {
            let indexes = Arc::new(Indexes {
                slots: Mutex::new(HashMap::new()),
                idle_ttl: ttl,
            });
            let first = Instant::now();
            search(&indexes, "git", "", &input).await.expect("answered");
            let after_first = held(&indexes);
            if first.elapsed() >= ttl {
                continue;
            }
            assert_eq!(after_first, 1);
            tokio::time::sleep(ttl / 2).await;
            let second = Instant::now();
            search(&indexes, "git", "", &input).await.expect("answered");
            // Past the first search's timer, short of the second's.
            tokio::time::sleep_until(second + ttl * 3 / 4).await;
            let after_restart = held(&indexes);
            if second.elapsed() >= ttl {
                continue;
            }
            assert!(first.elapsed() > ttl);
            assert_eq!(after_restart, 1, "a search restarts the idle timer");
            let deadline = Instant::now() + Duration::from_secs(20);
            while held(&indexes) != 0 {
                assert!(
                    Instant::now() < deadline,
                    "the idle index was never released"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(second.elapsed() >= ttl);
            return;
        }
        panic!("every run was slowed past its timing window");
    }
}
